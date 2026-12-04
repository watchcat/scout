# LLM Gateway, Steps 0–2 — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Put every model call in Scout behind one in-process gateway that records each call, then give that gateway retry, a circuit breaker, failover and a config file with more than one target.

**Architecture:** A new module `scout-core/src/llm/`. `GatewayModel` implements rig's `CompletionModel`, so agents are built on it instead of on rig's OpenAI client. It walks an ordered list of targets for the caller's role, reaches each through a small `Backend` trait (rig's chat-completions model in production, a scripted one in tests), and writes one `model_calls` row per target tried.

**Tech Stack:** Rust, rig-core 0.40, tokio, DuckDB (`duckdb` crate), `futures`, `toml` (new), wiremock for tests.

**Spec:** `docs/superpowers/specs/2026-12-04-llm-gateway-design.md`

---

## What this plan covers, and what it leaves

Covered: spec build-order steps 0 (probes), 1 (the gateway with one target, `model_calls`, the new `/metrics` series) and 2 (retry, breaker, failover, `LLM_CONFIG`).

Left for later plans: stored answers (step 3), the Responses API shape and Muse (step 4), Jev (step 5), and the `/stat` Models section and Telegram `/metrics` line, which only read rows this plan writes.

## Already settled by reading rig 0.40's source

- `CompletionModel` (`rig-core-0.40.0/src/completion/request.rs:613`) is a public trait with public associated types; rig's own `MockCompletionModel` implements it from outside the provider modules, streaming included. Task 2 proves it for Scout with a compiling test.
- `StreamingCompletionResponse::stream(inner)` is public and takes a `StreamingResult<R>`, so a wrapper can hand rig a stream of its own.
- A provider's stream cannot be unwrapped back into raw chunks (`inner` is `pub(crate)`), so the gateway re-wraps the consumer items. Text-block metadata and the provider's message id do not survive that. Neither matters for chat completions; it must be looked at again in step 4, where the Responses API pairs reasoning with a message id.
- rig drops response headers, so `Retry-After` cannot be honoured on a model call. Retries use `retry.rs`'s fixed waits.

## Where this plan departs from the spec, on purpose

| spec | here | why |
|---|---|---|
| A call may move target until its first text or tool-call fragment | Until its first chunk of any kind | Reasoning deltas are shown to the reader too |
| `scout_model_call_seconds{provider}` | Two unlabelled histograms, and `scout_model_call_ms_total{role,provider,model}` | `metrics.rs` has no labelled histogram; per-provider latency reads from `model_calls` |
| `needs = [...]` per role in the file | What a role needs is in the code (`Role::needs`) | The code knows which roles call tools and send images; a file could only get it wrong |
| 20 s first-byte limit on every call | 20 s to the first chunk of a stream; 120 s for a whole non-streamed answer | A non-streamed call has no first byte to see |
| Run id on every row inside a run | Side calls carry no run id yet | `side_call_with` has no observer; threading one through is its own change |
| `[chooser]` and `choose_from` in the file | Rejected as unknown keys | They arrive with step 5 |

## File structure

| file | responsibility |
|---|---|
| `crates/scout-core/src/llm/mod.rs` | Module root, re-exports, `Limits`, the source-reading test |
| `crates/scout-core/src/llm/backend.rs` | `Final`, `Backend`, `Rig<M>`: how a target is reached |
| `crates/scout-core/src/llm/target.rs` | `Target`, `Can`, `Price` |
| `crates/scout-core/src/llm/failure.rs` | `Fault`: what an error means for retry, failover and the breaker |
| `crates/scout-core/src/llm/record.rs` | `OpenCall`: one row in progress, written on every way out |
| `crates/scout-core/src/llm/route.rs` | `Role`, `Hop`, `Routes` |
| `crates/scout-core/src/llm/breaker.rs` | `Breaker` |
| `crates/scout-core/src/llm/gateway.rs` | `Gateway`, `Ctx`, `GatewayModel` |
| `crates/scout-core/src/llm/config.rs` | `Layout`: the `LLM_CONFIG` file, read and checked |
| `crates/scout-core/src/store/model_calls.rs` | `ModelCallRow` and its three queries |
| `scripts/llm-tools-probe.py` | Step 0's probe of a provider's tool calling |
| `deploy/llm.example.toml` | The file's shape, for an operator |

Modified: `lib.rs`, `store.rs`, `metrics.rs`, `agent.rs`, `core.rs`, `run.rs`, `flights.rs`, `specialist.rs`, `measure.rs`, `tools/delivery.rs`, `config.rs`, `Cargo.toml`, `scripts/deploy-k3s.sh`, `deploy/k8s/deployment.yaml`, `README.md`, `.env.example`, `docs/2026-10-17-side-provider-trial.md`, `docs/how-flight-search-works.md`, `docs/BOARD.md`.

All commands run from the repository root, `/Users/watchcat/work/rust/scout`. Work on a branch: `git checkout -b feat/llm-gateway main` (after the spec branch is merged, or from it).

---

## Step 0 — Probes

### Task 1: A probe of a provider's tool calling

Needs real keys, so it is run by hand. It gates steps 4 and 5, not the code below; do it in parallel with the rest.

**Files:**
- Create: `scripts/llm-tools-probe.py`
- Create: `docs/2026-12-04-llm-probes.md`

- [ ] **Step 1: Write the script**

```python
#!/usr/bin/env python3
"""Does a provider do tool calls, on which API shape, and does it report
cached tokens? Two requests per shape, counts and yes/no only; the key is
read from the environment and never printed.

    LLM_API_KEY=... LLM_BASE_URL=https://api.meta.ai/v1 LLM_MODEL=muse-spark-1.1 \
        scripts/llm-tools-probe.py

What to look for: `tool_call yes` on the shape Scout would use for that
provider. The second request of a shape repeats the first, so `cached`
above zero there says the provider's cache is reported.
"""
import json
import os
import sys
import urllib.error
import urllib.request

KEY = os.environ.get("LLM_API_KEY")
BASE = (os.environ.get("LLM_BASE_URL") or "").rstrip("/")
MODEL = os.environ.get("LLM_MODEL")
if not (KEY and BASE and MODEL):
    sys.exit("set LLM_API_KEY, LLM_BASE_URL and LLM_MODEL")

RULES = "You are a careful assistant. " + "Always use a tool when one fits. " * 400
QUESTION = "What is the weather in Lisbon? Use the tool."
PARAMS = {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}


def post(path, body):
    req = urllib.request.Request(
        BASE + path,
        data=json.dumps(body).encode(),
        headers={"Authorization": "Bearer " + KEY, "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=120) as resp:
            return resp.status, json.load(resp)
    except urllib.error.HTTPError as e:
        return e.code, {"error": e.read().decode(errors="replace")[:300]}


def chat():
    status, out = post("/chat/completions", {
        "model": MODEL,
        "messages": [{"role": "system", "content": RULES}, {"role": "user", "content": QUESTION}],
        "tools": [{"type": "function", "function": {"name": "get_weather", "description": "Weather in a city", "parameters": PARAMS}}],
    })
    if status != 200:
        return status, False, None, out.get("error")
    message = out["choices"][0]["message"]
    usage = out.get("usage") or {}
    cached = (usage.get("prompt_tokens_details") or {}).get("cached_tokens")
    return status, bool(message.get("tool_calls")), cached, None


def responses():
    status, out = post("/responses", {
        "model": MODEL,
        "instructions": RULES,
        "input": QUESTION,
        "tools": [{"type": "function", "name": "get_weather", "description": "Weather in a city", "parameters": PARAMS}],
    })
    if status != 200:
        return status, False, None, out.get("error")
    called = any(item.get("type") == "function_call" for item in out.get("output", []))
    usage = out.get("usage") or {}
    cached = (usage.get("input_tokens_details") or {}).get("cached_tokens")
    return status, called, cached, None


print("%-10s %-4s %-6s %-9s %s" % ("shape", "try", "http", "tool_call", "cached"))
for shape, ask in (("chat", chat), ("responses", responses)):
    for attempt in (1, 2):
        status, called, cached, error = ask()
        print("%-10s %-4d %-6d %-9s %s" % (shape, attempt, status, "yes" if called else "no", "-" if cached is None else cached))
        if error:
            print("           " + error.replace("\n", " "))
```

- [ ] **Step 2: Make it executable and check it refuses to run without a key**

Run: `chmod +x scripts/llm-tools-probe.py && env -u LLM_API_KEY scripts/llm-tools-probe.py`
Expected: `set LLM_API_KEY, LLM_BASE_URL and LLM_MODEL`, exit code 1.

- [ ] **Step 3: Run it against each provider that is a candidate**

For MiniMax (the key in `.env`), then OpenAI and Meta once their keys exist:

```
LLM_API_KEY=... LLM_BASE_URL=https://api.minimax.io/v1 LLM_MODEL=minimax-m3 scripts/llm-tools-probe.py
```

Expected: a four-row table per provider. A shape the provider does not serve shows a 404 and its error line.

- [ ] **Step 4: Write down what was found**

Create `docs/2026-12-04-llm-probes.md` with exactly these sections, filled from the output and from reading TypeSafe's documentation for Jev:

```markdown
# What the providers do, probed

Run with `scripts/llm-tools-probe.py` on <date>.

## Tool calls and cached tokens, by provider and shape

| provider | model | shape | http | tool call | cached on repeat |
|---|---|---|---|---|---|

## Meta's Model API

- Open to our billing entity: yes / no, and how that was checked.

## Jev

- Where its API is documented (URL).
- The request: endpoint, how the options are given, how the conversation is given.
- The response: where each option's score is.
- Its price and the latency seen on three calls.

## What this changes in the design

One line per finding that contradicts `docs/superpowers/specs/2026-12-04-llm-gateway-design.md`, or "nothing".
```

- [ ] **Step 5: Commit**

```bash
git add scripts/llm-tools-probe.py docs/2026-12-04-llm-probes.md
git commit -m "docs(llm): what the providers do with tools, probed"
```

---

## Step 1 — The gateway with one target

### Task 2: `Backend` — rig's model behind an object-safe trait

This is also the probe that rig's trait and streaming can be wrapped at all.

**Files:**
- Create: `crates/scout-core/src/llm/mod.rs`
- Create: `crates/scout-core/src/llm/backend.rs`
- Modify: `crates/scout-core/src/lib.rs` (the private `mod` list at the top)

- [ ] **Step 1: Declare the module**

In `crates/scout-core/src/lib.rs`, add `mod llm;` between `mod flights;` and `mod observer;`.

Create `crates/scout-core/src/llm/mod.rs`:

```rust
//! Every model call Scout makes goes through here.
//!
//! An agent is built on `GatewayModel`, which walks the targets of the
//! caller's role, and writes down each one it tried. Nothing outside this
//! module knows which provider answered.

mod backend;
```

Each later task adds its own `mod` line here; the tests of a file reach its items through `use super::*`. Task 9 writes this file out in full.

- [ ] **Step 2: Write the failing test**

Create `crates/scout-core/src/llm/backend.rs` with only the test module:

```rust
//! How a target is reached.

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use rig::completion::CompletionModel;
    use rig::streaming::{StreamedAssistantContent, StreamingCompletionResponse};
    use rig::test_utils::{MockCompletionModel, MockResponse, MockStreamEvent, MockTurn};

    fn request() -> rig::completion::CompletionRequest {
        MockCompletionModel::default().completion_request("hi").build()
    }

    fn used() -> rig::completion::Usage {
        let mut usage = rig::completion::Usage::new();
        usage.input_tokens = 40;
        usage.output_tokens = 4;
        usage
    }

    #[tokio::test]
    async fn a_streamed_turn_survives_the_rewrap_with_its_text_its_call_and_its_usage() {
        let model = MockCompletionModel::from_stream_turns([vec![
            MockStreamEvent::text("Looking. "),
            MockStreamEvent::tool_call("t1", "probe", serde_json::json!({"q": 7})),
            MockStreamEvent::FinalResponse(MockResponse::with_usage(used())),
        ]]);

        let chunks = Rig(model).stream(request()).await.unwrap();
        // Handed back to rig the way the gateway will hand it.
        let mut answer = StreamingCompletionResponse::stream(chunks);

        let (mut text, mut calls, mut usage) = (String::new(), Vec::new(), None);
        while let Some(item) = answer.next().await {
            match item.unwrap() {
                StreamedAssistantContent::Text(t) => text.push_str(&t.text),
                StreamedAssistantContent::ToolCall { tool_call, .. } => {
                    calls.push((tool_call.function.name, tool_call.function.arguments))
                }
                StreamedAssistantContent::Final(last) => usage = Some(last.usage),
                _ => {}
            }
        }
        assert_eq!(text, "Looking. ");
        assert_eq!(calls, vec![("probe".to_string(), serde_json::json!({"q": 7}))]);
        assert_eq!(usage, Some(used()), "the usage rides on the final chunk");
    }

    #[tokio::test]
    async fn a_whole_answer_keeps_its_text_and_its_usage() {
        let model = MockCompletionModel::from_turns([MockTurn::text("Cheapest beans").with_usage(used())]);

        let answer = Rig(model).completion(request()).await.unwrap();

        assert_eq!(answer.usage, used());
        assert_eq!(answer.raw_response, Final { usage: used() });
        let said: Vec<String> = answer
            .choice
            .iter()
            .filter_map(|c| match c {
                rig::completion::message::AssistantContent::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(said, vec!["Cheapest beans".to_string()]);
    }
}
```

- [ ] **Step 3: Run it to see it fail**

Run: `cargo test -p scout-core --lib llm::backend`
Expected: does not compile — `Rig`, `Final`, `Backend`, `Chunks` are not defined.

- [ ] **Step 4: Write the implementation**

Put this above the test module in `crates/scout-core/src/llm/backend.rs`:

