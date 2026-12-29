use crate::draft::{resolve_draft, DraftResolution};
use crate::progress::Live;
use crate::text::{split_message, TELEGRAM_LIMIT};
use dashmap::DashMap;
use std::sync::Arc;
use teloxide::net::Download;
use teloxide::prelude::*;
use teloxide::types::{
    ChatAction, CopyTextButton, InlineKeyboardButton, InlineKeyboardButtonKind,
    InlineKeyboardMarkup, MessageReactionUpdated, ParseMode, ReactionType,
};
use teloxide::utils::command::BotCommands;

pub struct App {
    /// Everything that is Scout rather than Telegram. Shared, never owned:
    /// in 2b-2 it lives in another process entirely.
    pub core: Arc<scout_core::core::Core>,
    /// Where the trip page's Mini App starts, when the site is served over
    /// https. `None` in a local run, and then no reply carries a button.
    pub mini_app: Option<url::Url>,
    /// Accounts sharing a live location, and what they have been told
    /// about today, so a place is said once as they come within reach.
    /// In memory on purpose: a live location lasts hours at most, and a
    /// restart costing one repeated line is nothing.
    pub live: DashMap<i64, LiveWatch>,
    /// One entry per (chat_id, sender_id). In a 1:1 chat a single user always
    /// hits the same slot; in a group/supergroup, each allowed user has
    /// their own history, draft and last_seen, isolating conversation
    /// context across tenants.
    pub chats: DashMap<(i64, i64), ChatSession>,
    /// Bot replies are visible to everyone in a chat, so a 👍 on them is
    /// resolved against a chat-scoped (not user-scoped) ring buffer.
    /// Separate from `chats` so removing one user's session doesn't drop
    /// another user's ability to react to historical replies.
    pub replies: DashMap<i64, std::collections::VecDeque<(i32, String)>>,
    /// Replies streaming right now, across every chat. Telegram's throughput
    /// limit is per bot token rather than per chat, so progress edits pace
    /// themselves against this rather than against their own chat alone.
    pub streams: Arc<std::sync::atomic::AtomicUsize>,
    /// Everyone admitted through an invite round and not since revoked,
    /// loaded from `members` at startup. The table is the durable record;
    /// this is what the gate reads.
    ///
    /// Not premature caching: the gate runs on *every* update, including
    /// every message from someone who was never invited. Reading DuckDB
    /// there would take the connection mutex on each one, so anybody who
    /// found the bot could contend with real work just by typing at it.
    /// Disk is touched only when membership actually changes — and the
    /// web can change it, which is what `membership::watch` is for.
    pub members: Arc<dashmap::DashSet<i64>>,
}

/// Every run slot was taken by other people for as long as core was
/// willing to wait. Nothing was spent, and nothing was started.
const OVERLOADED: &str =
    "Scout is busy with other people's requests right now — please try again in a minute.";

/// How many of the bot's own recent replies to keep per chat so reactions
/// (which carry only a message id) can be resolved back to their text.
const SENT_REPLY_CAP: usize = 30;

/// Key for the per-(chat,user) session map. Extracted here so the same
/// tuple is built everywhere; in 1:1 chats the same value is reused.
fn chat_key(chat_id: i64, user_id: i64) -> (i64, i64) {
    (chat_id, user_id)
}

/// One account's live location, as far as the bot has answered it.
#[derive(Debug, Default)]
pub struct LiveWatch {
    /// The local day the nudges below are about; a new day starts over.
    pub day: Option<chrono::NaiveDate>,
    pub nudged: std::collections::HashSet<i64>,
}

#[derive(Default)]
pub struct ChatSession {
    pub pending_draft: Option<String>,
    /// When this chat last had activity; None until the first message.
    pub last_seen: Option<std::time::Instant>,
}

/// True when the gap since `last_seen` exceeds the session TTL.
fn session_expired(last_seen: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    last_seen.is_some_and(|t| now.duration_since(t) > scout_core::session::SESSION_TTL)
}

/// Apply session expiry to one slot and hand back the aged-out history, if
/// there was any, for the continuation check to look at.
///
/// The slot belongs to a single (chat, user) pair, so this only ever touches
/// the caller's own context. A draft is dropped whenever the session ages
/// out, whether or not the history comes back: otherwise a photo drafted
/// before the gap stays armed and the next bare "ok" searches for it.
fn take_expired_session(chat: &mut ChatSession, now: std::time::Instant) -> bool {
    let expired = session_expired(chat.last_seen, now);
    chat.last_seen = Some(now);
    if expired {
        chat.pending_draft = None;
    }
    expired
}


/// Stash a sent reply against the per-chat ring buffer. Every bot reply in
/// `chat_id` is appended, with FIFO eviction past `SENT_REPLY_CAP`. Used by
/// 👍 reactions to resolve a message id back to its text.
fn remember_chat_reply(
    replies: &DashMap<i64, std::collections::VecDeque<(i32, String)>>,
    chat_id: i64,
    message_id: i32,
    text: &str,
) {
    let mut entry = replies.entry(chat_id).or_default();
    entry.push_back((message_id, text.to_string()));
    while entry.len() > SENT_REPLY_CAP {
        entry.pop_front();
    }
}

/// Look up a replied-to bot message by id in the per-chat ring buffer.
fn chat_reply_text(
    replies: &DashMap<i64, std::collections::VecDeque<(i32, String)>>,
    chat_id: i64,
    message_id: i32,
) -> Option<String> {
    replies
        .get(&chat_id)
        .and_then(|r| r.iter().find(|(id, _)| *id == message_id).map(|(_, t)| t.clone()))
}

/// `/start` is deliberately absent: it is the one command that has to reach
/// people the gate rejects, so it is routed by `is_start` on its own branch
/// ahead of this enum. Leaving a variant here that the router never feeds
/// would let a member's `/start` fall through to the LLM.
#[derive(BotCommands, Clone)]
#[command(rename_rule = "lowercase")]
enum Command {
    #[command(description = "show help")]
    Help,
    #[command(description = "forget this conversation and any pending photo draft")]
    Reset,
    #[command(description = "make a public link to this conversation")]
    Share,
    #[command(description = "usage statistics: /stat [days]")]
    Stat(String),
    #[command(description = "admin only: send a message to everyone: /advert <text>")]
    Advert(String),
    #[command(description = "admin only: invite rounds: /invite new|status|open|close|announce")]
    Invite(String),
    #[command(description = "admin only: remove a member: /kick <user_id>")]
    Kick(String),
    #[command(description = "admin only: undo a kick: /unkick <user_id>")]
    Unkick(String),
    #[command(description = "admin only: take a database backup now")]
    Backup,
    #[command(description = "admin only: what Scout has done since the last restart")]
    Metrics,
}

const HELP: &str = "\
I'm Scout - I research products for you.

Just tell me what you're looking for (budget, country, must-haves help).
Send a photo of a product and I'll draft a search from it.
Send a PDF ticket or booking confirmation and I'll put it on your trip once you say Add.
Send your location on a trip day and I'll list what's next, nearest first. Share a live location and I'll say when you're close to something.
Tell me when you bought something and I'll remember where and for how much.
I can remind you when it's time to reorder things you buy regularly.

After 10 quiet minutes I start a fresh conversation automatically (I'll pick
the old one back up if you're clearly continuing the same topic).

Commands:
/reset - forget this conversation right now
/share - a public link to this conversation, as it is now
/stat [days] - your usage statistics (default 7 days)
/help - this message";

/// Appended to `/help` for admins only, so the commands are discoverable by
/// the person who can use them without advertising themselves to everyone
/// else.
const ADMIN_HELP: &str = "\n\
/advert <text> - send an announcement to everyone (admin)\n\
/invite new <name> [capacity] - open a round and get its link (admin)\n\
/invite status - rounds, seats used, and who is waiting (admin)\n\
/invite open|close <name> - resume or stop admitting (admin)\n\
/invite announce <name> - tell the waitlist a round is open (admin)\n\
/kick <user_id> - remove a member (admin)\n\
/unkick <user_id> - undo a kick (admin)\n\
/backup - copy the database now, before doing something risky (admin)\n\
/metrics - runs, tools, provider errors and the store's lock since the last restart (admin)";

/// What `/metrics` says outside a private chat.
const METRICS_IN_PRIVATE: &str = "Ask me for /metrics in our private chat.";

/// What `/share` says in a group: a group's thread is not one person's to
/// make public.
const SHARE_IN_PRIVATE: &str = "I can only share a conversation you have with me directly.";

/// What `/share` says when the bot has no https address for the site, the
/// same condition under which the Mini App has no button.
const SHARE_NOT_SET_UP: &str = "Sharing is not set up here.";

/// What a stranger who sends a bare `/start` is told. The one message a
/// non-member gets unprompted: silence here reads as broken rather than as
/// closed, and pressing START is the single most likely thing a person does
/// with a bot link.
///
/// It does *not* tell them to go and open an invite link. By the time
/// anyone reads this they have messaged Scout — this reply is the answer to
/// their own `/start` — and a chat with history never shows the START
/// button again, so a link would carry no code. Sending the command by hand
/// is the route that still works for them.
const INVITE_ONLY: &str = "Scout is invite-only right now.\n\n\
If you have an invite code, send it to me like this:\n/start your-code-here";

/// Shown when a round cannot take them — full, closed, or a code that never
/// existed. One reply for all three: which it was is information with no
/// use to the person reading it, and telling them would say whether a code
/// they guessed exists.
const ROUND_FULL: &str = "All invites are gone — wait for the next round. \
I'll message you here when one opens.";

const ACCESS_REMOVED: &str = "Your access was removed.";

/// A claim that could not be written down is refused rather than granted.
/// Failing closed is right here: a failure that admits people is a failure
/// that overfills the round.
const CLAIM_FAILED: &str = "Sorry, something went wrong on my side. \
Please try that link again in a minute.";

/// `listener` is the webhook's intake when there is one; without it the
/// dispatcher polls, as it always did.
pub async fn run(bot: Bot, app: Arc<App>, listener: Option<crate::webhook::Listener>) {
    // `/start` is a sibling of the gate, not a child of it: the join path
    // has to reach people the gate would reject. The branch owns the whole
    // `/start` surface — payload or not — because splitting it would leave
    // a stranger's bare `/start` falling through to a gate that drops it
    // silently, and one handler with five cases means no message can take
    // the wrong path.
    let messages = Update::filter_message()
        .branch(dptree::filter(|msg: Message| is_start(&msg)).endpoint(handle_start))
        .branch(
            dptree::entry()
                .filter(|msg: Message, app: Arc<App>| is_member(&app, &msg))
                .branch(
                    dptree::entry()
                        .filter_command::<Command>()
                        .endpoint(handle_command),
                )
                .branch(
                    dptree::filter(|msg: Message| msg.photo().is_some()).endpoint(handle_photo),
                )
                .branch(
                    dptree::filter(|msg: Message| msg.document().is_some()).endpoint(handle_document),
                )
                .branch(
                    dptree::filter(|msg: Message| msg.location().is_some()).endpoint(handle_location),
                )
                .branch(
                    dptree::filter(|msg: Message| msg.text().is_some()).endpoint(handle_text),
                ),
        );
    // Adding this branch makes the dispatcher request message_reaction
    // updates from Telegram automatically (allowed_updates hinting).
    //
    // A button press is gated inside its handler rather than here: the
    // gate reads a `Message`'s sender, and a callback carries its own.
    // A live location arrives as edits of the message that started it.
    let handler = dptree::entry()
        .branch(messages)
        .branch(Update::filter_message_reaction_updated().endpoint(handle_reaction))
        .branch(Update::filter_callback_query().endpoint(handle_callback))
        .branch(
            Update::filter_edited_message()
                .filter(|msg: Message, app: Arc<App>| msg.location().is_some() && is_member(&app, &msg))
                .endpoint(handle_live_location),
        );

    let mut dispatcher = Dispatcher::builder(bot, handler)
        .dependencies(dptree::deps![app])
        .default_handler(|_| async {})
        .enable_ctrlc_handler()
        .build();

    // A deploy must not cut someone off mid-answer. On shutdown the
    // dispatcher stops taking new updates and then awaits every handler
    // still running, so a request that has already started gets to finish.
    // Ctrl-C is covered above; this is the one Docker actually sends.
    #[cfg(unix)]
    {
        let shutdown = dispatcher.shutdown_token();
        tokio::spawn(async move {
            let mut term =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                    Ok(term) => term,
                    Err(e) => {
                        tracing::error!(error = %e, "no SIGTERM handler; deploys will cut requests off");
                        return;
                    }
                };
            term.recv().await;
            tracing::info!("SIGTERM received; finishing in-flight requests before exit");
            let started = std::time::Instant::now();
            if let Ok(drained) = shutdown.shutdown() {
                drained.await;
            }
            tracing::info!(seconds = started.elapsed().as_secs(), "in-flight requests finished");
        });
    }

    match listener {
        Some(listener) => {
            let errors = teloxide::error_handlers::LoggingErrorHandler::with_custom_text("the webhook intake");
            dispatcher.dispatch_with_listener(listener, errors).await
        }
        None => dispatcher.dispatch().await,
    }
}

