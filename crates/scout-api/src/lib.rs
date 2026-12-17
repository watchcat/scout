/// The commit this binary was built from, as the image build names it
/// (`SCOUT_COMMIT`, which `scripts/deploy-k3s.sh` passes), and `None` for a
/// build that named none, as `cargo run` does. The metrics page says it as
/// `scout_build_info`, and a deploy compares it with what it set out to
/// ship.
///
/// It is read here because every other crate of the workspace depends on
/// this one, scout-browser through scout-core (nothing makes that so but
/// the manifests as they are). Cargo compiles a crate again when a value
/// its `option_env!` read has changed, and then every crate that depends on
/// it, whatever the times on their files say — so in a binary that names a
/// commit, every workspace crate in it was compiled with that commit named;
/// the dependencies come from the cache, as `Cargo.lock` decides them.
/// Read anywhere higher, a crate below that one could still be the last
/// build's.
pub fn commit() -> Option<&'static str> {
    option_env!("SCOUT_COMMIT").filter(|commit| !commit.is_empty())
}

/// How a piece of streamed text changed.
///
/// `Replace` is not an optimisation escape hatch — it is required. The
/// answer can *shrink*: `strip_thinking` discards everything before a
/// closing tag that has no opener, because such a closer means the text
/// began inside a thinking block. A client that only ever appends would go
/// on showing reasoning the run has already retracted.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TextUpdate {
    Append(String),
    Replace(String),
}

impl TextUpdate {
    /// Moves accumulated text forward by this update.
    ///
    /// The counterpart of `Shown::update`. Every client does exactly this,
    /// which is why it lives here rather than being written twice.
    pub fn apply(&self, into: &mut String) {
        match self {
            TextUpdate::Append(delta) => into.push_str(delta),
            TextUpdate::Replace(text) => {
                into.clear();
                into.push_str(text);
            }
        }
    }
}

/// What a client has been shown so far, and what to send it next.
///
/// Producers hold one of these per stream of text and feed it the whole
/// text each time; it works out the smallest honest update. `None` means
/// nothing changed and no event is worth sending.
#[derive(Debug, Default, Clone)]
pub struct Shown(String);

impl Shown {
    pub fn update(&mut self, next: &str) -> Option<TextUpdate> {
        if next == self.0 {
            return None;
        }
        let update = match next.strip_prefix(self.0.as_str()) {
            Some(rest) => TextUpdate::Append(rest.to_string()),
            None => TextUpdate::Replace(next.to_string()),
        };
        self.0 = next.to_string();
        Some(update)
    }
}

/// What the agent has to say while it works, independent of who is
/// listening.
///
/// `Answer` and `Thinking` carry a `TextUpdate` rather than the whole text —
/// see `TextUpdate` for why that update is sometimes a `Replace` rather than
/// an append. `Tool` and `Notice` stay whole text: each is one discrete
/// sentence that never grows, so there is nothing for an update to be
/// relative to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AgentEvent {
    /// A tool started, already rendered as a human sentence.
    Tool(String),
    /// The answer, as it changes.
    Answer(TextUpdate),
    /// Reasoning, as it changes. Shown only while the answer is empty.
    Thinking(TextUpdate),
    /// A line from the run itself rather than from the model — today only
    /// the wrap-up notice when a run is salvaged.
    Notice(String),
    /// One row of the run's trace, as it happens: a tool starting, a tool
    /// finishing, or something the run itself did. Recorded for every run
    /// and shown only to an admin with debug on; Telegram ignores it.
    Trace(TraceFrame),
}

/// A trace row on the wire. `seq` orders rows within a run and joins a
/// `Finished` to its `Started`.
///
/// `Eq` as well as `PartialEq` because `AgentEvent` derives `Eq` and this
/// sits inside it; `serde_json::Value` is `Eq`, so it costs nothing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TraceFrame {
    /// Sent once, first, so the page can fetch the saved trace later.
    Run { run_id: i64 },
    Started { seq: i64, tool: String, args: serde_json::Value, nested: bool },
    Finished { seq: i64, duration_ms: i64, status: String, detail: Option<String> },
    Event { seq: i64, detail: String, error: bool },
}

