use crate::agent::{build_agent, wrap_up_agent, HISTORY_CAP, WRAP_UP_NOTE};
use crate::core::Core;
use crate::text::strip_thinking;
use futures::StreamExt;
use rig::agent::MultiTurnStreamItem;
use rig::completion::Message as LlmMessage;
use rig::streaming::{StreamedAssistantContent, StreamingChat};

/// What a run produced.
///
/// `Busy` is not an error: asking two questions at once in one thread is an
/// ordinary thing to do. Each channel words it itself rather than core
/// writing chat copy.
pub enum RunOutcome {
    /// The reply, and the priority chips to draw under it when the run's
    /// flight searches were one journey that can be ranked again.
    Answered { reply: String, chips: Option<crate::rerank::Chips> },
    Busy,
    /// Every slot was taken by someone else's run for the whole of
    /// `QUEUE_WAIT`. Nothing was spent. Distinct from `Busy`, which is
    /// about this thread; this is about everybody else's.
    Overloaded,
}

/// The event a streamed chunk should produce, if anything changed.
///
/// A function rather than three lines inline, because `run_agent` needs a
/// live model and so nothing can test what happens inside it. Measured: with
/// this logic inline, reinstating the old `if !answer.is_empty()` guard —
/// which suppresses the retraction of reasoning already sent — was caught by
/// no test in the workspace. Here it is caught.
fn answer_event(
    shown: &mut scout_api::Shown,
    streamed: &str,
) -> Option<scout_api::AgentEvent> {
    shown.update(&strip_thinking(streamed)).map(scout_api::AgentEvent::Answer)
}

/// Runs the agent against a snapshot of this chat's history, then writes the
/// updated history back (capped). Snapshot-then-writeback keeps DashMap locks
/// from being held across awaits.
///
/// The run reports progress as events rather than drawing them, because the
/// tool calls alone take most of a minute and an idle chat looks broken —
/// but who draws them is not this function's business.
///
/// `events` is taken by value: returning drops it, which closes the channel
/// and ends whoever is rendering. That is the only shutdown signal the
/// renderer gets, so nothing outside this function may keep a sender. The
/// run's observer holds a clone — the loop below, the flight desk and its
/// specialist all report through it — but the observer is dropped with the
/// agent before this function returns, so the channel still closes then.
pub async fn run_agent(
    core: &Core,
    events: scout_api::EventSink,
    run: &scout_api::RunContext,
    prompt: &str,
) -> anyhow::Result<RunOutcome> {
    let Some(_guard) = begin_run(&core.deps.running, run.conversation_id) else {
        core.deps.metrics.run_refused("busy");
        return Ok(RunOutcome::Busy);
    };
    let (account_id, conversation_id) = (run.account_id, run.conversation_id);
    // After the thread is claimed, so a second message in the same thread
    // is told "still working" rather than queued behind strangers; before
    // anything is built, because nothing below this line is free.
    let Some(_slot) = take_slot(&core.deps.runs, &events).await else {
        core.deps.metrics.run_refused("overloaded");
        return Ok(RunOutcome::Overloaded);
    };
    let run_id = {
        let store = core.deps.store.clone();
        crate::core::blocking(move || store.open_run(account_id, conversation_id)).await?
    };
    let mut observer = crate::observer::Observer::new(events.clone(), run_id);
    observer.metrics = core.deps.metrics;
    let observer = std::sync::Arc::new(observer);
    observer.announce();
    // From here on the run has a row, and every way out must close it. The
    // body is a separate function so that closing happens in one place
    // below rather than beside each bail and each early return — one added
    // to the body later is covered without anyone remembering to.
    match run_with(core, run, prompt, &observer).await {
        Ok(outcome) => Ok(outcome),
        Err(e) => {
            finish_run(&core.deps.store, &observer, "failed", Some(&e.to_string())).await;
            Err(e)
        }
    }
}