fn is_member(app: &App, msg: &Message) -> bool {
    let member = sender_id(msg).is_some_and(|id| is_member_id(app, id));
    if !member {
        // Dropped without a word, by design — so said here, or a stranger
        // and a founder the gate stopped recognising look the same.
        tracing::info!(user_id = sender_id(msg), chat_id = msg.chat.id.0, "not a member; ignored");
    }
    member
}

/// The gate: founders from `ALLOWED_TELEGRAM_USER_IDS`, plus everyone
/// admitted through an invite round and not since revoked.
fn is_member_id(app: &App, user_id: i64) -> bool {
    app.core.is_founder(scout_core::ids::TelegramId(user_id)) || app.members.contains(&user_id)
}

/// True for `/start`, with or without an `@bot` suffix and with or without
/// a payload — the whole `/start` surface, since one handler answers all of
/// it.
fn is_start(msg: &Message) -> bool {
    msg.text().is_some_and(|t| start_payload(t).is_some())
}

/// `Some(payload)` — possibly empty — when `text` is a `/start` command.
fn start_payload(text: &str) -> Option<&str> {
    let text = text.trim();
    let (head, rest) = match text.split_once(char::is_whitespace) {
        Some((head, rest)) => (head, rest.trim()),
        None => (text, ""),
    };
    let suffix = head.strip_prefix("/start")?;
    // "/start@scout_bot" is the command; "/started" is a word.
    if !suffix.is_empty() && !suffix.starts_with('@') {
        return None;
    }
    Some(rest)
}

/// The invite code carried by a `/start` message, if it carries one.
fn join_code(text: &str) -> Option<&str> {
    start_payload(text).filter(|p| !p.is_empty())
}

fn sender_id(msg: &Message) -> Option<i64> {
    msg.from.as_ref().map(|u| u.id.0 as i64)
}

/// What `/stat` shows next to a user id. `@handle` when there is one, since
/// that is what people recognise; otherwise the Telegram first/last name.
fn display_name(user: &teloxide::types::User) -> String {
    if let Some(handle) = &user.username {
        return format!("@{handle}");
    }
    match &user.last_name {
        Some(last) => format!("{} {last}", user.first_name),
        None => user.first_name.clone(),
    }
}

/// `/help`'s text for one person: admins get their own commands appended.
fn help_for(app: &App, user_id: i64) -> String {
    match app.core.is_admin(scout_core::ids::TelegramId(user_id)) {
        true => format!("{HELP}{ADMIN_HELP}"),
        false => HELP.to_string(),
    }
}

/// The whole `/start` surface, for members and strangers alike — this is the
/// one handler that runs ahead of the gate.
///
/// Five cases: someone already in, a bare start from a stranger, and the
/// three outcomes of claiming a seat.
async fn handle_start(bot: Bot, msg: Message, app: Arc<App>) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let Some(user_id) = sender_id(&msg) else { return Ok(()) };
    let code = msg.text().and_then(join_code).map(str::to_string);

    // Founders and members: `/start` is just help, as it always was.
    if is_member_id(&app, user_id) {
        note_sender(&app, &msg);
        let intro = match code.is_some() {
            true => "You're already in.\n\n",
            false => "",
        };
        bot.send_message(chat_id, format!("{intro}{}", help_for(&app, user_id))).await?;
        return Ok(());
    }

    let Some(code) = code else {
        // A stranger's bare `/start`. Everything else they send is met with
        // silence; this is the deliberate exception.
        bot.send_message(chat_id, INVITE_ONLY).await?;
        return Ok(());
    };

    let claim = match scout_core::invites::claim(&app.core, user_id, chat_id.0, &code).await {
        Ok(claim) => claim,
        Err(e) => {
            tracing::error!(error = %e, user_id, code, "could not record an invite claim");
            bot.send_message(chat_id, CLAIM_FAILED).await?;
            return Ok(());
        }
    };
    tracing::info!(user_id, code, outcome = ?claim, "invite claim");

    match claim {
        scout_core::invites::Claim::Admitted => {
            app.members.insert(user_id);
            // Only now: `user_chats` is /advert's address book, and a
            // person turned away at the door has not used this bot.
            note_sender(&app, &msg);
            bot.send_message(
                chat_id,
                format!("You're in — welcome to Scout.\n\n{}", help_for(&app, user_id)),
            )
            .await?;
        }
        // The table is the authority when it and the set disagree, so a
        // claim that says they are in puts them in.
        scout_core::invites::Claim::AlreadyIn => {
            app.members.insert(user_id);
            note_sender(&app, &msg);
            bot.send_message(
                chat_id,
                format!("You're already in.\n\n{}", help_for(&app, user_id)),
            )
            .await?;
        }
        scout_core::invites::Claim::Revoked => {
            bot.send_message(chat_id, ACCESS_REMOVED).await?;
        }
        scout_core::invites::Claim::NoRoom => {
            bot.send_message(chat_id, ROUND_FULL).await?;
        }
    }
    Ok(())
}

async fn handle_command(
    bot: Bot,
    msg: Message,
    cmd: Command,
    app: Arc<App>,
) -> ResponseResult<()> {
    // Commands are not counted as requests, but they do tell us who is
    // asking — without this, running /stat never records your own name.
    note_sender(&app, &msg);
    match cmd {
        Command::Help => {
            let help = sender_id(&msg)
                .map(|id| help_for(&app, id))
                .unwrap_or_else(|| HELP.to_string());
            bot.send_message(msg.chat.id, help).await?;
        }
        Command::Invite(arg) => handle_invite(&bot, &msg, &app, &arg).await?,
        Command::Kick(arg) => handle_kick(&bot, &msg, &app, &arg, true).await?,
        Command::Unkick(arg) => handle_kick(&bot, &msg, &app, &arg, false).await?,
        Command::Reset => {
            // Only the caller's session in this chat is cleared; other
            // allowed users keep theirs intact.
            let Some(user_id) = sender_id(&msg) else {
                tracing::debug!("/reset from a message with no sender; ignoring");
                return Ok(());
            };
            app.chats.remove(&chat_key(msg.chat.id.0, user_id));
            // History lives in the store now, so clearing the slot alone
            // would leave the thread intact and /reset would do nothing.
            // A fresh conversation is what "cleared" has to mean.
            let account_id = match scout_core::session::account_of(
                &app.core,
                scout_core::ids::TelegramId(user_id),
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    tracing::error!(error = %e, user_id, "could not resolve an account");
                    bot.send_message(msg.chat.id, CLAIM_FAILED).await?;
                    return Ok(());
                }
            };
            let scope = crate::scope::conversation_scope(msg.chat.id.0, user_id);
            if let Err(e) = scout_core::session::reset(&app.core, account_id, &scope).await {
                tracing::error!(error = %e, user_id, "could not clear the conversation");
                bot.send_message(msg.chat.id, CLAIM_FAILED).await?;
                return Ok(());
            }
            bot.send_message(msg.chat.id, "Conversation cleared.").await?;
        }
        Command::Share => {
            let Some(user_id) = sender_id(&msg) else {
                tracing::debug!("/share from a message with no sender; ignoring");
                return Ok(());
            };
            if !msg.chat.is_private() {
                bot.send_message(msg.chat.id, SHARE_IN_PRIVATE).await?;
                return Ok(());
            }
            let Some(launch) = app.mini_app.as_ref() else {
                bot.send_message(msg.chat.id, SHARE_NOT_SET_UP).await?;
                return Ok(());
            };
            let account_id = match scout_core::session::account_of(
                &app.core,
                scout_core::ids::TelegramId(user_id),
            )
            .await
            {
                Ok(id) => id,
                Err(e) => {
                    tracing::error!(error = %e, user_id, "could not resolve an account");
                    bot.send_message(msg.chat.id, CLAIM_FAILED).await?;
                    return Ok(());
                }
            };
            // The command and this reply are not turns: no run, nothing
            // saved, so neither is in this copy or a later one.
            let token = scout_core::shared_threads::fresh_token();
            let outcome = match scout_core::shared_threads::share_current(&app.core, account_id, token).await {
                Ok(outcome) => outcome,
                Err(e) => {
                    tracing::error!(error = %e, user_id, "could not share the conversation");
                    bot.send_message(msg.chat.id, "Sorry, I could not make a link. Try again.").await?;
                    return Ok(());
                }
            };
            bot.send_message(msg.chat.id, crate::share::reply(&outcome, launch)).await?;
        }
        Command::Backup => {
            let Some(user_id) = msg.from.as_ref().map(|u| u.id.0 as i64) else {
                return Ok(());
            };
            if !app.core.is_admin(scout_core::ids::TelegramId(user_id)) {
                bot.send_message(msg.chat.id, scout_core::invites::NOT_ADMIN).await?;
                return Ok(());
            }
            let reply = match app.core.backup(scout_core::backup::Reason::Manual).await {
                Ok(to) => {
                    let kb = std::fs::metadata(&to).map(|m| m.len() / 1024).unwrap_or(0);
                    format!("Backed up to {} ({kb} KB)", to.display())
                }
                // Said out loud rather than only logged: a backup nobody knows
                // failed is the same as no backup.
                Err(e) => format!("Backup failed: {e}"),
            };
            bot.send_message(msg.chat.id, reply).await?;
        }
        // The same counts `/metrics` serves on the pod's own port, read
        // from memory: this is the process that keeps them. Admin only,
        // because they are everyone's runs, not the caller's.
        Command::Metrics => {
            let Some(user_id) = sender_id(&msg) else { return Ok(()) };
            if !app.core.is_admin(scout_core::ids::TelegramId(user_id)) {
                bot.send_message(msg.chat.id, scout_core::invites::NOT_ADMIN).await?;
                return Ok(());
            }
            // The admin is who asked, not who reads: in a group the
            // answer would go to everyone in it.
            if !msg.chat.is_private() {
                bot.send_message(msg.chat.id, METRICS_IN_PRIVATE).await?;
                return Ok(());
            }
            bot.send_message(msg.chat.id, scout_core::metrics::global().summary()).await?;
        }
        Command::Advert(body) => {
            let Some(user_id) = sender_id(&msg) else { return Ok(()) };
            // Same gate as the cross-user /stat view: the admin list is
            // the whole access-control surface for anything that reaches
            // beyond the caller.
            if !app.core.is_admin(scout_core::ids::TelegramId(user_id)) {
                bot.send_message(msg.chat.id, scout_core::invites::NOT_ADMIN).await?;
                return Ok(());
            }
            let body = match check_advert(&body) {
                Ok(body) => body.to_string(),
                Err(problem) => {
                    bot.send_message(msg.chat.id, problem).await?;
                    return Ok(());
                }
            };

            let targets = scout_core::invites::advert_targets(&app.core).await;
            let targets = match targets {
                Ok(targets) => targets,
                Err(e) => {
                    tracing::error!(error = %e, "could not read broadcast targets");
                    bot.send_message(msg.chat.id, "Sorry, couldn't work out who to send to.")
                        .await?;
                    return Ok(());
                }
            };

            let from = msg
                .from
                .as_ref()
                .map(display_name)
                .unwrap_or_else(|| "the admin".to_string());
            let text = advert_message(&body, &from);
            let results = broadcast(&bot, &targets, &text, None).await;
            let sent = results.iter().filter(|(_, d)| *d == Delivered::Ok).count();
            let failed: Vec<i64> = results
                .iter()
                .filter(|(_, d)| *d != Delivered::Ok)
                .map(|(recipient, _)| *recipient)
                .collect();

            let mut report = format!("Sent to {sent} chat(s).");
            if !failed.is_empty() {
                report.push_str(&format!(
                    "\nCould not reach {}: {}",
                    failed.len(),
                    failed.iter().map(|id| id.to_string()).collect::<Vec<_>>().join(", ")
                ));
            }
            bot.send_message(msg.chat.id, report).await?;
        }
        Command::Stat(arg) => {
            let Some(user_id) = sender_id(&msg) else {
                tracing::debug!("/stat from a message with no sender; ignoring");
                return Ok(());
            };
            // Ask Telegram for any display names we are missing before
            // reporting, so the table reads as people rather than numbers.
            backfill_names(&bot, &app).await;
            let report = scout_core::stats::report(&app.core, user_id, &arg).await;
            bot.send_message(msg.chat.id, format!("<pre>{report}</pre>"))
                .parse_mode(ParseMode::Html)
                .await?;
        }
    }
    Ok(())
}

