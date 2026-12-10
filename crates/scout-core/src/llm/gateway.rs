//! The model an agent is built on.

use super::answers::Answered;
use super::backend::{Chunks, Final};
use super::chooser::{self, Chooser};
use super::record::{now_text, OpenCall};
use super::route::{Hop, Role, Routes};
use super::{failure, Limits};
use crate::store::{ModelCallRow, ModelChoiceRow, Store};
use futures::StreamExt;
use rig::completion::message::AssistantContent;
use rig::completion::{CompletionError, CompletionModel, CompletionRequest, CompletionResponse, Usage};
use rig::streaming::{RawStreamingChoice, StreamingCompletionResponse};
use rig::OneOrMany;
use std::sync::Arc;
use url::Url;

/// The process's routes to its models, which of them are failing, and
/// where their calls are written.
pub struct Gateway {
    pub(super) routes: Routes,
    pub(super) limits: Limits,
    pub(super) store: Option<Store>,
    pub(super) breaker: super::breaker::Breaker,
    /// Who is asked which tier a run goes to; nobody, unless a file says.
    pub(super) chooser: Option<Arc<Chooser>>,
}

/// Who a call is for, and where it is counted.
#[derive(Clone)]
pub struct Ctx {
    pub metrics: &'static crate::metrics::Metrics,
    pub run_id: Option<i64>,
    pub account_id: Option<i64>,
    /// The run's trace, told when a call changes target.
    pub(crate) observer: Option<Arc<crate::observer::Observer>>,
}

impl Ctx {
    /// A call that belongs to no run.
    pub fn bare(metrics: &'static crate::metrics::Metrics) -> Self {
        Self { metrics, run_id: None, account_id: None, observer: None }
    }

    /// A call made for a run.
    pub(crate) fn of_run(metrics: &'static crate::metrics::Metrics, account_id: i64, observer: &Arc<crate::observer::Observer>) -> Self {
        Self { metrics, run_id: Some(observer.run_id), account_id: Some(account_id), observer: Some(observer.clone()) }
    }
}

impl Gateway {
    pub fn new(routes: Routes, limits: Limits, store: Option<Store>) -> Arc<Self> {
        Self::build(routes, limits, store, None)
    }

    pub(super) fn build(routes: Routes, limits: Limits, store: Option<Store>, chooser: Option<Arc<Chooser>>) -> Arc<Self> {
        let breaker = super::breaker::Breaker::new(limits.breaker_after, limits.breaker_open, limits.breaker_max, Box::new(std::time::Instant::now));
        Arc::new(Self { routes, limits, store, breaker, chooser })
    }

    /// Who the pages `fetch_page` reads in one run are put to, where the
    /// routes file asks for that. The run's trace does not go with it: a
    /// run's event channel closes when the run ends, and an answer that
    /// comes after must not hold it open.
    pub(crate) fn page_judge(self: &Arc<Self>, mut ctx: Ctx) -> Option<PageJudge> {
        let chooser = self.chooser.clone().filter(|chooser| chooser.pages)?;
        ctx.observer = None;
        Some(PageJudge { chooser, store: self.store.clone(), ctx })
    }

    /// The gateway a routes file describes, its chooser included.
    pub fn from_layout(layout: &super::Layout, store: Option<Store>) -> anyhow::Result<Arc<Self>> {
        let chooser = layout.chooser.as_ref().map(Chooser::new);
        Ok(Self::build(Routes::from_layout(layout)?, layout.limits, store, chooser))
    }