/// The run itself, once it has a row to be recorded under. An answered or
/// cut-short run closes its own row on the way out; an error of any kind
/// is closed by the caller.
async fn run_with(
    core: &Core,
    run: &scout_api::RunContext,
    prompt: &str,
    observer: &std::sync::Arc<crate::observer::Observer>,
) -> anyhow::Result<RunOutcome> {
    let (account_id, conversation_id) = (run.account_id, run.conversation_id);
    let facts = {
        let store = core.deps.store.clone();
        tokio::task::spawn_blocking(move || store.list_facts(account_id)).await??
    };
    let watch_to = crate::watch::deliver_to(&core.deps.store, run).await;
    let shops = core.shop_desk_for(account_id).await;
    let agent = build_agent(&core.deps, run, &facts, watch_to, shops.clone(), observer.clone());
    // History comes from the conversation the caller opened, so an
    // in-flight run always reads and writes that thread and never anyone
    // else's — the isolation the (chat, user) map used to provide.
    let mut history = {
        let store = core.deps.store.clone();
        crate::core::blocking(move || crate::session::load_history(&store, conversation_id, HISTORY_CAP)).await?
    };
    // Where the store's copy ends and this run's own messages begin. The
    // store holds the whole conversation and this run was handed a window
    // of it, so only what is appended past this mark is new — everything
    // below it is already written down, and writing it again would be
    // writing it twice. Nothing between here and the append may drop from
    // the front of `history`, or the mark moves under the messages it
    // points at.
    let loaded_len = history.len();

    let mut streamed = String::new();
    // Reasoning arrives on its own channel, separate from the answer text.
    let mut thinking = String::new();
    // What each client has been shown, so the run can send the smallest
    // honest update rather than the whole text every token.
    let mut answer_shown = scout_api::Shown::default();
    let mut thinking_shown = scout_api::Shown::default();
    let mut final_response = None;
    // The whole streamed run sits inside one deadline. A guard on
    // stream.next() alone is not enough: it leaves every await in the loop
    // body uncovered, and the budget check below it can only fire when an
    // item arrives — so a run that stops receiving anything is bounded by
    // nothing. Observed once at fifteen minutes before the provider finally
    // errored, with the user watching a frozen progress message.
    // Said to the observer too, so a desk called late in the run takes no
    // longer than the run has left.
    let ends = tokio::time::Instant::now() + RUN_BUDGET;
    observer.ends_at(ends);
    let outcome: Result<Result<Option<&'static str>, anyhow::Error>, _> =
        tokio::time::timeout_at(ends, async {
            let mut stream = agent.stream_chat(prompt, history.clone()).await;
            loop {
                // A silent stream is a stall only when nothing else in the
                // run is alive either: a specialist's nested run is silent
                // here for its whole length and reports through the pulse.
                let next = loop {
                    match tokio::time::timeout(STALL_CHECK, stream.next()).await {
                        Ok(Some(item)) => {
                            observer.pulse.touch();
                            break item;
                        }
                        Ok(None) => return Ok(None),
                        Err(_) if observer.pulse.since() < STREAM_STALL => continue,
                        Err(_) => {
                            observer.metrics.provider_error("model", "stalled");
                            return Ok(Some("the model stopped responding"));
                        }
                    }
                };
                let item = match next {
                    Ok(item) => item,
                    // Not fatal: by this point the research is usually done
                    // and only the write-up is missing. Salvaged below.
                    Err(e) if is_max_turns(&e) => {
                        return Ok(Some("I ran out of research steps"))
                    }
                    Err(e) => {
                        observer.metrics.provider_error("model", "error");
                        return Err(anyhow::Error::from(e));
                    }
                };
                match item {
                // The model's call, streamed before the tool runs: where its
                // clock starts. The start item comes only once it has returned.
                MultiTurnStreamItem::StreamAssistantItem(StreamedAssistantContent::ToolCall {
                    internal_call_id,
                    ..
                }) => {
                    observer.tool_called(&internal_call_id);
                }
                MultiTurnStreamItem::ToolExecutionStart { tool_call, internal_call_id } => {
                    let args = &tool_call.function.arguments;
                    scout_api::emit(
                        &observer.events,
                        scout_api::AgentEvent::Tool(crate::describe::describe(
                            &tool_call.function.name,
                            args,
                        )),
                    );
                    observer.tool_started(&internal_call_id, &tool_call.function.name, args.clone(), false);
                }
                MultiTurnStreamItem::StreamUserItem(rig::streaming::StreamedUserContent::ToolResult {
                    tool_result,
                    internal_call_id,
                }) => {
                    let text = tool_result
                        .content
                        .iter()
                        .filter_map(|c| match c {
                            rig::completion::message::ToolResultContent::Text(t) => Some(t.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    observer.tool_finished(&internal_call_id, &text);
                }
                MultiTurnStreamItem::StreamAssistantItem(StreamedAssistantContent::Text(t)) => {
                    streamed.push_str(&t.text);
                    // Unclosed <think> blocks render as nothing, so inline
                    // reasoning never reaches the chat as answer text — and
                    // when a stray closer proves the text so far *was*
                    // reasoning, the update is a Replace that takes it back.
                    // The old `if !answer.is_empty()` guard suppressed
                    // exactly that event, which is why it is gone.
                    if let Some(event) = answer_event(&mut answer_shown, &streamed) {
                        scout_api::emit(&observer.events, event);
                    }
                }
                // MiniMax streams its reasoning on a separate channel. Shown
                // in italics while it works, replaced by the answer after.
                MultiTurnStreamItem::StreamAssistantItem(
                    StreamedAssistantContent::ReasoningDelta { reasoning, .. },
                ) => {
                    thinking.push_str(&reasoning);
                    if strip_thinking(&streamed).is_empty() {
                        if let Some(update) = thinking_shown.update(&thinking) {
                            scout_api::emit(&observer.events, scout_api::AgentEvent::Thinking(update));
                        }
                    }
                }
                MultiTurnStreamItem::StreamAssistantItem(StreamedAssistantContent::Reasoning(
                    r,
                )) => {
                    for block in &r.content {
                        if let rig::completion::message::ReasoningContent::Text { text, .. } = block
                        {
                            thinking.push_str(text);
                        }
                    }
                    if strip_thinking(&streamed).is_empty() {
                        if let Some(update) = thinking_shown.update(&thinking) {
                            scout_api::emit(&observer.events, scout_api::AgentEvent::Thinking(update));
                        }
                    }
                }
                // One provider call done, with what it cost. Counted here
                // rather than from the final response's aggregate, so a run
                // cut short — out of turns, stalled, over budget — is
                // written as what it spent and not as free.
                MultiTurnStreamItem::CompletionCall(call) => observer.add_usage(call.usage),
                MultiTurnStreamItem::FinalResponse(res) => {
                    final_response = Some(res);
                    return Ok(None);
                }
                _ => {}
            }
            }
        })
        .await;

    // Partial text survives a dropped future: whatever the run wrote before
    // the deadline is still in `streamed`/`thinking` for the wrap-up.
    let mut salvage = match outcome {
        Ok(Ok(reason)) => reason,
        // Logged here rather than left to the channel: this is where the
        // conversation is known, and a channel that forgot would be silent
        // about the one thing worth knowing. The web channel did forget —
        // a run that died at turn 2 of 20 left the whole pod log without a
        // single WARN or ERROR in it, so there was nothing to diagnose.
        Ok(Err(e)) => {
            tracing::error!(error = %e, account_id, conversation_id, "the run failed");
            observer.event("the model call failed", true);
            return Err(e);
        }
        Err(_) => Some("this took too long"),
    };

    // The streamed deltas are the answer; the final response is the
    // authority on both the text and the history to keep.
    let (text, new_history) = match final_response {
        Some(res) => (res.output().to_string(), res.messages().map(|m| m.to_vec())),
        None => (streamed.clone(), None),
    };
    // Extended, not replaced. `rig`'s `messages()` is documented as "the
    // prompt plus all assistant turns and tool results, *excluding the
    // input history*" — so assigning it here dropped the loaded prefix on
    // the floor, and the repair turns below then ran against a history that
    // had lost everything said before this question.
    let history_returned = new_history.is_some();
    if let Some(h) = new_history {
        history.extend(h);
    }
    let mut reply = strip_thinking(&text);
    if reply.is_empty() {
        reply = strip_thinking(&streamed);
    }
    // A run that finished on its own and answered with reasoning alone has
    // not run out of anything: its tools are still there, and often its
    // reasoning is a decision it never carried out. Asked to put a church on
    // day 3, the model settled on it in a <think> block and stopped, and the
    // tool-less wrap-up below then described a Thursday with the church in
    // it while nothing was added to the trip. So the agent that can still act
    // is asked once, under the wrap-up's deadline; only if that also comes
    // back as nothing is the run written up from its notes. A run whose
    // history did not come back is not asked: the turn it would be
    // correcting is not in the history it would be asked against.
    if reply.is_empty() && salvage.is_none() && history_returned && has_notes(&thinking, &streamed) {
        tracing::warn!(conversation_id, "the reply was all reasoning; asking the model to act on it");
        observer.event("the reply was all reasoning; asking the model to act on it", false);
        reply = match tokio::time::timeout(WRAP_UP_BUDGET, chat_counted(&agent, REASONING_ONLY_NOTE, &mut history, observer)).await {
            Ok(Ok(text)) => strip_thinking(&text),
            Ok(Err(e)) => {
                observer.metrics.provider_error("model", "error");
                observer.event("the model call failed", true);
                return Err(e.into());
            }
            Err(_) => {
                observer.metrics.provider_error("model", "timeout");
                String::new()
            }
        };
    }
    // A reply that was reasoning from its first character to its last.
    // MiniMax wrapped a whole answer — Scout asking a traveller which
    // segments they meant — in one `<think>` block; `strip_thinking` took
    // all of it, and the empty string it left was handed to the channel as
    // the answer. The reader got a blank message and the log got nothing at
    // all, because an empty answer is not an error anywhere below here. One
    // run in fifteen, and total when it happens.
    //
    // The text existed and was only misfiled as reasoning, so this is the
    // interrupted run's situation — material but no write-up — and takes
    // the interrupted run's path. `strip_thinking` is left exactly as it
    // is: it is ruthless because a whole chain of thought, system prompt
    // and all, once reached a chat, and that is the worse failure.
    if reply.is_empty() && salvage.is_none() && has_notes(&thinking, &streamed) {
        salvage = Some("that reply came back as reasoning instead of an answer");
    }
    // And when there is nothing to write up either, the model produced
    // nothing at all: no answer, no reasoning, no text. The wrap-up is not
    // called, because it would be a model call with a blank page in front
    // of it and it is billed the same. An error rather than the empty
    // string, because every channel has a sentence for a run that failed
    // and none of them has one for a run that answered with nothing — the
    // browser renders the blank as Scout's reply.
    if reply.is_empty() && salvage.is_none() {
        let why = "the model produced no answer and no notes to write one from";
        observer.event(why, true);
        anyhow::bail!(why);
    }
    // What the wrap-up below is about to consume, kept for the run's row:
    // a written-up run is still one that was cut short.
    let cut_short: Option<&'static str> = salvage;

    if let Some(reason) = salvage {
        tracing::warn!(conversation_id, reason, "run interrupted; writing up from notes");
        observer.event("run interrupted; writing up from notes", false);
        scout_api::emit(
            &observer.events,
            scout_api::AgentEvent::Notice(
                "✍️ wrapping up with what I found so far".to_string(),
            ),
        );
        // The history of an interrupted run is never returned, so the
        // model's own notes are the material: its reasoning already lists
        // the prices it confirmed. A desk's report is not in them, being a
        // tool's result, so it is handed over beside them.
        let notes = wrap_up_notes(&thinking, &streamed, &observer.reports());
        let wrap_up = wrap_up_agent(&core.deps, &facts, account_id, shops.is_some(), observer);
        let asked = format!(
            "{WRAP_UP_NOTE}\nTell the user briefly that {reason}, then give the answer.\n\n\
             Your research notes so far:\n{notes}"
        );
        // The salvage attempt gets its own deadline: it must never become a
        // second way to hang.
        // No history: the notes are the whole prompt.
        reply = match tokio::time::timeout(WRAP_UP_BUDGET, chat_counted(&wrap_up, asked, &mut Vec::new(), observer)).await {
            Ok(Ok(text)) => strip_thinking(&text),
            Ok(Err(e)) => {
                observer.metrics.provider_error("model", "error");
                observer.event("the model call failed", true);
                return Err(e.into());
            }
            Err(_) => {
                observer.metrics.provider_error("model", "timeout");
                let why = "wrap-up timed out after the run was interrupted";
                observer.event(why, true);
                anyhow::bail!(why);
            }
        };
        // A write-up that is itself all reasoning, or empty, is a second
        // blank — the thing this path exists to stop. An error is a message
        // the reader sees; the empty string is silence.
        if reply.is_empty() {
            let why = "the wrap-up came back with no answer in it either";
            observer.event(why, true);
            anyhow::bail!(why);
        }
        // Keep the exchange in context; the interrupted turns are lost. A
        // run that reached its final response and is written up anyway —
        // the all-reasoning reply above — already has its prompt in
        // `history`, and pushing it again would show the question twice on
        // a page that renders the thread back.
        if !history_returned {
            history.push(LlmMessage::user(prompt));
        }
        history.push(LlmMessage::assistant(&reply));
    }

    // The model sometimes writes a tool call out as prose instead of making
    // one. `rig` sees a response with no structured call in it, concludes
    // the agent has finished, and hands the markup back as the answer — so
    // nothing errors, nothing is logged, and the reader gets XML. Observed
    // on minimax-m3 at turn 4 of 20.
    //
    // One corrective turn, because the research behind it is real and worth
    // keeping. Ordered before the dead-link check on purpose: there is no
    // point resolving urls inside markup, and the repaired answer is what
    // the reader will actually see, so it is the one that has to be
    // checked.
    if crate::toolcall::looks_like_tool_call(&reply) {
        tracing::warn!(conversation_id, "the model wrote a tool call as text; asking it to answer");
        observer.event("the model wrote a tool call as text; asking it to answer", false);
        reply = strip_thinking(&model_call(observer, chat_counted(&agent, crate::toolcall::REPAIR_NOTE, &mut history, observer).await)?);
        if crate::toolcall::looks_like_tool_call(&reply) {
            // Twice is not a slip. The run has not answered, and an apology
            // the reader understands beats markup they cannot.
            let why = "the model wrote a tool call as text instead of answering, twice";
            observer.event(why, true);
            anyhow::bail!(why);
        }
    }

    // Guard against links the model wrote but never saw: an invented Amazon
    // /dp/<ASIN> URL reads as a real product page and answers 404. One repair
    // turn, then scrub whatever is still dead.
    let skip_hosts: Vec<String> = core
        .deps
        .esim
        .as_ref()
        .map(|e| e.affiliates.skip_probe_hosts().into_iter().collect())
        .unwrap_or_default();
    let dead = crate::links::dead_links_in_skipping(&core.deps.web, &reply, &skip_hosts).await;
    if !dead.is_empty() {
        tracing::warn!(?dead, conversation_id, "dead links in reply; asking the agent to correct it");
        observer.event("dead links in reply; asking the agent to correct it", false);
        let note = crate::links::repair_prompt(&dead);
        reply = strip_thinking(&model_call(observer, chat_counted(&agent, note, &mut history, observer).await)?);
        let still_dead = crate::links::dead_links_in_skipping(&core.deps.web, &reply, &skip_hosts).await;
        if !still_dead.is_empty() {
            tracing::warn!(?still_dead, conversation_id, "dead links survived the correction; stripping");
            observer.event("dead links survived the correction; stripping", true);
            reply = crate::links::strike_dead(&reply, &still_dead);
        }
    }

    let added = new_since(&history, loaded_len);
    let (store, run_id) = (core.deps.store.clone(), observer.run_id);
    match crate::core::blocking(move || crate::session::append_history(&store, conversation_id, Some(run_id), &added)).await {
        // The answer is already on its way to the user; losing the thread is
        // worse than not saving it, but it is not worth failing the reply.
        Err(e) => tracing::warn!(error = %e, conversation_id, "could not save the conversation"),
        // Named only once saved, so a thread that failed to save is not
        // named as if it had. Writes only over a null title, so a rename
        // survives. Named from the person's words, never the prompt.
        Ok(()) => {
            if let Some(source) = &run.title_source {
                crate::session::title_if_missing(core, conversation_id, source).await;
            }
        }
    }
    finish_run(
        &core.deps.store,
        observer,
        if cut_short.is_some() { "cut_short" } else { "answered" },
        cut_short,
    )
    .await;
    let chips = crate::rerank::chips_for(core, account_id, run_id).await;
    Ok(RunOutcome::Answered { reply, chips })
}

/// `agent.chat`, with the tokens the turn used added to the run's: rig's
/// own `chat` is this exact request with the usage dropped on the floor,
/// and a repair or a wrap-up is a model call like any other. The history
/// is extended with the turn, as `chat` extends it.
async fn chat_counted(
    agent: &rig::agent::Agent<crate::llm::GatewayModel>,
    prompt: impl Into<LlmMessage> + Send,
    history: &mut Vec<LlmMessage>,
    observer: &crate::observer::Observer,
) -> Result<String, rig::completion::PromptError> {
    use rig::completion::Prompt;
    let response = agent.prompt(prompt).history(history.clone()).extended_details().await?;
    observer.add_usage(response.usage);
    if let Some(messages) = response.messages {
        history.extend(messages);
    }
    Ok(response.output)
}

/// A repair turn's answer, with a refusal counted as the model's error on
/// the way out — the turns that end in a bare `?` otherwise leave a failed
/// run with no provider error under it.
fn model_call<T>(observer: &crate::observer::Observer, result: Result<T, rig::completion::PromptError>) -> anyhow::Result<T> {
    result.map_err(|e| {
        observer.metrics.provider_error("model", "error");
        e.into()
    })
}

/// Writes the trace and closes the run, on every exit that has one. Never
/// fails the reply over it: the answer is already on its way.
async fn finish_run(store: &crate::store::Store, observer: &crate::observer::Observer, outcome: &str, detail: Option<&str>) {
    observer.metrics.run_finished(outcome, observer.elapsed());
    let tokens = observer.tokens();
    observer.metrics.model_tokens(tokens);
    let rows = observer.take_rows();
    let (store, run_id, outcome, detail) = (store.clone(), observer.run_id, outcome.to_string(), detail.map(str::to_string));
    if let Err(e) = crate::core::blocking(move || {
        store.append_traces(run_id, &rows)?;
        store.close_run(run_id, &outcome, detail.as_deref(), Some(tokens))
    })
    .await
    {
        tracing::warn!(error = %e, run_id, "could not save the trace");
    }
}

/// Runs allowed at once across every conversation and channel.
///
/// The per-conversation claim above stops one person from stacking runs;
/// this stops a hundred people from doing it at the same moment. Each run
/// is up to `MAX_TURNS` model calls plus searches billed per query, on one
/// key for the whole process, so a burst is a bill as much as a load.
pub const MAX_CONCURRENT_RUNS: usize = 8;

/// How long a run will wait for a slot before giving up.
///
/// Long enough that a burst clears — a slot frees every time a run ends,
/// and most end well inside a minute — and short enough that nobody waits
/// longer for their turn than the answer itself would take.
const QUEUE_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// Takes one of the process-wide run slots, saying so if it has to wait.
///
/// Silent when a slot is free: the common case should read exactly as it
/// did before the cap existed. `None` after `QUEUE_WAIT`, having spent
/// nothing — the caller turns that into an outcome the channel can word.
pub(crate) async fn take_slot(
    runs: &std::sync::Arc<tokio::sync::Semaphore>,
    events: &scout_api::EventSink,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    if let Ok(slot) = runs.clone().try_acquire_owned() {
        return Some(slot);
    }
    scout_api::emit(
        &events.clone(),
        scout_api::AgentEvent::Notice(
            "⏳ Scout is busy with other requests; yours is queued".to_string(),
        ),
    );
    tokio::time::timeout(QUEUE_WAIT, runs.clone().acquire_owned())
        .await
        .ok()
        .and_then(|acquired| acquired.ok())
}

/// Held for the length of a run. Dropping it frees the conversation, so a
/// panic, a timeout or a dropped future cannot wedge a thread forever —
/// which an insert/remove pair around the body would.
pub(crate) struct RunGuard {
    running: std::sync::Arc<dashmap::DashSet<i64>>,
    conversation_id: i64,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.running.remove(&self.conversation_id);
    }
}

/// Claims a conversation, or `None` if a run already holds it.
///
/// `DashSet::insert` reports whether the value was new, which makes this an
/// atomic check-and-claim rather than a check followed by a claim.
pub(crate) fn begin_run(
    running: &std::sync::Arc<dashmap::DashSet<i64>>,
    conversation_id: i64,
) -> Option<RunGuard> {
    running
        .insert(conversation_id)
        .then(|| RunGuard { running: running.clone(), conversation_id })
}

/// Turn an agent failure into a user-facing message; the max-turns budget
/// gets an actionable explanation instead of the generic apology.
pub fn agent_error_message(e: &anyhow::Error) -> &'static str {
    if e.to_string().contains("max turns") {
        "That request needed more research steps than I allow per message. \
         Try narrowing it (a more specific product, or fewer platforms), or \
         ask me to continue from where I stopped."
    } else {
        "Sorry, something went wrong on my side. Please try again."
    }
}

/// The follow-up handed to the agent when its whole reply was reasoning.
/// Opens with the marker so `session::turns_of` never renders it as
/// something the reader said.
const REASONING_ONLY_NOTE: &str = "[system note] Your last reply was all reasoning: none of it \
reached the user, and no tool ran. Do what it decided now - make any tool calls it needs - then \
give the user the answer. Reply with the answer only - no apology, and no explanation of this note.";

/// Whether the run left anything a write-up could be built from.
///
/// The model's own notes are its reasoning plus whatever text it streamed.
/// With neither, the wrap-up agent would be handed a blank page and asked
/// to answer from it — a model call that is billed like any other and can
/// only invent. So a run that produced genuinely nothing fails instead,
/// and only a run that produced *something* is written up.
///
/// A function rather than a condition inline, for the reason `new_since` is
/// one: `run_agent` cannot be entered without a model, and this is the part
/// of the decision that can be wrong.
fn has_notes(thinking: &str, streamed: &str) -> bool {
    !thinking.trim().is_empty() || !streamed.trim().is_empty()
}

/// The last `max` characters — the newest notes are the ones carrying
/// confirmed prices.
fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
}