/// How many names one `/stat` will look up. Bounded because each is a
/// round trip to Telegram; the answers are stored, so a second `/stat`
/// picks up where this one stopped.
const NAME_BACKFILL_LIMIT: usize = 25;

/// Fills in display names Scout has never recorded, by asking Telegram.
///
/// Takes both ids from the store: the Telegram one to ask with, the account
/// one to file under. Deriving one from the other is what previously turned a
/// stats report into `get_chat(ChatId(3))`.
async fn backfill_names(bot: &Bot, app: &Arc<App>) {
    let missing = match app.core.accounts_missing_names(NAME_BACKFILL_LIMIT).await {
        Ok(missing) => missing,
        Err(e) => {
            tracing::debug!(error = %e, "could not list accounts missing a name");
            return;
        }
    };
    for (account_id, telegram_id) in missing {
        let chat = match bot.get_chat(ChatId(telegram_id)).await {
            Ok(chat) => chat,
            // Blocked the bot, deleted account, never a private chat —
            // none of it is worth failing /stat over.
            Err(e) => {
                tracing::debug!(error = %e, telegram_id, "could not look up a display name");
                continue;
            }
        };
        let Some(name) = chat_display_name(&chat) else { continue };
        if let Err(e) = app.core.record_name(account_id, name).await {
            tracing::debug!(error = %e, account_id, "could not record a display name");
        }
    }
}

/// The `/stat` label for a chat fetched by id, matching `display_name` for
/// a `User`. Only private chats carry a person's name.
fn chat_display_name(chat: &teloxide::types::ChatFullInfo) -> Option<String> {
    if let Some(handle) = chat.username() {
        return Some(format!("@{handle}"));
    }
    let first = chat.first_name()?;
    Some(match chat.last_name() {
        Some(last) => format!("{first} {last}"),
        None => first.to_string(),
    })
}

/// Fire-and-forget usage logging; never delays request handling.
fn log_request(app: &Arc<App>, account_id: i64, kind: &'static str) {
    let core = app.core.clone();
    tokio::spawn(async move {
        if let Err(e) = core.log_request(account_id, kind).await {
            tracing::warn!(error = %e, "request logging failed");
        }
    });
}

/// Telegram clears the "typing…" indicator about five seconds after the
/// action is sent, so keeping it lit means resending it.
const TYPING_REFRESH: std::time::Duration = std::time::Duration::from_secs(4);

/// Holds Telegram's "typing…" indicator up for as long as it is alive, and
/// drops it the moment it goes out of scope.
///
/// The progress message covers the parts of a run that produce events. It
/// cannot cover the parts that produce nothing — a slow page render, or a
/// model call that stalls — and during those the last edit just sits there,
/// indistinguishable from a crashed bot. One user watched five minutes of
/// that. The indicator is the cheapest honest signal available: it says the
/// process is alive and this run has not been abandoned, without editing a
/// message or claiming progress that isn't happening.
struct Typing(tokio::task::JoinHandle<()>);

impl Typing {
    fn start(bot: Bot, chat_id: ChatId) -> Self {
        Self(tokio::spawn(async move {
            loop {
                // Failures are ignored on purpose: a missing indicator must
                // never be the reason a reply doesn't arrive.
                let _ = bot.send_chat_action(chat_id, ChatAction::Typing).await;
                tokio::time::sleep(TYPING_REFRESH).await;
            }
        }))
    }
}

impl Drop for Typing {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Fire-and-forget name refresh, so `/stat` has something to print besides
/// an id. Separate from `log_request` on purpose: running a command should
/// teach the bot your name without inflating your request count.
fn note_user(app: &Arc<App>, user_id: i64, name: String) {
    let core = app.core.clone();
    tokio::spawn(async move {
        if let Err(e) = core.note_display_name(user_id, name).await {
            tracing::warn!(error = %e, "display name update failed");
        }
    });
}

fn note_sender(app: &Arc<App>, msg: &Message) {
    if let Some(user) = msg.from.as_ref() {
        note_user(app, user.id.0 as i64, display_name(user));
        note_chat(app, user.id.0 as i64, msg.chat.id.0);
    }
}

/// Records where this person is talking, so `/advert` can reach them. A
/// user id is only the same as a chat id in a private chat.
fn note_chat(app: &Arc<App>, user_id: i64, chat_id: i64) {
    let core = app.core.clone();
    tokio::spawn(async move {
        if let Err(e) = core.note_address(user_id, "telegram", chat_id.to_string()).await {
            tracing::warn!(error = %e, "could not record the user's chat");
        }
    });
}

/// How an announcement reads when it lands. Marked as one, because it
/// arrives unprompted in a chat that is otherwise only ever a reply — and
/// says who sent it, so nobody has to wonder whether the bot has started
/// messaging people on its own.
pub fn advert_message(body: &str, from: &str) -> String {
    format!("Announcement from {from}:\n\n{}", body.trim())
}

/// What `/advert` refuses to send, with the reason as the user will read it.
pub fn check_advert(body: &str) -> Result<&str, String> {
    let body = body.trim();
    if body.is_empty() {
        return Err(
            "usage: /advert <message> — sends it to everyone who has used this bot. \
             Nothing is sent until you give it something to say."
                .to_string(),
        );
    }
    // Telegram rejects anything over 4096 characters, and the prefix has to
    // fit too. Better to say so than to have the send fail per recipient.
    if body.chars().count() > 3500 {
        return Err(format!(
            "that is {} characters; keep an announcement under 3500 so it fits in one message",
            body.chars().count()
        ));
    }
    Ok(body)
}














/// One recipient's outcome in a broadcast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivered {
    Ok,
    /// Cannot be reached again, ever: blocked the bot, deleted the account,
    /// or the chat is gone. Kept apart from `Failed` because it is
    /// permanent — a waitlist row for one of these would otherwise be
    /// retried at every future round, forever.
    Gone,
    Failed,
}

/// Telegram's bulk limit is around 30 messages per second across the whole
/// token. `/advert` was written when everyone who used this bot lived in
/// one house and a sequential loop stayed under that by accident; a hundred
/// members is where that stops being true. 20 per second leaves room for
/// the ordinary replies the bot is still sending while a broadcast runs.
const BROADCAST_INTERVAL: std::time::Duration = std::time::Duration::from_millis(50);

/// Sends `text` to each `(recipient, chat)` in turn and reports what
/// happened to each, so a caller that has bookkeeping to do — the announce
/// stamps who it reached and drops who it never can — knows which is which.
async fn broadcast(
    bot: &Bot,
    targets: &[(i64, i64)],
    text: &str,
    parse_mode: Option<ParseMode>,
) -> Vec<(i64, Delivered)> {
    let mut out = Vec::with_capacity(targets.len());
    for (i, (recipient, chat_id)) in targets.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(BROADCAST_INTERVAL).await;
        }
        let outcome = send_once(bot, ChatId(*chat_id), text, parse_mode).await;
        if outcome != Delivered::Ok {
            tracing::warn!(recipient, chat_id, ?outcome, "broadcast message not delivered");
        }
        out.push((*recipient, outcome));
    }
    out
}

async fn send_once(
    bot: &Bot,
    chat_id: ChatId,
    text: &str,
    parse_mode: Option<ParseMode>,
) -> Delivered {
    let attempt = async |bot: &Bot| {
        let req = bot.send_message(chat_id, text.to_string());
        match parse_mode {
            Some(mode) => req.parse_mode(mode).await.map(|_| ()),
            None => req.await.map(|_| ()),
        }
    };
    let Err(e) = attempt(bot).await else {
        return Delivered::Ok;
    };
    // Flood control is Telegram asking the *bot* to slow down, not a
    // recipient who cannot be reached. Counting it as a failure would
    // report a delivered-later message as lost; waiting the time it named
    // is the only thing that works.
    if let teloxide::RequestError::RetryAfter(after) = &e {
        let wait = after.duration();
        if wait <= MAX_FLOOD_WAIT {
            tracing::warn!(
                seconds = wait.as_secs(),
                chat_id = chat_id.0,
                "broadcast throttled; waiting as asked"
            );
            tokio::time::sleep(wait).await;
            return match attempt(bot).await {
                Ok(()) => Delivered::Ok,
                Err(e) => classify_send(&e),
            };
        }
    }
    classify_send(&e)
}

fn classify_send(e: &teloxide::RequestError) -> Delivered {
    use teloxide::{ApiError, RequestError};
    match e {
        RequestError::Api(
            ApiError::BotBlocked | ApiError::UserDeactivated | ApiError::ChatNotFound,
        ) => Delivered::Gone,
        _ => Delivered::Failed,
    }
}










/// Delivers an announcement core has planned, then tells core what landed.
///
/// Three steps on purpose: core decides who and what, the adapter sends, core
/// records. That is the shape a network forces, and it is the reason a failed
/// send is retried while a blocked recipient is dropped.
async fn announce_round(
    bot: &Bot,
    msg: &Message,
    app: &Arc<App>,
    code: &str,
) -> ResponseResult<()> {
    let planned = match scout_core::invites::plan_announcement(&app.core, code).await {
        Ok(planned) => planned,
        Err(e) => {
            tracing::error!(error = %e, "could not plan the announcement");
            bot.send_message(msg.chat.id, "Sorry, I couldn't read the rounds.").await?;
            return Ok(());
        }
    };
    let (targets, text) = match planned {
        scout_core::invites::Announcement::Refused(reason) => {
            bot.send_message(msg.chat.id, reason).await?;
            return Ok(());
        }
        scout_core::invites::Announcement::Ready { targets, text } => (targets, text),
    };

    let results = broadcast(bot, &targets, &text, Some(ParseMode::Html)).await;

    let outcomes: Vec<(i64, scout_core::invites::Reached)> = results
        .iter()
        .map(|(recipient, outcome)| {
            let reached = match outcome {
                Delivered::Ok => scout_core::invites::Reached::Yes,
                Delivered::Gone => scout_core::invites::Reached::Gone,
                Delivered::Failed => scout_core::invites::Reached::No,
            };
            (*recipient, reached)
        })
        .collect();

    let sent = outcomes.iter().filter(|(_, r)| *r == scout_core::invites::Reached::Yes).count();
    let dropped = outcomes.iter().filter(|(_, r)| *r == scout_core::invites::Reached::Gone).count();
    let retryable = outcomes.iter().filter(|(_, r)| *r == scout_core::invites::Reached::No).count();

    if let Err(e) = scout_core::invites::record_announcement(&app.core, outcomes).await {
        tracing::warn!(error = %e, "could not record what the announcement reached");
    }

    let mut report = format!("Told {sent} of {} people about \"{code}\".", targets.len());
    if dropped > 0 {
        report.push_str(&format!(
            "\nDropped {dropped} who have blocked Scout or deleted the chat."
        ));
    }
    if retryable > 0 {
        report.push_str(&format!(
            "\n{retryable} couldn't be reached this time; run it again to retry them."
        ));
    }
    report.push_str("\n\nThe message asks them to send the join command rather \
                     than tap a link, because a link carries no code into a chat \
                     that already has history.");
    bot.send_message(msg.chat.id, report).await?;
    Ok(())
}