/// A run as saved: what the trace panel heads with.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RunRow {
    pub id: i64,
    pub started_at: String,
    pub ended_at: Option<String>,
    /// `answered`, `cut_short` or `failed`; `None` while running.
    pub outcome: Option<String>,
    pub detail: Option<String>,
    /// Tokens the run's model calls used, as the provider reported them:
    /// input, the part of input served from the provider's cache, and
    /// output. `None` while running, and on a run from before they were
    /// kept.
    #[serde(default)]
    pub input_tokens: Option<i64>,
    #[serde(default)]
    pub cached_tokens: Option<i64>,
    #[serde(default)]
    pub output_tokens: Option<i64>,
}

/// A trace row as saved. `kind` is `tool` or `event`. `result` is the
/// tool's result text, cut at the store's cap when `truncated`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TraceRow {
    pub seq: i64,
    pub kind: String,
    pub tool: Option<String>,
    pub args: Option<serde_json::Value>,
    pub nested: bool,
    pub started_at: String,
    pub duration_ms: Option<i64>,
    pub status: Option<String>,
    pub detail: Option<String>,
    pub result: Option<String>,
    pub truncated: bool,
}

/// The sending half. `run_agent` takes one by value so that returning drops
/// it, which closes the channel and ends the renderer.
pub type EventSink = tokio::sync::mpsc::UnboundedSender<AgentEvent>;

/// Hands an event to whoever is listening, if anyone is.
///
/// A send fails only when the receiver has gone, which means nobody is
/// watching this run any more. That is not a reason to abandon work the
/// user may still be charged for, so the error is dropped on purpose.
pub fn emit(sink: &EventSink, event: AgentEvent) {
    let _ = sink.send(event);
}

/// One thing to deliver, to one address, on one channel.
///
/// `text` is written here so that a browser and a chat say the same
/// sentence. `channel` is what the caller asked for and is echoed back
/// rather than needed — the Telegram adapter never reads it — because on a
/// wire a row that names its own channel can be logged, batched or
/// forwarded without carrying the query along beside it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DueDelivery {
    pub id: i64,
    pub channel: String,
    pub address: String,
    pub text: String,
}

/// Where the side effects of a run should be delivered.
///
/// A run produces more than an answer: a reminder created mid-conversation
/// has to be sent somewhere later. That destination is a property of *where
/// the request arrived*, not of who made it — in a group chat the address is
/// the group, so a reminder asked for there goes back there. Resolving it
/// from the account's `deliveries` row instead would send it wherever that
/// account last spoke: `note_chat` records incoming chats, group or private
/// alike, last write wins. The destination would then depend on unrelated
/// later activity — quietly, and long after the reminder was made.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReplyTo {
    pub channel: String,
    pub address: String,
}

/// Who a run is for, which thread it belongs to, and where its side effects
/// should go.
///
/// Grouped rather than passed as three parameters because two of them are
/// bare `i64` and sat next to each other. `build_agent(d, account_id,
/// conversation_id, ..)` accepted them transposed, and a mutation check
/// confirmed nothing caught it: the reminder and flight tools were simply
/// wired to the wrong numbers, silently.
///
/// This does not make the mistake impossible — `account_id: conversation_id`
/// still compiles, and that was checked rather than assumed. What it does is
/// move the error from a position to a name, so making it now means writing
/// a line that is wrong on its face. That is worth more here than a test
/// would be, because observing the wiring from outside would mean reaching
/// inside a built agent to see which numbers its tools captured.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RunContext {
    pub account_id: i64,
    pub conversation_id: i64,
    /// Where a reminder made during this run should be delivered, or
    /// `None` when there is nowhere — a browser is not a delivery channel.
    /// A run with `None` is not offered the reminder tool at all, so the
    /// model never promises something that would silently never arrive.
    pub reply_to: Option<ReplyTo>,
    /// The person's own words, for naming a thread that has no name yet —
    /// or `None` when this run has none worth naming it after. Separate
    /// from the prompt because the prompt is not the message: Telegram
    /// appends a `[system note]` to price requests and builds a reaction
    /// follow-up from nothing else, and a title cut from that would read
    /// `cheapest usb hub [system note] This is a…`.
    ///
    /// This carries message text, so it must not be debug-logged whole.
    #[serde(default)]
    pub title_source: Option<String>,
}