/// What the wrap-up is given to write from: the reports a desk made in
/// this run, then the model's own notes.
///
/// A run cut short after `ask_flights` answered had the report nowhere:
/// the notes are the model's streamed text and reasoning, and a tool's
/// result is neither, so fares already searched and paid for reached no
/// one. The newest report is kept whole first and older ones while there
/// is room, since a later call to a desk is usually the question as it
/// now stands; a report longer than the room is cut at its end, where its
/// findings are, after its summary and its rules.
fn wrap_up_notes(thinking: &str, streamed: &str, reports: &[String]) -> String {
    let own = tail_chars(&format!("{thinking}\n\n{streamed}"), WRAP_UP_CONTEXT);
    let mut room = REPORT_CONTEXT;
    let mut kept: Vec<String> = Vec::new();
    for report in reports.iter().rev() {
        if room == 0 {
            break;
        }
        let part: String = report.chars().take(room).collect();
        room -= part.chars().count();
        kept.push(part);
    }
    if kept.is_empty() {
        return own;
    }
    kept.reverse();
    format!("{}\n\nYour own notes:\n{own}", kept.join("\n"))
}

/// The messages a run added to the history it was handed.
///
/// A function rather than a slice expression inline, because the run around
/// it cannot be tested without a live model and this is the part that can be
/// wrong. `loaded_len` is a promise that nothing reordered or shortened
/// `history` in between; `saturating_sub` keeps a broken promise from being
/// a panic in front of a reader who has already been given their answer.
fn new_since(history: &[LlmMessage], loaded_len: usize) -> Vec<LlmMessage> {
    history[loaded_len.min(history.len())..].to_vec()
}