async fn handle_text(bot: Bot, msg: Message, app: Arc<App>) -> ResponseResult<()> {
    let text = msg.text().unwrap_or_default().to_string();
    let chat_id = msg.chat.id;
    let Some(user_id) = sender_id(&msg) else { return Ok(()) };
    // Resolved once, before anything below is asked a question: everything
    // core stores for this person hangs off the account id, and a Telegram
    // id smuggled past here would read and write somebody else's row.
    let account_id = match scout_core::session::account_of(
        &app.core,
        scout_core::ids::TelegramId(user_id),
    )
    .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "could not resolve an account");
            return Ok(());
        }
    };
    // Checked before the request is logged: otherwise somebody over their
    // cap would push their own count up by being told they are over it, and
    // /stat would report refusals as work.
    if let Some(refusal) = scout_core::session::over_daily_cap(&app.core, account_id).await {
        bot.send_message(chat_id, refusal).await?;
        return Ok(());
    }
    log_request(&app, account_id, "text");
    note_sender(&app, &msg);

    // Session expiry: after a long gap the old context is set aside; a quick
    // LLM check restores it when the new message continues the same topic.
    // The session belongs to one (chat, user) pair, so what is restored is
    // always the caller's own context — in a group, user B can never inherit
    // user A's.
    let key = chat_key(chat_id.0, user_id);
    {
        // The draft is still in memory and still dies with the gap.
        let mut chat = app.chats.entry(key).or_default();
        take_expired_session(&mut chat, std::time::Instant::now());
    }
    let scope = crate::scope::conversation_scope(chat_id.0, user_id);
    let conversation_id = match scout_core::session::resolve_conversation(&app.core, account_id, &scope, &text).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "could not open a conversation");
            return Ok(());
        }
    };

    let pending = app
        .chats
        .get(&key)
        .and_then(|c| c.pending_draft.clone());
    let resolution = resolve_draft(pending.as_deref(), &text);
    let had_draft = !matches!(resolution, DraftResolution::NoDraft);
    if had_draft {
        if let Some(mut chat) = app.chats.get_mut(&key) {
            chat.pending_draft = None;
        }
    }
    // Two things, not one: what the agent is asked, and what the person
    // actually said. They part company on the next two lines — a draft is
    // wrapped in an instruction and a price request gets a note appended —
    // and a thread named after the prompt would be named after those.
    let (prompt, said) = match resolution {
        DraftResolution::NoDraft => (text.clone(), text),
        DraftResolution::Cancelled => {
            bot.send_message(chat_id, "Okay, dropped it.").await?;
            return Ok(());
        }
        DraftResolution::Confirmed(draft) | DraftResolution::Replaced(draft) => {
            (format!("Find this product for me: {draft}"), draft)
        }
    };

    let prompt = if looks_like_price_request(&prompt) {
        tracing::info!(chat_id = chat_id.0, "price request; requiring compare_prices");
        format!("{prompt}{PRICE_REQUEST_NOTE}")
    } else {
        prompt
    };

    let _typing = Typing::start(bot.clone(), chat_id);

    let (events, incoming) = tokio::sync::mpsc::unbounded_channel();
    let live = Live::new(bot.clone(), chat_id, app.streams.clone());
    // join! rather than spawn: both futures run in this task, so the
    // renderer's futures need no Send bound. `events` moves into the run and
    // drops when it returns, which is what ends the renderer.
    // Bound rather than passed inline: it has to outlive the borrow the run
    // holds on it. Every field is named here, which is what stops the two
    // adjacent i64s being handed over the wrong way round.
    let run = scout_api::RunContext {
        account_id,
        conversation_id,
        reply_to: Some(scout_api::ReplyTo::telegram(chat_id.0)),
        title_source: Some(said),
    };
    let (result, (mut live, touched)) = tokio::join!(
        scout_core::run::run_agent(&app.core, events, &run, &prompt),
        crate::progress::render_events(live, incoming),
    );
    match result {
        Ok(scout_core::run::RunOutcome::Answered { reply, chips }) => {
            let button = crate::chips::under_answer(chips, open_trip_button(&app, chat_id, &touched));
            tracing::info!(chat_id = chat_id.0, chars = reply.len(), trip_button = button.is_some(), "answered");
            deliver(&bot, &app, &mut live, chat_id, &reply, button).await?;
            record_own_turn(&app.core, account_id, chat_id.0).await;
        }
        Ok(scout_core::run::RunOutcome::Busy) => {
            live.show("I'm still working on your last message — one moment.", true).await;
        }
        Ok(scout_core::run::RunOutcome::Overloaded) => {
            live.show(OVERLOADED, true).await;
        }
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, "agent request failed");
            // Replace the progress message rather than sending a second one:
            // otherwise the user is left with a half-written thought frozen
            // above the apology.
            live.show(scout_core::run::agent_error_message(&e), true).await;

        }
    }
    Ok(())
}

/// Markers of a "find me the cheapest one" request, in the languages this
/// bot's users write in. Substrings, so Russian and Dutch inflections match.
const PRICE_MARKERS: &[&str] = &[
    "cheapest",
    "cheaper",
    "best price",
    "lowest price",
    "best deal",
    "bargain",
    "дешев",   // дешевый / дешевле / подешевле
    "дешёв",
    "лучшая цена",
    "лучшую цену",
    "goedkoop", // goedkoop / goedkoopste / goedkoper
    "beste prijs",
];

/// Appended to the user's message when they ask for the cheapest option.
/// The preamble carries the same rule, but it competes with a dozen others
/// halfway through a long search — as the freshest line in the prompt it
/// actually fires. (Observed: a cheapest-price request that opened eight
/// pages and answered from raw snippets without comparing anything.)
///
/// It ends by giving way. The markers are substrings, and "tell me when
/// it is cheaper than 300" has one in it: a request to be told later,
/// which is `watch_price`'s, was being ordered to search and compare by
/// the freshest line it had. The note says so itself, and not a second
/// list of phrases that would let such a message through, because how
/// people ask to be told is not something anyone has collected yet. The
/// tool is named because a run from Telegram always has it: there is
/// always the chat the message came from to tell the person in. Not yet
/// tried on a real model.
const PRICE_REQUEST_NOTE: &str = "\n\n[system note] This is a cheapest-price request. \
Before answering you MUST call compare_prices once, passing every candidate offer with its \
price, currency, pack size (units) and shipping cost where stated. Present its best_single \
and best_per_unit, using its numbers verbatim. Keep enough turns free to do it: search \
first, open at most 3 pages, then compare. The one exception: if the user is asking to be \
told later, when a price falls to or under an amount they name ('tell me when it is cheaper \
than 300'), that is a request for watch_price and none of the above applies - no search and \
no comparison are needed for it. Likewise, if the user is asking for a travel eSIM and \
search_esims is available, use search_esims instead of compare_prices.";

fn looks_like_price_request(text: &str) -> bool {
    let text = text.to_lowercase();
    PRICE_MARKERS.iter().any(|m| text.contains(m))
}





async fn handle_photo(bot: Bot, msg: Message, app: Arc<App>) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let Some(user_id) = sender_id(&msg) else { return Ok(()) };
    // Resolved once, before anything below is asked a question: everything
    // core stores for this person hangs off the account id, and a Telegram
    // id smuggled past here would read and write somebody else's row.
    let account_id = match scout_core::session::account_of(
        &app.core,
        scout_core::ids::TelegramId(user_id),
    )
    .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "could not resolve an account");
            bot.send_message(chat_id, CLAIM_FAILED).await?;
            return Ok(());
        }
    };
    // Before the session is touched as well as before the request is
    // logged: a refused photo should leave the conversation exactly as it
    // was, not clear a history and disarm a draft on its way out.
    if let Some(refusal) = scout_core::session::over_daily_cap(&app.core, account_id).await {
        bot.send_message(chat_id, refusal).await?;
        return Ok(());
    }
    let key = chat_key(chat_id.0, user_id);
    {
        // A photo after a long gap always starts fresh (no continuation
        // check — a new photo is a new product hunt), and any stale draft
        // is dropped either way.
        let mut chat = app.chats.entry(key).or_default();
        chat.last_seen = Some(std::time::Instant::now());
        chat.pending_draft = None;
    }
    // Sizes are ordered smallest to largest; take the largest.
    let Some(photo) = msg.photo().and_then(|sizes| sizes.last()) else {
        return Ok(());
    };
    log_request(&app, account_id, "photo");
    note_sender(&app, &msg);
    // Download plus a vision call, with no progress message in this path —
    // the indicator is the only sign anything is happening.
    let _typing = Typing::start(bot.clone(), chat_id);

    let bytes = match download_photo(&bot, photo.file.id.clone()).await {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "photo download failed");
            bot.send_message(
                chat_id,
                "Sorry, I couldn't download that photo. Please try again.",
            )
            .await?;
            return Ok(());
        }
    };

    match app.core.describe_photo(&bytes, msg.caption()).await {
        Ok(draft) => {
            app.chats.entry(key).or_default().pending_draft = Some(draft.clone());
            bot.send_message(
                chat_id,
                format!(
                    "Looks like: {draft}\n\nReply 'go' to search as-is, or tap the \
                     button to copy the text, then paste, edit and send it."
                ),
            )
            .reply_markup(copy_draft_markup(&draft))
            .await?;
        }
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "photo description failed");
            bot.send_message(
                chat_id,
                "Sorry, I couldn't make sense of that photo. Try describing the product in text.",
            )
            .await?;
        }
    }
    Ok(())
}

/// A location sent to the bot: where next, from here. A live one is also
/// the start of being told when something on today's plan is close.
async fn handle_location(bot: Bot, msg: Message, app: Arc<App>) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let Some(user_id) = sender_id(&msg) else { return Ok(()) };
    let Some(location) = msg.location() else { return Ok(()) };
    let account_id = match scout_core::session::account_of(&app.core, scout_core::ids::TelegramId(user_id)).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "could not resolve an account");
            bot.send_message(chat_id, CLAIM_FAILED).await?;
            return Ok(());
        }
    };
    let here = here_from(location);
    let _typing = Typing::start(bot.clone(), chat_id);
    let answer = match scout_core::nearby::where_next(&app.core, account_id, here).await {
        Ok(answer) => answer,
        Err(e) => {
            tracing::error!(error = %e, account_id, "where-next failed");
            bot.send_message(chat_id, "Sorry, I couldn't read your trips just now. Try again in a minute.").await?;
            return Ok(());
        }
    };
    let mut text = scout_core::nearby::render(&answer);
    if location.live_period.is_some() {
        // Fresh: a new share is a new day of nudges, whatever was said
        // on the last one.
        app.live.insert(account_id, LiveWatch::default());
        text.push_str("

While you share your location I'll say when you're within 500 m of something on today's plan.");
    }
    bot.send_message(chat_id, text).await?;
    Ok(())
}

