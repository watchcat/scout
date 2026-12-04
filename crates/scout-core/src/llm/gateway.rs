//! The model an agent is built on.

use super::backend::{Chunks, Final};
use super::record::{now_text, OpenCall};
use super::route::{Hop, Role, Routes};
use super::{failure, Limits};
use crate::store::{ModelCallRow, Store};
use futures::StreamExt;
use rig::completion::message::AssistantContent;
use rig::completion::{CompletionError, CompletionModel, CompletionRequest, CompletionResponse, Usage};
use rig::streaming::{RawStreamingChoice, StreamingCompletionResponse};
use rig::OneOrMany;
use std::sync::Arc;

/// The process's routes to its models, and where their calls are written.
pub struct Gateway {
    pub(super) routes: Routes,
    pub(super) limits: Limits,
    pub(super) store: Option<Store>,
}

/// Who a call is for, and where it is counted.
#[derive(Clone)]
pub struct Ctx {
    pub metrics: &'static crate::metrics::Metrics,
    pub run_id: Option<i64>,
    pub account_id: Option<i64>,
    /// The run's trace, told when a call changes target.
    pub observer: Option<Arc<crate::observer::Observer>>,
}

impl Ctx {
    /// A call that belongs to no run.
    pub fn bare(metrics: &'static crate::metrics::Metrics) -> Self {
        Self { metrics, run_id: None, account_id: None, observer: None }
    }

    /// A call made for a run.
    pub fn of_run(metrics: &'static crate::metrics::Metrics, account_id: i64, observer: &Arc<crate::observer::Observer>) -> Self {
        Self { metrics, run_id: Some(observer.run_id), account_id: Some(account_id), observer: Some(observer.clone()) }
    }
}

impl Gateway {
    pub fn new(routes: Routes, limits: Limits, store: Option<Store>) -> Arc<Self> {
        Arc::new(Self { routes, limits, store })
    }

    /// The model `role` is built on, for the length of one agent.
    pub fn model(self: &Arc<Self>, role: Role, ctx: Ctx) -> GatewayModel {
        GatewayModel { gateway: self.clone(), role, ctx }
    }

    /// One target for every role and nowhere to write: a test's gateway.
    #[cfg(test)]
    pub fn for_tests(base_url: &str, model: &str) -> Arc<Self> {
        Self::new(Routes::single(base_url, "sk", model).unwrap(), Limits::for_tests(), None)
    }
}

/// rig's model, as Scout's agents see it: a role's targets behind one type.
#[derive(Clone)]
pub struct GatewayModel {
    gateway: Arc<Gateway>,
    role: Role,
    ctx: Ctx,
}

impl GatewayModel {
    fn first_hop(&self) -> Result<Hop, CompletionError> {
        self.gateway
            .routes
            .of(self.role)
            .first()
            .cloned()
            .ok_or_else(|| CompletionError::ProviderError(format!("no model target is configured for {}", self.role.as_str())))
    }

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
fn recorded(first: RawStreamingChoice<Final>, rest: Chunks, open: OpenCall, on_error: impl Fn() + Send + 'static) -> Chunks {
    let usage = match &first {
        RawStreamingChoice::FinalResponse(last) => last.usage,
        _ => Usage::new(),
    };
    let head = futures::stream::once(async move { Ok(first) });
    let tail = futures::stream::unfold(Some((rest, open, usage, on_error)), |state| async move {
        let (mut rest, open, mut usage, on_error) = state?;
        match rest.next().await {
            Some(Ok(chunk)) => {
                if let RawStreamingChoice::FinalResponse(last) = &chunk {
                    usage = last.usage;
                }
                Some((Ok(chunk), Some((rest, open, usage, on_error))))
            }
            Some(Err(e)) => {
                on_error();
                open.finish("failed", Some(failure::MID_STREAM.kind), usage).await;
                Some((Err(e), None))
            }
            None => {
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
        let hop = self.first_hop()?;
        let mut open = self.open(&hop, 0);
        open.tried();
        match hop.target.backend.completion(request).await {
            Ok(answer) => {
                let outcome = if self.role.is_side() && said_nothing(&answer.choice) { "empty" } else { "ok" };
                open.finish(outcome, None, answer.usage).await;
                Ok(answer)
            }
            Err(e) => {
                open.finish("failed", Some(failure::of(&e).kind), Usage::new()).await;
                Err(e)
            }
        }
    }

    async fn stream(&self, request: CompletionRequest) -> Result<StreamingCompletionResponse<Final>, CompletionError> {
        let hop = self.first_hop()?;
        let mut open = self.open(&hop, 0);
        open.tried();
        match first_chunk(&hop, request).await {
            Ok((first, rest)) => {
                open.first_byte();
                Ok(StreamingCompletionResponse::stream(recorded(first, rest, open, || {})))
            }
            Err(e) => {
                open.finish("failed", Some(failure::of(&e).kind), Usage::new()).await;
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
}