impl ReplyTo {
    /// A Telegram chat, by id. The channel string is written once here so
    /// no caller has to spell it.
    pub fn telegram(chat_id: i64) -> Self {
        Self { channel: "telegram".to_string(), address: chat_id.to_string() }
    }
}

/// Who said a thing, as a reader sees it.
///
/// An enum rather than a string so a client cannot invent a third role, and
/// named for what appears on screen rather than for `rig`'s vocabulary — a
/// page that has to translate "assistant" into "Scout" is a page that will
/// eventually translate it inconsistently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Role {
    You,
    Scout,
}

/// One thing said in a conversation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Turn {
    pub role: Role,
    pub text: String,
    /// The run that produced a Scout turn, for its trace. `None` on You
    /// turns and on turns saved before runs were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<i64>,
}

/// One thread in the browser's list. `current` is the one a Telegram
/// message would continue and the mirror follows; exactly one row has it
/// whenever the list is non-empty.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Thread {
    pub id: i64,
    /// Null until the first answer lands.
    pub title: Option<String>,
    pub pinned: bool,
    /// RFC 3339, UTC. A string so the page does not need a date library
    /// to show "2h ago".
    pub updated_at: String,
    pub current: bool,
    /// How many live public links were made from this thread. Absent from
    /// an older server's answer, which is none.
    #[serde(default)]
    pub shared: usize,
}

/// One public link to a copy of a conversation, as its author's list
/// shows it. The copy itself is `SharedPage`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SharedThread {
    /// 22 base64url characters. The address is `/s/{token}`.
    pub token: String,
    /// The thread's title when it was shared.
    pub title: Option<String>,
    /// RFC 3339, UTC.
    pub created_at: String,
    /// How many turns the copy holds.
    pub turns: usize,
}

/// What a public link shows: a conversation as it stood when it was
/// shared. Names nobody, and no turn in it names a run.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SharedPage {
    pub title: Option<String>,
    /// RFC 3339, UTC.
    pub created_at: String,
    pub turns: Vec<Turn>,
}

/// A booking read out of a forwarded email, waiting on the Trips tab.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Arrival {
    pub id: i64,
    pub mail_id: i64,
    pub booking: bool,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub place: Option<String>,
    pub origin: Option<String>,
    pub destination: Option<String>,
    /// Which flight it was, for a flight: what the card shows and what the
    /// leg's own option row is written from. Defaulted on the wire because
    /// a page or a stored reply from before these existed has neither.
    #[serde(default)]
    pub airline: Option<String>,
    #[serde(default)]
    pub flight_number: Option<String>,
    /// The airports it changes planes at, in order. Empty for a direct
    /// flight and for everything that is not one.
    #[serde(default)]
    pub stops: Vec<String>,
    pub date: Option<String>,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub confirmation_code: Option<String>,
    pub price: Option<f64>,
    pub currency: Option<String>,
    pub confidence: Option<f64>,
    pub summary: String,
    pub trip_id: Option<i64>,
    /// The trip's name when `trip_id` is set, for the row.
    pub trip_name: Option<String>,
    pub status: String,
    pub received_at: String,
    pub attachments: Vec<AttachmentRef>,
}

/// A file that came in on an email: what the page needs to draw a link to
/// it and nothing else.
///
/// There is deliberately no size. Nothing displays one — not the pending
/// row, not the Other-mail row, not the trip card, not the printed plan —
/// and the only way to produce one is `octet_length(bytes)`, which makes
/// the query read the file itself: measured at ~13 ms cold and ~1 ms warm
/// per trip read for 40 tickets, on a path that runs once per incoming
/// mail. A feature that wants the size should add a `size` column written
/// at insert, not put that expression back.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AttachmentRef { pub id: i64, pub filename: String, pub mime: String }