/// A live location moved. Once per place per day, as it comes within
/// `NEAR_M`: the line, the map link, nothing else.
async fn handle_live_location(bot: Bot, msg: Message, app: Arc<App>) -> ResponseResult<()> {
    let Some(user_id) = sender_id(&msg) else { return Ok(()) };
    let Some(location) = msg.location() else { return Ok(()) };
    let Ok(account_id) = scout_core::session::account_of(&app.core, scout_core::ids::TelegramId(user_id)).await else {
        return Ok(());
    };
    // Only for someone who shared a live location with this bot and was
    // told what that means; a plain edit of a plain location is nothing.
    if !app.live.contains_key(&account_id) {
        return Ok(());
    }
    let here = here_from(location);
    let day = scout_core::nearby::local_date(here.now, here.coords.lng);
    let answer = match scout_core::nearby::where_next(&app.core, account_id, here).await {
        Ok(answer) => answer,
        Err(e) => {
            tracing::warn!(error = %e, account_id, "a live location could not be answered");
            return Ok(());
        }
    };
    let scout_core::nearby::WhereNext::Day { items, .. } = answer else { return Ok(()) };
    let lines: Vec<(i64, String)> = {
        let mut watch = app.live.entry(account_id).or_default();
        if watch.day != Some(day) {
            watch.day = Some(day);
            watch.nudged.clear();
        }
        scout_core::nearby::within(&items, scout_core::nearby::NEAR_M)
            .into_iter()
            .filter(|n| watch.nudged.insert(n.item_id))
            .map(|n| (n.item_id, scout_core::nearby::nudge_line(n)))
            .collect()
    };
    for (item_id, line) in lines {
        tracing::info!(account_id, item_id, "near something on the plan");
        bot.send_message(msg.chat.id, line).await?;
    }
    Ok(())
}

fn here_from(location: &teloxide::types::Location) -> scout_core::nearby::Here {
    scout_core::nearby::Here {
        coords: scout_core::geo::Coords { lat: location.latitude, lng: location.longitude },
        now: chrono::Utc::now(),
    }
}

/// The file kinds the bot reads as a booking. A PDF and nothing else,
/// for now: a photo is a product to find, as it always was, and a
/// screenshot of a booking would need telling apart from one.
fn is_pdf(doc: &teloxide::types::Document) -> bool {
    doc.mime_type.as_ref().is_some_and(|m| m.essence_str() == "application/pdf")
        || doc.file_name.as_deref().is_some_and(|n| n.to_ascii_lowercase().ends_with(".pdf"))
}

/// A file sent to the bot: a ticket or a confirmation, read the way one
/// forwarded to the booking address is. The reading happens in the inbox
/// worker, off this handler; what comes back is the same nudge a mailed
/// booking gets, with Add and Ignore under it.
async fn handle_document(bot: Bot, msg: Message, app: Arc<App>) -> ResponseResult<()> {
    let chat_id = msg.chat.id;
    let Some(user_id) = sender_id(&msg) else { return Ok(()) };
    let Some(doc) = msg.document() else { return Ok(()) };
    let account_id = match scout_core::session::account_of(&app.core, scout_core::ids::TelegramId(user_id)).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "could not resolve an account");
            bot.send_message(chat_id, CLAIM_FAILED).await?;
            return Ok(());
        }
    };
    if !is_pdf(doc) {
        bot.send_message(chat_id, "I can read a PDF ticket or confirmation sent here. For anything else, forward the email to your booking address.").await?;
        return Ok(());
    }
    // Reading a file is a model call, like a photo.
    if let Some(refusal) = scout_core::session::over_daily_cap(&app.core, account_id).await {
        bot.send_message(chat_id, refusal).await?;
        return Ok(());
    }
    let too_big = doc.file.size as usize > scout_web::ATTACHMENT_CAP;
    if too_big {
        bot.send_message(chat_id, "That file is over 10 MB, which is more than I keep. Forward the email instead, or send a smaller copy.").await?;
        return Ok(());
    }
    let filename = doc.file_name.clone().unwrap_or_else(|| "document.pdf".to_string());
    log_request(&app, account_id, "document");
    let _typing = Typing::start(bot.clone(), chat_id);
    let bytes = match download_photo(&bot, doc.file.id.clone()).await {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, "document download failed");
            bot.send_message(chat_id, "Sorry, I couldn't download that file. Please try again.").await?;
            return Ok(());
        }
    };
    let (bytes, text) = scout_web::pdf_text(0, bytes).await;
    // Telegram's own id for the file, under this account: the same PDF
    // sent twice is read once, unless that reading found no booking. The
    // account is in the key because Telegram's id is the file's, the same
    // for everyone who has it — someone else's copy is theirs to read.
    let provider_id = format!("telegram:{account_id}:{}", doc.file.unique_id);
    // The key a file sent before this had: without it, the first resend of
    // a file whose booking is already on the trip would be read again.
    let older_id = format!("telegram:{}", doc.file.unique_id);
    let recorded = scout_core::inbox::record_document(&app.core, account_id, &provider_id, Some(&older_id), &filename, "application/pdf", bytes, text).await;
    let reply = match recorded {
        Ok(scout_core::inbox::Recorded::Filed(_)) => "Reading it now. I'll say what I found in a moment.".to_string(),
        Ok(scout_core::inbox::Recorded::Held) => "I've read that file already; it's on your Trips tab.".to_string(),
        Ok(scout_core::inbox::Recorded::Reading) => "I'm still reading that one. I'll say what I found in a moment.".to_string(),
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, "could not file a document");
            "Sorry, something went wrong on my side. Please try again in a minute.".to_string()
        }
    };
    bot.send_message(chat_id, reply).await?;
    Ok(())
}

/// A priority chip, pressed under a flight answer or under an earlier
/// ranking. Core does the work and words every refusal; this only decides
/// where the answer goes.
async fn handle_press(bot: Bot, q: teloxide::types::CallbackQuery, app: Arc<App>, press: crate::chips::Press) -> ResponseResult<()> {
    use scout_core::rerank::RerankError;
    let alert = |text: String| bot.answer_callback_query(q.id.clone()).text(text).show_alert(true);
    let user_id = q.from.id.0 as i64;
    if !is_member_id(&app, user_id) {
        alert("Scout is invite-only right now.".to_string()).await?;
        return Ok(());
    }
    let account_id = match scout_core::session::account_of(&app.core, scout_core::ids::TelegramId(user_id)).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, user_id, "could not resolve an account for a chip");
            alert("Sorry, something went wrong. Try again in a minute.".to_string()).await?;
            return Ok(());
        }
    };
    let ranked = match scout_core::rerank::rerank(&app.core, account_id, press.run_id, press.choice).await {
        Ok(ranked) => ranked,
        Err(RerankError::Failed(e)) => {
            tracing::error!(error = %e, account_id, run_id = press.run_id, "a chip could not re-rank");
            alert("Sorry, something went wrong. Try again in a minute.".to_string()).await?;
            return Ok(());
        }
        // Expired, somebody else's, or a run in flight: core's own sentence.
        Err(refused) => {
            alert(refused.to_string()).await?;
            return Ok(());
        }
    };
    bot.answer_callback_query(q.id.clone()).await?;
    tracing::info!(account_id, run_id = press.run_id, priority = ?press.choice, "flights re-ranked from a chip");

    let markup = crate::chips::ranking_markup(ranked.chips);
    // An inaccessible message — too old, or deleted — has no chat to
    // answer in; the ranking is saved in the thread all the same.
    let Some(message) = q.message.as_ref().and_then(|m| m.regular_message()) else {
        return Ok(());
    };
    let chat_id = message.chat.id;
    // Which kind of message was pressed is said by the button, never read
    // from the message's words: the model is told to open an answer with
    // what it was ranked for, and its answer must not be written over. A
    // ranking too long for one message is sent, not edited in.
    let on_ranking = q.data.as_deref().is_some_and(crate::chips::pressed_on_ranking)
        && ranked.text.chars().count() <= TELEGRAM_LIMIT;
    if on_ranking {
        if let Err(e) = bot.edit_message_text(chat_id, message.id, &ranked.text).reply_markup(markup).await {
            // Pressing the chip that is already active changes nothing,
            // and Telegram calls that an error.
            tracing::debug!(error = %e, "could not edit a ranking in place");
        }
    } else {
        if let Some(sent) = send_chunked(&bot, &app, chat_id, &ranked.text).await? {
            if let Err(e) = bot.edit_message_reply_markup(chat_id, sent).reply_markup(markup).await {
                tracing::warn!(error = %e, chat_id = chat_id.0, "could not add the chips to a ranking");
            }
        }
        // The answer keeps its own chips, its open-trip button with them,
        // and is redrawn so its tick is not left on the old priority.
        let redrawn = crate::chips::refreshed(message.reply_markup(), ranked.chips);
        if let Err(e) = bot.edit_message_reply_markup(chat_id, message.id).reply_markup(redrawn).await {
            tracing::debug!(error = %e, "could not redraw an answer's chips");
        }
    }
    record_own_turn(&app.core, account_id, chat_id.0).await;
    Ok(())
}

/// Add or Ignore, pressed under a nudge. The account is the presser's, so
/// a button forwarded to somebody else decides nothing of theirs; the
/// store's own owner check is what enforces it.
async fn handle_callback(bot: Bot, q: teloxide::types::CallbackQuery, app: Arc<App>) -> ResponseResult<()> {
    use crate::arrivals::{decided_line, Decision};
    use scout_core::inbox::{AddTarget, Outcome};
    let answer = |text: &str| bot.answer_callback_query(q.id.clone()).text(text.to_string());
    if let Some(press) = q.data.as_deref().and_then(crate::chips::parse_callback) {
        return handle_press(bot, q, app, press).await;
    }
    let Some(decision) = q.data.as_deref().and_then(crate::arrivals::parse_callback) else {
        // A button this build does not know; answering closes the spinner.
        bot.answer_callback_query(q.id.clone()).await?;
        return Ok(());
    };
    let user_id = q.from.id.0 as i64;
    if !is_member_id(&app, user_id) {
        answer("Scout is invite-only right now.").await?;
        return Ok(());
    }
    let account_id = match scout_core::session::account_of(&app.core, scout_core::ids::TelegramId(user_id)).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, user_id, "could not resolve an account for a button");
            answer("Sorry, something went wrong. Try again in a minute.").await?;
            return Ok(());
        }
    };
    let arrival_id = match decision {
        Decision::Add(id) | Decision::Ignore(id) => id,
    };
    let before = scout_core::inbox::arrival(&app.core, account_id, arrival_id).await.ok().flatten();
    let title = before.as_ref().and_then(|a| a.title.clone());
    let outcome = match decision {
        Decision::Add(id) => scout_core::inbox::add_arrival(&app.core, account_id, id, AddTarget::Matched)
            .await
            .map(|o| match o {
                Outcome::Done(plan) => Outcome::Done(Some(plan.trip.name)),
                Outcome::NotFound => Outcome::NotFound,
                Outcome::NotPending => Outcome::NotPending,
            }),
        Decision::Ignore(id) => scout_core::inbox::ignore_arrival(&app.core, account_id, id).await.map(|o| match o {
            Outcome::Done(()) => Outcome::Done(None),
            Outcome::NotFound => Outcome::NotFound,
            Outcome::NotPending => Outcome::NotPending,
        }),
    };
    let line = match outcome {
        Ok(Outcome::Done(trip)) => decided_line(decision, title.as_deref(), trip.as_deref()),
        // Somebody else's, or gone: one answer for both, as on the page.
        Ok(Outcome::NotFound) => "That booking isn't here any more.".to_string(),
        // Say who decided when the store knows; a trip's booking goes to
        // everyone on it, so the second press is usually a person.
        Ok(Outcome::NotPending) => match scout_core::inbox::settler(&app.core, account_id, arrival_id).await {
            Ok(Some(s)) => crate::arrivals::already_line(s.added, &s.by),
            Ok(None) => "Already decided — on the Trips tab, or from another press.".to_string(),
            // The press itself went through; only the name is missing, so
            // the reader gets the plain line and the log gets the reason.
            Err(e) => {
                tracing::warn!(error = %e, account_id, arrival_id, "could not say who decided an arrival");
                "Already decided — on the Trips tab, or from another press.".to_string()
            }
        },
        Err(e) => {
            tracing::error!(error = %e, account_id, arrival_id, "a button could not decide an arrival");
            answer("Sorry, something went wrong. Try again in a minute.").await?;
            return Ok(());
        }
    };
    answer(&line).await?;
    tracing::info!(account_id, arrival_id, add = matches!(decision, Decision::Add(_)), "a booking decided from the chat");

    // The message becomes a record: the line under it, and only the
    // buttons that still ask something. An inaccessible message — too
    // old, or deleted — is left as it is; the answer above was seen.
    let Some(message) = q.message.as_ref().and_then(|m| m.regular_message()) else {
        return Ok(());
    };
    let remaining = match before.as_ref() {
        Some(a) => scout_core::inbox::pending_of_mail(&app.core, account_id, a.mail_id).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let trip = before.as_ref().and_then(|a| a.trip_name.as_deref());
    let open = match (&app.mini_app, trip) {
        (Some(launch), Some(trip)) if message.chat.id.0 > 0 => Some(crate::mini_app::open_trip_button(launch, trip)),
        _ => None,
    };
    let text = format!("{}\n\n{line}", message.text().unwrap_or_default());
    let edit = bot.edit_message_text(message.chat.id, message.id, text);
    let edited = match crate::arrivals::arrival_markup(&remaining, open) {
        Some(markup) => edit.reply_markup(markup).await,
        None => edit.await,
    };
    if let Err(e) = edited {
        tracing::warn!(error = %e, "could not update the nudge after a button press");
    }
    Ok(())
}