```rust
use futures::future::BoxFuture;
use futures::StreamExt;
use rig::completion::{CompletionError, CompletionModel, CompletionRequest, CompletionResponse, GetTokenUsage, Usage};
use rig::streaming::{RawStreamingChoice, RawStreamingToolCall, StreamedAssistantContent, StreamingResult};
use serde::{Deserialize, Serialize};

/// What the gateway keeps of a provider's own response: the tokens. Each
/// provider's raw response is a different type, and an agent is built on
/// one model type, so the raw response stops here.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Final {
    pub usage: Usage,
}

impl GetTokenUsage for Final {
    fn token_usage(&self) -> Usage {
        self.usage
    }
}

/// A provider's stream, in the shape rig takes one back in.
pub type Chunks = StreamingResult<Final>;

/// One target's way of answering. Object-safe, so targets of different
/// providers sit in one list — and so a test can script one.
pub trait Backend: Send + Sync {
    fn completion(&self, request: CompletionRequest) -> BoxFuture<'_, Result<CompletionResponse<Final>, CompletionError>>;
    fn stream(&self, request: CompletionRequest) -> BoxFuture<'_, Result<Chunks, CompletionError>>;
}

/// Any rig model as a `Backend`.
pub struct Rig<M>(pub M);

impl<M> Backend for Rig<M>
where
    M: CompletionModel + Send + Sync + 'static,
    M::StreamingResponse: Send + 'static,
{
    fn completion(&self, request: CompletionRequest) -> BoxFuture<'_, Result<CompletionResponse<Final>, CompletionError>> {
        Box::pin(async move {
            let answer = self.0.completion(request).await?;
            Ok(CompletionResponse {
                choice: answer.choice,
                usage: answer.usage,
                raw_response: Final { usage: answer.usage },
                message_id: answer.message_id,
            })
        })
    }

    fn stream(&self, request: CompletionRequest) -> BoxFuture<'_, Result<Chunks, CompletionError>> {
        Box::pin(async move {
            let inner = self.0.stream(request).await?;
            let chunks = inner.flat_map(|item| {
                futures::stream::iter(match item {
                    Ok(item) => raw(item).into_iter().map(Ok).collect::<Vec<_>>(),
                    Err(e) => vec![Err(e)],
                })
            });
            Ok(Box::pin(chunks) as Chunks)
        })
    }
}

/// A consumer item turned back into the raw chunk rig aggregates from.
/// rig keeps a provider's raw stream to itself, so this is the only way
/// to hand one model's stream on as another's. A reasoning block of
/// several parts becomes several chunks, which is how rig received it.
fn raw<R: GetTokenUsage>(item: StreamedAssistantContent<R>) -> Vec<RawStreamingChoice<Final>> {
    match item {
        StreamedAssistantContent::Text(text) => vec![RawStreamingChoice::Message(text.text)],
        StreamedAssistantContent::ToolCall { tool_call, internal_call_id } => {
            vec![RawStreamingChoice::ToolCall(RawStreamingToolCall {
                id: tool_call.id,
                internal_call_id,
                call_id: tool_call.call_id,
                name: tool_call.function.name,
                arguments: tool_call.function.arguments,
                signature: tool_call.signature,
                additional_params: tool_call.additional_params,
            })]
        }
        StreamedAssistantContent::ToolCallDelta { id, internal_call_id, content } => {
            vec![RawStreamingChoice::ToolCallDelta { id, internal_call_id, content }]
        }
        StreamedAssistantContent::Reasoning(reasoning) => {
            let id = reasoning.id;
            reasoning.content.into_iter().map(|content| RawStreamingChoice::Reasoning { id: id.clone(), content }).collect()
        }
        StreamedAssistantContent::ReasoningDelta { id, reasoning } => vec![RawStreamingChoice::ReasoningDelta { id, reasoning }],
        StreamedAssistantContent::Final(response) => vec![RawStreamingChoice::FinalResponse(Final { usage: response.token_usage() })],
        StreamedAssistantContent::Unknown(value) => vec![RawStreamingChoice::Unknown(value)],
    }
}
```

- [ ] **Step 5: Run the tests**

Run: `cargo test -p scout-core --lib llm::backend`
Expected: 2 passed. If the compiler names a field or variant differently from the above, the source of truth is `~/.cargo/registry/src/*/rig-core-0.40.0/src/streaming.rs`; fix the names, not the design.

If this cannot be made to compile at all, stop: the spec's "What is not yet verified" says a "no" here changes the design.

- [ ] **Step 6: Commit**

```bash
git add crates/scout-core/src/lib.rs crates/scout-core/src/llm
git commit -m "feat(llm): a rig model behind a trait a gateway can hold"
```

### Task 3: `Target`, and what a call costs

**Files:**
- Create: `crates/scout-core/src/llm/target.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/llm/target.rs` with:

```rust
//! One model at one provider.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_charges_cached_input_at_its_own_price_and_reasoning_inside_output() {
        let price = Price { input: 1.25, cached: 0.15, output: 4.25 };
        let mut used = rig::completion::Usage::new();
        used.input_tokens = 1_000_000;
        used.cached_input_tokens = 400_000;
        used.output_tokens = 100_000;
        used.reasoning_tokens = 60_000; // already inside output

        // 600k fresh at 1.25, 400k cached at 0.15, 100k out at 4.25.
        let expected = 0.6 * 1.25 + 0.4 * 0.15 + 0.1 * 4.25;
        assert!((price.cost(&used) - expected).abs() < 1e-9, "{}", price.cost(&used));
    }

    #[test]
    fn a_provider_reporting_more_cached_than_input_costs_nothing_negative() {
        let price = Price { input: 1.0, cached: 0.1, output: 1.0 };
        let mut used = rig::completion::Usage::new();
        used.input_tokens = 10;
        used.cached_input_tokens = 50;
        assert!(price.cost(&used) >= 0.0);
    }

    #[test]
    fn a_target_is_named_for_its_host() {
        let target = Target::chat("m3", "https://api.minimax.io/v1", "k", "minimax-m3", &[Can::Tools], Price::default()).unwrap();
        assert_eq!((target.name.as_str(), target.provider.as_str(), target.model.as_str()), ("m3", "api.minimax.io", "minimax-m3"));
        assert!(target.can(Can::Tools) && !target.can(Can::Images));
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Add `mod target;` to `llm/mod.rs`, then:

Run: `cargo test -p scout-core --lib llm::target`
Expected: does not compile — `Price`, `Target`, `Can` are not defined.

- [ ] **Step 3: Write the implementation**

Above the test module in `target.rs`:

```rust
use super::backend::{Backend, Rig};
use rig::client::CompletionClient;
use rig::providers::openai;
use serde::Deserialize;
use std::sync::Arc;

/// Something a role may need of a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Can {
    Tools,
    Images,
}

/// List prices, in USD per million tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub cached: f64,
    #[serde(default)]
    pub output: f64,
}

impl Price {
    /// What a call cost at list price. `cached` is the part of `input`
    /// the provider served from its cache; reasoning is already inside
    /// `output`, so a model that thinks pays for the thinking there.
    pub fn cost(&self, used: &rig::completion::Usage) -> f64 {
        let fresh = used.input_tokens.saturating_sub(used.cached_input_tokens);
        let cached = used.cached_input_tokens.min(used.input_tokens);
        (fresh as f64 * self.input + cached as f64 * self.cached + used.output_tokens as f64 * self.output) / 1_000_000.0
    }
}

/// One model at one provider, and how to reach it.
pub struct Target {
    /// The name the config file and the breaker know it by.
    pub name: String,
    /// The host it lives at, for the statistics.
    pub provider: String,
    pub model: String,
    pub can: Vec<Can>,
    pub price: Price,
    pub backend: Arc<dyn Backend>,
}

impl Target {
    /// A target that speaks OpenAI-shaped chat completions.
    pub fn chat(name: &str, base_url: &str, api_key: &str, model: &str, can: &[Can], price: Price) -> anyhow::Result<Self> {
        let client = openai::CompletionsClient::builder().api_key(api_key).base_url(base_url).build()?;
        Ok(Self {
            name: name.to_string(),
            provider: host_of(base_url),
            model: model.to_string(),
            can: can.to_vec(),
            price,
            backend: Arc::new(Rig(client.completion_model(model))),
        })
    }

    pub fn can(&self, what: Can) -> bool {
        self.can.contains(&what)
    }
}

fn host_of(base_url: &str) -> String {
    url::Url::parse(base_url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| base_url.to_string())
}
```

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::target`
Expected: 3 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm
git commit -m "feat(llm): a target, and what a call on it costs at list price"
```

### Task 4: The `model_calls` table

**Files:**
- Create: `crates/scout-core/src/store/model_calls.rs`
- Modify: `crates/scout-core/src/store.rs` (`MIGRATIONS`, a new step, `steps()`, a `mod` line)

- [ ] **Step 1: Write the failing test**

Create `crates/scout-core/src/store/model_calls.rs` with:

```rust
//! One row per target a model call tried.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn row(outcome: &str) -> ModelCallRow {
        ModelCallRow {
            run_id: Some(7),
            account_id: Some(3),
            started_at: "2026-12-04 10:00:00.250".into(),
            role: "main".into(),
            tier: "standard".into(),
            picked: "default".into(),
            provider: "api.minimax.io".into(),
            model: "minimax-m3".into(),
            api: "chat".into(),
            hop: 0,
            outcome: outcome.into(),
            error_kind: None,
            tries: 1,
            first_byte_ms: Some(420),
            total_ms: 1800,
            input_tokens: 1000,
            cached_tokens: 800,
            output_tokens: 50,
            reasoning_tokens: 10,
            tokens_saved: 0,
            cost_usd: 0.0125,
        }
    }

    #[test]
    fn a_call_is_kept_as_it_was_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("calls.duckdb")).unwrap();

        store.record_model_call(&row("ok")).unwrap();
        let mut failed = row("failed");
        failed.error_kind = Some("5xx".into());
        failed.run_id = None;
        failed.first_byte_ms = None;
        store.record_model_call(&failed).unwrap();

        let kept = store.model_calls().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], row("ok"), "in the order they were written");
        assert_eq!((kept[1].outcome.as_str(), kept[1].error_kind.as_deref(), kept[1].run_id, kept[1].first_byte_ms), ("failed", Some("5xx"), None, None));
    }

    #[test]
    fn rows_past_their_keep_are_pruned_and_the_rest_stay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("calls.duckdb")).unwrap();
        let mut old = row("ok");
        old.started_at = "2020-01-01 00:00:00.000".into();
        store.record_model_call(&old).unwrap();
        let mut fresh = row("ok");
        fresh.started_at = chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
        store.record_model_call(&fresh).unwrap();

        assert_eq!(store.prune_model_calls(90).unwrap(), 1);
        assert_eq!(store.model_calls().unwrap().len(), 1);
    }
}
```

- [ ] **Step 2: Run it to see it fail**

In `crates/scout-core/src/store.rs`, directly under the `use` lines at the top, add:

```rust
mod model_calls;
pub use model_calls::ModelCallRow;
```

Run: `cargo test -p scout-core --lib store::model_calls`
Expected: does not compile — `ModelCallRow` and the three methods are not defined.

- [ ] **Step 3: Add the table to the schema**

In `store.rs`, append this inside `MIGRATIONS`, immediately before its closing `"#;` (the constant that starts at `const MIGRATIONS: &str = r#"`):

```sql
CREATE SEQUENCE IF NOT EXISTS model_calls_id_seq;
CREATE TABLE IF NOT EXISTS model_calls (
    id BIGINT PRIMARY KEY DEFAULT nextval('model_calls_id_seq'),
    run_id BIGINT, account_id BIGINT,
    started_at TIMESTAMP NOT NULL,
    role TEXT NOT NULL, tier TEXT NOT NULL, picked TEXT NOT NULL,
    provider TEXT NOT NULL, model TEXT NOT NULL, api TEXT NOT NULL,
    hop BIGINT NOT NULL,
    outcome TEXT NOT NULL, error_kind TEXT, tries BIGINT NOT NULL,
    first_byte_ms BIGINT, total_ms BIGINT NOT NULL,
    input_tokens BIGINT NOT NULL, cached_tokens BIGINT NOT NULL,
    output_tokens BIGINT NOT NULL, reasoning_tokens BIGINT NOT NULL,
    tokens_saved BIGINT NOT NULL, cost_usd DOUBLE NOT NULL
);
```

Directly above `fn steps()`, add the step. It repeats the table on purpose — see the comment on `STEP_27_SHOP_DELIVERY` just above it:

```rust
/// One row per target a model call tried. A new table and nothing else,
/// so the step is the version bump and the backup that comes with it; see
/// `STEP_18_MAIL_PARTS` for why it still builds the table `MIGRATIONS` does.
const STEP_29_MODEL_CALLS: &str = r#"
CREATE SEQUENCE IF NOT EXISTS model_calls_id_seq;
CREATE TABLE IF NOT EXISTS model_calls (
    id BIGINT PRIMARY KEY DEFAULT nextval('model_calls_id_seq'),
    run_id BIGINT, account_id BIGINT,
    started_at TIMESTAMP NOT NULL,
    role TEXT NOT NULL, tier TEXT NOT NULL, picked TEXT NOT NULL,
    provider TEXT NOT NULL, model TEXT NOT NULL, api TEXT NOT NULL,
    hop BIGINT NOT NULL,
    outcome TEXT NOT NULL, error_kind TEXT, tries BIGINT NOT NULL,
    first_byte_ms BIGINT, total_ms BIGINT NOT NULL,
    input_tokens BIGINT NOT NULL, cached_tokens BIGINT NOT NULL,
    output_tokens BIGINT NOT NULL, reasoning_tokens BIGINT NOT NULL,
    tokens_saved BIGINT NOT NULL, cost_usd DOUBLE NOT NULL
);
"#;
```

In `fn steps()`, add after the `(28, …)` line:

```rust
        (29, Step::Sql(STEP_29_MODEL_CALLS)),
```

- [ ] **Step 4: Write the queries**

Above the test module in `store/model_calls.rs`:

```rust
use super::{minutes_ago, Store};
use anyhow::Result;
use duckdb::params;

/// A model call on one target, as `llm::record` writes it. Tokens and
/// cost are zero on a row that never got an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCallRow {
    pub run_id: Option<i64>,
    pub account_id: Option<i64>,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub started_at: String,
    pub role: String,
    pub tier: String,
    /// How the tier was picked: `jev`, `default`, `fallback` or `fixed`.
    pub picked: String,
    pub provider: String,
    pub model: String,
    pub api: String,
    /// Where this target came in the order tried, from zero.
    pub hop: i64,
    /// `ok`, `cached`, `empty`, `failed` or `timeout`.
    pub outcome: String,
    pub error_kind: Option<String>,
    pub tries: i64,
    pub first_byte_ms: Option<i64>,
    pub total_ms: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub tokens_saved: i64,
    pub cost_usd: f64,
}