    /// The model `role` is built on, for the length of one agent: what it
    /// sticks to, it sticks to until the agent is dropped.
    pub fn model(self: &Arc<Self>, role: Role, ctx: Ctx) -> GatewayModel {
        GatewayModel {
            gateway: self.clone(),
            role,
            ctx,
            deadline: None,
            stuck: Arc::new(std::sync::Mutex::new(None)),
            moved: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chosen: Arc::new(tokio::sync::Mutex::new(None)),
            answered: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// One target for every role and nowhere to write: a test's gateway.
    #[cfg(test)]
    pub fn for_tests(base_url: &str, model: &str) -> Arc<Self> {
        Self::new(Routes::single(base_url, "sk", model).unwrap(), Limits::for_tests(), None)
    }
}

/// rig's model, as Scout's agents see it: a role's targets behind one type.
/// The name a judged page's rows and counts go by, where a run's go by
/// its role.
pub(crate) const PAGE_ROLE: &str = "fetch_page";

/// Puts a page `fetch_page` read to the chooser, in shadow: the question
/// goes behind the request's back and its answer is written down, next to
/// what `fetch_page`'s own rules took the page for. Nothing waits for it
/// and nothing is done with it.
#[derive(Clone)]
pub(crate) struct PageJudge {
    chooser: Arc<Chooser>,
    store: Option<Store>,
    ctx: Ctx,
}

impl PageJudge {
    /// `rules` is what the rules took the page for — one of
    /// `chooser::PAGE_KINDS` — and `host` is where it was read, which is
    /// logged here and sent nowhere.
    pub(crate) fn note(&self, rules: &'static str, at: &Url, text: &str) {
        let (this, at, text) = (self.clone(), at.clone(), text.to_string());
        tokio::spawn(async move {
            let asked = this.chooser.ask_page(&text).await;
            let said = asked.tier.as_deref().unwrap_or("none");
            let reason = asked.reason.unwrap_or("shadow");
            this.ctx.metrics.model_choice(PAGE_ROLE, said, reason);
            tracing::info!(host = at.host_str().unwrap_or(""), url = %at, rules, said, confidence = asked.confidence, outcome = reason, chars = text.chars().count(), "a page was put to the chooser");
            let Some(store) = this.store.clone() else { return };
            let row = ModelChoiceRow {
                run_id: this.ctx.run_id,
                account_id: this.ctx.account_id,
                asked_at: now_text(),
                role: PAGE_ROLE.to_string(),
                mode: "shadow".to_string(),
                default_tier: rules.to_string(),
                tier: asked.tier.clone(),
                confidence: asked.confidence,
                scores: asked.scores.clone(),
                used: false,
                reason: Some(reason.to_string()),
                took_ms: asked.took.as_millis().min(i64::MAX as u128) as i64,
                input_tokens: i64::try_from(asked.input_tokens).unwrap_or(i64::MAX),
                cost_usd: asked.cost_usd,
                url: Some(at.to_string()),
            };
            if let Err(e) = crate::core::blocking(move || store.record_model_choice(&row)).await {
                tracing::warn!(error = %e, "could not record what a page was taken for");
            }
        });
    }
}

#[derive(Clone)]
pub struct GatewayModel {
    gateway: Arc<Gateway>,
    role: Role,
    ctx: Ctx,
    /// When the caller stops waiting. No try is started past it.
    deadline: Option<std::time::Instant>,
    /// The target that last answered. Shared by every clone rig makes of
    /// this model, so a run's turns keep to one target and its cache.
    stuck: Arc<std::sync::Mutex<Option<String>>>,
    /// Whether this run has changed target since it began. From then on
    /// its history holds another target's reasoning, on every turn.
    moved: Arc<std::sync::atomic::AtomicBool>,
    /// The tier this run was chosen, once it has been asked for, shared
    /// by every clone: the inner `None` is "the role's own".
    chosen: Arc<tokio::sync::Mutex<Option<Option<String>>>>,
    /// Who gave this model's last whole answer, shared by every clone:
    /// what `side_call_with` writes beside an answer it keeps.
    answered: Arc<std::sync::Mutex<Option<Answered>>>,
}

impl GatewayModel {
    fn open(&self, hop: &Hop, position: usize) -> OpenCall {
        OpenCall::new(
            self.gateway.store.clone(),
            self.ctx.metrics,
            ModelCallRow {
                run_id: self.ctx.run_id,
                account_id: self.ctx.account_id,
                started_at: now_text(),
                role: self.role.as_str().to_string(),
                tier: hop.tier.clone(),
                picked: hop.picked.to_string(),
                provider: hop.target.provider.clone(),
                model: hop.target.model.clone(),
                api: "chat".to_string(),
                hop: position as i64,
                outcome: String::new(),
                error_kind: None,
                tries: 0,
                first_byte_ms: None,
                total_ms: 0,
                input_tokens: 0,
                cached_tokens: 0,
                output_tokens: 0,
                reasoning_tokens: 0,
                tokens_saved: 0,
                cost_usd: 0.0,
            },
            hop.target.price,
        )
    }

    /// The same model, giving up at `deadline`.
    pub fn until(mut self, deadline: std::time::Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    fn stuck_to(&self) -> Option<String> {
        self.stuck.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Who gave this model's last whole answer, and what it cost.
    pub(crate) fn answered(&self) -> Option<Answered> {
        self.answered.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The tier this run goes to, when a chooser said so. Asked on the
    /// run's first call, with that call's request, and kept: a run is one
    /// question, and its later turns stay where the first went.
    ///
    /// The flight desk's agent lives as long as the main run and is called
    /// more than once in it. A request of its with no answer in it yet
    /// begins another call of the desk, which is another question — and
    /// nothing the last call stuck to holds for it.
    async fn tier(&self, request: &CompletionRequest) -> Option<String> {
        self.gateway.chooser.as_ref()?;
        let mut chosen = self.chosen.lock().await;
        let again = chosen.is_some() && self.role == Role::Flight && begins(request) && !self.gateway.routes.choices(self.role).is_empty();
        if again {
            *self.stuck.lock().unwrap_or_else(|e| e.into_inner()) = None;
            self.moved.store(false, std::sync::atomic::Ordering::Relaxed);
        }
        if chosen.is_none() || again {
            let tier = self.choose(request).await;
            if tier.is_some() {
                // The thread's history may hold the reasoning of whichever
                // target an earlier run was chosen; it is not this one's.
                self.moved.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            *chosen = Some(tier);
        }
        chosen.clone().flatten()
    }

    async fn choose(&self, request: &CompletionRequest) -> Option<String> {
        let chooser = self.gateway.chooser.clone()?;
        let options = self.gateway.routes.choices(self.role);
        if options.is_empty() {
            return None;
        }
        let state = chooser::state_of(self.role, request);
        if chooser.live {
            let asked = chooser.ask(self.role, &options, state).await;
            return self.chose(&asked, true);
        }
        // Shadow: the question is put and its answer written down, and
        // nothing waits for either. The task takes no part of the run's
        // trace with it: a run's event channel closes when the run ends,
        // and nothing may hold it open past that.
        let mut this = self.clone();
        this.ctx.observer = None;
        tokio::spawn(async move {
            let asked = chooser.ask(this.role, &options, state).await;
            this.chose(&asked, false);
        });
        None
    }

    /// Writes down what the chooser said, and returns the tier to use
    /// when it is to be used. The row is written behind the run's back:
    /// the database may be busy, and the answer must not wait for it.
    fn chose(&self, asked: &chooser::Asked, live: bool) -> Option<String> {
        let used = live && asked.reason.is_none();
        let reason = asked.reason.or((!live).then_some("shadow"));
        self.ctx.metrics.model_choice(self.role.as_str(), asked.tier.as_deref().unwrap_or("none"), if used { "used" } else { reason.unwrap_or("shadow") });
        if let Some(store) = self.gateway.store.clone() {
            let row = ModelChoiceRow {
                run_id: self.ctx.run_id,
                account_id: self.ctx.account_id,
                asked_at: now_text(),
                role: self.role.as_str().to_string(),
                mode: if live { "on" } else { "shadow" }.to_string(),
                default_tier: self.gateway.routes.default_tier(self.role).to_string(),
                tier: asked.tier.clone(),
                confidence: asked.confidence,
                scores: asked.scores.clone(),
                used,
                reason: reason.map(str::to_string),
                took_ms: asked.took.as_millis().min(i64::MAX as u128) as i64,
                input_tokens: i64::try_from(asked.input_tokens).unwrap_or(i64::MAX),
                cost_usd: asked.cost_usd,
                url: None,
            };
            tokio::spawn(async move {
                if let Err(e) = crate::core::blocking(move || store.record_model_choice(&row)).await {
                    tracing::warn!(error = %e, "could not record a model choice");
                }
            });
        }
        if !used {
            return None;
        }
        if let (Some(observer), Some(tier)) = (&self.ctx.observer, &asked.tier) {
            observer.event(&format!("model tier {tier} chosen ({:.2})", asked.confidence.unwrap_or(0.0)), false);
        }
        asked.tier.clone()
    }

    /// The role's targets in the order to try them — under `tier` when
    /// one was chosen — with the one this run is stuck to first.
    fn order(&self, tier: Option<&str>) -> Vec<Hop> {
        let routes = &self.gateway.routes;
        let mut hops = tier.and_then(|tier| routes.of_tier(self.role, tier)).unwrap_or_else(|| routes.of(self.role)).to_vec();
        if let Some(name) = self.stuck_to() {
            if let Some(at) = hops.iter().position(|hop| hop.target.name == name) {
                let hop = hops.remove(at);
                hops.insert(0, hop);
            }
        }
        hops
    }

    /// The targets this call may go to, each with its place in the order:
    /// those whose breaker is not shut. When every one is shut the
    /// whole order is tried anyway — a breaker passes a failing target over
    /// for another, never for nothing, and with one target configured
    /// there is no other.
    fn to_try(&self, tier: Option<&str>) -> Vec<(usize, Hop)> {
        let hops = self.order(tier);
        let open: Vec<(usize, Hop)> =
            hops.iter().cloned().enumerate().filter(|(_, hop)| !self.gateway.breaker.is_shut(&hop.target.name)).collect();
        if open.is_empty() {
            hops.into_iter().enumerate().collect()
        } else {
            open
        }
    }

    /// At most `most`, and no more than the caller has left. `None` once
    /// the caller has stopped waiting.
    fn limit(&self, most: std::time::Duration) -> Option<std::time::Duration> {
        match self.deadline {
            None => Some(most),
            Some(deadline) => {
                let left = deadline.checked_duration_since(std::time::Instant::now()).filter(|left| !left.is_zero())?;
                Some(most.min(left))
            }
        }
    }

    /// Waits before the retry numbered `attempt`, if there is time to.
    async fn pause(&self, attempt: usize) -> bool {
        let wait = crate::retry::wait_before(attempt, None);
        if self.limit(wait) != Some(wait) {
            return false;
        }
        tokio::time::sleep(wait).await;
        self.ctx.metrics.provider_retry("model");
        true
    }

    /// A try on `hop` is about to start: its breaker is told, in case
    /// this is its probe, and the run's stall guard is told the run is
    /// alive — a call working through its targets says nothing to the
    /// reader for as long as that takes.
    fn starting(&self, hop: &Hop) {
        self.gateway.breaker.probe(&hop.target.name);
        if let Some(observer) = &self.ctx.observer {
            observer.pulse.touch();
        }
    }

    /// The request as `hop` should see it. Reasoning is a target's own:
    /// once a run has changed target, or is about to, the reasoning in its
    /// history is left out — on this turn and on every one after it.
    fn request_for(&self, hop: &Hop, request: &CompletionRequest) -> CompletionRequest {
        let elsewhere = self.stuck_to().is_some_and(|name| name != hop.target.name);
        if elsewhere || self.moved.load(std::sync::atomic::Ordering::Relaxed) {
            without_reasoning(request.clone())
        } else {
            request.clone()
        }
    }

    /// `hop` failed with `fault`: the breaker, the gauge and the log.
    fn mark(&self, hop: &Hop, fault: failure::Fault) {
        let name = &hop.target.name;
        if fault.opens {
            tracing::error!(target_name = %name, kind = fault.kind, "a model target refused the call outright: its key, its credit or the model's name");
        }
        let opened = if fault.opens {
            self.gateway.breaker.open(name)
        } else if fault.counts {
            self.gateway.breaker.failed(name)
        } else {
            false
        };
        if opened {
            tracing::warn!(target_name = %name, "a model target is failing and will be skipped for a while");
            self.ctx.metrics.model_breaker(&hop.target.provider, &hop.target.model, true);
        }
    }

    /// `hop` answered, or began to: the run sticks to it, and — when
    /// another target failed first — the failover is counted and traced.
    fn stick(&self, hop: &Hop, failed_first: Option<&str>) {
        let before = self.stuck.lock().unwrap_or_else(|e| e.into_inner()).replace(hop.target.name.clone());
        if before.is_some_and(|name| name != hop.target.name) {
            self.moved.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(from) = failed_first {
            self.ctx.metrics.model_failover(self.role.as_str(), from, &hop.target.name);
            tracing::warn!(role = self.role.as_str(), from, to = %hop.target.name, "a model call failed over");
            if let Some(observer) = &self.ctx.observer {
                observer.event(&format!("model {from} failed; answered by {}", hop.target.name), false);
            }
        }
    }

    /// `hop` answered in full: its failures are forgotten. Not at a
    /// stream's first chunk — a target whose streams begin and then break
    /// would clear its own count every time, and never be passed over.
    fn healthy(&self, hop: &Hop) {
        if self.gateway.breaker.succeeded(&hop.target.name) {
            self.ctx.metrics.model_breaker(&hop.target.provider, &hop.target.model, false);
        }
    }

    /// The caller stopped waiting before `hop` could be tried again.
    fn out_of_time(&self, hop: &Hop) -> CompletionError {
        CompletionError::ProviderError(format!("no time was left to ask {} again", hop.target.name))
    }

    fn exhausted(&self, last: Option<CompletionError>) -> CompletionError {
        tracing::error!(role = self.role.as_str(), "every model target for this role failed or is shut");
        last.unwrap_or_else(|| CompletionError::ProviderError(format!("no model target is available for {}", self.role.as_str())))
    }
}

/// Whether a request begins a conversation: nothing in it has been
/// answered yet.
fn begins(request: &CompletionRequest) -> bool {
    !request.chat_history.iter().any(|message| matches!(message, rig::completion::message::Message::Assistant { .. }))
}

/// Whether an answer said nothing once its thinking is taken out, and
/// called no tool: the pattern `text.rs` describes.
fn said_nothing(choice: &OneOrMany<AssistantContent>) -> bool {
    let mut text = String::new();
    for part in choice.iter() {
        match part {
            AssistantContent::Text(t) => text.push_str(&t.text),
            AssistantContent::ToolCall(_) => return false,
            _ => {}
        }
    }
    crate::text::strip_thinking(&text).trim().is_empty()
}

/// A request with the reasoning blocks taken out of its history. An
/// assistant turn that was nothing but reasoning goes with them.
fn without_reasoning(mut request: CompletionRequest) -> CompletionRequest {
    use rig::completion::message::Message;
    let kept: Vec<Message> = request
        .chat_history
        .clone() // `many` below can refuse, and the request must then be whole
        .into_iter()
        .filter_map(|message| match message {
            Message::Assistant { id, content } => {
                let rest: Vec<AssistantContent> = content.into_iter().filter(|part| !matches!(part, AssistantContent::Reasoning(_))).collect();
                OneOrMany::many(rest).ok().map(|content| Message::Assistant { id, content })
            }
            other => Some(other),
        })
        .collect();
    if let Ok(history) = OneOrMany::many(kept) {
        request.chat_history = history;
    }
    request
}

/// The first chunk of a target's stream, and the rest of it. Until this
/// returns, nothing has been handed on, and the call may still move.
async fn first_chunk(hop: &Hop, request: CompletionRequest) -> Result<(RawStreamingChoice<Final>, Chunks), CompletionError> {
    let mut chunks = hop.target.backend.stream(request).await?;
    match chunks.next().await {
        Some(Ok(first)) => Ok((first, chunks)),
        Some(Err(e)) => Err(e),
        None => Err(CompletionError::ResponseError("the stream ended before it said anything".to_string())),
    }
}

/// A stream handed on, with its row closed when it ends: `ok` at its end,
/// `failed` if it errors — and a `timeout`, by `OpenCall`'s drop, if the
/// reader walks away first.
fn recorded(
    first: RawStreamingChoice<Final>,
    rest: Chunks,
    open: OpenCall,
    on_error: impl Fn() + Send + 'static,
    on_end: impl Fn() + Send + 'static,
) -> Chunks {
    let usage = match &first {
        RawStreamingChoice::FinalResponse(last) => last.usage,
        _ => Usage::new(),
    };
    let head = futures::stream::once(async move { Ok(first) });
    let tail = futures::stream::unfold(Some((rest, open, usage, on_error, on_end)), |state| async move {
        let (mut rest, open, mut usage, on_error, on_end) = state?;
        match rest.next().await {
            Some(Ok(chunk)) => {
                if let RawStreamingChoice::FinalResponse(last) = &chunk {
                    usage = last.usage;
                }
                Some((Ok(chunk), Some((rest, open, usage, on_error, on_end))))
            }
            Some(Err(e)) => {
                on_error();
                open.finish("failed", Some(failure::MID_STREAM.kind), usage).await;
                Some((Err(e), None))
            }
            None => {
                on_end();
                open.finish("ok", None, usage).await;
                None
            }
        }
    });
    Box::pin(head.chain(tail))
}

impl CompletionModel for GatewayModel {
    type Response = Final;
    type StreamingResponse = Final;
    /// Nothing can be one: a `GatewayModel` comes from `Gateway::model`,
    /// which knows the role.
    type Client = std::convert::Infallible;

    fn make(client: &Self::Client, _model: impl Into<String>) -> Self {
        match *client {}
    }

    async fn completion(&self, request: CompletionRequest) -> Result<CompletionResponse<Final>, CompletionError> {
        let tier = self.tier(&request).await;
        let mut last = None;
        let mut failed_first: Option<String> = None;
        let mut thought_only: Option<CompletionResponse<Final>> = None;
        'hops: for (position, hop) in &self.to_try(tier.as_deref()) {
            if self.limit(self.gateway.limits.answer).is_none() {
                break;
            }
            let request = self.request_for(hop, &request);
            let mut open = self.open(hop, *position);
            let mut attempt = 0;
            let fault = loop {
                // Asked again before each try: a retry starts later than
                // the first, and the caller has less time left for it.
                let Some(limit) = self.limit(self.gateway.limits.answer) else {
                    open.finish("timeout", None, Usage::new()).await;
                    last = Some(self.out_of_time(hop));
                    break 'hops;
                };
                self.starting(hop);
                open.tried();
                match tokio::time::timeout(limit, hop.target.backend.completion(request.clone())).await {
                    Ok(Ok(answer)) => {
                        if self.role.is_side() && said_nothing(&answer.choice) {
                            open.finish("empty", None, answer.usage).await;
                            if thought_only.is_some() {
                                return Ok(answer);
                            }
                            thought_only = Some(answer);
                            break None;
                        }
                        self.healthy(hop);
                        self.stick(hop, failed_first.as_deref());
                        *self.answered.lock().unwrap_or_else(|e| e.into_inner()) = Some(Answered {
                            provider: hop.target.provider.clone(),
                            model: hop.target.model.clone(),
                            tokens: answer.usage.input_tokens.saturating_add(answer.usage.output_tokens),
                        });
                        open.finish("ok", None, answer.usage).await;
                        return Ok(answer);
                    }
                    Ok(Err(e)) => {
                        let fault = failure::of(&e);
                        if fault.retry && attempt < self.gateway.limits.retries && self.pause(attempt).await {
                            attempt += 1;
                            continue;
                        }
                        open.finish("failed", Some(fault.kind), Usage::new()).await;
                        last = Some(e);
                        break Some(fault);
                    }
                    Err(_) => {
                        open.finish("timeout", Some(failure::LATE.kind), Usage::new()).await;
                        last = Some(CompletionError::ProviderError(format!("{} did not answer in time", hop.target.name)));
                        break Some(failure::LATE);
                    }
                }
            };
            if let Some(fault) = fault {
                self.mark(hop, fault);
                failed_first.get_or_insert_with(|| hop.target.name.clone());
            }
        }
        match thought_only {
            Some(answer) => Ok(answer),
            None => Err(self.exhausted(last)),
        }
    }

    async fn stream(&self, request: CompletionRequest) -> Result<StreamingCompletionResponse<Final>, CompletionError> {
        let tier = self.tier(&request).await;
        let mut last = None;
        let mut failed_first: Option<String> = None;
        'hops: for (position, hop) in &self.to_try(tier.as_deref()) {
            if self.limit(self.gateway.limits.first_byte).is_none() {
                break;
            }
            let request = self.request_for(hop, &request);
            let mut open = self.open(hop, *position);
            let mut attempt = 0;
            let fault = loop {
                let Some(limit) = self.limit(self.gateway.limits.first_byte) else {
                    open.finish("timeout", None, Usage::new()).await;
                    last = Some(self.out_of_time(hop));
                    break 'hops;
                };
                self.starting(hop);
                open.tried();
                match tokio::time::timeout(limit, first_chunk(hop, request.clone())).await {
                    Ok(Ok((first, rest))) => {
                        open.first_byte();
                        self.stick(hop, failed_first.as_deref());
                        // From here the call can no longer move. A stream
                        // that breaks later is one failure against the
                        // target; one that reaches its end clears them.
                        let (this, broke) = (self.clone(), hop.clone());
                        let on_error = move || this.mark(&broke, failure::MID_STREAM);
                        let (this, ended) = (self.clone(), hop.clone());
                        let on_end = move || this.healthy(&ended);
                        return Ok(StreamingCompletionResponse::stream(recorded(first, rest, open, on_error, on_end)));
                    }
                    Ok(Err(e)) => {
                        let fault = failure::before_any_chunk(&e);
                        if fault.retry && attempt < self.gateway.limits.retries && self.pause(attempt).await {
                            attempt += 1;
                            continue;
                        }
                        open.finish("failed", Some(fault.kind), Usage::new()).await;
                        last = Some(e);
                        break fault;
                    }
                    Err(_) => {
                        open.finish("timeout", Some(failure::SLOW.kind), Usage::new()).await;
                        last = Some(CompletionError::ProviderError(format!("{} did not start answering in time", hop.target.name)));
                        break failure::SLOW;
                    }
                }
            };
            self.mark(hop, fault);
            failed_first.get_or_insert_with(|| hop.target.name.clone());
        }
        Err(self.exhausted(last))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::llm::backend::{Backend, Chunks};
    use crate::llm::target::{Can, Price, Target};
    use crate::store::Store;
    use futures::future::BoxFuture;
    use futures::StreamExt;
    use rig::completion::message::AssistantContent;
    use rig::completion::{CompletionError, CompletionModel, CompletionRequest, CompletionResponse, Usage};
    use rig::streaming::RawStreamingChoice;
    use rig::OneOrMany;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;

    /// What a scripted target does on its next try.
    #[derive(Clone, Copy)]
    pub enum Say {
        Text(&'static str),
        /// An HTTP status, before anything is said.
        Fail(u16),
        /// Never answers.
        Hang,
        /// Says this much, then the stream errors.
        DieAfter(&'static str),
    }

    /// A target that follows a script and remembers what it was asked.
    /// Once the script runs out it says "ok" for ever.
    pub struct Scripted {
        turns: Mutex<VecDeque<Say>>,
        pub asked: Mutex<Vec<CompletionRequest>>,
    }

    impl Scripted {
        pub fn new(turns: &[Say]) -> Arc<Self> {
            Arc::new(Self { turns: Mutex::new(turns.iter().cloned().collect()), asked: Mutex::new(Vec::new()) })
        }
        pub fn times_asked(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
        fn next(&self, request: CompletionRequest) -> Say {
            self.asked.lock().unwrap().push(request);
            self.turns.lock().unwrap().pop_front().unwrap_or(Say::Text("ok"))
        }
    }

    pub fn used() -> Usage {
        let mut usage = Usage::new();
        usage.input_tokens = 10;
        usage.cached_input_tokens = 4;
        usage.output_tokens = 2;
        usage
    }

    fn refused(code: u16) -> CompletionError {
        CompletionError::from_http_response(reqwest::StatusCode::from_u16(code).unwrap(), "no")
    }

    impl Backend for Scripted {
        fn completion(&self, request: CompletionRequest) -> BoxFuture<'_, Result<CompletionResponse<Final>, CompletionError>> {
            Box::pin(async move {
                match self.next(request) {
                    Say::Text(text) | Say::DieAfter(text) => Ok(CompletionResponse {
                        choice: OneOrMany::one(AssistantContent::text(text)),
                        usage: used(),
                        raw_response: Final { usage: used() },
                        message_id: None,
                    }),
                    Say::Fail(code) => Err(refused(code)),
                    Say::Hang => futures::future::pending().await,
                }
            })
        }

        fn stream(&self, request: CompletionRequest) -> BoxFuture<'_, Result<Chunks, CompletionError>> {
            Box::pin(async move {
                let chunks: Vec<Result<RawStreamingChoice<Final>, CompletionError>> = match self.next(request) {
                    Say::Text(text) => vec![Ok(RawStreamingChoice::Message(text.to_string())), Ok(RawStreamingChoice::FinalResponse(Final { usage: used() }))],
                    Say::DieAfter(text) => vec![Ok(RawStreamingChoice::Message(text.to_string())), Err(CompletionError::ProviderError("cut".into()))],
                    Say::Fail(code) => return Err(refused(code)),
                    Say::Hang => futures::future::pending().await,
                };
                Ok(Box::pin(futures::stream::iter(chunks)) as Chunks)
            })
        }
    }

    pub fn target(name: &str, backend: Arc<Scripted>) -> Arc<Target> {
        Arc::new(Target {
            name: name.to_string(),
            provider: format!("{name}.example"),
            model: format!("{name}-model"),
            can: vec![Can::Tools, Can::Images],
            price: Price { input: 1.0, cached: 0.5, output: 2.0 },
            backend,
        })
    }

    /// A gateway whose every role is sent to `targets`, in that order.
    pub fn gateway_over(targets: &[Arc<Target>], store: Option<Store>) -> Arc<Gateway> {
        let hops: Vec<Hop> = targets.iter().map(|t| Hop { target: t.clone(), tier: "standard".into(), picked: "default" }).collect();
        let by_role: HashMap<Role, Vec<Hop>> = Role::ALL.into_iter().map(|role| (role, hops.clone())).collect();
        Gateway::new(Routes::new(by_role), Limits::for_tests(), store)
    }

    pub fn request() -> CompletionRequest {
        rig::test_utils::MockCompletionModel::default().completion_request("hi").build()
    }

    pub fn metrics() -> &'static crate::metrics::Metrics {
        Box::leak(Box::default())
    }

    pub fn store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Store::open(dir.path().join("g.duckdb")).unwrap(), dir)
    }

    /// Reads a stream to its end: the text, and the error it ended in.
    pub async fn drained(model: &GatewayModel) -> (String, Option<String>) {
        let mut answer = match model.stream(request()).await {
            Ok(answer) => answer,
            Err(e) => return (String::new(), Some(e.to_string())),
        };
        let (mut text, mut error) = (String::new(), None);
        while let Some(item) = answer.next().await {
            match item {
                Ok(rig::streaming::StreamedAssistantContent::Text(t)) => text.push_str(&t.text),
                Ok(_) => {}
                Err(e) => error = Some(e.to_string()),
            }
        }
        (text, error)
    }

    #[tokio::test]
    async fn a_whole_answer_is_recorded_with_its_target_its_tokens_and_its_cost() {
        let (store, _dir) = store();
        let a = Scripted::new(&[Say::Text("Cheapest beans")]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(store.clone()));
        let ctx = Ctx { metrics: metrics(), run_id: Some(9), account_id: Some(3), observer: None };

        let answer = gateway.model(Role::Main, ctx).completion(request()).await.unwrap();

        assert_eq!(answer.usage, used());
        let rows = store.model_calls().unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(
            (row.role.as_str(), row.tier.as_str(), row.picked.as_str(), row.provider.as_str(), row.model.as_str(), row.api.as_str()),
            ("main", "standard", "default", "a.example", "a-model", "chat"),
        );
        assert_eq!((row.run_id, row.account_id, row.hop, row.tries, row.outcome.as_str()), (Some(9), Some(3), 0, 1, "ok"));
        assert_eq!((row.input_tokens, row.cached_tokens, row.output_tokens), (10, 4, 2));
        // 6 fresh at 1.0, 4 cached at 0.5, 2 out at 2.0, per million.
        assert!((row.cost_usd - 12.0 / 1_000_000.0).abs() < 1e-12, "{}", row.cost_usd);
        assert_eq!(row.first_byte_ms, None, "a whole answer has no first byte to time");
    }

    #[tokio::test]
    async fn a_streamed_answer_is_recorded_when_its_stream_ends() {
        let (store, _dir) = store();
        let gateway = gateway_over(&[target("a", Scripted::new(&[Say::Text("Looking.")]))], Some(store.clone()));

        let (text, error) = drained(&gateway.model(Role::Main, Ctx::bare(metrics()))).await;

        assert_eq!((text.as_str(), error), ("Looking.", None));
        let rows = store.model_calls().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].outcome.as_str(), rows[0].input_tokens, rows[0].output_tokens), ("ok", 10, 2));
        assert!(rows[0].first_byte_ms.is_some());
    }

    #[tokio::test]
    async fn a_refused_call_is_recorded_as_failed_with_its_kind() {
        let (store, _dir) = store();
        let gateway = gateway_over(&[target("a", Scripted::new(&[Say::Fail(400)]))], Some(store.clone()));

        let result = gateway.model(Role::Main, Ctx::bare(metrics())).completion(request()).await;

        assert!(result.is_err());
        let rows = store.model_calls().unwrap();
        assert_eq!((rows[0].outcome.as_str(), rows[0].error_kind.as_deref()), ("failed", Some("bad_request")));
    }

    #[tokio::test]
    async fn a_side_call_answered_with_reasoning_only_is_recorded_as_empty() {
        let (store, _dir) = store();
        let gateway = gateway_over(&[target("a", Scripted::new(&[Say::Text("<think>naming it</think>")]))], Some(store.clone()));

        gateway.model(Role::Title, Ctx::bare(metrics())).completion(request()).await.unwrap();

        assert_eq!(store.model_calls().unwrap()[0].outcome, "empty");
    }

    #[tokio::test]
    async fn a_500_is_tried_again_and_then_the_next_target_answers() {
        let (store, _dir) = store();
        let a = Scripted::new(&[Say::Fail(500), Say::Fail(500), Say::Fail(500)]);
        let b = Scripted::new(&[Say::Text("from b")]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", b.clone())], Some(store.clone()));
        let m = metrics();

        let (text, error) = drained(&gateway.model(Role::Main, Ctx::bare(m))).await;

        assert_eq!((text.as_str(), error), ("from b", None));
        assert_eq!((a.times_asked(), b.times_asked()), (3, 1), "the first try and two more, then b once");
        let rows = store.model_calls().unwrap();
        assert_eq!(rows.len(), 2, "a row per target tried");
        assert_eq!((rows[0].model.as_str(), rows[0].hop, rows[0].tries, rows[0].outcome.as_str(), rows[0].error_kind.as_deref()), ("a-model", 0, 3, "failed", Some("5xx")));
        assert_eq!((rows[1].model.as_str(), rows[1].hop, rows[1].tries, rows[1].outcome.as_str()), ("b-model", 1, 1, "ok"));
        assert!(m.render().contains("scout_model_failovers_total{role=\"main\",from=\"a\",to=\"b\"} 1\n"), "{}", m.render());
    }

    #[tokio::test]
    async fn a_retry_that_works_stays_on_the_same_target() {
        let (store, _dir) = store();
        let a = Scripted::new(&[Say::Fail(429), Say::Text("from a")]);
        let b = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", b.clone())], Some(store.clone()));

        let answer = gateway.model(Role::Main, Ctx::bare(metrics())).completion(request()).await.unwrap();

        assert_eq!(answer.usage, used());
        assert_eq!((a.times_asked(), b.times_asked()), (2, 0));
        let rows = store.model_calls().unwrap();
        assert_eq!((rows.len(), rows[0].tries, rows[0].outcome.as_str()), (1, 2, "ok"), "one row, two tries on it");
    }

    #[tokio::test]
    async fn a_target_that_never_speaks_is_left_for_the_next_inside_the_limit() {
        let (store, _dir) = store();
        let a = Scripted::new(&[Say::Hang]);
        let b = Scripted::new(&[Say::Text("from b")]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", b)], Some(store.clone()));
        let started = std::time::Instant::now();

        let (text, _) = drained(&gateway.model(Role::Main, Ctx::bare(metrics()))).await;

        assert_eq!(text, "from b");
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "the wait is the limit, not the target's");
        let rows = store.model_calls().unwrap();
        assert_eq!((rows[0].outcome.as_str(), rows[0].error_kind.as_deref(), a.times_asked()), ("timeout", Some("first_byte"), 1), "a silent target is not asked twice");
    }

    #[tokio::test]
    async fn a_stream_that_dies_after_it_spoke_is_not_started_again_elsewhere() {
        let (store, _dir) = store();
        let a = Scripted::new(&[Say::DieAfter("Two flights, ")]);
        let b = Scripted::new(&[Say::Text("from b")]);
        let gateway = gateway_over(&[target("a", a), target("b", b.clone())], Some(store.clone()));

        let (text, error) = drained(&gateway.model(Role::Main, Ctx::bare(metrics()))).await;

        assert_eq!(text, "Two flights, ", "what was said stays said");
        assert!(error.is_some(), "and the reader is told it broke");
        assert_eq!(b.times_asked(), 0, "nobody restarts an answer mid-sentence");
        let rows = store.model_calls().unwrap();
        assert_eq!((rows.len(), rows[0].outcome.as_str(), rows[0].error_kind.as_deref()), (1, "failed", Some("stream")));
    }

    #[tokio::test]
    async fn a_run_sticks_to_the_target_that_answered_it() {
        let a = Scripted::new(&[Say::Fail(400)]);
        let b = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", b.clone())], None);
        let model = gateway.model(Role::Main, Ctx::bare(metrics()));

        model.completion(request()).await.unwrap();
        model.clone().completion(request()).await.unwrap();

        assert_eq!((a.times_asked(), b.times_asked()), (1, 2), "the second turn went straight to b, through a clone as rig makes one");
        // Another run starts from the top.
        gateway.model(Role::Main, Ctx::bare(metrics())).completion(request()).await.unwrap();
        assert_eq!(a.times_asked(), 2);
    }

    #[tokio::test]
    async fn a_bad_request_moves_on_and_is_not_held_against_the_target() {
        let a = Scripted::new(&[Say::Fail(400), Say::Fail(400), Say::Fail(400), Say::Fail(400)]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", Scripted::new(&[]))], None);

        for _ in 0..4 {
            gateway.model(Role::Main, Ctx::bare(metrics())).completion(request()).await.unwrap();
        }

        assert_eq!(a.times_asked(), 4, "four bad requests and it is still asked first");
    }

    #[tokio::test]
    async fn three_failures_shut_a_target_and_a_refused_key_shuts_it_at_once() {
        let a = Scripted::new(&[Say::Fail(503); 9]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", Scripted::new(&[]))], None);
        let m = metrics();
        // Each call spends three tries on a and counts one failure.
        for _ in 0..3 {
            gateway.model(Role::Main, Ctx::bare(m)).completion(request()).await.unwrap();
        }
        assert_eq!(a.times_asked(), 9);
        gateway.model(Role::Main, Ctx::bare(m)).completion(request()).await.unwrap();
        assert_eq!(a.times_asked(), 9, "shut: the fourth call does not go near it");
        assert!(m.render().contains("scout_model_breaker_open{provider=\"a.example\",model=\"a-model\"} 1\n"));

        let c = Scripted::new(&[Say::Fail(401)]);
        let gateway = gateway_over(&[target("c", c.clone()), target("d", Scripted::new(&[]))], None);
        gateway.model(Role::Main, Ctx::bare(m)).completion(request()).await.unwrap();
        gateway.model(Role::Main, Ctx::bare(m)).completion(request()).await.unwrap();
        assert_eq!(c.times_asked(), 1, "one refusal was enough");
    }

    #[tokio::test]
    async fn when_every_target_fails_the_last_error_comes_back() {
        let gateway = gateway_over(&[target("a", Scripted::new(&[Say::Fail(400)])), target("b", Scripted::new(&[Say::Fail(401)]))], None);

        let error = gateway.model(Role::Main, Ctx::bare(metrics())).completion(request()).await.unwrap_err();

        assert!(error.to_string().contains("401"), "{error}");
    }

    #[tokio::test]
    async fn a_side_call_that_only_thought_gets_one_more_target_and_no_more() {
        let (store, _dir) = store();
        let a = Scripted::new(&[Say::Text("<think>hm</think>")]);
        let b = Scripted::new(&[Say::Text("<think>hm again</think>")]);
        let c = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a), target("b", b), target("c", c.clone())], Some(store.clone()));

        let answer = gateway.model(Role::Title, Ctx::bare(metrics())).completion(request()).await.unwrap();

        assert!(said_nothing(&answer.choice), "the second empty answer is what the caller gets");
        assert_eq!(c.times_asked(), 0);
        let outcomes: Vec<_> = store.model_calls().unwrap().into_iter().map(|r| r.outcome).collect();
        assert_eq!(outcomes, vec!["empty", "empty"]);
    }

    #[tokio::test]
    async fn a_call_past_its_deadline_starts_no_try() {
        let a = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone())], None);
        let model = gateway.model(Role::Title, Ctx::bare(metrics())).until(std::time::Instant::now());

        assert!(model.completion(request()).await.is_err());
        assert_eq!(a.times_asked(), 0);
    }

    #[tokio::test]
    async fn reasoning_does_not_cross_to_another_target() {
        use rig::completion::message::{Message, Reasoning};
        let a = Scripted::new(&[Say::Text("first"), Say::Fail(400)]);
        let b = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", b.clone())], None);
        let model = gateway.model(Role::Main, Ctx::bare(metrics()));
        model.completion(request()).await.unwrap(); // sticks to a

        let mut second = request();
        second.chat_history = OneOrMany::many(vec![
            Message::user("hi"),
            Message::Assistant {
                id: None,
                content: OneOrMany::many(vec![AssistantContent::Reasoning(Reasoning::new("a's own thinking")), AssistantContent::text("first")]).unwrap(),
            },
            Message::user("and then?"),
        ])
        .unwrap();
        model.completion(second.clone()).await.unwrap(); // a refuses; b answers
        model.completion(second).await.unwrap(); // and b is asked again, the run now its own

        let has_reasoning = |request: &CompletionRequest| {
            request.chat_history.iter().any(|m| matches!(m, Message::Assistant { content, .. } if content.iter().any(|c| matches!(c, AssistantContent::Reasoning(_)))))
        };
        assert!(has_reasoning(&a.asked.lock().unwrap()[1]), "a is handed its own reasoning back");
        let asked_b = b.asked.lock().unwrap();
        let to_b = &asked_b[0];
        assert!(!has_reasoning(to_b), "b is not handed a's");
        assert!(!has_reasoning(&asked_b[1]), "nor on the turn after the move, when a's reasoning is still in the history");
        assert_eq!(to_b.chat_history.iter().count(), 3, "and nothing else is dropped");
    }

    #[tokio::test]
    async fn a_target_with_no_other_to_turn_to_is_asked_though_its_breaker_is_shut() {
        // One target, as on a deployment with no config file. Shut out, it
        // would turn three failures of one kind of call into every call
        // failing for as long as the breaker waits.
        let a = Scripted::new(&[Say::Fail(503); 9]);
        let gateway = gateway_over(&[target("a", a.clone())], None);
        for _ in 0..3 {
            assert!(gateway.model(Role::Page, Ctx::bare(metrics())).completion(request()).await.is_err());
        }
        assert_eq!(a.times_asked(), 9, "three calls, three tries each: its breaker is shut now");

        let answer = gateway.model(Role::Extract, Ctx::bare(metrics())).completion(request()).await;

        assert!(answer.is_ok(), "the next call is still put to it, and answered");
        assert_eq!(a.times_asked(), 10);
    }

    #[tokio::test]
    async fn a_target_whose_streams_keep_breaking_is_passed_over_in_the_end() {
        // Each stream begins, so each call "worked" at its first chunk. If
        // that cleared the count, three breaks in a row would never add up.
        let a = Scripted::new(&[Say::DieAfter("one"), Say::DieAfter("two"), Say::DieAfter("three")]);
        let b = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone()), target("b", b.clone())], None);
        for _ in 0..3 {
            let (_, error) = drained(&gateway.model(Role::Main, Ctx::bare(metrics()))).await;
            assert!(error.is_some());
        }

        let (text, error) = drained(&gateway.model(Role::Main, Ctx::bare(metrics()))).await;

        assert_eq!((text.as_str(), error), ("ok", None), "the fourth call goes to b");
        assert_eq!((a.times_asked(), b.times_asked()), (3, 1));
    }

    #[tokio::test]
    async fn a_shut_target_that_was_not_reached_is_still_probed_by_a_later_call() {
        // a is shut; a run stuck to b keeps being answered by b, so a is
        // listed and never tried. That must not use up a's one probe.
        let now = Arc::new(Mutex::new(std::time::Instant::now()));
        let clock = now.clone();
        let a = Scripted::new(&[Say::Fail(401)]);
        let b = Scripted::new(&[]);
        let hops: Vec<Hop> = [target("a", a.clone()), target("b", b.clone())]
            .iter()
            .map(|t| Hop { target: t.clone(), tier: "standard".into(), picked: "default" })
            .collect();
        let limits = Limits::for_tests();
        let gateway = Arc::new(Gateway {
            routes: Routes::new(Role::ALL.into_iter().map(|role| (role, hops.clone())).collect::<HashMap<_, _>>()),
            limits,
            store: None,
            breaker: crate::llm::breaker::Breaker::new(limits.breaker_after, limits.breaker_open, limits.breaker_max, Box::new(move || *clock.lock().unwrap())),
            chooser: None,
        });
        let stuck_to_b = gateway.model(Role::Main, Ctx::bare(metrics()));
        stuck_to_b.completion(request()).await.unwrap(); // a refuses its key and is shut; b answers
        *now.lock().unwrap() += limits.breaker_open + std::time::Duration::from_secs(1);
        stuck_to_b.completion(request()).await.unwrap(); // b first, and b answers: a is not reached
        assert_eq!(a.times_asked(), 1);

        gateway.model(Role::Main, Ctx::bare(metrics())).completion(request()).await.unwrap();

        assert_eq!(a.times_asked(), 2, "a new run starts with a, whose wait is over");
    }

    use crate::llm::chooser::Chooser;
    use std::time::Duration;

    /// A Jev that picks `tier` with `confidence`, after `after`.
    async fn jev_picks(tier: &str, confidence: f64, after: Duration) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/systemone"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_delay(after).set_body_json(serde_json::json!({
                "model": "jev-1.14.0",
                "answers": { "tier": { "type": "choice", "choice": tier, "confidence": confidence, "probabilities": { tier: confidence } } },
                "usage": { "input_tokens": 400, "output_tokens": 30 },
            })))
            .mount(&server)
            .await;
        server
    }

    /// Every role goes to `standard`; main and flight may be chosen `cheap`, which
    /// is `cheap` and then `standard`.
    fn choosing(cheap: &Arc<Target>, standard: &Arc<Target>, chooser: Arc<Chooser>, store: Option<Store>) -> Arc<Gateway> {
        let hop = |target: &Arc<Target>, tier: &str, picked| Hop { target: target.clone(), tier: tier.to_string(), picked };
        let by_role: HashMap<Role, Vec<Hop>> = Role::ALL.into_iter().map(|role| (role, vec![hop(standard, "standard", "default")])).collect();
        let mut chosen = HashMap::new();
        for role in [Role::Main, Role::Flight] {
            chosen.insert((role, "cheap".to_string()), vec![hop(cheap, "cheap", "jev"), hop(standard, "standard", "default")]);
            chosen.insert((role, "standard".to_string()), vec![hop(standard, "standard", "jev")]);
        }
        Gateway::build(Routes::choosing(by_role, chosen), Limits::for_tests(), store, Some(chooser))
    }

    fn of_a_run() -> Ctx {
        Ctx { metrics: metrics(), run_id: Some(9), account_id: Some(3), observer: None }
    }

    /// Waits for a row a background task writes.
    async fn choices_once_written(store: &Store) -> Vec<crate::store::ModelChoiceRow> {
        for _ in 0..40 {
            let rows = store.model_choices().unwrap();
            if !rows.is_empty() {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Vec::new()
    }

    #[tokio::test]
    async fn a_run_goes_to_the_tier_jev_picked_and_is_asked_once() {
        let (store, _dir) = store();
        let jev = jev_picks("cheap", 0.9, Duration::ZERO).await;
        let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), true), Some(store.clone()));
        let model = gateway.model(Role::Main, of_a_run());

        drained(&model).await;
        drained(&model.clone()).await;

        assert_eq!((cheap.times_asked(), standard.times_asked()), (2, 0));
        assert_eq!(jev.received_requests().await.unwrap().len(), 1, "one question a run, not one a turn");
        let call = &store.model_calls().unwrap()[0];
        assert_eq!((call.tier.as_str(), call.picked.as_str()), ("cheap", "jev"));
        let choices = choices_once_written(&store).await;
        assert_eq!(choices.len(), 1);
        let choice = &choices[0];
        assert_eq!((choice.run_id, choice.account_id, choice.role.as_str(), choice.mode.as_str()), (Some(9), Some(3), "main", "on"));
        assert_eq!((choice.default_tier.as_str(), choice.tier.as_deref(), choice.used, choice.reason.as_deref()), ("standard", Some("cheap"), true, None));
        assert_eq!(choice.input_tokens, 400);
    }

    #[tokio::test]
    async fn an_unsure_jev_and_a_slow_one_each_leave_the_run_on_its_own_tier_and_say_why() {
        for (confidence, after, reason, tier) in [(0.4, Duration::ZERO, "unsure", Some("cheap")), (0.9, Duration::from_secs(2), "timeout", None)] {
            let (store, _dir) = store();
            let jev = jev_picks("cheap", confidence, after).await;
            let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
            let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), true), Some(store.clone()));

            let (text, error) = drained(&gateway.model(Role::Main, of_a_run())).await;

            assert_eq!((text.as_str(), error), ("ok", None), "{reason}");
            assert_eq!((cheap.times_asked(), standard.times_asked()), (0, 1), "{reason}");
            assert_eq!(store.model_calls().unwrap()[0].picked, "default", "{reason}");
            let choices = choices_once_written(&store).await;
            let choice = &choices[0];
            assert_eq!((choice.used, choice.reason.as_deref(), choice.tier.as_deref()), (false, Some(reason), tier));
        }
    }

    #[tokio::test]
    async fn in_shadow_jev_is_asked_and_written_down_and_nothing_waits_for_it() {
        let (store, _dir) = store();
        // Slow enough that the run's answer is back first: the row is not
        // there when the answer is, and turns up a moment later.
        let jev = jev_picks("cheap", 0.9, Duration::from_millis(400)).await;
        let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), false), Some(store.clone()));

        let started = std::time::Instant::now();
        let (text, _) = drained(&gateway.model(Role::Main, of_a_run())).await;
        assert!(started.elapsed() < Duration::from_millis(300), "the answer did not wait for Jev's");

        assert_eq!(text, "ok");
        assert_eq!((cheap.times_asked(), standard.times_asked()), (0, 1), "shadow changes nothing");
        let choices = choices_once_written(&store).await;
        let choice = &choices[0];
        assert_eq!((choice.mode.as_str(), choice.tier.as_deref(), choice.used, choice.reason.as_deref()), ("shadow", Some("cheap"), false, Some("shadow")));
    }

    /// A Jev that says a page is `kind`.
    async fn jev_reads_a_page_as(kind: &str, confidence: f64) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/v1/systemone"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_delay(Duration::from_millis(200)).set_body_json(serde_json::json!({
                "model": "jev-1.14.0",
                "answers": { "page": { "type": "choice", "choice": kind, "confidence": confidence, "probabilities": { kind: confidence } } },
                "usage": { "input_tokens": 120, "output_tokens": 30 },
            })))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test]
    async fn what_jev_takes_a_page_for_is_written_down_next_to_what_the_rules_did_and_nobody_waits() {
        let (store, _dir) = store();
        let jev = jev_reads_a_page_as("bot_check", 0.93).await;
        let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap), &target("standard", standard), Chooser::for_tests(&jev.uri(), false), Some(store.clone()));
        let judge = gateway.page_judge(of_a_run()).expect("the chooser is put pages");

        let started = std::time::Instant::now();
        let at = Url::parse("https://www.hornbach.nl/p/vloerolie/123/").unwrap();
        judge.note("page", &at, "Client Challenge JavaScript is disabled in your browser.");
        assert!(started.elapsed() < Duration::from_millis(100), "noting a page does not wait for Jev");

        let rows = choices_once_written(&store).await;
        let row = &rows[0];
        assert_eq!((row.role.as_str(), row.mode.as_str(), row.default_tier.as_str(), row.tier.as_deref()), ("fetch_page", "shadow", "page", Some("bot_check")));
        assert_eq!((row.used, row.reason.as_deref(), row.confidence, row.run_id, row.account_id), (false, Some("shadow"), Some(0.93), Some(9), Some(3)));
        // The row says which page it was, so the two answers can be held
        // against it.
        assert_eq!(row.url.as_deref(), Some("https://www.hornbach.nl/p/vloerolie/123/"));
        // What was sent names no shop and no address.
        let sent = String::from_utf8(jev.received_requests().await.unwrap()[0].body.clone()).unwrap();
        assert!(!sent.contains("hornbach") && !sent.contains("vloerolie"), "{sent}");
    }

    #[tokio::test]
    async fn an_unsure_answer_about_a_page_is_written_down_as_unsure() {
        let (store, _dir) = store();
        let jev = jev_reads_a_page_as("gone", 0.3).await;
        let gateway = choosing(&target("cheap", Scripted::new(&[])), &target("standard", Scripted::new(&[])), Chooser::for_tests(&jev.uri(), false), Some(store.clone()));
        gateway.page_judge(of_a_run()).unwrap().note("blocked", &Url::parse("https://shop.example/p/1").unwrap(), "Not here any more.");
        let rows = choices_once_written(&store).await;
        assert_eq!((rows[0].default_tier.as_str(), rows[0].tier.as_deref(), rows[0].reason.as_deref(), rows[0].used), ("blocked", Some("gone"), Some("unsure"), false));
    }

    #[tokio::test]
    async fn no_page_is_put_to_a_chooser_that_was_not_given_pages_or_where_there_is_none() {
        let spec = crate::llm::config::ChooserSpec { pages: false, ..Chooser::spec_for_tests("https://jev.example", false) };
        let gateway = choosing(&target("cheap", Scripted::new(&[])), &target("standard", Scripted::new(&[])), Chooser::new(&spec), None);
        assert!(gateway.page_judge(of_a_run()).is_none());
        let plain = Gateway::build(Routes::choosing(HashMap::new(), HashMap::new()), Limits::for_tests(), None, None);
        assert!(plain.page_judge(of_a_run()).is_none());
    }

    #[tokio::test]
    async fn a_chosen_tier_that_fails_falls_to_the_roles_own() {
        let jev = jev_picks("cheap", 0.9, Duration::ZERO).await;
        let (cheap, standard) = (Scripted::new(&[Say::Fail(401)]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), true), None);

        let (text, error) = drained(&gateway.model(Role::Main, of_a_run())).await;

        assert_eq!((text.as_str(), error), ("ok", None));
        assert_eq!((cheap.times_asked(), standard.times_asked()), (1, 1));
    }

    #[tokio::test]
    async fn the_flight_desk_is_asked_again_for_each_brief_and_not_for_a_turn_inside_one() {
        use rig::completion::message::Message;
        let jev = jev_picks("cheap", 0.9, Duration::ZERO).await;
        let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), true), None);
        // One model for the whole run, as `ask_flights` builds it.
        let desk = gateway.model(Role::Flight, of_a_run());

        drained(&desk).await;
        assert_eq!(jev.received_requests().await.unwrap().len(), 1, "the first brief");

        // A later turn of the same call: the brief has been answered.
        let mut later = request();
        later.chat_history = OneOrMany::many(vec![Message::user("the brief"), Message::assistant("searching"), Message::user("what the tool said")]).unwrap();
        let mut answer = desk.stream(later).await.unwrap();
        while answer.next().await.is_some() {}
        assert_eq!(jev.received_requests().await.unwrap().len(), 1, "a turn inside a call is not a question");

        drained(&desk).await;
        assert_eq!(jev.received_requests().await.unwrap().len(), 2, "a second brief is");
        assert_eq!((cheap.times_asked(), standard.times_asked()), (3, 0));
    }

    #[tokio::test]
    async fn a_side_call_and_a_role_with_no_choice_never_ask_jev() {
        let jev = jev_picks("cheap", 0.9, Duration::ZERO).await;
        let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), true), None);

        gateway.model(Role::Title, Ctx::bare(metrics())).completion(request()).await.unwrap();
        drained(&gateway.model(Role::WrapUp, of_a_run())).await;

        assert!(jev.received_requests().await.unwrap().is_empty());
        assert_eq!(cheap.times_asked(), 0);
    }
}