/// A 👍 on one of the bot's replies means "I'm considering buying this" —
/// resolve the reacted message's text and let the agent offer to save the
/// right product to purchase memory.
async fn handle_reaction(
    bot: Bot,
    reaction: MessageReactionUpdated,
    app: Arc<App>,
) -> ResponseResult<()> {
    tracing::info!(
        chat_id = reaction.chat.id.0,
        message_id = reaction.message_id.0,
        new_reaction = ?reaction.new_reaction,
        "reaction update received"
    );
    let Some(user) = reaction.user() else { return Ok(()) };
    let user_id = user.id.0 as i64;
    // The same gate the message branches use. Reactions are routed on their
    // own branch, so an allowlist check left behind here would have dropped
    // every invited member's 👍 while their messages worked fine.
    if !is_member_id(&app, user_id) {
        return Ok(());
    }
    if !thumbs_up_added(&reaction.old_reaction, &reaction.new_reaction) {
        tracing::debug!("not a newly added thumbs-up; ignoring");
        return Ok(());
    }
    let chat_id = reaction.chat.id;
    let Some(text) = chat_reply_text(&app.replies, chat_id.0, reaction.message_id.0) else {
        // Reacted to something we no longer (or never) tracked — stay quiet
        // toward the user (the cache is in-memory, so replies from before the
        // last restart can't be resolved).
        tracing::info!(
            message_id = reaction.message_id.0,
            "thumbs-up on an untracked message (sent before last restart?); ignoring"
        );
        return Ok(());
    };

    // Resolved after the membership gate, not before it: `account_of`
    // creates an account on first sight, so asking earlier would mint one
    // for every stranger whose 👍 this handler is about to drop.
    let account_id = match scout_core::session::account_of(
        &app.core,
        scout_core::ids::TelegramId(user_id),
    )
    .await
    {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, user_id, "could not resolve an account");
            return Ok(());
        }
    };
    log_request(&app, account_id, "reaction");
    note_user(&app, user_id, display_name(user));
    let _typing = Typing::start(bot.clone(), chat_id);
    let prompt = format!(
        "[system note] The user reacted with a thumbs-up to this earlier reply \
         of yours:\n---\n{text}\n---\nThat means they are considering buying \
         one of the products in it. If the reply contains exactly one product, \
         ask them to confirm saving it to purchase memory (confirm store and \
         price while you're at it). If it contains several, list them as a \
         short numbered list and ask which one to save. Do NOT call \
         record_purchase until they confirm."
    );
    // A reaction continues whatever thread this chat is already in, so it
    // never starts one: an empty excerpt would just make the classifier
    // guess.
    let scope = crate::scope::conversation_scope(chat_id.0, user_id);
    let conversation_id = match scout_core::session::resolve_conversation(&app.core, account_id, &scope, &prompt).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, "could not open a conversation");
            return Ok(());
        }
    };
    let (events, incoming) = tokio::sync::mpsc::unbounded_channel();
    let live = Live::new(bot.clone(), chat_id, app.streams.clone());
    // Bound rather than passed inline: it has to outlive the borrow the run
    // holds on it. Every field is named here, which is what stops the two
    // adjacent i64s being handed over the wrong way round.
    let run = scout_api::RunContext {
        account_id,
        conversation_id,
        reply_to: Some(scout_api::ReplyTo::telegram(chat_id.0)),
        // A reaction has no words of the person's to name a thread after.
        // If it happens to start one — the continuation check can — the
        // thread stays nameless until their next message names it.
        title_source: None,
    };
    let (result, (mut live, touched)) = tokio::join!(
        scout_core::run::run_agent(&app.core, events, &run, &prompt),
        crate::progress::render_events(live, incoming),
    );
    match result {
        Ok(scout_core::run::RunOutcome::Answered { reply, chips }) => {
            let button = crate::chips::under_answer(chips, open_trip_button(&app, chat_id, &touched));
            tracing::info!(chat_id = chat_id.0, chars = reply.len(), trip_button = button.is_some(), "answered");
            deliver(&bot, &app, &mut live, chat_id, &reply, button).await?;
            record_own_turn(&app.core, account_id, chat_id.0).await;
        }
        Ok(scout_core::run::RunOutcome::Busy) => {
            live.show("I'm still working on your last message — one moment.", true).await;
        }
        Ok(scout_core::run::RunOutcome::Overloaded) => {
            live.show(OVERLOADED, true).await;
        }
        Err(e) => {
            tracing::error!(error = %e, chat_id = chat_id.0, "reaction follow-up failed");
            live.show(scout_core::run::agent_error_message(&e), true).await;
        }
    }
    Ok(())
}

fn thumbs_up_added(old: &[ReactionType], new: &[ReactionType]) -> bool {
    let has_thumb = |rs: &[ReactionType]| {
        rs.iter()
            .any(|r| matches!(r, ReactionType::Emoji { emoji } if emoji == "👍"))
    };
    !has_thumb(old) && has_thumb(new)
}

/// Downloads a Telegram file by id into memory.
async fn download_photo(
    bot: &Bot,
    file_id: teloxide::types::FileId,
) -> anyhow::Result<Vec<u8>> {
    let file = bot.get_file(file_id).await?;
    let mut bytes: Vec<u8> = Vec::new();
    bot.download_file(&file.path, &mut bytes).await?;
    Ok(bytes)
}





/// Inline button under a photo draft: tapping copies the draft into the
/// clipboard so the user can paste, edit and send it. Bot API caps
/// copyable text at 256 chars.
fn copy_draft_markup(draft: &str) -> InlineKeyboardMarkup {
    let text: String = draft.chars().take(256).collect();
    InlineKeyboardMarkup::new(vec![vec![InlineKeyboardButton::new(
        "📋 Copy to edit",
        InlineKeyboardButtonKind::CopyText(CopyTextButton { text }),
    )]])
}

/// Records what this chat has already seen, so a browser backfill does not
/// send it back.
///
/// Written unconditionally, not only when mirroring is on: the reader may
/// switch it on tomorrow, and by then the only way to know these messages
/// were already delivered is to have said so at the time.
///
/// Reads the transcript rather than being handed the text, so it records
/// exactly what a backfill would send. Passing `reply` in was wrong three
/// ways at once — `strike_dead` appends to it after the stored copy is
/// written, the repair paths leave a superseded answer beside its
/// replacement, and the prompt the model saw is not what the reader typed.
async fn record_own_turn(core: &scout_core::core::Core, account_id: i64, chat_id: i64) {
    if let Err(e) =
        scout_core::mirror::record_delivered(core, account_id, &chat_id.to_string()).await
    {
        tracing::warn!(error = %e, account_id, "could not record a Telegram turn");
    }
}

/// Puts the finished answer where the progress message already is: the first
/// chunk replaces it, any remainder follows as new messages. Every chunk is
/// remembered so a later 👍 resolves to its text.
/// "Open <trip>" under a reply that changed one, in a private chat, when
/// the site is somewhere Telegram can open. A group gets none: Telegram
/// allows web-app buttons only in a chat with the bot itself.
fn open_trip_button(app: &App, chat_id: ChatId, touched: &crate::mini_app::TouchedTrips) -> Option<InlineKeyboardMarkup> {
    if chat_id.0 <= 0 {
        return None;
    }
    let launch = app.mini_app.as_ref()?;
    Some(crate::mini_app::open_trip_markup(launch, touched.last()?))
}

async fn deliver(
    bot: &Bot,
    app: &App,
    live: &mut Live,
    chat_id: ChatId,
    text: &str,
    button: Option<InlineKeyboardMarkup>,
) -> ResponseResult<()> {
    let mut chunks = split_message(text, TELEGRAM_LIMIT).into_iter();
    let Some(first) = chunks.next() else {
        live.show("(no answer - please try again)", true).await;
        return Ok(());
    };
    let mut last = None;
    // The answer goes into the progress message when it can. When it
    // cannot — flood control, most often, after a long run has been editing
    // the same message for minutes — `Live` swallows the failure, so
    // without this the finished answer would vanish and the chat would keep
    // whatever half-written frame was on screen. Sending it instead goes
    // through the path that waits as long as Telegram asked.
    if live.show(&first, true).await {
        if let Some(id) = live.message_id() {
            remember_chat_reply(&app.replies, chat_id.0, id.0, live.shown());
            last = Some(id);
        }
    } else {
        tracing::warn!(chat_id = chat_id.0, "could not edit the answer in; sending it instead");
        last = send_chunked(bot, app, chat_id, &first).await?.or(last);
    }
    last = send_chunked(bot, app, chat_id, &chunks.collect::<Vec<_>>().join("\n")).await?.or(last);
    // On the reply's last message, where the reader finishes, and added
    // after it is sent rather than with it: the first part is the progress
    // message being edited, and which message ends up last is only known
    // here. A failure costs the button and nothing else.
    if let (Some(markup), Some(id)) = (button, last) {
        if let Err(e) = bot.edit_message_reply_markup(chat_id, id).reply_markup(markup).await {
            tracing::warn!(error = %e, chat_id = chat_id.0, "could not add the open-trip button");
        }
    }
    Ok(())
}

/// A guess at how long to wait before trying a failed send again.
const RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

/// The longest this will sit waiting on Telegram's flood control.
///
/// A deploy gives handlers 330s to drain, so a wait longer than this would
/// hold one open past its welcome. Beyond it the answer is given up on
/// rather than blocking a shutdown.
const MAX_FLOOD_WAIT: std::time::Duration = std::time::Duration::from_secs(240);

/// How long to wait before retrying a send, given why it failed.
///
/// `None` means do not retry — the wait Telegram asked for is longer than
/// this is willing to hold a handler open.
///
/// Measured in production: a long research run drew `RetryAfter(238s)` on
/// one chat. The old code paused a flat 500ms and tried again, which cannot
/// possibly satisfy a 238-second penalty, so the second attempt failed too
/// and `?` threw away a finished answer the user never saw. When Telegram
/// names a number, that number is the only one that works.
fn retry_delay(error: &teloxide::RequestError) -> Option<std::time::Duration> {
    match error {
        teloxide::RequestError::RetryAfter(after) => {
            let wait = after.duration();
            (wait <= MAX_FLOOD_WAIT).then_some(wait)
        }
        _ => Some(RETRY_PAUSE),
    }
}