impl Store {
    pub fn record_model_call(&self, row: &ModelCallRow) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO model_calls (run_id, account_id, started_at, role, tier, picked, provider, model, api, hop,
                                      outcome, error_kind, tries, first_byte_ms, total_ms,
                                      input_tokens, cached_tokens, output_tokens, reasoning_tokens, tokens_saved, cost_usd)
             VALUES (?, ?, CAST(? AS TIMESTAMP), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row.run_id, row.account_id, row.started_at, row.role, row.tier, row.picked, row.provider, row.model, row.api, row.hop,
                row.outcome, row.error_kind, row.tries, row.first_byte_ms, row.total_ms,
                row.input_tokens, row.cached_tokens, row.output_tokens, row.reasoning_tokens, row.tokens_saved, row.cost_usd
            ],
        )?;
        Ok(())
    }

    /// Every row, oldest first. For tests and for `/stat`, which will ask
    /// with a window of its own.
    pub fn model_calls(&self) -> Result<Vec<ModelCallRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT run_id, account_id, strftime(started_at, '%Y-%m-%d %H:%M:%S.%g'), role, tier, picked, provider, model, api, hop,
                    outcome, error_kind, tries, first_byte_ms, total_ms,
                    input_tokens, cached_tokens, output_tokens, reasoning_tokens, tokens_saved, cost_usd
             FROM model_calls ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ModelCallRow {
                run_id: r.get(0)?, account_id: r.get(1)?, started_at: r.get(2)?, role: r.get(3)?, tier: r.get(4)?,
                picked: r.get(5)?, provider: r.get(6)?, model: r.get(7)?, api: r.get(8)?, hop: r.get(9)?,
                outcome: r.get(10)?, error_kind: r.get(11)?, tries: r.get(12)?, first_byte_ms: r.get(13)?, total_ms: r.get(14)?,
                input_tokens: r.get(15)?, cached_tokens: r.get(16)?, output_tokens: r.get(17)?, reasoning_tokens: r.get(18)?,
                tokens_saved: r.get(19)?, cost_usd: r.get(20)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Drops rows older than `keep_days`. Returns how many went.
    pub fn prune_model_calls(&self, keep_days: i64) -> Result<usize> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_calls WHERE started_at < CAST(? AS TIMESTAMP)", params![minutes_ago(keep_days * 1440)])?)
    }
}
```

- [ ] **Step 5: Run the tests**

Run: `cargo test -p scout-core --lib store::model_calls`
Expected: 2 passed.

Then the whole store, since a schema step was added: `cargo test -p scout-core --lib store::`
Expected: all pass. If a test pins the newest schema version at 28, change that number to 29 — find it with `grep -n "28" crates/scout-core/src/store.rs | grep -i "version\|step"`.

- [ ] **Step 6: Commit**

```bash
git add crates/scout-core/src/store.rs crates/scout-core/src/store
git commit -m "feat(store): model_calls, one row per target a model call tried (step 29)"
```

### Task 5: The `/metrics` series

**Files:**
- Modify: `crates/scout-core/src/metrics.rs`

- [ ] **Step 1: Write the failing test**

Add to the `tests` module at the bottom of `metrics.rs`:

```rust
    #[test]
    fn a_model_call_is_counted_by_role_provider_and_model() {
        let m = Metrics::default();
        let mut used = rig::completion::Usage::new();
        used.input_tokens = 7;
        used.cached_input_tokens = 2;
        used.output_tokens = 3;
        used.reasoning_tokens = 1;

        m.model_call("title", "api.minimax.io", "minimax-m3", "ok", Duration::from_millis(1500), used, 0.0125);
        m.model_first_byte(Duration::from_millis(400));
        m.model_failover("main", "minimax-m3", "muse-spark");
        m.model_breaker("api.minimax.io", "minimax-m3", true);

        let page = m.render();
        for line in [
            "scout_model_calls_total{role=\"title\",provider=\"api.minimax.io\",model=\"minimax-m3\",outcome=\"ok\"} 1",
            "scout_model_call_tokens_total{role=\"title\",provider=\"api.minimax.io\",model=\"minimax-m3\",kind=\"input\"} 7",
            "scout_model_call_tokens_total{role=\"title\",provider=\"api.minimax.io\",model=\"minimax-m3\",kind=\"cached\"} 2",
            "scout_model_call_tokens_total{role=\"title\",provider=\"api.minimax.io\",model=\"minimax-m3\",kind=\"output\"} 3",
            "scout_model_call_tokens_total{role=\"title\",provider=\"api.minimax.io\",model=\"minimax-m3\",kind=\"reasoning\"} 1",
            "scout_model_call_ms_total{role=\"title\",provider=\"api.minimax.io\",model=\"minimax-m3\"} 1500",
            "scout_model_cost_usd_total{role=\"title\",provider=\"api.minimax.io\",model=\"minimax-m3\"} 0.012500",
            "scout_model_failovers_total{role=\"main\",from=\"minimax-m3\",to=\"muse-spark\"} 1",
            "scout_model_breaker_open{provider=\"api.minimax.io\",model=\"minimax-m3\"} 1",
            "scout_model_first_byte_seconds_count 1",
            "scout_model_call_seconds_count 1",
        ] {
            assert!(page.contains(&format!("{line}\n")), "{line} is missing:\n{page}");
        }

        m.model_breaker("api.minimax.io", "minimax-m3", false);
        assert!(m.render().contains("scout_model_breaker_open{provider=\"api.minimax.io\",model=\"minimax-m3\"} 0\n"));
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib metrics::tests::a_model_call_is_counted`
Expected: does not compile — `model_call` and the rest are not defined.

- [ ] **Step 3: Implement**

Next to `RUN_BUCKETS`, add:

```rust
/// Bounds for a model call's time, to its first chunk and in all.
const MODEL_BUCKETS: &[f64] = &[0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 60.0, 120.0];
```

In `impl Counter`, after `render`, add:

```rust
    /// `render`, for a count kept in millionths: the page shows the unit.
    fn render_millionths(&self, out: &mut String, name: &str, help: &str) {
        header(out, name, help, "counter");
        for (values, n) in self.values.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            let pairs: Vec<String> =
                self.labels.iter().zip(values).map(|(label, value)| format!("{label}=\"{}\"", escape(value))).collect();
            out.push_str(&format!("{name}{{{}}} {:.6}\n", pairs.join(","), *n as f64 / 1_000_000.0));
        }
    }
```

In `struct Metrics`, after `compared_offers: Counter,` add:

```rust
    model_calls: Counter,
    model_call_tokens: Counter,
    model_call_ms: Counter,
    /// In millionths of a dollar, so a counter of whole numbers holds it.
    model_cost: Counter,
    model_failovers: Counter,
    model_first_byte: Histogram,
    model_call_duration: Histogram,
    /// Targets by (provider, model), and whether each one's breaker is open.
    breakers: Mutex<BTreeMap<(String, String), bool>>,
```

In `Default for Metrics`, after `compared_offers: Counter::new(&["shipping"]),` add:

```rust
            model_calls: Counter::new(&["role", "provider", "model", "outcome"]),
            model_call_tokens: Counter::new(&["role", "provider", "model", "kind"]),
            model_call_ms: Counter::new(&["role", "provider", "model"]),
            model_cost: Counter::new(&["role", "provider", "model"]),
            model_failovers: Counter::new(&["role", "from", "to"]),
            model_first_byte: Histogram::new(MODEL_BUCKETS),
            model_call_duration: Histogram::new(MODEL_BUCKETS),
            breakers: Mutex::new(BTreeMap::new()),
```

In the first `impl Metrics`, after `side_call_tokens`, add:

```rust
    /// A model call on one target ended: `ok`, `cached`, `empty`, `failed`
    /// or `timeout`, after `took`, having used `used` and cost `cost_usd`
    /// at list price. One call that failed over is counted once a target.
    #[allow(clippy::too_many_arguments)]
    pub fn model_call(&self, role: &str, provider: &str, model: &str, outcome: &str, took: Duration, used: rig::completion::Usage, cost_usd: f64) {
        self.model_calls.add(&[role, provider, model, outcome]);
        for (kind, n) in [
            ("input", used.input_tokens),
            ("cached", used.cached_input_tokens),
            ("output", used.output_tokens),
            ("reasoning", used.reasoning_tokens),
        ] {
            self.model_call_tokens.add_n(&[role, provider, model, kind], n);
        }
        self.model_call_ms.add_n(&[role, provider, model], took.as_millis().min(u64::MAX as u128) as u64);
        self.model_cost.add_n(&[role, provider, model], (cost_usd.max(0.0) * 1_000_000.0).round() as u64);
        self.model_call_duration.observe(took);
    }

    /// How long a streamed model call waited for its first chunk.
    pub fn model_first_byte(&self, took: Duration) {
        self.model_first_byte.observe(took);
    }

    /// A call that `from` failed was answered by `to`.
    pub fn model_failover(&self, role: &str, from: &str, to: &str) {
        self.model_failovers.add(&[role, from, to]);
    }

    /// A target's breaker opened or closed.
    pub fn model_breaker(&self, provider: &str, model: &str, open: bool) {
        self.breakers.lock().unwrap_or_else(|e| e.into_inner()).insert((provider.to_string(), model.to_string()), open);
    }
```

In `render`, before `out` is returned, add:

```rust
        self.model_calls.render(&mut out, "scout_model_calls_total", "Model calls, one per target tried, by role, provider, model and how each ended: ok, cached, empty (all reasoning, nothing said), failed, timeout.");
        self.model_call_tokens.render(&mut out, "scout_model_call_tokens_total", "Tokens the model calls used, by role, provider, model and kind; cached is part of input and reasoning part of output.");
        self.model_call_ms.render(&mut out, "scout_model_call_ms_total", "Milliseconds the model calls took, by role, provider and model; divide by the calls for a mean.");
        self.model_cost.render_millionths(&mut out, "scout_model_cost_usd_total", "What the model calls cost at list price, in US dollars, by role, provider and model.");
        self.model_failovers.render(&mut out, "scout_model_failovers_total", "Model calls one target failed and another answered, by role and the two targets.");
        self.model_first_byte.render(&mut out, "scout_model_first_byte_seconds", "How long a streamed model call waited for its first chunk.");
        self.model_call_duration.render(&mut out, "scout_model_call_seconds", "How long a model call on one target took, start to end.");
        header(&mut out, "scout_model_breaker_open", "1 while a model target is being skipped after failing, 0 once it answers again.", "gauge");
        for ((provider, model), open) in self.breakers.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            out.push_str(&format!("scout_model_breaker_open{{provider=\"{}\",model=\"{}\"}} {}\n", escape(provider), escape(model), u8::from(*open)));
        }
```

If `Mutex` or `BTreeMap` is not yet imported at the top of `metrics.rs`, add it to the existing `use std::…` lines (`Counter` already uses both).

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib metrics::`
Expected: all pass, the new one included. A test in this module lists every series name the page must carry (near the line containing `"scout_side_calls_total",`); leave it for now — Task 10 removes the side-call series and updates that list.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/metrics.rs
git commit -m "feat(metrics): model calls by role, provider and model, with cost"
```

### Task 6: `Fault` — what an error means

**Files:**
- Create: `crates/scout-core/src/llm/failure.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/llm/failure.rs` with:

```rust
//! What a provider's error means for the next move.

#[cfg(test)]
mod tests {
    use super::*;
    use rig::completion::CompletionError;

    fn status(code: u16) -> CompletionError {
        CompletionError::from_http_response(reqwest::StatusCode::from_u16(code).unwrap(), "no")
    }

    #[test]
    fn a_rate_limit_and_a_server_error_are_worth_another_try() {
        for (code, kind) in [(429, "429"), (500, "5xx"), (503, "5xx")] {
            let fault = of(&status(code));
            assert_eq!((fault.kind, fault.retry, fault.counts, fault.opens), (kind, true, true, false), "{code}");
        }
    }

    #[test]
    fn a_refused_key_opens_the_breaker_and_is_not_tried_again() {
        for code in [401, 403] {
            let fault = of(&status(code));
            assert_eq!((fault.kind, fault.retry, fault.opens), ("auth", false, true), "{code}");
        }
    }

    #[test]
    fn a_bad_request_is_ours_and_does_not_count_against_the_target() {
        let fault = of(&status(400));
        assert_eq!((fault.kind, fault.retry, fault.counts, fault.opens), ("bad_request", false, false, false));
    }