/// Caps `history` at `cap` messages, then trims further so it never starts
/// mid tool-call/tool-result exchange. Providers serialize history as-is, and
/// a leading orphaned tool-result message (a user-role message whose content
/// is a `ToolResult` left behind when its assistant tool-call got cut) is
/// rejected by strict OpenAI-compatible backends. We only trust a history
/// that begins with a plain user text message.
pub(crate) fn trim_history(history: &mut Vec<LlmMessage>, cap: usize) {
    if history.len() <= cap {
        return;
    }
    let full = std::mem::take(history);
    let mut window = full[full.len() - cap..].to_vec();
    match window.iter().position(is_plain_user_text) {
        Some(0) => *history = window,
        Some(i) => {
            window.drain(..i);
            *history = window;
        }
        // One turn produced more tool traffic than the whole cap, so the
        // window is tool calls all the way up and there is no safe head in
        // it. Clearing here is what turned a four-leg trip search into "I
        // don't have a recent flight search in our conversation", with the
        // search still on screen above the reply.
        //
        // Keep the prose instead. Text carries no call/result pairing, so
        // it cannot be orphaned however it is cut, and it is the part worth
        // remembering — what was asked and what was answered.
        None => {
            let mut text: Vec<LlmMessage> = full.into_iter().filter(is_text_only).collect();
            if text.len() > cap {
                text.drain(..text.len() - cap);
            }
            *history = text;
        }
    }
}

/// A message that is prose and nothing else.
///
/// Providers reject a tool result whose call was trimmed away; text has no
/// such pairing to break, so a history of text alone is safe to send no
/// matter where it was cut.
fn is_text_only(msg: &LlmMessage) -> bool {
    match msg {
        LlmMessage::User { content } => {
            content.iter().all(|c| matches!(c, rig::message::UserContent::Text(_)))
        }
        LlmMessage::Assistant { content, .. } => {
            content.iter().all(|c| matches!(c, rig::message::AssistantContent::Text(_)))
        }
        // Instruction text, and never part of a call/result pair.
        LlmMessage::System { .. } => true,
    }
}

/// A `Message::User` whose content is entirely plain text - no tool-result,
/// image, or other part that only makes sense following a tool call.
fn is_plain_user_text(msg: &LlmMessage) -> bool {
    matches!(
        msg,
        LlmMessage::User { content }
            if content.iter().all(|c| !matches!(c, rig::message::UserContent::ToolResult(_)))
    )
}

/// How much of the model's own notes to hand the wrap-up agent.
const WRAP_UP_CONTEXT: usize = 6000;

/// How much of the desks' reports to hand the wrap-up agent, beside its
/// own notes. The parent would have read a report whole; this is a ceiling
/// on a write-up that has ninety seconds, not a summary.
const REPORT_CONTEXT: usize = 24_000;

/// A pulse this old means the run is stuck: nothing in it — not the outer
/// stream, not a specialist's nested run — has done anything for this long.
/// Generous, because a tool call (three site searches, a page fetch and its
/// dead-link probes) runs between items — but all of those carry their own
/// timeouts well under this. rig's client has no timeout of its own, so this
/// is the only thing standing between a stalled connection and a chat that
/// waits forever.
const STREAM_STALL: std::time::Duration = std::time::Duration::from_secs(90);

/// How often a loop looks up from a silent stream to ask whether the run is
/// alive. Short, so a real stall is still caught within its stall window
/// plus one check. Shared with the specialist's own guard: the cadence is
/// the same question asked of a different stream, and two numbers for it
/// would only drift apart.
pub(crate) const STALL_CHECK: std::time::Duration = std::time::Duration::from_secs(15);

/// The last moment anything in this run was seen doing something.
///
/// The outer stream goes quiet for the whole of a specialist's nested run
/// — rig yields a tool's start and result together, after it returns —
/// so a stall guard on the stream alone would kill every flight question
/// that takes longer than `STREAM_STALL`. The outer loop touches this on
/// every stream item and the specialist on every nested one; the guard
/// asks how long ago that was.
#[derive(Debug)]
pub(crate) struct Pulse(std::sync::Mutex<tokio::time::Instant>);

impl Default for Pulse {
    fn default() -> Self {
        Self(std::sync::Mutex::new(tokio::time::Instant::now()))
    }
}

impl Pulse {
    /// A pulse that was last touched `by` ago, so a test can tell a real
    /// touch apart from the freshness a just-built pulse has anyway.
    #[cfg(test)]
    pub(crate) fn aged(by: std::time::Duration) -> Self {
        Self(std::sync::Mutex::new(tokio::time::Instant::now() - by))
    }

    pub(crate) fn touch(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = tokio::time::Instant::now();
    }

    pub(crate) fn since(&self) -> std::time::Duration {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).elapsed()
    }
}

/// Hard ceiling on one request. A thorough price comparison takes ~60-90s;
/// past this the user is better served by an answer built from the notes.
const RUN_BUDGET: std::time::Duration = std::time::Duration::from_secs(300);

/// The salvage write-up is one tool-less call.
const WRAP_UP_BUDGET: std::time::Duration = std::time::Duration::from_secs(90);