/// Send in <=4096-char chunks; each chunk gets one retry. Sent chunks are
/// remembered per chat so a later reaction on one can be resolved to its
/// text.
/// Sends `text` in as many messages as it takes, and says which was last.
async fn send_chunked(bot: &Bot, app: &App, chat_id: ChatId, text: &str) -> ResponseResult<Option<teloxide::types::MessageId>> {
    let chunks = split_message(text, TELEGRAM_LIMIT);
    let mut last = None;
    for chunk in chunks {
        let sent = match bot.send_message(chat_id, chunk.clone()).await {
            Ok(sent) => sent,
            Err(e) => {
                let Some(wait) = retry_delay(&e) else {
                    tracing::error!(error = %e, "flood wait too long to hold the answer for");
                    return Err(e);
                };
                tracing::warn!(error = %e, seconds = wait.as_secs(), "send failed; waiting as asked");
                tokio::time::sleep(wait).await;
                bot.send_message(chat_id, chunk.clone()).await?
            }
        };
        remember_chat_reply(&app.replies, chat_id.0, sent.id.0, &chunk);
        last = Some(sent.id);
    }
    Ok(last)
}

/// Parses a Telegram invite command and hands the request to core.
///
/// Parsing the wire format is the adapter's job; deciding what the request
/// means is not. Announce is routed separately because it has to *send*
/// things, which core cannot do.
async fn handle_invite(bot: &Bot, msg: &Message, app: &Arc<App>, arg: &str) -> ResponseResult<()> {
    let Some(user_id) = sender_id(msg) else { return Ok(()) };
    // Checked here as well as inside core: announce does not go through
    // `invite`, so relying on core's check alone would leave it open.
    if !app.core.is_admin(scout_core::ids::TelegramId(user_id)) {
        bot.send_message(msg.chat.id, scout_core::invites::NOT_ADMIN).await?;
        return Ok(());
    }
    let cmd = match scout_core::invites::parse_invite(arg) {
        Ok(cmd) => cmd,
        Err(problem) => {
            bot.send_message(msg.chat.id, problem).await?;
            return Ok(());
        }
    };
    if let scout_core::invites::InviteCmd::Announce(code) = &cmd {
        return announce_round(bot, msg, app, code).await;
    }
    // Only a new round needs the link, and losing the round because a
    // username lookup blipped would be worse than a reply without one.
    let username = match cmd {
        scout_core::invites::InviteCmd::New { .. } => {
            match teloxide::prelude::Requester::get_me(bot).await {
                Ok(me) => me.username.clone(),
                Err(e) => {
                    tracing::warn!(error = %e, "could not read the bot's username");
                    None
                }
            }
        }
        _ => None,
    };
    let reply = scout_core::invites::invite(&app.core, user_id, cmd, username.as_deref()).await;
    bot.send_message(msg.chat.id, reply).await?;
    Ok(())
}