    #[test]
    fn an_answer_that_would_not_parse_counts_but_is_not_repeated() {
        let fault = of(&CompletionError::ResponseError("not json".into()));
        assert_eq!((fault.kind, fault.retry, fault.counts), ("bad_response", false, true));
        let fault = of(&CompletionError::ProviderError("overloaded".into()));
        assert_eq!((fault.kind, fault.retry, fault.counts), ("provider", false, true));
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Add `mod failure;` to `llm/mod.rs`, then:

Run: `cargo test -p scout-core --lib llm::failure`
Expected: does not compile — `of` is not defined.

- [ ] **Step 3: Implement**

Above the test module:

```rust
use rig::completion::CompletionError;

/// A failed try, read for what to do about it. Every fault moves the call
/// on to the next target; these say what else it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    /// The `error_kind` a row is written with.
    pub kind: &'static str,
    /// Worth the same target again, after a wait.
    pub retry: bool,
    /// One failure towards the target's breaker.
    pub counts: bool,
    /// Opens the breaker at once.
    pub opens: bool,
}

/// No first chunk, or no whole answer, inside the limit.
pub const SLOW: Fault = Fault { kind: "first_byte", retry: false, counts: true, opens: false };
/// The stream ended in an error after it had begun.
pub const MID_STREAM: Fault = Fault { kind: "stream", retry: false, counts: true, opens: false };

pub fn of(error: &CompletionError) -> Fault {
    let fault = |kind, retry, counts, opens| Fault { kind, retry, counts, opens };
    match status_of(error) {
        Some(429) => fault("429", true, true, false),
        Some(500..=599) => fault("5xx", true, true, false),
        Some(401 | 403) => fault("auth", false, false, true),
        Some(_) => fault("bad_request", false, false, false),
        None => match error {
            // No status: the request never got an answer. A refused or
            // dropped connection is the provider's, and may not last.
            CompletionError::HttpError(_) => fault("connect", true, true, false),
            CompletionError::JsonError(_) | CompletionError::ResponseError(_) => fault("bad_response", false, true, false),
            CompletionError::UrlError(_) | CompletionError::RequestError(_) => fault("bad_request", false, false, false),
            _ => fault("provider", false, true, false),
        },
    }
}

fn status_of(error: &CompletionError) -> Option<u16> {
    use rig::http_client::Error as Http;
    match error {
        CompletionError::HttpError(Http::InvalidStatusCode(status)) => Some(status.as_u16()),
        CompletionError::HttpError(Http::InvalidStatusCodeWithMessage(status, _)) => Some(status.as_u16()),
        CompletionError::ProviderResponse(response) => response.status.map(|s| s.as_u16()),
        _ => None,
    }
}
```

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::failure`
Expected: 4 passed. The compiler warns that `retry`, `counts`, `opens`, `SLOW` and `MID_STREAM` are never used; Task 13 uses them, and until then the warnings are expected.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm
git commit -m "feat(llm): a provider's error, read for what to do next"
```

### Task 7: `OpenCall` — a row written on every way out

**Files:**
- Create: `crates/scout-core/src/llm/record.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/llm/record.rs` with:

```rust
//! One model call on one target, from its first try to however it ends.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn blank() -> ModelCallRow {
        ModelCallRow {
            run_id: None, account_id: None, started_at: now_text(),
            role: "title".into(), tier: "legacy".into(), picked: "fixed".into(),
            provider: "p".into(), model: "m".into(), api: "chat".into(), hop: 0,
            outcome: String::new(), error_kind: None, tries: 0, first_byte_ms: None, total_ms: 0,
            input_tokens: 0, cached_tokens: 0, output_tokens: 0, reasoning_tokens: 0, tokens_saved: 0, cost_usd: 0.0,
        }
    }

    fn used() -> rig::completion::Usage {
        let mut usage = rig::completion::Usage::new();
        usage.input_tokens = 1_000_000;
        usage.output_tokens = 1_000_000;
        usage
    }

    #[tokio::test]
    async fn a_finished_call_is_written_with_its_tokens_its_cost_and_its_count() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("r.duckdb")).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        let price = Price { input: 1.0, cached: 0.0, output: 2.0 };

        let mut open = OpenCall::new(Some(store.clone()), metrics, blank(), price);
        open.tried();
        open.first_byte();
        open.finish("ok", None, used()).await;

        let rows = store.model_calls().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].outcome.as_str(), rows[0].tries, rows[0].input_tokens, rows[0].output_tokens), ("ok", 1, 1_000_000, 1_000_000));
        assert!((rows[0].cost_usd - 3.0).abs() < 1e-9);
        assert!(rows[0].first_byte_ms.is_some());
        assert!(metrics.render().contains("scout_model_calls_total{role=\"title\",provider=\"p\",model=\"m\",outcome=\"ok\"} 1\n"));
    }

    #[tokio::test]
    async fn a_call_dropped_before_it_ended_is_written_as_a_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("r.duckdb")).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());

        let mut open = OpenCall::new(Some(store.clone()), metrics, blank(), Price::default());
        open.tried();
        drop(open);

        // The write is handed to the blocking pool; give it a moment.
        let mut rows = Vec::new();
        for _ in 0..50 {
            rows = store.model_calls().unwrap();
            if !rows.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(rows.len(), 1, "a caller's deadline must still leave a row");
        assert_eq!(rows[0].outcome, "timeout");
    }

    #[tokio::test]
    async fn with_no_store_the_call_is_still_counted() {
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        let mut open = OpenCall::new(None, metrics, blank(), Price::default());
        open.tried();
        open.finish("failed", Some("5xx"), rig::completion::Usage::new()).await;
        assert!(metrics.render().contains("outcome=\"failed\"} 1\n"));
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Add `mod record;` to `llm/mod.rs`, then:

Run: `cargo test -p scout-core --lib llm::record`
Expected: does not compile — `OpenCall`, `now_text` are not defined.

- [ ] **Step 3: Implement**

Above the test module:

```rust
use super::target::Price;
use crate::metrics::Metrics;
use crate::store::{ModelCallRow, Store};
use rig::completion::Usage;
use std::time::Instant;

/// Now, in the form `model_calls.started_at` is written in.
pub fn now_text() -> String {
    chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

/// A call on one target, open until `finish`. Dropped unfinished — the
/// caller's own deadline cancelled it — it writes itself as a `timeout`,
/// so no way out of a model call leaves no row.
pub struct OpenCall {
    row: ModelCallRow,
    price: Price,
    started: Instant,
    store: Option<Store>,
    metrics: &'static Metrics,
    done: bool,
}

impl OpenCall {
    pub fn new(store: Option<Store>, metrics: &'static Metrics, row: ModelCallRow, price: Price) -> Self {
        Self { row, price, started: Instant::now(), store, metrics, done: false }
    }

    /// One more try on this target.
    pub fn tried(&mut self) {
        self.row.tries += 1;
    }

    /// The first chunk of a stream arrived.
    pub fn first_byte(&mut self) {
        let took = self.started.elapsed();
        self.row.first_byte_ms = Some(took.as_millis().min(i64::MAX as u128) as i64);
        self.metrics.model_first_byte(took);
    }

    /// Ends the call and writes its row. Never fails the call over the
    /// write: the answer is already on its way.
    pub async fn finish(mut self, outcome: &str, error_kind: Option<&str>, used: Usage) {
        self.close(outcome, error_kind, used);
        if let Some(store) = self.store.clone() {
            let row = self.row.clone();
            if let Err(e) = crate::core::blocking(move || store.record_model_call(&row)).await {
                tracing::warn!(error = %e, "could not record a model call");
            }
        }
    }

    fn close(&mut self, outcome: &str, error_kind: Option<&str>, used: Usage) {
        let clamp = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let took = self.started.elapsed();
        self.row.outcome = outcome.to_string();
        self.row.error_kind = error_kind.map(str::to_string);
        self.row.total_ms = took.as_millis().min(i64::MAX as u128) as i64;
        self.row.input_tokens = clamp(used.input_tokens);
        self.row.cached_tokens = clamp(used.cached_input_tokens);
        self.row.output_tokens = clamp(used.output_tokens);
        self.row.reasoning_tokens = clamp(used.reasoning_tokens);
        self.row.cost_usd = self.price.cost(&used);
        self.metrics.model_call(&self.row.role, &self.row.provider, &self.row.model, outcome, took, used, self.row.cost_usd);
        self.done = true;
    }
}

impl Drop for OpenCall {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.close("timeout", None, Usage::new());
        let (Some(store), Ok(runtime)) = (self.store.clone(), tokio::runtime::Handle::try_current()) else {
            return;
        };
        let row = self.row.clone();
        runtime.spawn_blocking(move || {
            if let Err(e) = store.record_model_call(&row) {
                tracing::warn!(error = %e, "could not record an abandoned model call");
            }
        });
    }
}
```

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::record`
Expected: 3 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm
git commit -m "feat(llm): a model call's row, written on every way out"
```

### Task 8: `Role` and `Routes`

**Files:**
- Create: `crates/scout-core/src/llm/route.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/llm/route.rs` with:

```rust
//! Who is asking, and which targets that role may be sent to.

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> crate::config::Config {
        let dir = tempfile::tempdir().unwrap();
        crate::config::Config::for_test(dir.path().join("r.duckdb").to_str().unwrap())
    }

    #[test]
    fn every_side_call_name_is_a_role() {
        use crate::agent::*;
        for call in [SIDE_TITLE, SIDE_CONTINUATION, SIDE_EXTRACT, SIDE_PHOTO, SIDE_PAGE, SIDE_DELIVERY] {
            let role = Role::named(call).unwrap_or_else(|| panic!("{call} names no role"));
            assert!(role.is_side());
            assert_eq!(role.as_str(), call);
        }
        assert!(!Role::Main.is_side() && !Role::Flight.is_side() && !Role::WrapUp.is_side());
    }

    #[test]
    fn todays_variables_give_every_role_one_target() {
        let mut cfg = cfg();
        cfg.llm_model = "main-model".into();
        cfg.flight_model = "flight-model".into();
        cfg.side_llm = Some(crate::config::SideLlm { api_key: "sk".into(), base_url: "https://other.example/v1".into(), model: "side-model".into() });

        let routes = Routes::legacy(&cfg).unwrap();

        let model_of = |role| {
            let hops = routes.of(role);
            assert_eq!(hops.len(), 1, "{role:?}");
            assert_eq!((hops[0].tier.as_str(), hops[0].picked), ("legacy", "fixed"));
            (hops[0].target.model.clone(), hops[0].target.provider.clone())
        };
        assert_eq!(model_of(Role::Main).0, "main-model");
        assert_eq!(model_of(Role::WrapUp).0, "main-model");
        assert_eq!(model_of(Role::Flight).0, "flight-model");
        assert_eq!(model_of(Role::Title), ("side-model".to_string(), "other.example".to_string()));
        assert_eq!(model_of(Role::Delivery).0, "side-model");
    }

    #[test]
    fn with_no_side_model_the_side_calls_share_the_main_target() {
        let routes = Routes::legacy(&cfg()).unwrap();
        assert!(std::sync::Arc::ptr_eq(&routes.of(Role::Main)[0].target, &routes.of(Role::Title)[0].target));
        assert!(std::sync::Arc::ptr_eq(&routes.of(Role::Main)[0].target, &routes.of(Role::Flight)[0].target));
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Add `mod route;` to `llm/mod.rs`, then:

Run: `cargo test -p scout-core --lib llm::route`
Expected: does not compile — `Role`, `Routes` are not defined.

- [ ] **Step 3: Implement**

Above the test module:

```rust
use super::target::{Can, Price, Target};
use std::collections::HashMap;
use std::sync::Arc;

/// Who is asking the model. The side calls keep the names `/metrics` has
/// always counted them under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Main,
    Flight,
    WrapUp,
    Title,
    Continuation,
    Extract,
    Photo,
    Page,
    Delivery,
}

impl Role {
    pub const ALL: [Role; 9] =
        [Role::Main, Role::Flight, Role::WrapUp, Role::Title, Role::Continuation, Role::Extract, Role::Photo, Role::Page, Role::Delivery];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Main => "main",
            Role::Flight => "flight",
            Role::WrapUp => "wrap_up",
            Role::Title => "title",
            Role::Continuation => "continuation",
            Role::Extract => "extract",
            Role::Photo => "photo",
            Role::Page => "page",
            Role::Delivery => "delivery",
        }
    }

    pub fn named(name: &str) -> Option<Role> {
        Role::ALL.into_iter().find(|role| role.as_str() == name)
    }

    /// A tool-less, one-question call, as against an agent's turn.
    pub fn is_side(self) -> bool {
        !matches!(self, Role::Main | Role::Flight | Role::WrapUp)
    }

    /// What a target must be able to do to serve this role. In the code
    /// and not the config file: the code is what calls tools and sends
    /// pictures.
    pub fn needs(self) -> &'static [Can] {
        match self {
            Role::Main | Role::Flight => &[Can::Tools],
            Role::Photo | Role::Page => &[Can::Images],
            _ => &[],
        }
    }
}

/// One stop on a role's way: a target, the tier it came from, and how
/// that tier was picked — `default`, `fallback` or `fixed`.
#[derive(Clone)]
pub struct Hop {
    pub target: Arc<Target>,
    pub tier: String,
    pub picked: &'static str,
}

/// Every role's targets, in the order they are tried.
pub struct Routes {
    by_role: HashMap<Role, Vec<Hop>>,
}

impl Routes {
    pub fn new(by_role: HashMap<Role, Vec<Hop>>) -> Self {
        Self { by_role }
    }

    pub fn of(&self, role: Role) -> &[Hop] {
        self.by_role.get(&role).map(Vec::as_slice).unwrap_or(&[])
    }

    /// One target for every role: a tool run outside Scout, and the tests.
    pub fn single(base_url: &str, api_key: &str, model: &str) -> anyhow::Result<Self> {
        let target = Arc::new(Target::chat(model, base_url, api_key, model, &[Can::Tools, Can::Images], Price::default())?);
        Ok(Self::new(Role::ALL.into_iter().map(|role| (role, vec![fixed(&target)])).collect()))
    }

    /// The routes today's variables describe: `LLM_*` for the agents,
    /// `FLIGHT_MODEL` for the flight desk, `SIDE_LLM_*` for the side
    /// calls. No prices are known here, so every cost is zero.
    pub fn legacy(cfg: &crate::config::Config) -> anyhow::Result<Self> {
        let all = [Can::Tools, Can::Images];
        let main = Arc::new(Target::chat(&cfg.llm_model, &cfg.llm_base_url, &cfg.llm_api_key, &cfg.llm_model, &all, Price::default())?);
        let flight = if cfg.flight_model == cfg.llm_model {
            main.clone()
        } else {
            Arc::new(Target::chat(&cfg.flight_model, &cfg.llm_base_url, &cfg.llm_api_key, &cfg.flight_model, &all, Price::default())?)
        };
        let side = match &cfg.side_llm {
            Some(s) => Arc::new(Target::chat(&s.model, &s.base_url, &s.api_key, &s.model, &all, Price::default())?),
            None => main.clone(),
        };
        Ok(Self::new(
            Role::ALL
                .into_iter()
                .map(|role| {
                    let target = match role {
                        Role::Main | Role::WrapUp => &main,
                        Role::Flight => &flight,
                        _ => &side,
                    };
                    (role, vec![fixed(target)])
                })
                .collect(),
        ))
    }
}

fn fixed(target: &Arc<Target>) -> Hop {
    Hop { target: target.clone(), tier: "legacy".to_string(), picked: "fixed" }
}
```

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::route`
Expected: 3 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm
git commit -m "feat(llm): roles, and the routes today's variables describe"
```

### Task 9: `GatewayModel`, one target, recorded

**Files:**
- Create: `crates/scout-core/src/llm/gateway.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`

- [ ] **Step 1: Write the failing tests, with the scripted backend they share**

Create `crates/scout-core/src/llm/gateway.rs` with:

```rust
//! The model an agent is built on.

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
```

- [ ] **Step 2: Run them to see them fail**

Replace `llm/mod.rs` with:

```rust
//! Every model call Scout makes goes through here.
//!
//! An agent is built on `GatewayModel`, which walks the targets of the
//! caller's role, and writes down each one it tried. Nothing outside this
//! module knows which provider answered.

// Retry, the breaker and the file use what is unused so far. Task 15
// removes this line, and what is still unused then is deleted.
#![allow(dead_code)]

mod backend;
mod failure;
mod gateway;
mod record;
mod route;
mod target;

pub(crate) use gateway::{Ctx, Gateway, GatewayModel};
pub(crate) use route::{Role, Routes};

use std::time::Duration;

/// The gateway's numbers. Starting values, none of them measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Limits {
    /// More tries on one target after its first, for a failure worth one.
    pub retries: usize,
    /// How long a stream may take to say its first chunk.
    pub first_byte: Duration,
    /// How long a whole, non-streamed answer may take.
    pub answer: Duration,
    /// Failures in a row that open a target's breaker.
    pub breaker_after: u32,
    /// How long a breaker stays open the first time.
    pub breaker_open: Duration,
    /// The most a breaker's wait doubles to.
    pub breaker_max: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            retries: 2,
            first_byte: Duration::from_secs(20),
            answer: Duration::from_secs(120),
            breaker_after: 3,
            breaker_open: Duration::from_secs(30),
            breaker_max: Duration::from_secs(300),
        }
    }
}

#[cfg(test)]
impl Limits {
    /// The same policy, with waits a test can sit through.
    pub fn for_tests() -> Self {
        Self { first_byte: Duration::from_millis(200), answer: Duration::from_millis(200), ..Self::default() }
    }
}
```

Run: `cargo test -p scout-core --lib llm::gateway`
Expected: does not compile — `Gateway`, `Ctx`, `GatewayModel` are not defined.

- [ ] **Step 3: Implement**

Above the test module in `gateway.rs`:

```rust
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
```

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::`
Expected: every `llm::` test passes (backend 2, target 3, failure 4, record 3, route 3, gateway 4).

`Say::Hang`, `Say::DieAfter` and `times_asked` are used from Task 13 on; if the compiler warns about them now, leave the warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm
git commit -m "feat(llm): the gateway model, one target, every call recorded"
```

### Task 10: Every agent and side call on the gateway

One change across several files, because `AgentDeps` loses four fields at once and nothing compiles in between. The compiler is the checklist: after Step 6, `cargo build -p scout-core --tests` must be clean.

**Files:**
- Modify: `crates/scout-core/src/agent.rs`
- Modify: `crates/scout-core/src/core.rs`
- Modify: `crates/scout-core/src/run.rs`
- Modify: `crates/scout-core/src/flights.rs`
- Modify: `crates/scout-core/src/specialist.rs` (one test)
- Modify: `crates/scout-core/src/tools/delivery.rs`
- Modify: `crates/scout-core/src/measure.rs`
- Modify: `crates/scout-core/src/metrics.rs`
- Modify: `crates/scout-core/src/llm/mod.rs` (the source-reading test)

- [ ] **Step 1: Write the test that nothing outside `llm/` builds a provider client**

Add at the bottom of `crates/scout-core/src/llm/mod.rs`:

```rust
#[cfg(test)]
mod tests {
    #[test]
    fn nothing_outside_this_module_builds_a_provider_client() {
        // A client built elsewhere is a model call the gateway never sees:
        // no row, no retry, no second target.
        for (name, src) in [
            ("agent.rs", include_str!("../agent.rs")),
            ("core.rs", include_str!("../core.rs")),
            ("run.rs", include_str!("../run.rs")),
            ("flights.rs", include_str!("../flights.rs")),
            ("specialist.rs", include_str!("../specialist.rs")),
            ("vision.rs", include_str!("../vision.rs")),
            ("inbox.rs", include_str!("../inbox.rs")),
            ("measure.rs", include_str!("../measure.rs")),
            ("watch.rs", include_str!("../watch.rs")),
            ("tools/delivery.rs", include_str!("../tools/delivery.rs")),
        ] {
            let src = &src[..src.find("#[cfg(test)]").unwrap_or(src.len())];
            for forbidden in ["CompletionsClient", "providers::openai", "llm_client("] {
                assert!(!src.contains(forbidden), "{name} reaches a provider past the gateway: {forbidden}");
            }
        }
    }
}
```

Run: `cargo test -p scout-core --lib llm::tests`
Expected: FAIL — `agent.rs reaches a provider past the gateway: CompletionsClient`.

- [ ] **Step 2: `agent.rs` — the deps and the builders**

Delete: the `pub type LlmClient = openai::CompletionsClient;` line, the doc comment and body of `pub fn llm_client`, and the `SideModel` struct with its doc comment. Remove the `openai` import and `rig::client::CompletionClient` import if the compiler then reports them unused. Keep the note on timeouts as a comment on `STREAM_STALL` only if it is not already said there; otherwise delete it with the function.

In `struct AgentDeps`, replace the four fields `llm`, `model`, `flight_model` and `side` (and their doc comments) with:

```rust
    /// Every route to a model: the agents', the flight desk's and the side
    /// calls'. See `llm`.
    pub gateway: std::sync::Arc<crate::llm::Gateway>,
```

Replace `side_call` and `side_call_with` (keep the doc comment of `side_call`, and replace that of `side_call_with` with the one below):

```rust
pub(crate) async fn side_call(
    d: &AgentDeps,
    call: &'static str,
    budget: std::time::Duration,
    preamble: &str,
    prompt: impl Into<rig::completion::Message> + Send,
) -> Result<String> {
    side_call_with(&d.gateway, d.metrics, call, budget, preamble, prompt).await
}

/// `side_call` for a caller that cannot hold the deps: a rig tool owns its
/// fields, and `AgentDeps` is only ever borrowed. Such a caller keeps the
/// gateway and the metrics and asks through this. The gateway times and
/// counts the call under `call`'s role; what is left here is the budget
/// and the answer's reasoning.
pub(crate) async fn side_call_with(
    gateway: &std::sync::Arc<crate::llm::Gateway>,
    metrics: &'static crate::metrics::Metrics,
    call: &'static str,
    budget: std::time::Duration,
    preamble: &str,
    prompt: impl Into<rig::completion::Message> + Send,
) -> Result<String> {
    use rig::completion::Prompt;
    let role = crate::llm::Role::named(call).expect("a side call's name is one of the roles");
    let model = gateway.model(role, crate::llm::Ctx::bare(metrics));
    let agent = rig::agent::AgentBuilder::new(model).preamble(preamble).build();
    match tokio::time::timeout(budget, agent.prompt(prompt)).await {
        Ok(Ok(answer)) => {
            let text = crate::text::strip_thinking(&answer);
            if text.trim().is_empty() {
                Err(anyhow::anyhow!("the model answered with nothing besides thinking"))
            } else {
                Ok(text)
            }
        }
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Err(anyhow::anyhow!("the model did not answer in time")),
    }
}
```

Replace `wrap_up_agent`'s signature and first lines (the doc comment stays):

```rust
pub fn wrap_up_agent(
    d: &AgentDeps,
    facts: &[(String, String)],
    account_id: i64,
    observer: &std::sync::Arc<crate::observer::Observer>,
) -> rig::agent::Agent<crate::llm::GatewayModel> {
    let model = d.gateway.model(crate::llm::Role::WrapUp, crate::llm::Ctx::of_run(d.metrics, account_id, observer));
    rig::agent::AgentBuilder::new(model)
        .preamble(&preamble_with_profile(facts, &available_tools(d)))
        .default_max_turns(1)
        .build()
}
```

In `build_agent`, change the return type to `rig::agent::Agent<crate::llm::GatewayModel>`, and replace

```rust
    let mut builder = d
        .llm
        .agent(&d.model)
        .preamble(&preamble_with_profile(facts, &available_tools(d)))
```

with

```rust
    let model = d.gateway.model(crate::llm::Role::Main, crate::llm::Ctx::of_run(d.metrics, account_id, &observer));
    let mut builder = rig::agent::AgentBuilder::new(model)
        .preamble(&preamble_with_profile(facts, &available_tools(d)))
```

- [ ] **Step 3: `core.rs`, `run.rs`, `flights.rs`**

`core.rs`: replace everything from `let llm = crate::agent::llm_client(&cfg.llm_api_key, &cfg.llm_base_url)?;` to the end of the `let side = match &cfg.side_llm { … };` statement with:

```rust
        // Said out loud, since nothing else would show which model a
        // title came from.
        if let Some(s) = &cfg.side_llm {
            tracing::info!(model = %s.model, base_url = %s.base_url, "the side calls go to a second model");
        }
        let gateway = crate::llm::Gateway::new(crate::llm::Routes::legacy(&cfg)?, crate::llm::Limits::default(), Some(store.clone()));
```

and in the `AgentDeps { … }` literal replace the four lines `llm,`, `model: cfg.llm_model.clone(),`, `flight_model: cfg.flight_model.clone(),`, `side,` with `gateway,`.

`run.rs`:
- `chat_counted`'s first parameter becomes `agent: &rig::agent::Agent<crate::llm::GatewayModel>,`.
- `let wrap_up = wrap_up_agent(&core.deps, &facts);` becomes `let wrap_up = wrap_up_agent(&core.deps, &facts, account_id, observer);`.

`flights.rs`:
- `build_flight_agent` gains a last parameter `observer: &std::sync::Arc<crate::observer::Observer>,`, returns `rig::agent::Agent<crate::llm::GatewayModel>`, and its builder start

```rust
    let mut builder = d
        .llm
        .agent(&d.flight_model)
        .preamble(&flight_preamble(&available_tools(d)))
```

becomes

```rust
    let model = d.gateway.model(crate::llm::Role::Flight, crate::llm::Ctx::of_run(d.metrics, account_id, observer));
    let mut builder = rig::agent::AgentBuilder::new(model)
        .preamble(&flight_preamble(&available_tools(d)))
```

- `ask_flights` returns `Specialist<crate::llm::GatewayModel>`, and its `agent: build_flight_agent(d, run, facts, budget),` becomes `agent: build_flight_agent(d, run, facts, budget, &observer),`. If `observer` is moved into the `Specialist` on an earlier line of that literal, build the agent into a `let` above the literal instead.

- [ ] **Step 4: `tools/delivery.rs` and `measure.rs`**

`tools/delivery.rs`:
- The import line becomes `use crate::agent::{side_call_with, AgentDeps, SIDE_DELIVERY};`.
- In `struct Reader<'a>`: `pub side: &'a SideModel,` becomes `pub gateway: &'a std::sync::Arc<crate::llm::Gateway>,` and `pub metrics: &'a crate::metrics::Metrics,` becomes `pub metrics: &'static crate::metrics::Metrics,`. Update its doc comment's "the side model" to "the gateway".
- The call `side_call_with(self.side, self.metrics, SIDE_DELIVERY, …)` becomes `side_call_with(self.gateway, self.metrics, SIDE_DELIVERY, …)`.
- In `struct DeliveryDesk`: `side: SideModel,` becomes `gateway: std::sync::Arc<crate::llm::Gateway>,`; in `DeliveryDesk::new`, `side: d.side.clone(),` becomes `gateway: d.gateway.clone(),`.
- `Reader { reach: Reach::Guarded(&self.web), side: &self.side, metrics: self.metrics }` becomes `Reader { reach: Reach::Guarded(&self.web), gateway: &self.gateway, metrics: self.metrics }`.
- In the tests: `let side = SideModel { llm: crate::agent::llm_client("sk", &w.model.uri()).unwrap(), name: "side-model".to_string() };` becomes `let gateway = crate::llm::Gateway::for_tests(&w.model.uri(), "side-model");`, and the `Reader` literal after it takes `gateway: &gateway`.
- The comment mentioning `scout_side_call_ms_total{call="delivery"}` becomes `scout_model_call_ms_total{role="delivery"}`.
- The two assertions near the end of the tests become:

```rust
        assert!(page.contains("scout_model_calls_total{role=\"delivery\",provider=\"127.0.0.1\",model=\"side-model\",outcome=\"ok\"} 1\n"), "{page}");
        assert!(page.contains("scout_model_call_tokens_total{role=\"delivery\",provider=\"127.0.0.1\",model=\"side-model\",kind=\"input\"} 700\n"), "{page}");
```

`measure.rs`, in `delivery_as_read`: replace the `let model = crate::agent::SideModel { … };` line and the `let counts = crate::metrics::Metrics::default();` line with

```rust
    let gateway = crate::llm::Gateway::new(
        crate::llm::Routes::single(&side.base_url, &side.api_key, &side.model)?,
        crate::llm::Limits::default(),
        None,
    );
    // A set of its own: this question is no run's, and its counts are
    // read back below. Leaked, because the gateway counts into a set that
    // outlives any call; this runs once in a process that then exits.
    let counts: &'static crate::metrics::Metrics = Box::leak(Box::default());
```

and the `Reader` literal becomes `delivery::Reader { reach: delivery::Reach::Unguarded(&http), gateway: &gateway, metrics: counts }`. Where the function later reads `counts.render()` or passes `&counts`, drop the `&`. If it picks `scout_side_call` lines out of the page, change the prefix to `scout_model_call`.

- [ ] **Step 5: Remove the side-call series, and move the tests that read them**

`metrics.rs`: delete the fields `side_calls`, `side_call_tokens`, `side_call_ms`, their three lines in `Default`, the methods `side_call` and `side_call_tokens`, and their three `render` lines. In the test that lists the series the page carries, replace `"scout_side_calls_total"`, `"scout_side_call_tokens_total"`, `"scout_side_call_ms_total"` with `"scout_model_calls_total"`, `"scout_model_call_tokens_total"`, `"scout_model_call_ms_total"`. If that test asserts a series appears with no observation, and one of the new names fails it, look at how it treats `scout_model_tokens_total` and follow that.

`agent.rs` tests:

In `an_answer_that_was_all_reasoning_is_empty_not_ok`, the two assertions on the page become:

```rust
        assert!(page.contains("scout_model_calls_total{role=\"title\",provider=\"127.0.0.1\",model=\"thinker\",outcome=\"empty\"} 1\n"), "{page}");
        assert!(page.contains("scout_model_call_tokens_total{role=\"title\",provider=\"127.0.0.1\",model=\"thinker\",kind=\"output\"} 9\n"), "paid for all the same: {page}");
```

In `a_side_call_goes_to_the_side_provider_and_is_counted_by_model`, the `for line in [...]` list and the line after the loop become:

```rust
        for line in [
            "scout_model_calls_total{role=\"title\",provider=\"127.0.0.1\",model=\"side-model\",outcome=\"ok\"} 1",
            "scout_model_call_tokens_total{role=\"title\",provider=\"127.0.0.1\",model=\"side-model\",kind=\"input\"} 7",
            "scout_model_call_tokens_total{role=\"title\",provider=\"127.0.0.1\",model=\"side-model\",kind=\"cached\"} 2",
            "scout_model_call_tokens_total{role=\"title\",provider=\"127.0.0.1\",model=\"side-model\",kind=\"output\"} 3",
            "scout_model_call_tokens_total{role=\"title\",provider=\"127.0.0.1\",model=\"side-model\",kind=\"reasoning\"} 1",
        ] {
            assert!(page.contains(&format!("{line}\n")), "{line} is missing:\n{page}");
        }
        assert!(page.contains("scout_model_call_ms_total{role=\"title\",provider=\"127.0.0.1\",model=\"side-model\"} "), "{page}");
        // And the call has a row of its own, which no counter ever was.
        let rows = core.store().model_calls().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].role.as_str(), rows[0].model.as_str(), rows[0].outcome.as_str(), rows[0].input_tokens), ("title", "side-model", "ok", 7));
```

In `a_side_call_needs_only_the_side_model_and_is_counted_under_its_own_name`: `let model = SideModel { … };` becomes `let gateway = crate::llm::Gateway::for_tests(&side.uri(), "side-model");`, the call becomes `side_call_with(&gateway, metrics, SIDE_DELIVERY, TITLE_BUDGET, "One JSON object.", "Shop: shop.example")`, and its list becomes:

```rust
        for line in [
            "scout_model_calls_total{role=\"delivery\",provider=\"127.0.0.1\",model=\"side-model\",outcome=\"ok\"} 1",
            "scout_model_call_tokens_total{role=\"delivery\",provider=\"127.0.0.1\",model=\"side-model\",kind=\"input\"} 7",
            "scout_model_call_tokens_total{role=\"delivery\",provider=\"127.0.0.1\",model=\"side-model\",kind=\"output\"} 3",
        ] {
```

In `every_side_call_is_built_on_the_side_model_and_nowhere_else`, the forbidden list becomes `["gateway.model(", "AgentBuilder", ".agent("]`: a side call's file may hold the gateway to hand to `side_call_with`, as `tools/delivery.rs` does, but may not build a model on it. Reword the test's comment to say that.

`specialist.rs`, the test that builds an agent on a closed port: replace

```rust
        let llm = crate::agent::llm_client("k", "http://127.0.0.1:1").unwrap();
        let agent = llm.agent(crate::agent::DEFAULT_MODEL).preamble("test").default_max_turns(2).build();
```

with

```rust
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        let model = crate::llm::Gateway::for_tests("http://127.0.0.1:1", crate::agent::DEFAULT_MODEL)
            .model(crate::llm::Role::Flight, crate::llm::Ctx::bare(metrics));
        let agent = rig::agent::AgentBuilder::new(model).preamble("test").default_max_turns(2).build();
```

and drop that test's `use rig::client::CompletionClient;`.

- [ ] **Step 6: Build until clean**

Run: `cargo build -p scout-core --tests 2>&1 | grep -E "^(error|warning: unused)" -A6 | head -80`

Fix what it lists. The kinds to expect, and the fix for each:
- `no field llm / model / flight_model / side on AgentDeps` in a test helper that builds `AgentDeps` or sets `cfg`: those set `cfg.llm_model` and friends on `Config`, which still has them — only a literal `AgentDeps { … }` needs `gateway`.
- `expected Agent<GatewayModel>, found Agent<CompletionModel>`: a signature that still names `rig::providers::openai::completion::CompletionModel`; change it to `crate::llm::GatewayModel`.
- A string assertion in `agent.rs` or `run.rs` that pins source text, such as `"build_agent(&core.deps, run, &facts, watch_to, observer.clone())"`: unchanged by this task; if one pins `wrap_up_agent(&core.deps, &facts)`, update the string to the new call.

Repeat until the command prints nothing.

- [ ] **Step 7: Run everything**

Run: `cargo test -p scout-core`
Expected: all pass, including `llm::tests::nothing_outside_this_module_builds_a_provider_client` and `run`'s tests against the wiremock MiniMax — those prove a real streamed run and its wrap-up go through the gateway unchanged.

Run: `cargo test --workspace`
Expected: all pass. `scout-web` and `scout-telegram` name none of the removed items; if one does, it is a `scout_side_call` string, to be renamed as above.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: clean. The `#![allow(dead_code)]` at the top of `llm/mod.rs` stays until Task 15.

- [ ] **Step 8: Check a run leaves its rows**

Add to the `tests` module of `run.rs`, beside the other tests that use `a_run_against`:

```rust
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
```

Run: `cargo test -p scout-core --lib run::tests::a_run_leaves_a_row`
Expected: PASS.

- [ ] **Step 9: Commit**

```bash
git add crates
git commit -m "feat(llm): every agent and side call goes through the gateway"
```

### Task 11: Prune `model_calls`, and bring the documents along

**Files:**
- Modify: `crates/scout-core/src/core.rs`
- Modify: `docs/2026-10-17-side-provider-trial.md`
- Modify: `docs/how-flight-search-works.md`

- [ ] **Step 1: Prune in the hourly tick**

In `core.rs`, next to `REQUEST_LOG_KEEP_DAYS` and `prune_request_log`, add:

```rust
    /// How long a model call's row is kept: the longest window `/stat`
    /// is asked for.
    const MODEL_CALLS_KEEP_DAYS: i64 = 90;

    async fn prune_model_calls(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.prune_model_calls(Self::MODEL_CALLS_KEEP_DAYS)).await
    }
```

In the hourly loop, directly after the `match self.prune_outbox().await { … }` block, add:

```rust
            match self.prune_model_calls().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "model call rows past ninety days dropped"),
                Err(e) => tracing::warn!(error = %e, "could not prune the model calls"),
            }
```

- [ ] **Step 2: Build**

Run: `cargo test -p scout-core --lib core::`
Expected: all pass. (The store's own test in Task 4 covers what the prune deletes.)

- [ ] **Step 3: The documents**

`docs/2026-10-17-side-provider-trial.md`: replace the three bullets naming `scout_side_calls_total`, `scout_side_call_tokens_total` and `scout_side_call_ms_total` with:

```markdown
- `scout_model_calls_total{role, provider, model, outcome}` — `ok`, `empty`
  (the model answered with reasoning and nothing else), `failed`,
  `timeout`; a side call's `role` is its name;
- `scout_model_call_tokens_total{role, provider, model, kind}` — `input`,
  `cached`, `output`, and `reasoning` on its own, which is the number the
  card is worried about;
- `scout_model_call_ms_total{role, provider, model}` — divide by the calls
  for a mean.

Since 2026-12 every call also has a row in `model_calls`, which a restart
does not empty.
```

and in "How to run it", `scripts/metrics.sh scout_side_call` becomes `scripts/metrics.sh scout_model_call`.

`docs/how-flight-search-works.md`: in the sentence ending "calls' tokens are in `scout_side_call_tokens_total`", the series becomes `scout_model_call_tokens_total`.

- [ ] **Step 4: Commit**

```bash
git add crates/scout-core/src/core.rs docs/2026-10-17-side-provider-trial.md docs/how-flight-search-works.md
git commit -m "feat(llm): model call rows kept ninety days; the trial's notes on the new series"
```

**Step 1 of the spec ends here.** Scout behaves as before; every model call has a row and a count. It can be deployed on its own.

---

## Step 2 — Retry, breaker, failover, and the file

### Task 12: `Breaker`

**Files:**
- Create: `crates/scout-core/src/llm/breaker.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/llm/breaker.rs` with:

```rust
//! Which targets are failing, and for how long to leave them alone.

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// A breaker on a clock the test moves: opens after 3, for 30 s, up to 300 s.
    fn breaker() -> (Breaker, Arc<Mutex<Instant>>) {
        let now = Arc::new(Mutex::new(Instant::now()));
        let clock = now.clone();
        let breaker = Breaker::new(3, Duration::from_secs(30), Duration::from_secs(300), Box::new(move || *clock.lock().unwrap()));
        (breaker, now)
    }

    fn pass(now: &Arc<Mutex<Instant>>, secs: u64) {
        *now.lock().unwrap() += Duration::from_secs(secs);
    }

    #[test]
    fn three_failures_in_a_row_open_it_and_a_success_in_between_starts_the_count_again() {
        let (b, _now) = breaker();
        assert!(!b.failed("a") && !b.failed("a"));
        assert!(!b.succeeded("a"), "it was not open, so nothing closed");
        assert!(!b.failed("a") && !b.failed("a"));
        assert!(b.allows("a"), "two since the success");
        assert!(b.failed("a"), "the third opens it, and says so");
        assert!(!b.allows("a"));
        assert!(b.allows("b"), "one target's failures are its own");
    }

    #[test]
    fn when_the_wait_is_over_one_call_goes_through_as_a_probe() {
        let (b, now) = breaker();
        for _ in 0..3 {
            b.failed("a");
        }
        pass(&now, 29);
        assert!(!b.allows("a"));
        pass(&now, 2);
        assert!(b.allows("a"), "the probe");
        assert!(!b.allows("a"), "and only the one, until it comes back");
        assert!(b.succeeded("a"), "closing is reported, for the gauge");
        assert!(b.allows("a") && b.allows("a"));
    }

    #[test]
    fn a_failed_probe_doubles_the_wait_up_to_the_ceiling() {
        let (b, now) = breaker();
        for _ in 0..3 {
            b.failed("a");
        }
        let mut wait = 30;
        for _ in 0..6 {
            pass(&now, wait + 1);
            assert!(b.allows("a"), "probe after {wait}s");
            b.failed("a");
            wait = (wait * 2).min(300);
            pass(&now, wait - 1);
            assert!(!b.allows("a"), "still shut {}s into a wait of {wait}s", wait - 1);
            // Back to the moment the probe failed, for the next round.
            *now.lock().unwrap() -= Duration::from_secs(wait - 1);
        }
        assert_eq!(wait, 300);
    }

    #[test]
    fn a_refused_key_opens_it_at_once() {
        let (b, _now) = breaker();
        assert!(b.open("a"));
        assert!(!b.allows("a"));
        assert!(!b.open("a"), "already open: nothing new to report");
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Add `mod breaker;` to `llm/mod.rs`, then:

Run: `cargo test -p scout-core --lib llm::breaker`
Expected: does not compile — `Breaker` is not defined.

- [ ] **Step 3: Implement**

Above the test module:

```rust
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    /// Failures in a row since the last success.
    failures: u32,
    /// Set while open: when the next probe may go.
    open_until: Option<Instant>,
    /// The wait in force, doubled by each failed probe.
    wait: Duration,
    /// A probe is out and has not come back.
    probing: bool,
}

/// Per target, in memory, for this process. A target that keeps failing
/// is skipped without spending any of a call's time on it.
pub struct Breaker {
    after: u32,
    open_for: Duration,
    max: Duration,
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
    states: Mutex<HashMap<String, State>>,
}

impl Breaker {
    pub fn new(after: u32, open_for: Duration, max: Duration, clock: Box<dyn Fn() -> Instant + Send + Sync>) -> Self {
        Self { after, open_for, max, clock, states: Mutex::new(HashMap::new()) }
    }

    /// Whether a call may go to `name` now. While open, no; once the wait
    /// is over, yes to one caller — the probe — and no to the rest until
    /// it reports.
    pub fn allows(&self, name: &str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = states.get_mut(name) else { return true };
        let Some(until) = state.open_until else { return true };
        if (self.clock)() < until || state.probing {
            return false;
        }
        state.probing = true;
        true
    }

    /// `name` answered. Returns whether that closed an open breaker.
    pub fn succeeded(&self, name: &str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        states.remove(name).is_some_and(|state| state.open_until.is_some())
    }

    /// `name` failed in a way that counts. Returns whether that opened it
    /// just now.
    pub fn failed(&self, name: &str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(name.to_string()).or_default();
        state.failures += 1;
        let now = (self.clock)();
        if state.open_until.is_some() {
            // The probe failed: shut again, for twice as long.
            state.wait = (state.wait * 2).min(self.max);
            state.open_until = Some(now + state.wait);
            state.probing = false;
            false
        } else if state.failures >= self.after {
            state.wait = self.open_for;
            state.open_until = Some(now + state.wait);
            true
        } else {
            false
        }
    }

    /// Opens `name` whatever its count: a refused key will be refused
    /// again. Returns whether it was shut before.
    pub fn open(&self, name: &str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states.entry(name.to_string()).or_default();
        if state.open_until.is_some() {
            return self.reopen(state);
        }
        state.wait = self.open_for;
        state.open_until = Some((self.clock)() + state.wait);
        true
    }

    /// An open breaker refused again: a failed probe, by another name.
    fn reopen(&self, state: &mut State) -> bool {
        state.wait = (state.wait * 2).min(self.max);
        state.open_until = Some((self.clock)() + state.wait);
        state.probing = false;
        false
    }
}
```

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::breaker`
Expected: 4 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm
git commit -m "feat(llm): a breaker per target, on a clock a test can move"
```

### Task 13: The loop — retry, failover, limits, stickiness

**Files:**
- Modify: `crates/scout-core/src/llm/gateway.rs`
- Modify: `crates/scout-core/src/agent.rs` (`side_call_with` passes its deadline)

- [ ] **Step 1: Write the failing tests**

Add to the `tests` module of `gateway.rs`:

```rust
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
        model.completion(second).await.unwrap(); // a refuses; b answers

        let has_reasoning = |request: &CompletionRequest| {
            request.chat_history.iter().any(|m| matches!(m, Message::Assistant { content, .. } if content.iter().any(|c| matches!(c, AssistantContent::Reasoning(_)))))
        };
        assert!(has_reasoning(&a.asked.lock().unwrap()[1]), "a is handed its own reasoning back");
        let to_b = &b.asked.lock().unwrap()[0];
        assert!(!has_reasoning(to_b), "b is not handed a's");
        assert_eq!(to_b.chat_history.iter().count(), 3, "and nothing else is dropped");
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib llm::gateway`
Expected: does not compile — `until` is not defined. Comment that one test out for a moment and the rest fail on behaviour: `a_500_is_tried_again…` gets an error instead of `"from b"`. Restore the test.

- [ ] **Step 3: Implement**

In `gateway.rs`:

Replace the `Gateway` struct, `Gateway::new` and `Gateway::model` with:

```rust
/// The process's routes to its models, which of them are failing, and
/// where their calls are written.
pub struct Gateway {
    pub(super) routes: Routes,
    pub(super) limits: Limits,
    pub(super) store: Option<Store>,
    pub(super) breaker: super::breaker::Breaker,
}
```

```rust
    pub fn new(routes: Routes, limits: Limits, store: Option<Store>) -> Arc<Self> {
        let breaker = super::breaker::Breaker::new(limits.breaker_after, limits.breaker_open, limits.breaker_max, Box::new(std::time::Instant::now));
        Arc::new(Self { routes, limits, store, breaker })
    }

    /// The model `role` is built on, for the length of one agent: what it
    /// sticks to, it sticks to until the agent is dropped.
    pub fn model(self: &Arc<Self>, role: Role, ctx: Ctx) -> GatewayModel {
        GatewayModel { gateway: self.clone(), role, ctx, deadline: None, stuck: Arc::new(std::sync::Mutex::new(None)) }
    }
```

Replace the `GatewayModel` struct and delete `first_hop` (keep `open`):

```rust
/// rig's model, as Scout's agents see it: a role's targets behind one type.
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
}
```

Add to `impl GatewayModel`:

```rust
    /// The same model, giving up at `deadline`.
    pub fn until(mut self, deadline: std::time::Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    fn stuck_to(&self) -> Option<String> {
        self.stuck.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The role's targets in the order to try them: the one this run is
    /// stuck to first, then the rest as configured.
    fn order(&self) -> Vec<Hop> {
        let mut hops = self.gateway.routes.of(self.role).to_vec();
        if let Some(name) = self.stuck_to() {
            if let Some(at) = hops.iter().position(|hop| hop.target.name == name) {
                let hop = hops.remove(at);
                hops.insert(0, hop);
            }
        }
        hops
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

    /// The request as `hop` should see it: a run that has been answered by
    /// another target carries that target's reasoning, which is its own.
    fn request_for(&self, hop: &Hop, request: &CompletionRequest) -> CompletionRequest {
        match self.stuck_to() {
            Some(name) if name != hop.target.name => without_reasoning(request.clone()),
            _ => request.clone(),
        }
    }

    /// `hop` failed with `fault`: the breaker, the gauge and the log.
    fn mark(&self, hop: &Hop, fault: failure::Fault) {
        let name = &hop.target.name;
        if fault.kind == "auth" {
            tracing::error!(target_name = %name, "a model target refused its key");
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

    /// `hop` answered: the breaker, where the run now sticks, and — when
    /// another target failed first — the failover, counted and traced.
    fn worked(&self, hop: &Hop, failed_first: Option<&str>) {
        if self.gateway.breaker.succeeded(&hop.target.name) {
            self.ctx.metrics.model_breaker(&hop.target.provider, &hop.target.model, false);
        }
        *self.stuck.lock().unwrap_or_else(|e| e.into_inner()) = Some(hop.target.name.clone());
        if let Some(from) = failed_first {
            self.ctx.metrics.model_failover(self.role.as_str(), from, &hop.target.name);
            tracing::warn!(role = self.role.as_str(), from, to = %hop.target.name, "a model call failed over");
            if let Some(observer) = &self.ctx.observer {
                observer.event(&format!("model {from} failed; answered by {}", hop.target.name), false);
            }
        }
    }

    fn exhausted(&self, last: Option<CompletionError>) -> CompletionError {
        tracing::error!(role = self.role.as_str(), "every model target for this role failed or is shut");
        last.unwrap_or_else(|| CompletionError::ProviderError(format!("no model target is available for {}", self.role.as_str())))
    }
```

Add as a free function beside `said_nothing`:

```rust
/// A request with the reasoning blocks taken out of its history. An
/// assistant turn that was nothing but reasoning goes with them.
fn without_reasoning(mut request: CompletionRequest) -> CompletionRequest {
    use rig::completion::message::Message;
    let kept: Vec<Message> = request
        .chat_history
        .clone()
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
```

Replace the bodies of `completion` and `stream` in `impl CompletionModel for GatewayModel`:

```rust
    async fn completion(&self, request: CompletionRequest) -> Result<CompletionResponse<Final>, CompletionError> {
        let mut last = None;
        let mut failed_first: Option<String> = None;
        let mut thought_only: Option<CompletionResponse<Final>> = None;
        for (position, hop) in self.order().iter().enumerate() {
            if !self.gateway.breaker.allows(&hop.target.name) {
                continue;
            }
            let Some(limit) = self.limit(self.gateway.limits.answer) else { break };
            let request = self.request_for(hop, &request);
            let mut open = self.open(hop, position);
            let mut attempt = 0;
            let fault = loop {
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
                        self.worked(hop, failed_first.as_deref());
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
                        open.finish("timeout", Some(failure::SLOW.kind), Usage::new()).await;
                        last = Some(CompletionError::ProviderError(format!("{} did not answer in time", hop.target.name)));
                        break Some(failure::SLOW);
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
        let mut last = None;
        let mut failed_first: Option<String> = None;
        for (position, hop) in self.order().iter().enumerate() {
            if !self.gateway.breaker.allows(&hop.target.name) {
                continue;
            }
            let Some(limit) = self.limit(self.gateway.limits.first_byte) else { break };
            let request = self.request_for(hop, &request);
            let mut open = self.open(hop, position);
            let mut attempt = 0;
            let fault = loop {
                open.tried();
                match tokio::time::timeout(limit, first_chunk(hop, request.clone())).await {
                    Ok(Ok((first, rest))) => {
                        open.first_byte();
                        self.worked(hop, failed_first.as_deref());
                        // A stream that breaks later is one failure against
                        // the target, though the call can no longer move.
                        let (this, broke) = (self.clone(), hop.clone());
                        let on_error = move || this.mark(&broke, failure::MID_STREAM);
                        return Ok(StreamingCompletionResponse::stream(recorded(first, rest, open, on_error)));
                    }
                    Ok(Err(e)) => {
                        let fault = failure::of(&e);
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
```


- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::`
Expected: every test passes — the four from Task 9 unchanged, and the eleven new ones.

Notes for a failure:
- `a_refused_call_is_recorded_as_failed_with_its_kind` (Task 9) still passes: one target, a 400, nothing to move to.
- If the borrow checker objects to `open.finish(…)` inside the `loop` ("use of moved value"), every branch that calls `finish` must `break` or `return` directly after it — check none falls through to `continue`.

- [ ] **Step 5: `side_call_with` hands its budget to the gateway**

In `agent.rs`, in `side_call_with`, replace

```rust
    let model = gateway.model(role, crate::llm::Ctx::bare(metrics));
```

with

```rust
    // The budget covers every try on every target together: the gateway
    // starts none it cannot finish, and the timeout below is the backstop.
    let model = gateway.model(role, crate::llm::Ctx::bare(metrics)).until(std::time::Instant::now() + budget);
```

- [ ] **Step 6: Run everything**

Run: `cargo test -p scout-core && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all pass, clippy clean.

One existing behaviour changes and its test may say so: a run whose only target answers 5xx is now asked three times before it fails. If a test in `run.rs` or `agent.rs` mounts a failing model with `.expect(1)`, change the expectation to 3 and say why in the assertion message: "the first try and two more".

- [ ] **Step 7: Commit**

```bash
git add crates/scout-core/src
git commit -m "feat(llm): retry, a breaker and failover across a role's targets"
```

### Task 14: `LLM_CONFIG` — the file

**Files:**
- Modify: `crates/scout-core/Cargo.toml`
- Create: `crates/scout-core/src/llm/config.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`
- Modify: `crates/scout-core/src/llm/route.rs`

- [ ] **Step 1: Add the dependency**

Run: `cargo add toml -p scout-core`
Expected: `Adding toml v… to dependencies`.

- [ ] **Step 2: Write the failing tests**

Create `crates/scout-core/src/llm/config.rs` with:

```rust
//! The `LLM_CONFIG` file: targets, tiers, and which tier each role uses.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::route::{Role, Routes};

    const TWO: &str = r#"
[limits]
retries = 1
first_byte_secs = 5

[[target]]
name = "m3"
base_url = "https://api.minimax.io/v1"
key_env = "LLM_API_KEY"
model = "minimax-m3"
can = ["tools", "images"]
price = { input = 0.3, cached = 0.03, output = 1.2 }

[[target]]
name = "muse"
base_url = "https://api.meta.ai/v1"
key_env = "META_API_KEY"
model = "muse-spark-1.1"
can = ["tools"]
price = { input = 1.25, cached = 0.15, output = 4.25 }

[tier]
cheap = ["muse", "m3"]
standard = ["m3", "muse"]

[role.main]
default = "standard"

[role.title]
default = "cheap"
fallback = "standard"

[role.photo]
default = "cheap"
"#;

    fn keys(name: &str) -> Option<String> {
        match name {
            "LLM_API_KEY" => Some("mk".into()),
            "META_API_KEY" => Some("fk".into()),
            _ => None,
        }
    }

    #[test]
    fn a_file_is_read_into_targets_tiers_roles_and_limits() {
        let layout = Layout::parse(TWO, &keys).unwrap();

        assert_eq!(layout.targets.len(), 2);
        assert_eq!((layout.targets[1].name.as_str(), layout.targets[1].api_key.as_str(), layout.targets[1].can.clone()), ("muse", "fk", vec![Can::Tools]));
        assert!((layout.targets[1].price.output - 4.25).abs() < 1e-9);
        assert_eq!(layout.limits.retries, 1);
        assert_eq!(layout.limits.first_byte, Duration::from_secs(5));
        assert_eq!(layout.limits.answer, crate::llm::Limits::default().answer, "what the file leaves out keeps its default");
    }

    #[test]
    fn a_role_is_routed_through_its_tier_then_its_fallback_and_only_to_targets_that_can_serve_it() {
        let routes = Routes::from_layout(&Layout::parse(TWO, &keys).unwrap()).unwrap();
        let names = |role| routes.of(role).iter().map(|h| (h.target.name.clone(), h.tier.clone(), h.picked)).collect::<Vec<_>>();

        assert_eq!(names(Role::Main), vec![("m3".into(), "standard".into(), "default"), ("muse".into(), "standard".into(), "default")]);
        assert_eq!(
            names(Role::Title),
            vec![("muse".into(), "cheap".into(), "default"), ("m3".into(), "cheap".into(), "default")],
            "the fallback tier adds nothing the default tier already holds",
        );
        assert_eq!(names(Role::Flight), names(Role::Main), "a role the file does not name uses main's");
        assert_eq!(names(Role::Photo), vec![("m3".into(), "cheap".into(), "default")], "muse cannot take a picture, so photo skips it");
    }

    #[test]
    fn what_is_wrong_with_a_file_is_said_at_start_up() {
        let broken = |from: &str, to: &str| {
            let text = TWO.replace(from, to);
            let layout = match Layout::parse(&text, &keys) {
                Ok(layout) => layout,
                Err(e) => return e.to_string(),
            };
            Routes::from_layout(&layout).err().map(|e| e.to_string()).unwrap_or_default()
        };

        assert!(broken("key_env = \"META_API_KEY\"", "key_env = \"NO_SUCH_KEY\"").contains("NO_SUCH_KEY"));
        assert!(broken("standard = [\"m3\", \"muse\"]", "standard = [\"m3\", \"moose\"]").contains("moose"));
        assert!(broken("default = \"standard\"", "default = \"premium\"").contains("premium"));
        assert!(broken("[role.main]", "[role.mian]").contains("mian"));
        assert!(broken("model = \"muse-spark-1.1\"", "model = \"muse-spark-1.1\"\napi = \"responses\"").contains("responses"));
        assert!(broken("retries = 1", "retrys = 1").contains("retrys"), "a misspelt key is not silently ignored");
        // photo needs images; a tier of muse alone cannot serve it.
        assert!(broken("cheap = [\"muse\", \"m3\"]", "cheap = [\"muse\"]").contains("photo"));
        assert!(broken("[role.main]\ndefault = \"standard\"", "").contains("main"), "main is the one role a file must name");
    }
}
```

- [ ] **Step 3: Run them to see them fail**

Add `mod config;` and `pub(crate) use config::Layout;` to `llm/mod.rs`, then:

Run: `cargo test -p scout-core --lib llm::config`
Expected: does not compile — `Layout`, `Routes::from_layout` are not defined.

- [ ] **Step 4: Implement the file**

Above the test module in `config.rs`:

```rust
use super::target::{Can, Price};
use super::Limits;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::Duration;

/// A target as the file describes it, its key already looked up.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetSpec {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub can: Vec<Can>,
    pub price: Price,
}

/// The tier a role starts on, and the one it falls to.
#[derive(Debug, Clone, PartialEq)]
pub struct RoleSpec {
    pub default: String,
    pub fallback: Option<String>,
}

/// The whole file, read. Plain data: `Routes::from_layout` is what builds
/// clients from it and checks that it hangs together.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub targets: Vec<TargetSpec>,
    pub tiers: BTreeMap<String, Vec<String>>,
    pub roles: BTreeMap<String, RoleSpec>,
    pub limits: Limits,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileToml {
    #[serde(default)]
    limits: LimitsToml,
    #[serde(default)]
    target: Vec<TargetToml>,
    #[serde(default)]
    tier: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    role: BTreeMap<String, RoleToml>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct LimitsToml {
    retries: Option<usize>,
    first_byte_secs: Option<u64>,
    answer_secs: Option<u64>,
    breaker_after: Option<u32>,
    breaker_open_secs: Option<u64>,
    breaker_max_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetToml {
    name: String,
    base_url: String,
    key_env: String,
    #[serde(default = "chat")]
    api: String,
    model: String,
    #[serde(default)]
    can: Vec<Can>,
    #[serde(default)]
    price: Price,
}

fn chat() -> String {
    "chat".to_string()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleToml {
    default: String,
    fallback: Option<String>,
}

impl Layout {
    /// Reads the file at `path`; `get` is the environment its keys are in.
    pub fn read(path: &str, get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("LLM_CONFIG names {path}, which cannot be read"))?;
        Self::parse(&text, get).with_context(|| format!("in {path}"))
    }

    pub fn parse(text: &str, get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let file: FileToml = toml::from_str(text)?;
        let mut targets = Vec::new();
        for t in file.target {
            if t.api != "chat" {
                bail!("target {}: api = {:?} is not spoken yet; only \"chat\" is", t.name, t.api);
            }
            let api_key = get(&t.key_env)
                .filter(|v| !v.trim().is_empty())
                .with_context(|| format!("target {}: {} is not set", t.name, t.key_env))?;
            targets.push(TargetSpec { name: t.name, base_url: t.base_url, api_key, model: t.model, can: t.can, price: t.price });
        }
        let d = Limits::default();
        let secs = |v: Option<u64>, or: Duration| v.map(Duration::from_secs).unwrap_or(or);
        let limits = Limits {
            retries: file.limits.retries.unwrap_or(d.retries),
            first_byte: secs(file.limits.first_byte_secs, d.first_byte),
            answer: secs(file.limits.answer_secs, d.answer),
            breaker_after: file.limits.breaker_after.unwrap_or(d.breaker_after),
            breaker_open: secs(file.limits.breaker_open_secs, d.breaker_open),
            breaker_max: secs(file.limits.breaker_max_secs, d.breaker_max),
        };
        let roles = file.role.into_iter().map(|(name, r)| (name, RoleSpec { default: r.default, fallback: r.fallback })).collect();
        Ok(Self { targets, tiers: file.tier, roles, limits })
    }
}
```

- [ ] **Step 5: Implement `Routes::from_layout`**

Add to `impl Routes` in `route.rs`:

```rust
    /// The routes a file describes, or what is wrong with it. Everything a
    /// run could trip over later is refused here, at start-up: a name
    /// that points at nothing, and a tier that cannot serve a role that
    /// reaches it.
    pub fn from_layout(layout: &super::Layout) -> anyhow::Result<Self> {
        use anyhow::{bail, Context};
        let mut targets: HashMap<&str, Arc<Target>> = HashMap::new();
        for spec in &layout.targets {
            let target = Target::chat(&spec.name, &spec.base_url, &spec.api_key, &spec.model, &spec.can, spec.price)?;
            if targets.insert(spec.name.as_str(), Arc::new(target)).is_some() {
                bail!("two targets are named {}", spec.name);
            }
        }
        for (tier, names) in &layout.tiers {
            if names.is_empty() {
                bail!("tier {tier} names no target");
            }
            if let Some(unknown) = names.iter().find(|name| !targets.contains_key(name.as_str())) {
                bail!("tier {tier} names {unknown}, which is no target");
            }
        }
        if let Some(unknown) = layout.roles.keys().find(|name| Role::named(name).is_none()) {
            bail!("[role.{unknown}] is no role; the roles are {}", Role::ALL.map(Role::as_str).join(", "));
        }
        let main = layout.roles.get("main").context("the file has no [role.main], which every unnamed role uses")?;

        let mut by_role = HashMap::new();
        for role in Role::ALL {
            let spec = layout.roles.get(role.as_str()).unwrap_or(main);
            let mut hops: Vec<Hop> = Vec::new();
            for (tier, picked) in std::iter::once((&spec.default, "default")).chain(spec.fallback.iter().map(|t| (t, "fallback"))) {
                let names = layout.tiers.get(tier).with_context(|| format!("role {} uses tier {tier}, which is no tier", role.as_str()))?;
                let able: Vec<&Arc<Target>> =
                    names.iter().map(|name| &targets[name.as_str()]).filter(|t| role.needs().iter().all(|need| t.can(*need))).collect();
                if able.is_empty() {
                    bail!("tier {tier} holds no target that can serve {} (it needs {:?})", role.as_str(), role.needs());
                }
                for target in able {
                    if !hops.iter().any(|hop| Arc::ptr_eq(&hop.target, target)) {
                        hops.push(Hop { target: target.clone(), tier: tier.clone(), picked });
                    }
                }
            }
            by_role.insert(role, hops);
        }
        Ok(Self::new(by_role))
    }
```

- [ ] **Step 6: Run the tests**

Run: `cargo test -p scout-core --lib llm::config`
Expected: 3 passed.

If the `photo` case of `what_is_wrong_with_a_file…` fails because another role reaches `cheap` first and names itself in the error, assert on `"cheap"` and `"images"` instead; the point is that start-up refuses the file.

- [ ] **Step 7: Commit**

```bash
git add crates/scout-core/Cargo.toml Cargo.lock crates/scout-core/src/llm
git commit -m "feat(llm): the LLM_CONFIG file, read and checked at start-up"
```

### Task 15: `LLM_CONFIG` reaches `Core`, end to end

**Files:**
- Modify: `crates/scout-core/src/config.rs`
- Modify: `crates/scout-core/src/core.rs`
- Modify: `crates/scout-core/src/agent.rs` (one test)

- [ ] **Step 1: Write the failing test**

Add to the `tests` module of `agent.rs`, after `a_side_call_goes_to_the_side_provider_and_is_counted_by_model`:

```rust
    #[tokio::test]
    async fn with_a_config_file_a_failing_provider_costs_a_title_nothing() {
        use wiremock::matchers::{method, path};
        let down = wiremock::MockServer::start().await;
        wiremock::Mock::given(method("POST")).and(path("/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(503))
            .mount(&down).await;
        let up = wiremock::MockServer::start().await;
        model_saying(&up, "Cheapest beans").await;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("llm.toml");
        std::fs::write(&file, format!(r#"
[[target]]
name = "first"
base_url = "{}"
key_env = "MINIMAX_API_KEY"
model = "first-model"
can = ["tools", "images"]

[[target]]
name = "second"
base_url = "{}"
key_env = "MINIMAX_API_KEY"
model = "second-model"
can = ["tools", "images"]
price = {{ input = 1.0, output = 2.0 }}

[tier]
standard = ["first", "second"]

[role.main]
default = "standard"
"#, down.uri(), up.uri())).unwrap();
        let cfg = crate::config::Config::for_test_with(dir.path().join("f.duckdb").to_str().unwrap(), "LLM_CONFIG", file.to_str().unwrap());
        let mut core = crate::core::Core::start(cfg, None).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        core.deps.metrics = metrics;

        let title = title_for(&core.deps, "me: cheapest beans?").await.unwrap();

        assert_eq!(title, "Cheapest beans");
        assert_eq!(down.received_requests().await.unwrap().len(), 3, "the first try and two more");
        assert_eq!(up.received_requests().await.unwrap().len(), 1);
        let rows = core.store().model_calls().unwrap();
        assert_eq!(rows.iter().map(|r| (r.model.as_str(), r.outcome.as_str())).collect::<Vec<_>>(), vec![("first-model", "failed"), ("second-model", "ok")]);
        // 7 in (2 of them cached, at no cached price) and 3 out, per million.
        assert!((rows[1].cost_usd - (5.0 * 1.0 + 3.0 * 2.0) / 1_000_000.0).abs() < 1e-12, "{}", rows[1].cost_usd);
        assert!(metrics.render().contains("scout_model_failovers_total{role=\"title\",from=\"first\",to=\"second\"} 1\n"));
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib agent::tests::with_a_config_file`
Expected: FAIL — the title call errors with a connection error to `127.0.0.1:1`, because `LLM_CONFIG` is not read yet.

- [ ] **Step 3: `Config` reads the file**

In `config.rs`, add a field to `struct Config`, after `side_llm`:

```rust
    /// `LLM_CONFIG`: a file of targets, tiers and roles, read and its keys
    /// looked up. Unset, the routes are the ones the variables above
    /// describe. Not `pub`: it holds keys, and no channel needs it.
    pub(crate) llm: Option<crate::llm::Layout>,
```

In `from_lookup`, directly above `Ok(Self {`, add:

```rust
        let llm = match non_empty("LLM_CONFIG") {
            Some(path) => Some(crate::llm::Layout::read(&path, &get)?),
            None => None,
        };
```

and add `llm,` to the `Self { … }` literal beside `side_llm,`.

If `get` is a generic `impl Fn(&str) -> Option<String>` that `&get` does not coerce to `&dyn Fn(&str) -> Option<String>`, pass `&|k: &str| get(k)`.

- [ ] **Step 4: `Core` builds the routes from it**

In `core.rs`, replace the `let gateway = …;` statement from Task 10 with:

```rust
        let gateway = match &cfg.llm {
            Some(layout) => {
                tracing::info!(targets = layout.targets.len(), tiers = layout.tiers.len(), "model routes come from LLM_CONFIG");
                crate::llm::Gateway::new(crate::llm::Routes::from_layout(layout)?, layout.limits, Some(store.clone()))
            }
            None => crate::llm::Gateway::new(crate::llm::Routes::legacy(&cfg)?, crate::llm::Limits::default(), Some(store.clone())),
        };
```

- [ ] **Step 5: Run the tests**

Run: `cargo test -p scout-core --lib agent::tests::with_a_config_file`
Expected: PASS.

- [ ] **Step 6: Take the `allow` off the module**

In `crates/scout-core/src/llm/mod.rs`, delete the `#![allow(dead_code)]` line and the two comment lines above it.

Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all pass, clippy clean. Everything in `llm/` now has a caller. If clippy names something as never used, delete it rather than allowing it — nothing in this plan is written for a later step.

- [ ] **Step 7: Commit**

```bash
git add crates/scout-core/src
git commit -m "feat(llm): LLM_CONFIG decides the routes when it is set"
```

### Task 16: The file for an operator, and the deploy

**Files:**
- Create: `deploy/llm.example.toml`
- Modify: `deploy/k8s/deployment.yaml`
- Modify: `scripts/deploy-k3s.sh`
- Modify: `.env.example`
- Modify: `README.md`
- Modify: `docs/BOARD.md`

- [ ] **Step 1: The example file**

Create `deploy/llm.example.toml`:

```toml
# Scout's routes to its models. Copy to deploy/llm.toml, edit, and set
# LLM_CONFIG to where the running process finds it (in the pod:
# /etc/scout/llm.toml). Without LLM_CONFIG none of this is read, and the
# LLM_*, FLIGHT_MODEL and SIDE_LLM_* variables decide as before.
#
# No secret goes in this file: a target names the variable its key is in.

# Each of these is optional; the values shown are the defaults.
[limits]
retries = 2             # more tries on one target, for a 429, a 5xx or a refused connection
first_byte_secs = 20    # how long a streamed answer may take to begin
answer_secs = 120       # how long a whole, non-streamed answer may take
breaker_after = 3       # failures in a row before a target is skipped
breaker_open_secs = 30  # for this long the first time
breaker_max_secs = 300  # doubling, on each failed probe, up to this

# One model at one provider. `can` is what it may be asked for; `price`
# is USD per million tokens at list price, and decides the cost column.
[[target]]
name = "m3"
base_url = "https://api.minimax.io/v1"
key_env = "LLM_API_KEY"
model = "minimax-m3"
can = ["tools", "images"]
price = { input = 0.0, cached = 0.0, output = 0.0 }

[[target]]
name = "second"
base_url = "https://api.example.com/v1"
key_env = "SECOND_LLM_API_KEY"
model = "the-provider's-model-id"
can = ["tools"]
price = { input = 0.0, cached = 0.0, output = 0.0 }

# A tier is an order to try targets in.
[tier]
standard = ["m3", "second"]
cheap = ["second", "m3"]

# Which tier a role starts on, and optionally one to fall to. `main` is
# required, and is what every role not named here uses. The roles: main,
# flight, wrap_up, title, continuation, extract, photo, page, delivery.
# main and flight need a target that can do tools; photo and page, images.
[role.main]
default = "standard"

[role.title]
default = "cheap"
fallback = "standard"
```

- [ ] **Step 2: Check the example parses**

Add to the `tests` module of `crates/scout-core/src/llm/config.rs`:

```rust
    #[test]
    fn the_example_file_an_operator_copies_is_one_this_reads() {
        let text = include_str!("../../../../deploy/llm.example.toml");
        let layout = Layout::parse(text, &|_: &str| Some("k".to_string())).unwrap();
        Routes::from_layout(&layout).unwrap();
        assert_eq!(layout.limits, crate::llm::Limits::default(), "the example's limits are the defaults it says they are");
    }
```

Run: `cargo test -p scout-core --lib llm::config::tests::the_example_file`
Expected: PASS. It fails with "photo" if a tier in the example cannot serve a picture — `cheap` and `standard` both hold `m3`, which can, so it should not.

- [ ] **Step 3: Mount the file in the pod**

In `deploy/k8s/deployment.yaml`, the `scout` container's `volumeMounts` and the pod's `volumes` become (keep the existing `data` volume's own lines as they are; add the `llm` ones):

```yaml
          volumeMounts:
            - { name: data, mountPath: /data }
            - { name: llm, mountPath: /etc/scout, readOnly: true }
      volumes:
        - name: llm
          configMap: { name: scout-llm, optional: true }
```

followed by the existing `- name: data` volume. `optional: true` means a deployment with no such ConfigMap starts as before.

In `scripts/deploy-k3s.sh`, directly after the `step "kubectl create secret scout (bot keys only)"` command and its continuation lines, add:

```bash
# The model routes are a file, not a secret: deploy/llm.toml if there is
# one, as the ConfigMap the pod mounts at /etc/scout. LLM_CONFIG in .env
# is what makes Scout read it; without the file the ConfigMap is removed,
# so a deleted file is not still mounted.
if [ -f deploy/llm.toml ]; then
    step "kubectl create configmap scout-llm" \
        && "${SSH[@]}" 'kubectl -n scout create configmap scout-llm \
             --from-file=llm.toml=/dev/stdin --dry-run=client -o yaml | kubectl apply -f -' < deploy/llm.toml
else
    step "no deploy/llm.toml: removing configmap scout-llm if present" \
        && "${SSH[@]}" 'kubectl -n scout delete configmap scout-llm --ignore-not-found'
fi
```

Read the lines around where you put it first: `step` is this script's own helper and decides whether a dry run executes the command after `&&` — follow exactly the form the secret's `step` uses.

Run: `bash -n scripts/deploy-k3s.sh`
Expected: no output (the script parses).

- [ ] **Step 4: `.env.example` and the README**

In `.env.example`, after the `SIDE_LLM_*` block, add:

```
# Several models, with retry and failover between them: a file of
# targets, tiers and roles (deploy/llm.example.toml shows its shape).
# When set, the file decides every route and LLM_BASE_URL, LLM_MODEL,
# FLIGHT_MODEL and SIDE_LLM_* above are not read for routing; keys are
# still read from the variables the file names.
#LLM_CONFIG=/etc/scout/llm.toml
```

In `README.md`, in the variables table, after the `SIDE_LLM_BASE_URL` + `SIDE_LLM_API_KEY` row, add:

```markdown
| `LLM_CONFIG` | no | — | a file of model targets, tiers and roles, for more than one provider with retry and failover between them; see `deploy/llm.example.toml`. When set, it decides every route |
```

- [ ] **Step 5: The board**

In `docs/BOARD.md`, add to the top of the done list (the `- [x]` entries), using the commit hashes of Tasks 10 and 13:

```markdown
- [x] 2026-12-XX — **The LLM gateway, steps 1 and 2** (`<task 10 hash>`, `<task 13 hash>`): every model call goes through `scout-core/src/llm/` — the agents, the flight desk, the wrap-up and the six side calls are built on one `GatewayModel`. Each call leaves a row per target tried in `model_calls` (role, provider, model, how it ended, tries, time to first chunk, tokens, cost at list price; schema step 29, kept 90 days) and is counted on `/metrics` as `scout_model_*`, which replaces `scout_side_call_*`. A 429, a 5xx or a refused connection is tried twice more; a target that keeps failing is skipped for 30 s to 5 min; a call moves to the role's next target until its first chunk has been handed on, and a run then stays on the target that answered. `LLM_CONFIG` names a file of targets, tiers and roles (`deploy/llm.example.toml`); without it the `LLM_*` variables decide as before. Design: `docs/superpowers/specs/2026-12-04-llm-gateway-design.md`. Not yet: stored answers, the Responses API and Muse, Jev, `/stat`'s Models section.
```

Replace `2026-12-XX` with the day it merges. And in the card **"The repair and the link correction have no deadline"**, append: ` — Since the gateway (2026-12): each model call inside them is bounded by `answer_secs` (120 s) and by `first_byte_secs` when streamed; the turns between calls are still theirs to run out.`

- [ ] **Step 6: Run everything one last time**

Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all pass, clippy clean.

- [ ] **Step 7: Commit**

```bash
git add deploy/llm.example.toml deploy/k8s/deployment.yaml scripts/deploy-k3s.sh .env.example README.md docs/BOARD.md crates/scout-core/src/llm/config.rs
git commit -m "docs(llm): the routes file for an operator, mounted by the deploy"
```

**Step 2 of the spec ends here.** Deploying is the owner's to do (`scripts/deploy-k3s.sh`); nothing in this plan runs it. With no `deploy/llm.toml` and no `LLM_CONFIG`, production behaves as after Task 11, plus retries on the one target.

---

## After a deploy, by hand

- `scripts/metrics.sh scout_model_calls_total` shows rows by role within a few messages.
- From a backup: `SELECT role, model, outcome, count(*), sum(cost_usd) FROM model_calls GROUP BY ALL` reads the first day.
- With a second target configured: stop it being reachable for a minute (a wrong `base_url` in a copy of the file, deployed to a test namespace, not production) and see `scout_model_failovers_total` rise and `scout_model_breaker_open` go to 1 and back.