/// rig wraps the turn-limit failure in its own error types; the message is
/// the stable part across them.
pub(crate) fn is_max_turns(e: &impl std::fmt::Display) -> bool {
    let text = e.to_string();
    text.contains("MaxTurnsError") || text.contains("max turns")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_call_written_as_text_is_repaired_before_the_links_are_checked() {
        // Neither branch is reachable without a live model, so the ordering
        // is asserted from the source instead. Resolving urls that sit
        // inside markup is wasted work, and the repaired answer is the one
        // the reader actually sees — so it is the one that has to be
        // link-checked.
        let src = include_str!("run.rs");
        let repair = src.find("looks_like_tool_call").expect("the repair must exist");
        let links = src.find("dead_links_in").expect("the link check must exist");
        assert!(repair < links, "the tool-call repair must run before the dead-link check");
    }

    fn slots(n: usize) -> std::sync::Arc<tokio::sync::Semaphore> {
        std::sync::Arc::new(tokio::sync::Semaphore::new(n))
    }

    #[tokio::test(start_paused = true)]
    async fn a_free_slot_is_taken_without_a_word() {
        let (events, mut seen) = tokio::sync::mpsc::unbounded_channel();

        let slot = take_slot(&slots(1), &events).await;

        assert!(slot.is_some());
        assert!(seen.try_recv().is_err(), "nothing waited, so nothing should have been said");
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_house_says_so_and_then_proceeds_when_a_slot_frees() {
        let runs = slots(1);
        let held = runs.clone().acquire_owned().await.unwrap();
        let (events, mut seen) = tokio::sync::mpsc::unbounded_channel();

        let waiting = tokio::spawn({
            let runs = runs.clone();
            async move { take_slot(&runs, &events).await }
        });
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(
            matches!(seen.try_recv(), Ok(scout_api::AgentEvent::Notice(ref n)) if n.contains("queued")),
            "the person waiting was not told they were queued"
        );

        drop(held);
        let slot = tokio::time::timeout(std::time::Duration::from_secs(1), waiting)
            .await
            .expect("a freed slot should end the wait")
            .unwrap();
        assert!(slot.is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_past_the_limit_gives_up() {
        let runs = slots(1);
        let _held = runs.clone().acquire_owned().await.unwrap();
        let (events, _seen) = tokio::sync::mpsc::unbounded_channel();

        let slot = take_slot(&runs, &events).await;

        assert!(slot.is_none(), "a run that never got a slot must not pretend it did");
    }

    #[test]
    fn every_run_takes_a_slot_before_it_spends_anything() {
        // The slot has to be taken after the conversation is claimed — a
        // second message in the same thread must be told "still working",
        // not queued behind strangers — and before the agent is built,
        // because building it is where the model calls start.
        let src = include_str!("run.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let claim = src.find("begin_run(").expect("the conversation claim must exist");
        let slot = src.find("take_slot(").expect("the run cap must exist");
        let build = src.find("build_agent(").expect("the agent build must exist");
        assert!(claim < slot && slot < build, "the run cap is in the wrong place");
    }

    #[test]
    fn a_run_writes_down_only_what_it_added() {
        // The pure half of the fix. A run's own messages are everything past
        // the prefix it loaded — the model's turns, plus whatever the repair
        // paths appended after them. Nothing above `loaded_len` is written
        // again, because the store already holds it.
        let history = vec![
            user_text("q1"),
            assistant_text("a1"),
            user_text("q2"),
            assistant_tool_call("call-1", "search"),
            tool_result("call-1"),
            assistant_text("a2"),
            // What a repair turn leaves behind: `rig`'s `chat` appends its
            // correction and the answer to it onto the same history.
            user_text("two of those links are dead"),
            assistant_text("a2, corrected"),
        ];

        assert_eq!(
            new_since(&history, 3),
            history[3..].to_vec(),
            "the run wrote down something other than its own new messages"
        );
        // A run that added nothing writes nothing, rather than rewriting the
        // thread it was handed.
        assert!(new_since(&history, history.len()).is_empty());
    }

    #[test]
    fn nothing_shifts_the_history_under_the_tail_the_run_saves() {
        // `trim_history` drops from the *front*, so a trim between the load
        // and the tail would renumber every index and `history[loaded_len..]`
        // would save the middle of the conversation as if it were new. The
        // trim now lives in `session::load_history`, where it shapes what the
        // model is sent and nothing else — so `run_agent` must not carry one.
        //
        // Asserted from the source because neither the run nor its repair
        // turns can be reached without a live model.
        let src = include_str!("run.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let body = &src[src.find("pub async fn run_agent").expect("the run must exist")..];
        let body = &body[..body.find("\n/// Runs allowed at once").unwrap_or(body.len())];

        let loaded = body.find("loaded_len").expect("the run must remember where the loaded prefix ends");
        let tail = body.find("new_since(").expect("the run must save only what it added");
        assert!(loaded < tail, "the tail is taken before the run knows where the prefix ended");
        assert!(
            !body.contains("trim_history("),
            "a trim inside the run shifts the indexes the tail is cut at"
        );
        assert!(
            !body.contains("replace_messages") && !body.contains("save_history("),
            "the run rewrites the conversation instead of appending to it"
        );
        assert!(body.contains("append_history("), "the run does not append what it added");
    }

    #[test]
    fn every_answered_run_names_a_thread_that_has_no_name_yet() {
        // Telegram never shows titles, so a thread started there would sit
        // nameless in the sidebar forever if only the web path titled it.
        // The one place both channels pass through is here.
        let src = include_str!("run.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let src = &src[src.find("pub async fn run_agent").expect("the run must exist")..];
        let saved = src.find("append_history(").expect("the save must exist");
        let titled = src.find("title_if_missing(").expect("the title must be set");
        assert_eq!(src.matches("title_if_missing(").count(), 1, "the thread is named more than once");
        assert!(saved < titled, "the title is set before the history is saved");
        // Named from the person's words. The prompt is not the message:
        // Telegram appends a `[system note]` to a price request, and a
        // title cut from that reads `cheapest usb hub [system note] This…`.
        assert!(
            src.contains("title_if_missing(core, conversation_id, source)"),
            "the thread is named from something other than the caller's title source"
        );
    }

    #[test]
    fn a_stray_closer_makes_the_run_retract_the_answer_it_already_sent() {
        // `Shown` is tested on its own, but this is the wiring: a guard
        // added here would swallow the retraction while every unit test
        // stayed green. That is not hypothetical — it was true until this
        // test existed.
        let source = "secret reasoning here</think>The answer";
        let mut shown = scout_api::Shown::default();

        assert!(
            matches!(
                answer_event(&mut shown, &source[..21]),
                Some(scout_api::AgentEvent::Answer(scout_api::TextUpdate::Append(ref t)))
                    if t == "secret reasoning here"
            ),
            "reasoning should reach the client before the closer proves what it is"
        );
        assert!(
            matches!(
                answer_event(&mut shown, &source[..29]),
                Some(scout_api::AgentEvent::Answer(scout_api::TextUpdate::Replace(ref t)))
                    if t.is_empty()
            ),
            "the run did not retract reasoning it had already sent"
        );
    }

    /// The wire MiniMax speaks: one `data:` line per delta, the last of them
    /// carrying the stop, then a usage-only chunk and `[DONE]`. Written out
    /// rather than built with a helper from `rig`, because the shape of the
    /// bytes is half of what these tests are pinning.
    fn streamed_text(chunks: &[&str]) -> String {
        let mut body = String::new();
        for (i, text) in chunks.iter().enumerate() {
            let stop = if i + 1 == chunks.len() { Some("stop") } else { None };
            let delta = serde_json::json!({
                "id": "c1",
                "model": "m",
                "choices": [{"delta": {"content": text, "tool_calls": []}, "finish_reason": stop}],
                "usage": null,
            });
            body.push_str(&format!("data: {delta}\n\n"));
        }
        body.push_str("data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n");
        body.push_str("data: [DONE]\n\n");
        body
    }

    /// A stand-in MiniMax: a streamed turn for the run itself, and a
    /// non-streaming turn for the wrap-up, told apart by the `stream` flag
    /// `rig` merges into the body. `wrap_up` of `None` mounts the second as
    /// a call that must never be made — wiremock checks the count when the
    /// server drops, so a run that pays for a write-up it was not owed
    /// fails the test rather than passing it quietly.
    async fn minimax(streamed: String, wrap_up: Option<&str>) -> wiremock::MockServer {
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        // Mounted first, so it wins the tie on insertion order.
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"stream\":true"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(streamed, "text/event-stream"))
            .mount(&server)
            .await;
        let answer = wrap_up.unwrap_or("a write-up nobody should have asked for");
        let mount = Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "w1",
                "model": "m",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": answer},
                    "finish_reason": "stop",
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            })));
        match wrap_up {
            Some(_) => mount.mount(&server).await,
            None => mount.expect(0).mount(&server).await,
        }
        server
    }

    /// One whole run against that stand-in, with a real database under it.
    ///
    /// `run_agent` builds its own agent out of `Core`, so the only seam a
    /// test has is the address the model client is pointed at — which is
    /// `Config`'s, and which production already moves for a self-hoster
    /// fronting MiniMax with a proxy of their own.
    struct Ran {
        outcome: anyhow::Result<RunOutcome>,
        shown: Vec<scout_api::AgentEvent>,
        core: Core,
        account_id: i64,
        conversation_id: i64,
        /// The run's own counts, apart from every other test's.
        metrics: &'static crate::metrics::Metrics,
        /// Held so the database outlives the run it is read back from.
        _dir: tempfile::TempDir,
    }

    impl Ran {
        /// The run as the store kept it: its row and its trace.
        fn saved(&self) -> (scout_api::RunRow, Vec<scout_api::TraceRow>) {
            let store = self.core.store();
            let run_id = store.latest_run_id(self.conversation_id).unwrap().expect("the run opened a row");
            store.trace_of(run_id, self.account_id).unwrap().expect("the row is this account's")
        }
    }

    async fn a_run_against(llm: &wiremock::MockServer) -> Ran {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::Config::for_test(
            dir.path().join("run.duckdb").to_str().unwrap(),
        );
        cfg.llm_base_url = llm.uri();
        // Not the default: what the config names is what every call must ask for.
        cfg.llm_model = "the-configured-model".into();
        let mut core = Core::start(cfg, None).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        core.deps.metrics = metrics;
        let store = core.store();
        let account_id = store.account_for_telegram(4242).unwrap();
        let conversation_id = store.start_conversation(account_id, "direct").unwrap();
        let run = scout_api::RunContext {
            account_id,
            conversation_id,
            reply_to: None,
            title_source: None,
        };
        let (events, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let outcome = run_agent(&core, events, &run, "which flights did you price?").await;
        // The run drops its sink on return, so what is left in the channel
        // is the whole of what the reader was shown.
        let mut shown = Vec::new();
        while let Ok(event) = seen.try_recv() {
            shown.push(event);
        }
        Ran { outcome, shown, core, account_id, conversation_id, metrics, _dir: dir }
    }

    /// `minimax`, with the corrective turn an all-reasoning reply gets
    /// mounted in front: told apart by the note it carries, as the wrap-up
    /// is by the notes it is handed.
    async fn minimax_correcting(streamed: String, corrected: &str, wrap_up: Option<&str>) -> wiremock::MockServer {
        use wiremock::matchers::{body_string_contains, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let reply = |id: &str, content: &str| {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": id,
                "model": "m",
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": content},
                    "finish_reason": "stop",
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            }))
        };
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("\"stream\":true"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(streamed, "text/event-stream"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("Your last reply was all reasoning"))
            .respond_with(reply("r1", corrected))
            .expect(1)
            .mount(&server)
            .await;
        let wrap_up_mount = Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(body_string_contains("Your research notes so far"))
            .respond_with(reply("w1", wrap_up.unwrap_or("a write-up nobody should have asked for")));
        match wrap_up {
            Some(_) => wrap_up_mount.mount(&server).await,
            None => wrap_up_mount.expect(0).mount(&server).await,
        }
        server
    }

    #[tokio::test]
    async fn a_reply_that_was_all_reasoning_gets_one_more_turn_with_its_tools() {
        // Production, 2026-09-18: asked to put a church on day 3 of a trip,
        // the model decided to — in its reasoning — and ended the turn there,
        // with no tool call and no text. The run had not run out of anything,
        // yet it was written up by the tool-less wrap-up agent, told it
        // "cannot call any more tools". The reader got a tidy plan for
        // Thursday, an apology for notes they never saw, and no item on the
        // trip. The agent that can still act is the one to ask.
        let llm = minimax_correcting(
            streamed_text(&["<think>Day 3 it is. Add the church to the trip at 15:00.</think>"]),
            "Added the church to Thursday 24/9 at 15:00.",
            None,
        )
        .await;

        let ran = a_run_against(&llm).await;

        match ran.outcome.as_ref().expect("a run with a corrected answer must not fail") {
            RunOutcome::Answered { reply, .. } => assert_eq!(reply, "Added the church to Thursday 24/9 at 15:00."),
            _ => panic!("a run that produced an answer must answer"),
        }
        // The turn went to the agent with its tools, not a write-up without.
        let requests = llm.received_requests().await.unwrap_or_default();
        let corrective = requests
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).to_string())
            .find(|b| b.contains("Your last reply was all reasoning"))
            .expect("no corrective turn was asked for");
        assert!(corrective.contains("\"tools\""), "the corrective turn was asked without tools");
        // Nothing ran short, so nothing is recorded as cut short — but the
        // trace says what happened.
        let (run, rows) = ran.saved();
        assert_eq!(run.outcome.as_deref(), Some("answered"));
        assert!(
            rows.iter().any(|r| r.kind == "event"
                && r.detail.as_deref() == Some("the reply was all reasoning; asking the model to act on it")),
            "the corrective turn is not in the trace: {rows:?}"
        );
        assert!(
            !ran.shown.iter().any(|e| matches!(e, scout_api::AgentEvent::Notice(n) if n.contains("wrapping up"))),
            "the reader was told the answer was being written up from notes: {:?}",
            ran.shown
        );
    }

    #[tokio::test]
    async fn a_reply_that_was_all_reasoning_is_written_up_instead_of_delivered_as_silence() {
        // Production: MiniMax wrapped a complete reply — Scout asking a
        // traveller which segments they meant — in a single <think> block.
        // `strip_thinking` took all of it, the empty string went out as the
        // answer, and the log held no error to say why the chat had gone
        // quiet. The content was there the whole time.
        //
        // The corrective turn comes first now; this is the case where it
        // too comes back as nothing but reasoning.
        let llm = minimax_correcting(
            streamed_text(&[
                "<think>They gave me Fukuoka to HKG but never the dates. ",
                "Ask which segments they meant.</think>",
            ]),
            "<think>Still weighing which segments they meant.</think>",
            Some("Which segments did you mean? Give me the dates and I'll price them."),
        )
        .await;

        let ran = a_run_against(&llm).await;

        // The run's row says it was cut short and why, and the trace holds
        // the event beside the warning that was logged.
        let (run, rows) = ran.saved();
        assert_eq!(run.outcome.as_deref(), Some("cut_short"));
        assert_eq!(run.detail.as_deref(), Some("that reply came back as reasoning instead of an answer"));
        assert!(run.ended_at.is_some(), "the row was closed");
        assert!(
            rows.iter().any(|r| r.kind == "event" && r.detail.as_deref() == Some("run interrupted; writing up from notes")),
            "the write-up is not in the trace: {rows:?}"
        );
        match ran.outcome.expect("a run with an answer in it must not fail") {
            RunOutcome::Answered { reply, .. } => {
                assert!(reply.contains("Which segments"), "the answer was lost: {reply:?}")
            }
            _ => panic!("a run that produced text must answer"),
        }
        assert!(
            ran.shown.iter().any(|e| matches!(e, scout_api::AgentEvent::Notice(n) if n.contains("wrapping up"))),
            "the reader was not told the answer was being written up: {:?}",
            ran.shown
        );
    }

    #[tokio::test]
    async fn a_run_that_produced_nothing_at_all_is_not_written_up() {
        // The other half of the same decision. No text and no reasoning
        // means no notes, and the wrap-up agent would be handed a blank
        // page and asked to answer from it — billed like any other call,
        // and able only to invent. So the run fails instead, which every
        // channel has a sentence for; an empty answer is what the browser
        // renders as Scout's reply.
        let llm = minimax(streamed_text(&[""]), None).await;

        let ran = a_run_against(&llm).await;

        // A failed run is closed as one, with the failure in its trace —
        // and the event's millisecond `Z` timestamp came back through the
        // store's TIMESTAMP cast in one piece.
        let (run, rows) = ran.saved();
        assert_eq!(run.outcome.as_deref(), Some("failed"));
        assert!(run.detail.as_deref().unwrap_or("").contains("no answer and no notes"), "got: {run:?}");
        let event = rows.iter().find(|r| r.kind == "event").expect("the failure is in the trace");
        assert_eq!(event.status.as_deref(), Some("failed"));
        assert!(event.detail.as_deref().unwrap_or("").contains("no answer and no notes"), "got: {event:?}");
        assert!(event.started_at.starts_with("20") && event.started_at.contains(':'), "got: {:?}", event.started_at);
        let Err(err) = ran.outcome else {
            panic!("an answer of nothing is not an answer");
        };
        assert!(err.to_string().contains("no answer and no notes"), "got: {err}");
        // That no wrap-up was bought is checked by the mount above when the
        // server drops at the end of this test.
    }

    /// The value of one series on a page, or 0 before it has been counted.
    fn counted(metrics: &crate::metrics::Metrics, series: &str) -> u64 {
        let page = metrics.render();
        let start = format!("{series} ");
        page.lines().find_map(|l| l.strip_prefix(start.as_str())).map_or(0, |n| n.parse().unwrap())
    }

    #[tokio::test]
    async fn a_model_that_refuses_the_call_is_one_provider_error_and_one_failed_run() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let llm = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(500).set_body_string("upstream is down"))
            .mount(&llm)
            .await;

        let ran = a_run_against(&llm).await;

        assert!(ran.outcome.is_err());
        assert_eq!(counted(ran.metrics, "scout_provider_errors_total{provider=\"model\",kind=\"error\"}"), 1);
        assert_eq!(counted(ran.metrics, "scout_runs_total{outcome=\"failed\"}"), 1);
        assert_eq!(counted(ran.metrics, "scout_run_duration_seconds_count"), 1);
    }

    #[tokio::test]
    async fn a_run_writes_down_what_its_model_calls_cost() {
        // The stand-in answers with one token in and one out on every
        // call — the streamed run and, here, the wrap-up it asks for after
        // an all-reasoning reply — so the row carries their sum.
        let llm = minimax_correcting(
            streamed_text(&["<think>Still thinking.</think>"]),
            "<think>Still weighing.</think>",
            Some("Lisbon in May is warm."),
        )
        .await;
        let ran = a_run_against(&llm).await;
        assert!(ran.outcome.is_ok(), "{:?}", ran.outcome.as_ref().err());
        let (run, _) = ran.saved();
        assert_eq!((run.input_tokens, run.cached_tokens, run.output_tokens), (Some(3), Some(0), Some(3)), "stream + correction + wrap-up, one token each way");
        let page = ran.metrics.render();
        assert!(page.contains("scout_model_tokens_total{kind=\"input\"} 3\n"), "{page}");
        assert!(page.contains("scout_model_tokens_total{kind=\"output\"} 3\n"), "{page}");
    }

    #[tokio::test]
    async fn every_model_call_asks_for_the_model_the_config_names() {
        let llm = minimax(streamed_text(&["Lisbon in May is warm."]), None).await;
        let ran = a_run_against(&llm).await;
        assert!(ran.outcome.is_ok());
        let bodies: Vec<String> =
            llm.received_requests().await.unwrap().iter().map(|r| String::from_utf8_lossy(&r.body).to_string()).collect();
        assert!(!bodies.is_empty());
        for body in &bodies {
            assert!(body.contains("\"model\":\"the-configured-model\""), "a call asked for another model: {body}");
        }
    }

    #[tokio::test]
    async fn an_answered_run_is_counted_with_its_tools_and_no_provider_error() {
        let llm = minimax(streamed_text(&["Lisbon in May is warm."]), None).await;

        let ran = a_run_against(&llm).await;

        assert!(ran.outcome.is_ok());
        assert_eq!(counted(ran.metrics, "scout_runs_total{outcome=\"answered\"}"), 1);
        assert!(!ran.metrics.render().contains("scout_provider_errors_total{"), "{}", ran.metrics.render());
    }

    #[tokio::test]
    async fn a_run_leaves_a_row_for_each_model_call_it_made() {
        let llm = minimax(streamed_text(&["Lisbon in May is warm."]), None).await;
        let ran = a_run_against(&llm).await;
        ran.outcome.as_ref().expect("the run answered");

        let rows = ran.core.store().model_calls().unwrap();
        let ours: Vec<_> = rows.iter().filter(|r| r.role == "main").collect();
        assert_eq!(ours.len(), 1, "one streamed turn, one row: {rows:?}");
        let (run, _) = ran.saved();
        assert_eq!(ours[0].run_id, Some(run.id), "the row names its run");
        assert_eq!((ours[0].account_id, ours[0].model.as_str(), ours[0].outcome.as_str()), (Some(ran.account_id), "the-configured-model", "ok"));
        assert_eq!((ours[0].input_tokens, ours[0].output_tokens), (1, 1), "the stand-in's usage chunk");
        assert!(ran.metrics.render().contains("scout_model_calls_total{role=\"main\",provider=\"127.0.0.1\",model=\"the-configured-model\",outcome=\"ok\"} 1\n"));
    }

    /// A core whose runs are counted on a set of the test's own, for the
    /// refusals: neither gets as far as the model, so none is mounted.
    fn a_core_counting(dir: &tempfile::TempDir) -> (Core, &'static crate::metrics::Metrics, scout_api::RunContext) {
        let cfg = crate::config::Config::for_test(dir.path().join("run.duckdb").to_str().unwrap());
        let mut core = Core::start(cfg, None).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        core.deps.metrics = metrics;
        let store = core.store();
        let account_id = store.account_for_telegram(4242).unwrap();
        let conversation_id = store.start_conversation(account_id, "direct").unwrap();
        let run = scout_api::RunContext { account_id, conversation_id, reply_to: None, title_source: None };
        (core, metrics, run)
    }

    #[tokio::test]
    async fn a_second_run_in_a_busy_thread_is_counted_as_busy_with_no_length() {
        let dir = tempfile::tempdir().unwrap();
        let (core, metrics, run) = a_core_counting(&dir);
        let _first = begin_run(&core.deps.running, run.conversation_id).unwrap();
        let (events, _seen) = tokio::sync::mpsc::unbounded_channel();

        let outcome = run_agent(&core, events, &run, "and the hotels?").await.unwrap();

        assert!(matches!(outcome, RunOutcome::Busy));
        assert_eq!(counted(metrics, "scout_runs_total{outcome=\"busy\"}"), 1);
        assert_eq!(counted(metrics, "scout_run_duration_seconds_count"), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_never_gets_a_slot_is_counted_as_overloaded_with_no_length() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, metrics, run) = a_core_counting(&dir);
        core.deps.runs = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let (events, _seen) = tokio::sync::mpsc::unbounded_channel();

        let outcome = run_agent(&core, events, &run, "flights to Lisbon").await.unwrap();

        assert!(matches!(outcome, RunOutcome::Overloaded));
        assert_eq!(counted(metrics, "scout_runs_total{outcome=\"overloaded\"}"), 1);
        assert_eq!(counted(metrics, "scout_run_duration_seconds_count"), 0);
    }

    #[test]
    fn the_reasoning_note_is_never_shown_as_something_the_reader_said() {
        assert!(REASONING_ONLY_NOTE.starts_with(crate::text::SYSTEM_NOTE));
        assert_eq!(crate::text::said_by_person(REASONING_ONLY_NOTE), "");
    }

    #[test]
    fn notes_are_whatever_the_model_wrote_down_in_either_channel() {
        // Reasoning arrives on its own channel and text on another, and a
        // write-up can be built from either. Whitespace is not material:
        // `<think>\n</think>` leaves a newline behind and would otherwise
        // buy a wrap-up with nothing in front of it.
        assert!(has_notes("weighing the two fares", ""));
        assert!(has_notes("", "EUR 369.94 on Etihad"));
        assert!(!has_notes("", ""));
        assert!(!has_notes(" \n", "\t"));
    }

    use rig::completion::message::{AssistantContent, ToolResult, ToolResultContent, UserContent};
    use rig::message::ToolCall;
    use rig::one_or_many::OneOrMany;

    fn user_text(s: &str) -> LlmMessage {
        LlmMessage::user(s)
    }

    fn assistant_text(s: &str) -> LlmMessage {
        LlmMessage::assistant(s)
    }

    fn assistant_tool_call(id: &str, name: &str) -> LlmMessage {
        LlmMessage::Assistant {
            id: None,
            content: OneOrMany::one(AssistantContent::ToolCall(ToolCall::new(
                id.to_string(),
                rig::message::ToolFunction {
                    name: name.to_string(),
                    arguments: serde_json::json!({}),
                },
            ))),
        }
    }

    fn tool_result(id: &str) -> LlmMessage {
        LlmMessage::User {
            content: OneOrMany::one(UserContent::ToolResult(ToolResult {
                id: id.to_string(),
                call_id: None,
                content: OneOrMany::one(ToolResultContent::text("result")),
            })),
        }
    }

    #[test]
    fn under_cap_is_untouched() {
        let mut history = vec![user_text("hi"), assistant_text("hello")];
        let original = history.clone();
        trim_history(&mut history, 10);
        assert_eq!(history, original);
    }

    #[test]
    fn at_cap_is_untouched() {
        let mut history = vec![user_text("hi"), assistant_text("hello")];
        let original = history.clone();
        trim_history(&mut history, 2);
        assert_eq!(history, original);
    }

    #[test]
    fn over_cap_trims_to_cap_and_starts_on_plain_user_text() {
        // Clean exchanges only, so the cap boundary itself lands on a user
        // text message - no further trimming needed.
        let mut history = vec![
            user_text("q1"),
            assistant_text("a1"),
            user_text("q2"),
            assistant_text("a2"),
            user_text("q3"),
            assistant_text("a3"),
        ];
        trim_history(&mut history, 4);
        assert!(history.len() <= 4);
        assert!(is_plain_user_text(&history[0]), "got: {:?}", history[0]);
        assert_eq!(history.last(), Some(&assistant_text("a3")));
    }

    #[test]
    fn drain_landing_on_tool_result_trims_forward_to_next_user_text() {
        // Cap of 4 lands the drain boundary right on the tool-result message
        // (index 2), which must not be kept as the new head.
        let mut history = vec![
            user_text("q1"),                        // 0 - dropped by cap
            assistant_tool_call("call-1", "search"), // 1 - dropped by cap
            tool_result("call-1"),                   // 2 - would be new head; orphaned, must drop
            assistant_text("a1"),                    // 3 - also orphaned (no leading user turn)
            user_text("q2"),                         // 4 - first safe head
            assistant_text("a2"),                    // 5
        ];
        trim_history(&mut history, 4);
        assert_eq!(history, vec![user_text("q2"), assistant_text("a2")]);
        assert!(is_plain_user_text(&history[0]));
    }

    #[test]
    fn the_turn_limit_is_recognised_however_rig_wraps_it() {
        // Exactly what production logged when a user was left hanging.
        assert!(is_max_turns(&"PromptError: MaxTurnsError: reached max turns limit: 12"));
        assert!(is_max_turns(&"reached max turns limit: 16"));
        assert!(!is_max_turns(&"kagi api error (status 401): bad key"));
        assert!(!is_max_turns(&"perplexity request failed: timed out"));
    }

    #[test]
    fn a_run_with_no_desk_writes_up_from_its_own_notes_as_before() {
        assert_eq!(wrap_up_notes("weighing", "EUR 369.94", &[]), "weighing\n\nEUR 369.94");
    }

    #[test]
    fn a_desks_report_reaches_the_wrap_up_ahead_of_the_models_own_notes() {
        // The run was cut short after ask_flights answered: the fares are
        // a tool's result, in neither the reasoning nor the text.
        let report = "What ask_flights reported:\nSearched AMS to LIS.\nIts findings: EUR 212.40 on TAP".to_string();
        let notes = wrap_up_notes("about to write the answer", "", std::slice::from_ref(&report));
        assert!(notes.starts_with(&report), "got: {notes}");
        assert!(notes.ends_with("Your own notes:\nabout to write the answer\n\n"), "got: {notes}");
    }

    #[test]
    fn the_newest_report_is_kept_whole_before_an_older_one_gets_room() {
        let older = format!("older {}", "o".repeat(REPORT_CONTEXT));
        let newer = format!("newer {}", "n".repeat(REPORT_CONTEXT - 106));
        let notes = wrap_up_notes("", "", &[older, newer.clone()]);
        let desk = notes.split("\n\nYour own notes:").next().unwrap();
        assert_eq!(desk.chars().count(), REPORT_CONTEXT + 1, "the room, and the line between the two");
        assert!(desk.ends_with(&newer), "the newest whole, and last as it was made last");
        assert!(desk.starts_with("older ooo"), "the older one cut at its end");
        // And one report longer than the room keeps its head.
        let long = format!("summary and rules {}", "f".repeat(REPORT_CONTEXT));
        let notes = wrap_up_notes("", "", &[long]);
        assert!(notes.starts_with("summary and rules fff"));
        assert_eq!(notes.split("\n\nYour own notes:").next().unwrap().chars().count(), REPORT_CONTEXT);
    }

    #[test]
    fn wrap_up_notes_keep_the_newest_findings() {
        let notes = format!("{}\nconfirmed: 44.99 EUR for 9 kg", "old chatter ".repeat(500));
        let kept = tail_chars(&notes, 60);
        assert_eq!(kept.chars().count(), 60);
        assert!(kept.ends_with("confirmed: 44.99 EUR for 9 kg"), "got: {kept}");
        // shorter than the cap: untouched
        assert_eq!(tail_chars("short", 60), "short");
    }

    #[test]
    fn no_safe_head_after_drain_falls_back_to_the_text_of_the_conversation() {
        // Not empty: an answer with nothing to anchor it is still worth
        // keeping, and dropping it is how a reply becomes "I don't have a
        // recent search in our conversation".
        let mut history = vec![
            assistant_tool_call("call-1", "search"),
            tool_result("call-1"),
            assistant_text("final answer"),
        ];
        trim_history(&mut history, 1);
        assert_eq!(history.len(), 1);
        assert!(matches!(&history[0], LlmMessage::Assistant { .. }));
    }

    #[test]
    fn one_turn_of_heavy_tool_use_does_not_erase_the_conversation() {
        // Measured in production: a four-leg trip search ran twelve searches
        // in one turn. Twenty-five messages of tool traffic pushed the
        // user's own message out of the capped window, no plain user text
        // was left to start from, and the whole history was cleared. The
        // next reply was "I don't have a recent flight search in our
        // conversation" — with the search still on screen above it.
        let mut history = vec![
            user_text("flights to Japan via Hong Kong"),
            assistant_text("let me look"),
            user_text("around 15 September"),
        ];
        for i in 0..12 {
            history.push(assistant_tool_call(&format!("call-{i}"), "search_flights"));
            history.push(tool_result(&format!("call-{i}")));
        }
        history.push(assistant_text("AMS to HKG on Etihad, EUR 369.94"));

        trim_history(&mut history, HISTORY_CAP);

        assert!(!history.is_empty(), "a turn must not be able to erase the conversation");
        assert!(
            is_plain_user_text(&history[0]),
            "whatever survives still has to start somewhere a provider accepts"
        );
        // The substance survives even though the tool traffic does not.
        let text = format!("{history:?}");
        assert!(text.contains("Hong Kong"), "the question is still there: {text}");
        assert!(text.contains("369.94"), "and so is the answer: {text}");
        assert!(!text.contains("ToolCall"), "but the tool calls are gone");
        assert!(!text.contains("ToolResult"), "and so are their results");
    }

    #[test]
    fn a_conversation_admits_one_run_and_frees_itself_when_it_ends() {
        // Two runs on one thread both load the history and both write it
        // back wholesale, so the second erases the first's exchange. A
        // laptop and a phone on the shared `direct` thread make that
        // ordinary rather than rare.
        let running = std::sync::Arc::new(dashmap::DashSet::new());
        let first = begin_run(&running, 7).expect("the first run should start");
        assert!(begin_run(&running, 7).is_none(), "a second run got in");
        // A different thread is unaffected.
        assert!(begin_run(&running, 8).is_some());

        drop(first);
        assert!(
            begin_run(&running, 7).is_some(),
            "the conversation stayed locked after its run ended"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_pulse_ages_until_something_touches_it() {
        let pulse = Pulse::default();
        tokio::time::advance(std::time::Duration::from_secs(100)).await;
        assert!(pulse.since() >= std::time::Duration::from_secs(100));
        pulse.touch();
        assert!(pulse.since() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn the_stall_guard_reads_the_pulse_not_the_stream_alone() {
        // A specialist's nested run is silent on the outer stream for its
        // whole length; only the pulse knows it is alive.
        let src = include_str!("run.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        assert!(src.contains("timeout(STALL_CHECK, stream.next())"), "the stream is polled in short checks");
        assert!(src.contains("observer.pulse.since() < STREAM_STALL"), "and a stall is judged by the pulse");
    }

    #[test]
    fn every_warning_about_the_run_is_also_a_trace_event() {
        // The log on the node and the trace under the answer must tell the
        // same story; a warning with no event is a failure the admin
        // cannot see from the browser.
        let src = include_str!("run.rs");
        let body = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        for wording in [
            "run interrupted; writing up from notes",
            "the reply was all reasoning; asking the model to act on it",
            "the model wrote a tool call as text; asking it to answer",
            "dead links in reply; asking the agent to correct it",
            "dead links survived the correction; stripping",
        ] {
            let at = body.find(wording).unwrap_or_else(|| panic!("{wording:?} is no longer logged"));
            let after = &body[at..];
            let end = after.len().min(after.find('\n').unwrap_or(after.len()) + 400);
            let end = (end..=after.len()).find(|&n| after.is_char_boundary(n)).unwrap_or(after.len());
            assert!(after[..end].contains("observer.event("), "{wording:?} is logged but not traced");
        }
        assert!(body.contains(r#"finish_run(&core.deps.store, &observer, "failed""#), "a failed run closes its row");
    }

    #[test]
    fn the_run_is_opened_before_the_agent_and_traces_are_saved_after_the_messages() {
        let src = include_str!("run.rs");
        let body = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let open = body.find("open_run(").expect("the run must be opened");
        let build = body.find("build_agent(").expect("the agent build must exist");
        let append = body.find("append_history(").expect("messages are appended");
        let save = body.rfind("finish_run(").expect("traces are saved");
        assert!(open < build, "the run id must exist before the observer is built");
        assert!(append < save, "traces are saved after the messages that point at the run");
    }

    #[test]
    fn a_tools_clock_starts_at_the_models_call() {
        // rig surfaces a tool's start together with its result, after the
        // tool returned; a clock started there reads zero for every tool.
        let src = include_str!("run.rs");
        let body = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let called = body.find("observer.tool_called(&internal_call_id)").expect("the clock starts at the model's call");
        let started = body.find("observer.tool_started(").expect("the start is recorded");
        assert!(called < started, "the call arm comes before the start arm, as the items do");
    }

    #[test]
    fn a_closed_run_is_counted_with_how_it_ended_and_how_long_it_took() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (store, _dir) = crate::store::tests::test_store();
        let me = store.account_for_telegram(1).unwrap();
        let conv = store.start_conversation(me, "direct").unwrap();
        let run_id = store.open_run(me, conv).unwrap();
        let (events, _seen) = tokio::sync::mpsc::unbounded_channel();
        let mut observer = crate::observer::Observer::new(events, run_id);
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        observer.metrics = metrics;

        rt.block_on(finish_run(&store, &observer, "cut_short", Some("this took too long")));

        let page = metrics.render();
        assert!(page.contains("scout_runs_total{outcome=\"cut_short\"} 1\n"), "{page}");
        assert!(page.contains("scout_run_duration_seconds_count 1\n"), "{page}");
    }

    #[test]
    fn once_a_run_has_a_row_there_is_no_way_out_that_leaves_it_open() {
        // A `?` between opening the run and the inner call would return
        // past the one place that closes the row. The two repair turns and
        // the history load all end in one, so the body lives in `run_with`
        // and the outer function has exactly one exit for its errors.
        let src = include_str!("run.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let outer = &src[src.find("pub async fn run_agent").expect("the run must exist")..];
        let outer = &outer[..outer.find("\nasync fn run_with(").expect("the body must be its own function")];
        let after_open = &outer[outer.find("Observer::new(").expect("the observer is built in the outer function")..];
        assert_eq!(after_open.matches("run_with(").count(), 1, "the body is called exactly once");
        // Code only: a question asked in a comment is not an early return.
        let code: Vec<&str> = after_open.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
        let code = code.join("\n");
        assert!(!code.contains('?'), "a `?` after the run is opened skips closing it: {code}");
        assert!(
            after_open.contains(r#"finish_run(&core.deps.store, &observer, "failed""#),
            "the outer function is where a failed run is closed"
        );
        let inner = &src[src.find("\nasync fn run_with(").unwrap()..];
        assert_eq!(
            inner.matches(r#""failed""#).count(),
            0,
            "the body must not close failed runs itself; that is the caller's one job"
        );
    }
}