/// Hands a moderation request to core, then follows the answer with the
/// gate's cache.
async fn handle_kick(
    bot: &Bot,
    msg: &Message,
    app: &Arc<App>,
    arg: &str,
    kicking: bool,
) -> ResponseResult<()> {
    let Some(user_id) = sender_id(msg) else { return Ok(()) };
    let outcome = scout_core::invites::kick(&app.core, user_id, arg, kicking).await;
    // The table is the record; the set follows it.
    if let (Some(now_member), Ok(target)) = (outcome.membership, arg.trim().parse::<i64>()) {
        if now_member {
            app.members.insert(target);
        } else {
            app.members.remove(&target);
        }
    }
    bot.send_message(msg.chat.id, outcome.reply).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_answer_this_bot_delivers_is_also_written_down() {
        // Two handlers bind `RunOutcome::Answered` — a message and a
        // thumbs-up follow-up — and a third arrived once before without
        // anyone noticing. If one delivers without recording, a browser
        // backfill sends that conversation back to the chat it came from,
        // and nothing errors.
        //
        // A source assertion because this crate cannot build a `Core` in a
        // test. Scoped above the test module: this file contains the names
        // being searched for, and a whole-file scan would match them.
        let src = include_str!("bot.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        assert_eq!(
            src.matches("RunOutcome::Answered { reply, chips }").count(),
            // Less the function itself, and the chip press: that delivers a
            // ranking core wrote, with no run to answer, and records it too.
            src.matches("record_own_turn(").count() - 2,
            "an answered run is delivered without being recorded"
        );
    }

    #[test]
    fn a_note_this_channel_writes_to_itself_is_marked_so_it_is_never_rendered() {
        // Both notes below are appended to, or sent as, a user message, and
        // `rig` saves the prompt into the history — so anything unmarked
        // gets rendered back to the reader on the web page as something
        // they said. The marker is what `session::turns_of` cuts on.
        let asked = format!("find me the cheapest one{}", super::PRICE_REQUEST_NOTE);
        assert_eq!(scout_core::text::said_by_person(&asked), "find me the cheapest one");

        // A tripwire, not a count that matters: adding a note here should
        // make someone check it carries the marker before changing this.
        let src = include_str!("bot.rs");
        assert_eq!(
            src.matches(scout_core::text::SYSTEM_NOTE).count(),
            2,
            "a note this channel writes to itself must carry the marker, or the reader \
             will see it in their transcript as their own words"
        );
    }

    #[test]
    fn metrics_are_for_the_admin_alone() {
        // Everyone's runs and every provider's failures: the admin's to
        // read, and listed only in the help an admin is shown. A source
        // assertion for the reason the tests above give.
        let src = include_str!("bot.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let arm = &src[src.find("Command::Metrics =>").expect("the command is handled")..];
        let arm = &arm[..arm[1..].find("Command::").expect("another arm follows") + 1];
        let gate = arm.find("if !app.core.is_admin(").expect("the arm turns away anyone but the admin");
        let private = arm.find("if !msg.chat.is_private()").expect("the arm turns away a group");
        let reply = arm.find("summary()").expect("the arm sends the summary");
        assert!(gate < private && private < reply, "both checks come before the summary");
        assert_eq!(
            arm[..gate].matches("send_message").count(),
            0,
            "nothing is sent before the admin check"
        );
        assert!(arm[gate..private].contains("NOT_ADMIN"), "anyone else is told it is the admin's");
        assert!(super::ADMIN_HELP.contains("/metrics"));
        assert!(!super::HELP.contains("/metrics"));
    }

    #[test]
    fn share_is_for_a_private_chat_on_a_site_that_can_be_linked_to() {
        // A group's thread cannot be shared from anywhere, and without an
        // https address there is nothing to build a link from. Both are
        // settled before a copy is made: a source assertion, for the
        // reason the test above gives.
        let src = include_str!("bot.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let arm = &src[src.find("Command::Share =>").expect("the command is handled")..];
        let arm = &arm[..arm[1..].find("Command::").expect("another arm follows") + 1];
        let private = arm.find("if !msg.chat.is_private()").expect("the arm turns away a group");
        let site = arm.find("app.mini_app.as_ref()").expect("the arm needs the site's address");
        let made = arm.find("share_current(").expect("the arm shares the current thread");
        assert!(private < made && site < made, "both checks come before a copy is made");
        assert!(arm[..made].contains("SHARE_IN_PRIVATE") && arm[..made].contains("SHARE_NOT_SET_UP"));
        // Each refusal is said and then left: a check with nothing in it,
        // or one that falls through, would pass the order above.
        for refusal in ["SHARE_IN_PRIVATE", "SHARE_NOT_SET_UP"] {
            let after = &arm[arm.find(refusal).unwrap()..made];
            let left = after.find("return Ok(());").expect("a refusal returns before a copy is made");
            assert!(!after[..left].contains('}'), "{refusal} is sent outside the block that returns");
        }
        assert!(super::HELP.contains("/share"));
    }

    #[test]
    fn a_thread_started_here_is_never_named_after_the_prompt() {
        // The prompt is not the message on this channel: a price request
        // has `PRICE_REQUEST_NOTE` appended, a confirmed photo draft gets
        // "Find this product for me: " in front, and the reaction follow-up
        // is nothing but a system note. A title cut from any of those reads
        // `cheapest usb hub …This is a cheapest-price request…`.
        //
        // A source assertion because this crate cannot build a `Core` in a
        // test. Scoped above the test module, which contains these names.
        let src = include_str!("bot.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        assert_eq!(
            src.matches("title_source: None").count(),
            1,
            "only the reaction follow-up has no words of the person's to be named after"
        );
        assert!(
            src.contains("title_source: Some("),
            "a message the person typed must name the thread it starts"
        );
        assert!(
            !src.contains("title_source: Some(prompt"),
            "the augmented prompt must never name a thread"
        );
        assert!(
            src.contains("title_source: Some(said)"),
            "the text path must name a thread from what the person said"
        );
    }

    #[test]
    fn the_gate_answers_from_memory_alone() {
        // Not a style point. The gate runs on every update, including from
        // people who were never invited, so a store read here means anyone
        // who finds the bot can make it do disk work by typing at it. That
        // is why the member set is cached in the first place.
        let src = include_str!("bot.rs");
        let start = src.find("fn is_member_id").expect("the gate must exist");
        let end = src[start..].find("\n}").expect("the gate must end") + start;
        let body = &src[start..end];
        assert!(!body.contains("store"), "the gate must not touch the store");
        assert!(!body.contains(".await"), "the gate must not await anything");
    }




    use super::{thumbs_up_added, ChatSession, SENT_REPLY_CAP};
    use dashmap::DashMap;
    use teloxide::types::ReactionType;

    fn thumb() -> ReactionType {
        ReactionType::Emoji { emoji: "👍".to_string() }
    }

    fn heart() -> ReactionType {
        ReactionType::Emoji { emoji: "❤".to_string() }
    }

    #[test]
    fn thumbs_up_detection_only_fires_on_newly_added_thumb() {
        assert!(thumbs_up_added(&[], &[thumb()]));
        assert!(thumbs_up_added(&[heart()], &[heart(), thumb()]));
        // removing, unrelated reactions, or pre-existing thumb: no trigger
        assert!(!thumbs_up_added(&[thumb()], &[]));
        assert!(!thumbs_up_added(&[], &[heart()]));
        assert!(!thumbs_up_added(&[thumb()], &[thumb(), heart()]));
    }

    #[test]
    fn the_typing_indicator_is_refreshed_before_telegram_drops_it() {
        // Telegram clears the action after about five seconds. Refreshing on
        // or after that boundary leaves visible gaps, and a gap in the only
        // liveness signal we have is exactly the thing this replaced.
        use super::TYPING_REFRESH;
        assert!(
            TYPING_REFRESH < std::time::Duration::from_secs(5),
            "refresh must beat Telegram's ~5s expiry, got {TYPING_REFRESH:?}"
        );
    }

    #[test]
    fn session_expiry_boundary() {
        use super::session_expired;
        use std::time::Instant;
        let now = Instant::now();
        assert!(!session_expired(None, now), "first contact is never stale");
        assert!(!session_expired(Some(now - scout_core::session::SESSION_TTL / 2), now));
        assert!(session_expired(
            Some(now - scout_core::session::SESSION_TTL - std::time::Duration::from_secs(1)),
            now
        ));
    }


    #[test]
    fn chat_key_isolates_session_state_per_user() {
        // The previous DashMap<i64, ChatSession> collapsed every allowed
        // sender in the same chat into one entry. The new key tuple forces
        // each user to a distinct slot, so their history and draft never
        // cross.
        let chats: DashMap<(i64, i64), ChatSession> = DashMap::new();

        let alice_key = chat_key(9001, 111);
        let bob_key = chat_key(9001, 222);

        // Alice arms a draft. History no longer lives here — it is scoped
        // per (account, conversation scope) in the store — but the draft
        // still is, and it must stay hers.
        {
            let mut s = chats.entry(alice_key).or_default();
            s.pending_draft = Some("USB hub".to_string());
        }

        // Bob's entry is independent — same chat, different user.
        assert!(chats.get(&bob_key).is_none());
        chats.entry(bob_key).or_default().last_seen = Some(std::time::Instant::now());

        // Guards are scoped: DashMap deadlocks against itself if a read
        // guard is still alive when the same shard is written below.
        {
            let alice = chats.get(&alice_key).unwrap();
            assert_eq!(alice.pending_draft.as_deref(), Some("USB hub"));

            let bob = chats.get(&bob_key).unwrap();
            assert_eq!(bob.pending_draft, None, "Alice's draft must not reach Bob");
        }

        // /reset drops one user's slot and leaves the others alone.
        chats.remove(&alice_key);
        assert!(chats.get(&alice_key).is_none());
        assert!(chats.get(&bob_key).is_some(), "removing one user must not affect others");
    }

    #[test]
    fn expiry_takes_the_history_and_disarms_the_draft() {
        use super::take_expired_session;
        use std::time::{Duration, Instant};

        let now = Instant::now();
        let stale = now - scout_core::session::SESSION_TTL - Duration::from_secs(1);

        // Aged out with history: hand it back for the continuation check,
        // and drop the draft — a photo drafted before the gap must not be
        // confirmed by the next bare "ok".
        // Aged out: report it, and drop the draft — a photo drafted before
        // the gap must not be confirmed by the next bare "ok".
        let mut chat = ChatSession {
            pending_draft: Some("USB hub, 4-port, black".to_string()),
            last_seen: Some(stale),
        };
        assert!(take_expired_session(&mut chat, now), "the gap should be reported");
        assert_eq!(chat.pending_draft, None, "stale draft must be disarmed");
        assert_eq!(chat.last_seen, Some(now));

        // Still inside the TTL: nothing is touched.
        let mut chat = ChatSession {
            pending_draft: Some("USB hub, 4-port, black".to_string()),
            last_seen: Some(now - scout_core::session::SESSION_TTL / 2),
        };
        assert!(!take_expired_session(&mut chat, now));
        assert_eq!(chat.pending_draft.as_deref(), Some("USB hub, 4-port, black"));
    }

    #[test]
    fn reply_ring_buffer_is_shared_per_chat_not_per_user() {
        // Bot replies are public; their lookup must work for any reactor in
        // the chat. This is the deliberate exception to per-user scoping.
        let replies: DashMap<i64, std::collections::VecDeque<(i32, String)>> = DashMap::new();
        remember_chat_reply(&replies, 9001, 42, "Option A: bol.com — 12.99 EUR");
        // Anyone asking about message 42 in chat 9001 sees the same text.
        assert_eq!(
            chat_reply_text(&replies, 9001, 42),
            Some("Option A: bol.com — 12.99 EUR".to_string())
        );
        // A different chat does not see it.
        assert!(chat_reply_text(&replies, 9002, 42).is_none());
        // An unknown message id in the same chat does not see it.
        assert!(chat_reply_text(&replies, 9001, 99).is_none());
    }

    #[test]
    fn reply_ring_buffer_caps() {
        let replies: DashMap<i64, std::collections::VecDeque<(i32, String)>> = DashMap::new();
        for i in 0..(SENT_REPLY_CAP as i32 + 5) {
            remember_chat_reply(&replies, 9001, i, &format!("reply {i}"));
        }
        assert_eq!(
            chat_reply_text(&replies, 9001, 0),
            None,
            "oldest evicted past SENT_REPLY_CAP"
        );
        assert!(chat_reply_text(&replies, 9001, SENT_REPLY_CAP as i32 - 1).is_some());
    }

    use super::*;

    #[test]
    fn an_advert_says_it_is_one_and_who_sent_it() {
        // It lands unprompted in a chat that is otherwise only ever a
        // reply, so it has to be obvious that a person sent it and the bot
        // has not started messaging people on its own.
        let out = advert_message("  Flights are live now.  ", "@watchcat");
        assert!(out.starts_with("Announcement from @watchcat:"), "got: {out}");
        assert!(out.contains("Flights are live now."));
        assert!(!out.contains("  Flights"), "the body should be trimmed: {out}");
    }

    #[test]
    fn an_advert_with_nothing_to_say_is_refused_before_anyone_is_messaged() {
        // Sending a bare "/advert" to the whole household would be
        // unrecallable and meaningless.
        for empty in ["", "   ", "\n"] {
            let problem = check_advert(empty).unwrap_err();
            assert!(problem.contains("usage:"), "got: {problem}");
        }
        assert_eq!(check_advert("  hello  ").unwrap(), "hello");
    }

    #[test]
    fn an_advert_too_long_for_telegram_is_refused_rather_than_failing_per_recipient() {
        let long = "x".repeat(3501);
        let problem = check_advert(&long).unwrap_err();
        assert!(problem.contains("3500"), "got: {problem}");
        assert!(check_advert(&"x".repeat(3500)).is_ok());
    }











    #[test]
    fn price_requests_are_recognised_across_languages() {
        for asking in [
            "find the cheapest ariel professional detergent",
            "Найди самый дешевый Ariel Professional liquid colour detergent",
            "где подешевле?",
            "wat is de goedkoopste optie?",
            "which one has the BEST PRICE",
        ] {
            assert!(looks_like_price_request(asking), "missed: {asking}");
        }
        for other in [
            "find me a body groomer for sensitive skin",
            "did I buy coffee last month?",
        ] {
            assert!(!looks_like_price_request(other), "false positive: {other}");
        }
    }

    #[test]
    fn a_request_to_be_told_when_a_price_falls_is_not_ordered_to_compare() {
        // "Cheaper than 300" carries the marker of a cheapest-price
        // request, and the note that follows one was an order to search
        // and compare. Asked to be told later, that is the wrong errand,
        // and the note is the freshest line the model reads.
        let english = "tell me when these are cheaper than €300";
        let dutch = "laat me weten wanneer deze goedkoper is dan €300";
        let russian = "скажи, когда они станут дешевле 300 евро";
        // The prompt as the handler makes it.
        let sent = |text: &str| match looks_like_price_request(text) {
            true => format!("{text}{PRICE_REQUEST_NOTE}"),
            false => text.to_string(),
        };
        for asking in [english, dutch, russian] {
            let prompt = sent(asking);
            assert!(
                !prompt.contains("MUST call compare_prices") || prompt.contains("The one exception: "),
                "ordered to compare, with no way out: {asking}"
            );
        }
        // Two of the three do get the note, which is what this is about.
        // (The Dutch one does not: "goedkoper" has one o and the marker
        // two. It is here for the day the list learns the comparative.)
        assert!(looks_like_price_request(english) && looks_like_price_request(russian));

        // The note gives way itself, in whatever words the request was
        // made: last, where it is read last, and naming the tool.
        let exception = PRICE_REQUEST_NOTE
            .split("The one exception: ")
            .nth(1)
            .expect("the note names its exception, after the order");
        for said in ["to be told later", "watch_price", "none of the above applies", "no search and no comparison"] {
            assert!(exception.contains(said), "the exception does not say {said:?}: {exception}");
        }
        assert!(
            exception.contains("search_esims"),
            "the exception must route travel eSIM requests to search_esims: {exception}"
        );
        // And for the request it was written for it says what it said,
        // under the marker that keeps it out of the person's transcript.
        let order = format!(
            "\n\n{} This is a cheapest-price request. Before answering you MUST call compare_prices once",
            scout_core::text::SYSTEM_NOTE
        );
        assert!(PRICE_REQUEST_NOTE.starts_with(&order), "got: {PRICE_REQUEST_NOTE}");
    }

    #[test]
    fn a_flood_wait_is_honoured_for_as_long_as_telegram_asked() {
        use teloxide::types::Seconds;
        use teloxide::RequestError;

        // The measured case: Telegram answered RetryAfter(238s) and the old
        // code slept 500ms, so the retry could not succeed and the finished
        // answer was thrown away with the error.
        let flood = RequestError::RetryAfter(Seconds::from_seconds(238));
        assert_eq!(
            retry_delay(&flood),
            Some(std::time::Duration::from_secs(238)),
            "wait what it asked for, not a guess"
        );

        // Long enough to outlast a deploy's drain window is not worth
        // holding a handler open for.
        let forever = RequestError::RetryAfter(Seconds::from_seconds(3600));
        assert_eq!(retry_delay(&forever), None);

        // Anything else keeps the short retry it always had.
        let other = RequestError::InvalidJson {
            source: std::sync::Arc::new(
                serde_json::from_str::<serde_json::Value>("{").unwrap_err(),
            ),
            raw: String::new().into(),
        };
        assert_eq!(retry_delay(&other), Some(RETRY_PAUSE));
    }



    #[test]
    fn start_is_recognised_across_every_form_telegram_sends() {
        // A bare start and a start with a payload, each with and without
        // the @bot suffix a group chat adds.
        assert_eq!(start_payload("/start"), Some(""));
        assert_eq!(start_payload("/start@scout_bot"), Some(""));
        assert_eq!(start_payload("/start autumn-drop"), Some("autumn-drop"));
        assert_eq!(start_payload("/start@scout_bot autumn-drop"), Some("autumn-drop"));
        // Telegram clients are tidy but people are not.
        assert_eq!(start_payload("  /start   autumn-drop  "), Some("autumn-drop"));

        // A message that merely begins with the word is not the command.
        assert_eq!(start_payload("start"), None);
        assert_eq!(start_payload("started looking for a bike"), None);
        assert_eq!(start_payload("/started"), None);
        assert_eq!(start_payload("please /start"), None);
        assert_eq!(start_payload(""), None);
    }

    #[test]
    fn join_code_is_the_payload_and_nothing_else() {
        assert_eq!(join_code("/start autumn-drop"), Some("autumn-drop"));
        assert_eq!(join_code("/start@scout_bot autumn-drop"), Some("autumn-drop"));
        // A bare start carries no code — that is the "invite-only" case,
        // not a claim against a round named "".
        assert_eq!(join_code("/start"), None);
        assert_eq!(join_code("/start   "), None);
        assert_eq!(join_code("find me a bike"), None);
    }






    #[test]
    fn a_stranger_is_told_the_route_that_still_works_for_them() {
        // Anyone reading this reply has just messaged Scout, so their chat
        // has history and Telegram will never show them the START button
        // again — a link would open a chat carrying no code. Telling them
        // to go and tap one would be advice that cannot work.
        assert!(INVITE_ONLY.contains("/start "), "got: {INVITE_ONLY}");
        assert!(
            !INVITE_ONLY.to_lowercase().contains("press start"),
            "the button they are being pointed at will not appear: {INVITE_ONLY}"
        );
    }



    #[test]
    fn broadcast_pacing_stays_under_telegrams_bulk_limit() {
        // ~30 messages per second across the whole token. The delay is what
        // keeps a hundred-member announce from finding that ceiling.
        let per_second = 1000.0 / BROADCAST_INTERVAL.as_millis() as f64;
        assert!(per_second <= 30.0, "{per_second} messages/second is over the limit");
    }

    #[test]
    fn a_blocked_recipient_is_told_apart_from_a_failed_send() {
        use teloxide::{ApiError, RequestError};
        // Permanent: carrying these forward would retry the same failure at
        // every future round, forever.
        for gone in [ApiError::BotBlocked, ApiError::UserDeactivated, ApiError::ChatNotFound] {
            assert_eq!(classify_send(&RequestError::Api(gone)), Delivered::Gone);
        }
        // Transient: leave the waitlist row alone so a re-run retries it.
        assert_eq!(
            classify_send(&RequestError::Api(ApiError::Unknown("server oops".into()))),
            Delivered::Failed
        );
    }

    #[test]
    fn start_is_not_a_command_the_router_can_reach() {
        // /start has to answer people the gate rejects, so it lives on its
        // own branch. A Start variant left in the enum would be routed
        // behind the gate, and a stranger's /start would fall through to
        // silence — or a member's would reach the LLM.
        assert!(
            <Command as BotCommands>::bot_commands()
                .iter()
                .all(|c| c.command != "/start"),
            "/start must not be a gated command"
        );
    }
}