/// A message under Other mail: not a booking, unreadable, or ignored.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MailRow {
    pub mail_id: i64,
    pub from: String,
    pub subject: Option<String>,
    pub received_at: String,
    /// `not_booking` | `failed` | `ignored`
    pub reason: String,
    pub forwarded: bool,
    /// Whether this mail came from the account itself — the person
    /// forwarding something out of their own inbox rather than a hotel
    /// writing to their booking address. Such a mail is deliberately not
    /// forwarded, and the row says that rather than leaving `forwarded:
    /// false` to read as a failure.
    ///
    /// Not a column on the mail: it is `sender_is_the_account` asked of
    /// the row's sender, and `scout_core::inbox::view` fills it in, so
    /// the page and the worker cannot come to disagree about one mail.
    pub sent_by_you: bool,
    /// The first decided reading of that mail. One mail can hold several —
    /// a return ticket is two — and this row stands for the mail, so this
    /// names one of them rather than all.
    pub arrival_id: Option<i64>,
    pub attachments: Vec<AttachmentRef>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InboxView {
    pub handle: Option<String>,
    pub domain: String,
    pub pending: Vec<Arrival>,
    pub other: Vec<MailRow>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_context_without_a_title_source_still_arrives() {
        // The field was added after clients existed. A stored or in-flight
        // context written before it must still decode, nameless.
        let run: RunContext =
            serde_json::from_str(r#"{"account_id":1,"conversation_id":2,"reply_to":null}"#).unwrap();
        assert_eq!(run.title_source, None);
    }

    #[test]
    fn emitting_into_a_closed_channel_is_not_an_error() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
        drop(rx);
        // Nobody is listening. A run that is still doing useful work must
        // not be brought down because the chat went away.
        emit(&tx, AgentEvent::Answer(TextUpdate::Append("still working".to_string())));
    }

    #[test]
    fn events_arrive_in_the_order_they_were_sent() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
        emit(&tx, AgentEvent::Tool("searching Kagi".to_string()));
        emit(&tx, AgentEvent::Thinking(TextUpdate::Append("comparing".to_string())));
        emit(&tx, AgentEvent::Answer(TextUpdate::Append("The cheapest".to_string())));
        drop(tx);

        let mut got = Vec::new();
        while let Ok(e) = rx.try_recv() {
            got.push(e);
        }
        assert_eq!(
            got,
            vec![
                AgentEvent::Tool("searching Kagi".to_string()),
                AgentEvent::Thinking(TextUpdate::Append("comparing".to_string())),
                AgentEvent::Answer(TextUpdate::Append("The cheapest".to_string())),
            ]
        );
    }

    #[test]
    fn an_event_survives_the_json_round_trip_both_sides_will_use() {
        // In 2b-2b this crosses a socket. The point of one shared crate is
        // that the two ends cannot disagree about what an event is.
        let each_kind = vec![
            AgentEvent::Tool("🔎 searching: wasmiddel".to_string()),
            AgentEvent::Answer(TextUpdate::Append("The cheapest is".to_string())),
            AgentEvent::Thinking(TextUpdate::Append("comparing fares".to_string())),
            AgentEvent::Notice("wrapped up early".to_string()),
        ];
        for event in each_kind {
            let wire = serde_json::to_string(&event).unwrap();
            let back: AgentEvent = serde_json::from_str(&wire).unwrap();
            assert_eq!(back, event, "round trip changed the event: {wire}");
        }
    }

    #[test]
    fn a_reply_to_survives_a_round_trip_and_names_its_channel() {
        // W4 puts this on a wire, so it has to serialise; the Telegram
        // constructor exists so an adapter cannot spell "telegram" wrong.
        let r = ReplyTo::telegram(-100123);
        assert_eq!(r.channel, "telegram");
        assert_eq!(r.address, "-100123");

        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<ReplyTo>(&json).unwrap(), r);
    }

    #[test]
    fn growing_text_produces_appends_and_shrinking_text_produces_a_replace() {
        let mut shown = Shown::default();
        assert_eq!(shown.update("Here"), Some(TextUpdate::Append("Here".into())));
        assert_eq!(shown.update("Here are"), Some(TextUpdate::Append(" are".into())));
        // Not an extension, so the client has to be told to start over.
        assert_eq!(shown.update("Hello"), Some(TextUpdate::Replace("Hello".into())));
    }

    #[test]
    fn text_that_did_not_change_produces_no_event_at_all() {
        // Otherwise every streamed token inside a <think> block would send
        // an empty Append.
        let mut shown = Shown::default();
        shown.update("same");
        assert_eq!(shown.update("same"), None);
    }

    #[test]
    fn becoming_empty_is_a_replace_and_not_silence() {
        // The retraction. `strip_thinking` discards everything before a
        // stray closer, so the answer can go from text to nothing, and a
        // client that is not told will keep showing reasoning.
        let mut shown = Shown::default();
        shown.update("secret reasoning here");
        assert_eq!(shown.update(""), Some(TextUpdate::Replace(String::new())));
    }

    #[test]
    fn applying_updates_in_order_reproduces_the_text_that_produced_them() {
        let mut shown = Shown::default();
        let mut client = String::new();
        for step in ["a", "ab", "abc", "xyz", "", "done"] {
            if let Some(update) = shown.update(step) {
                update.apply(&mut client);
            }
            assert_eq!(client, step, "client drifted from the source text");
        }
    }

    #[test]
    fn a_thread_serialises_with_the_names_the_page_reads() {
        let t = Thread {
            id: 7,
            title: None,
            pinned: true,
            updated_at: "2026-09-05T10:00:00Z".to_string(),
            current: false,
            shared: 0,
        };
        let json = serde_json::to_value(&t).unwrap();
        assert_eq!(json["id"], 7);
        assert!(json["title"].is_null());
        assert_eq!(json["pinned"], true);
        assert_eq!(json["updated_at"], "2026-09-05T10:00:00Z");
        assert_eq!(json["current"], false);
    }

    #[test]
    fn a_shared_page_carries_turns_and_no_run() {
        let page = SharedPage {
            title: Some("cheapest beans".to_string()),
            created_at: "2026-12-17T10:00:00Z".to_string(),
            turns: vec![
                Turn { role: Role::You, text: "beans?".to_string(), run_id: None },
                Turn { role: Role::Scout, text: "three brands".to_string(), run_id: None },
            ],
        };
        let json = serde_json::to_string(&page).unwrap();
        assert!(!json.contains("run_id"), "a public copy named a run: {json}");
        assert!(json.contains(r#""role":"You""#), "got: {json}");
        let back: SharedPage = serde_json::from_str(&json).unwrap();
        assert_eq!(back, page);
    }

    #[test]
    fn a_shared_thread_serialises_with_the_names_a_list_reads() {
        let s = SharedThread {
            token: "AAAAAAAAAAAAAAAAAAAAAA".to_string(),
            title: None,
            created_at: "2026-12-17T10:00:00Z".to_string(),
            turns: 2,
        };
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["token"], "AAAAAAAAAAAAAAAAAAAAAA");
        assert!(json["title"].is_null());
        assert_eq!(json["turns"], 2);
    }

    #[test]
    fn a_trace_frame_serialises_under_its_own_tag() {
        let f = AgentEvent::Trace(TraceFrame::Started {
            seq: 3, tool: "search_web".into(), args: serde_json::json!({"query": "beans"}), nested: false,
        });
        let json = serde_json::to_value(&f).unwrap();
        assert_eq!(json["Trace"]["kind"], "started");
        assert_eq!(json["Trace"]["seq"], 3);
        let back: AgentEvent = serde_json::from_value(json).unwrap();
        assert!(matches!(back, AgentEvent::Trace(TraceFrame::Started { seq: 3, .. })));
    }

    #[test]
    fn a_turn_without_a_run_still_parses() {
        // Turns saved before run ids existed, and every You turn.
        let t: Turn = serde_json::from_str(r#"{"role":"You","text":"hi"}"#).unwrap();
        assert_eq!(t.run_id, None);
    }

    #[test]
    fn an_arrival_survives_a_round_trip() {
        let a = Arrival {
            id: 1, mail_id: 2, booking: true, kind: Some("stay".into()), title: Some("Hotel Alfama".into()),
            place: Some("Lisbon".into()), origin: None, destination: None, airline: None,
            flight_number: None, stops: Vec::new(), date: Some("2026-10-12".into()),
            starts_at: None, ends_at: Some("2026-10-15".into()), confirmation_code: Some("ABC".into()),
            price: Some(320.0), currency: Some("EUR".into()), confidence: Some(0.9),
            summary: "Hotel Alfama, 12–15 Oct".into(), trip_id: Some(3), trip_name: Some("Lisbon".into()),
            status: "pending".into(), received_at: "2026-09-15 10:00:00".into(),
            attachments: vec![AttachmentRef { id: 4, filename: "ticket.pdf".into(), mime: "application/pdf".into() }],
        };
        let json = serde_json::to_string(&a).unwrap();
        assert_eq!(serde_json::from_str::<Arrival>(&json).unwrap(), a);
    }
}
