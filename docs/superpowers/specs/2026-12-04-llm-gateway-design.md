# The LLM Gateway — Design

## Purpose

Scout reaches its models through one OpenAI-compatible chat client pointed
at one provider. Four things are wanted of that path that it does not do:

1. **Tolerance.** A model that errors, rate-limits or stalls should cost a
   retry or a change of provider, not the run. And a role — the main
   agent, the flight desk, a side call — should be able to run on any
   provider, including one that needs a different API shape.
2. **Choice.** Several models available at once, with Jev (TypeSafe AI's
   decision model) picking which one a task needs.
3. **Caching.** The provider's prompt cache kept working across all of the
   above, and the answers of repeated side calls stored.
4. **Statistics and monitoring.** A record of every model call — where it
   went, how it ended, how long it took, what it cost — inside Scout.

This document is the design of one layer that does all four: a gateway
inside `scout-core`, between the agents and the providers.

## What is there today

Read from the code on 2026-12-04.

| fact | where |
|---|---|
| One client type, rig's `openai::CompletionsClient`, built from `LLM_API_KEY` / `LLM_BASE_URL` | `agent.rs`, `llm_client` |
| MiniMax M3 by default; `FLIGHT_MODEL` moves the flight desk, `SIDE_LLM_*` moves the six tool-less side calls | `config.rs` |
| No retry and no failover on a model call. `retry.rs` covers the HTTP providers (Duffel, Kagi and the rest) only | `retry.rs` |
| A stall is caught by a 90 s pulse guard and a 300 s run budget; a model error fails the run | `run.rs` |
| The repair turn and the link correction have no deadline of their own | `docs/BOARD.md` |
| Tokens (input, cached, output) are summed per run into `runs` and `/metrics`; side calls are counted by call and model | `observer.rs`, `metrics.rs` |
| No per-call record, no per-call latency, no cost | — |
| The only cache is the provider's: 71% to 85% of all runs' input is reported as cached | `docs/how-flight-search-works.md`, 7.9 |
| The system prompt already puts the shared rules first and the per-user facts last | `docs/2026-10-17-prompt-cache.md` |

## Decisions

Each was put as a question and answered before this was written.

| question | decision |
|---|---|
| What "tolerant" means | Both: survive a failing provider, and be free of one API shape |
| Which caches | The provider's prompt cache, and stored answers for side calls. Not agent turns, not a semantic cache |
| Where statistics live | Inside Scout: DuckDB rows, `/metrics`, `/stat`. No external tool |
| Which API shapes first | OpenAI-compatible chat completions and OpenAI Responses. Meta's Muse is a target on one of the two |
| Where Jev sits | Inside the gateway, as a chooser of a tier. Not OpenRouter's ready-made Jev Router |
| How often Jev chooses | Once per run for the main agent; once per call of the flight desk. Side calls are not chosen |
| Where the gateway runs | In-process, in `scout-core`. Not a LiteLLM pod, not a gateway service of our own |

Why in-process: it is the only shape in which the statistics and the
failover policy are Scout's own with no new moving part. LiteLLM would
want Redis and Postgres on a single node and would hold the statistics
outside Scout; a service of our own means writing both sides of the wire
protocol for one consumer. If the model keys ever need a pod of their own,
this design's route and record types move there unchanged.

## What is not yet verified

Step 0 of the build order settles these. A "no" to any of them changes
this design before code is written.

- That rig 0.40's `CompletionModel` trait can be implemented from outside
  the crate, with streaming.
- That rig's Responses provider handles tool calls.
- That Muse does generic tool calling. Meta documents only its web-search
  grounding tool; LiteLLM's provider page, not Meta, is the source for
  `/chat/completions` being served at `api.meta.ai/v1`.
- That Meta's Model API is open to Scout's billing entity: coverage
  describes the public preview as US developers'.
- Jev's own API: its request, its response, and how options are put to
  it. Everything said of Jev here comes from coverage and OpenRouter's
  page, not from TypeSafe's documentation.

## The pieces

A new module, `scout-core/src/llm/`, one file per piece. Nothing outside
it knows which provider answered.

| piece | what it does |
|---|---|
| **Target** | One model at one provider: base URL, key, API shape (`chat` or `responses`), model id, list prices, what it can do (`tools`, `images`), and extra request parameters passed through as they are |
| **Tier** | A named, ordered list of targets — `cheap`, `standard`, `strong`. The order is the failover order |
| **Role** | Who is asking: `main`, `flight`, `wrap_up`, or a side call (`title`, `continuation`, `extract`, `photo`, `page`, `delivery`). Each has a default tier, the tiers Jev may pick from, a fallback tier, and what it needs of a target |
| **Chooser** | Asks Jev for a tier. Returns the role's default if Jev is slow, down or unsure |
| **GatewayModel** | Implements rig's `CompletionModel`. Agents are built on it. Runs the retry and failover loop over a tier's targets |
| **Backend** | How a target is reached: rig's chat provider, rig's Responses provider, or a scripted one for tests |
| **Breaker** | Remembers which targets are failing and skips them for a while |
| **AnswerCache** | Stored answers of side calls, in DuckDB |
| **Recorder** | Writes one row per target tried and updates `/metrics` |

## How a run flows

```
message arrives
   │
   ▼
Chooser ──(Jev: role + message + recent history)──► tier      [once per run]
   │
   ▼
GatewayModel(role, tier)  ◄── the rig agent calls it once per turn
   │
   ├─ side call?  AnswerCache hit ──► return, recorded as cached
   │
   ├─ take the first target of the tier the Breaker allows
   ├─ call it through its Backend
   ├─ on failure before any content: retry, then the next target
   │
   ▼
Recorder: one row (role, target, tokens, time, outcome, tries)
```

Two rules:

- **A run sticks to its target.** Once a turn succeeds on a target, the
  run's later turns go to it first, so the provider's prompt cache keeps
  working. If it fails mid-run, the run moves to the next target and
  sticks there.
- **Side calls skip the Chooser.** Each side call has a fixed tier. Only
  `main` and `flight` are chosen.

## Failure policy

| what the target did | same target again | next target | breaker |
|---|---|---|---|
| Connection refused, 5xx, 429 | Up to 2 more tries, waiting as `retry.rs` does, `Retry-After` honoured | Yes, after the tries | One failure |
| No first byte within the first-byte limit | No | Yes | One failure |
| 401 / 403 | No | Yes | Opens at once; logged as an error |
| 400 (too long, unsupported feature) | No | Yes | Not counted: the request is at fault |
| A side call answered with reasoning only | No | Yes, once | Not counted |
| The stream died after content was sent on | No | No | One failure |

**The first-content rule.** A call may move to another target only until
its first text or tool-call fragment has been handed to rig. After that
the reader may have seen it; the error surfaces, and `run.rs`'s salvage
and wrap-up take over as they do today.

**Deadlines.** Every gateway call takes a deadline from its caller and
does not start a try it cannot finish.

- The first-byte limit is 20 s for an agent's turn, so two targets can
  fail and a third answer inside the 90 s stall guard.
- A side call keeps its 30 s or 60 s budget, which now covers all its
  tries together.
- The repair turn and the link correction go through the gateway like any
  other call, which gives them the deadline the board says they lack.

**When a tier runs out.** The call falls to the role's fallback tier. When
that is exhausted too, the run fails as it does now.

**The breaker.** Per target, in memory, per process. Three failures in a
row open it for 30 s. When the time is up one call goes through as a
probe: success closes it, failure doubles the wait, up to 5 minutes. An
open target is skipped without spending any of the deadline.

**Moving mid-run.** A run that changes target between turns takes its
history along as rig's generic messages. Reasoning blocks are dropped —
they are a provider's own — and text, tool calls and tool results are
kept.

**Capabilities.** A role says what it needs. At start-up, a tier a role
can reach that holds no target able to serve it is a configuration error.

**Jev.** One try, a 1 s limit, no retry. A timeout, an error, or a top
score under the confidence threshold means the role's default tier, with
the reason recorded.

**What the reader sees.** Nothing, when a failover works. The `/debug`
trace names the target that failed and the one that answered.

The numbers here — 2 retries, 20 s, three failures, 30 s to 5 minutes,
1 s for Jev — are starting values held in config. None is a measurement.

## Caching

### The provider's prompt cache

MiniMax, Meta and OpenAI each cache a repeated prefix on their own, with
no marker in the request. The gateway's part is to not break that, and to
measure it.

- A run sticks to its target, and Jev chooses per run, not per turn.
- Preamble, tools and history go through unchanged and in the same order
  on every try.
- A target's extra request parameters cover a provider's own hints —
  Meta's 24-hour retention setting, say — without the gateway knowing each.

The cost accepted: two runs in one thread can land on different tiers, and
the first turn on the new model starts cold. Every call's row carries its
cached input tokens, so the hit rate reads by target, by role, and for
first turns against later ones. That is what will say whether Jev's
switching loses more in cache than it saves in price.

### Stored answers for side calls

| side call | stored | kept | why |
|---|---|---|---|
| `page` | yes | 30 days | The inbox worker retries; the same page is read again |
| `extract` | yes | 30 days | The same retries, the same mail |
| `delivery` | yes | 7 days | A shop's terms change. Sits under the `shop_delivery` table, for pages it has no row for |
| `photo` | yes | 30 days | Cheap to keep, sometimes resent |
| `title`, `continuation` | no | — | The input never repeats, and `continuation` depends on the moment |

**The key** is a SHA-256 over the call, the tier, the preamble and the
whole prompt, an image's bytes included. The tier is in the key and the
model is not: the targets of one tier are treated as interchangeable, and
a change of tier never serves the old tier's answers.

**The table**, `model_answers`: the key, the call, the tier, the model
that answered, the answer, the tokens the original call used, when it was
written, when it expires.

- The prompt is not stored, only its hash.
- An answer can hold a person's data — a booking read into JSON — in the
  same database as the mail it was read from. Nothing is newly exposed.
- Only an `ok` answer is stored: never an error, a timeout, or a reply
  that was all reasoning.
- Core's hourly tick deletes what has expired.
- A hit is recorded as a model call with the outcome `cached`, no tokens
  spent, and the original call's tokens as tokens saved.

Left out: one in-flight call shared between two identical requests, and a
way for a caller to demand a fresh answer. Neither has a known need.

## Statistics and monitoring

### `model_calls`: one row per target tried

A call that fails over leaves two rows, the failed one and the one that
answered. Retries on one target are a count on its row.

| group | columns |
|---|---|
| Who asked | run id and account id (both empty outside a run, as in the inbox worker), role, start time |
| Where it went | tier, how the tier was picked (`jev`, `default`, `fallback`, `fixed`), provider, model, API shape, position in the failover order |
| How it ended | outcome (`ok`, `cached`, `empty`, `failed`, `timeout`), error kind (`429`, `5xx`, `connect`, `auth`, `bad_request`, `first_byte`, `stream`), tries |
| How long | milliseconds to the first byte, milliseconds in all |
| What it cost | input, cached, output and reasoning tokens; tokens saved; cost in USD |

- Cost is list price, worked out when the row is written from the
  target's prices in config, so a later price change rewrites nothing.
- No prompt and no answer is stored here. `/debug`'s traces remain the
  place for content.
- Kept 90 days, the window `/stat` reads, and pruned by the hourly tick.
- The per-run sums in `runs` stay; they come from the same usage numbers.

### `model_choices`: one row per Jev decision

Run id, role, the tier chosen, its score, all the scores, whether the
choice was used, why not when it was not (`timeout`, `error`, `unsure`,
`shadow`), how long Jev took, and what the Jev call cost.

**Shadow mode.** The chooser is `off`, `shadow` or `on`. In `shadow` Jev
is asked and its answer recorded, and the role's default tier is used: a
week of what Jev would have picked beside what the default model did,
before any run depends on it.

### `/metrics`

| series | labels |
|---|---|
| `scout_model_calls_total` | role, provider, model, outcome |
| `scout_model_call_tokens_total` | role, provider, model, kind |
| `scout_model_cost_usd_total` | role, provider, model |
| `scout_model_call_seconds` (histogram; first byte, and total) | provider |
| `scout_model_failovers_total` | role, from, to |
| `scout_model_breaker_open` (gauge) | provider, model |
| `scout_model_choices_total` | role, tier, outcome |
| `scout_model_answer_cache_total` | call, outcome (`hit`, `miss`, `stored`) |

The three `scout_side_call_*` series go: a side call is a role like any
other. `docs/2026-10-17-side-provider-trial.md` and `scripts/metrics.sh`
are brought to the new names. `scout_model_tokens_total` stays.

### In Telegram

- `/metrics`: the Providers line gains model failovers and any open
  breaker.
- `/stat`: a Models section over the window asked for — per model, its
  calls, tokens, cached share, failure rate and cost — and a line for
  Jev: choices by tier, and the share that fell to the default.

### Logs

`warn` when a breaker opens and when a call fails over. `error` on an
auth failure and when a role's tiers are all exhausted.

Left out: an alert pushed to the admin, a dashboard, an export to an
outside tool. The rows and series above are what any of them would read.

## Configuration

Targets, tiers and roles are structured, so they are a file. Secrets stay
in `.env`.

- `LLM_CONFIG` names a TOML file. A key is given as the name of its
  environment variable, so the file holds no secret and is checked in.
- With `LLM_CONFIG` unset, the routes are built from today's variables —
  `LLM_*`, `FLIGHT_MODEL`, `SIDE_LLM_*` — one target per distinct model.
  A self-hoster who changes nothing has today's behaviour, with retries
  and statistics.

The shape of the file. The names, the URL and what is in each tier are
there to show the shape and are not a proposed line-up:

```toml
[chooser]
mode = "shadow"            # off | shadow | on
key_env = "JEV_API_KEY"
confidence = 0.6

[[target]]
name = "minimax-m3"
base_url = "https://api.minimax.io/v1"
key_env = "LLM_API_KEY"
api = "chat"               # chat | responses
model = "minimax-m3"
can = ["tools", "images"]
price = { input = 0.0, cached = 0.0, output = 0.0 }   # USD per million

[tier]
cheap    = ["muse-spark", "minimax-m3"]
standard = ["minimax-m3", "muse-spark"]
strong   = ["gpt-luna", "minimax-m3"]

[role.main]
default = "standard"
choose_from = ["cheap", "standard", "strong"]
fallback = "standard"
needs = ["tools"]

[role.title]
default = "cheap"
fallback = "standard"
```

The failure policy's numbers live in the same file, under a `[limits]`
table, each with the default this document gives.

## What changes in the existing code

| where | change |
|---|---|
| `llm/` (new) | `target`, `route`, `gateway`, `backend`, `breaker`, `chooser`, `answers`, `record`, `config` — a file each |
| `agent.rs` | `LlmClient` and `llm_client` go. `AgentDeps` carries the gateway in place of `llm` and `side`. `side_call` keeps its signature and becomes a thin call into the gateway |
| `run.rs` | Asks the chooser when a run starts. `chat_counted` takes the gateway's model type. The stall guard and the run budget are untouched |
| `flights.rs`, `specialist.rs` | The specialist is already generic over its model. The flight desk asks the chooser with its brief |
| `store.rs` | Three schema steps: `model_calls`, `model_choices`, `model_answers`. Their queries go in a new file beside it; `store.rs` is 14,700 lines already |
| `metrics.rs`, `stats.rs` | The new series and the Models section |
| `config.rs` | Reads `LLM_CONFIG`, or builds the routes from the old variables |

## Testing

- **Unit.** The breaker's states with an injected clock; route and
  capability checks at load; the cache key; the cost sum.
- **The gateway against `wiremock`**, as the code already tests its
  providers: a 500 and then a second target answers; a 429 with
  `Retry-After`; no first byte in time; a stream that dies after content
  does not fail over; a run sticks to its target; history crosses targets
  without its reasoning blocks.
- **The chooser.** Jev slow, Jev unsure, shadow mode: each ends on the
  default tier with its reason recorded.
- **A test that reads the source**, like
  `every_paid_provider_sends_through_the_retry`: nothing outside `llm/`
  builds a rig provider client.
- **By hand, as scripts** in the manner of `prompt-cache-probe.py`: tool
  calling on Muse through both API shapes; whether each provider reports
  cached tokens; Jev's real request and response.

## The order to build it in

Each step deploys on its own and leaves Scout working.

0. **Probes.** Everything under "What is not yet verified".
1. **The gateway with one target**, built from today's variables, writing
   `model_calls` and the new series. No change in behaviour.
2. **Retry, breaker, failover**, and the config file with a second target.
3. **Stored answers** for side calls.
4. **The Responses shape**, and Muse as a target.
5. **The chooser in shadow**; a reading after a week; then `on`.

One design, more than one implementation plan: steps 0 to 2 are the first
plan, and the others are written once those are live.

## What building steps 1 and 2 changed

Found while building and in review, 2026-12-04. Where this section and
the ones above disagree, this one is what the code does. The plan's own
table of departures is in
`docs/superpowers/plans/2026-12-04-llm-gateway-steps-0-2.md`.

- **A breaker passes a target over for another, never for nothing.** When
  every target of a role is shut, the order is tried anyway. With one
  target, shutting it would have turned three failures of one kind of
  call — a page that would not be read — into every call failing for as
  long as the breaker waited; a test of the inbox worker caught it.
- **A probe is not a flag.** A call about to try a target whose wait is
  over shuts it for one more wait while it finds out. A probe that never
  reports — the caller gave up, the answer neither counted nor cleared —
  costs that one wait. Being listed for a call that another target then
  answered is not a probe at all.
- **A stream clears a target's failures at its end, not at its first
  chunk.** Otherwise a target whose streams begin and then break would
  clear its own count every time.
- **Once a run has changed target, reasoning stays out of its history**
  on every later turn, not only on the turn of the move.
- **With no file, the first-chunk limit is 120 s**, past the run's 90 s
  stall guard, so a slow first answer on the one target ends as it did
  before the gateway — the guard, then the write-up — and not as an
  error. A file's `first_byte_secs` is its own, 20 s unless it says.
- **A try tells the stall guard the run is alive**, so a call working
  through two targets is not cut at 90 s for being quiet.
- **Error kinds.** A refused or reset connection before a stream's first
  chunk is `connect` and is tried again; rig reports it without a
  status. A 402 or a 404 is `refused` and shuts the target at once, as a
  401 does. A 403 counts and does not shut at once: it may be one
  prompt. A whole answer that did not come in time is `answer`, not
  `first_byte`.
- **The file is checked for more.** A limit of zero seconds and a
  `base_url` that is no address are refused at start-up.
- **The deploy restarts the pod when the routes changed** and the image
  did not, since the file is read once at start.

## What building step 5 changed

Where this section and the ones above disagree, this one is what the
code does. The plan is
`docs/superpowers/plans/2026-12-04-llm-gateway-step-5-chooser.md`.

- **Jev's API was read and tried**: `POST /v1/systemone`, a `choice`
  question whose criteria are the tiers and a sentence on each. 0.2 s an
  answer, $0.042 a million input tokens.
- **The model asks, not the run.** A `GatewayModel` puts the question on
  its first call, from that call's request, and keeps the answer. The
  flight desk's agent is built before its brief exists; its first request
  holds the brief.
- **A chosen tier falls to the role's default tier, then its fallback.**
- **Tiers are described in the file**, under `[chooser.describe]`.
- **Shadow is never waited for.**
- **What is sent**: the run's prompt, to 4,000 characters, and the four
  turns before it, to 400 each. Not the preamble, not tool results. The
  prompt is the person's message with whatever note a channel put around
  it; the flight desk's is the main model's brief, which can repeat what
  the profile says. So "never the profile" is true of the preamble only.
- **The flight desk is asked per brief.** Its agent lives for the whole
  main run; a request of its with no answer in it yet is a new call of
  the desk, a new question, and is not held to the last call's target.
- **A run that was chosen a tier sends no reasoning from its history**:
  the thread's last run may have been chosen another target.
- **The row is written behind the run**, and the shadow task holds no
  part of the run's trace.
- **Refused at start-up**: a chooser with no `choose_from` anywhere, the
  same tier twice, a sentence about no tier, a limit over 5 s, an
  address that is not https.
- **Left for later**: the `/stat` line for Jev.

## What building step 3 changed

Where this section and the ones above disagree, this one is what the
code does. The plan is
`docs/superpowers/plans/2026-12-06-llm-gateway-step-3-stored-answers.md`.

- **The store sits above the model, in `side_call_with`.** It looks
  before an agent is built and keeps after the caller has read the
  answer. The `GatewayModel` only remembers who last answered it.
- **An answer is kept when its caller says so.** `side_call_with` takes a
  reader: `Keep`, `Once`, or an error. A reply that was not the JSON
  asked for is `Unread`, kept nowhere, and the retry asks again.
- **A kept answer its caller can no longer read is dropped** and the
  model asked: counted as `dropped`.
- **A page and an extraction are kept one day, not thirty.** They serve
  the three tries of one mail, five minutes apart. An extraction is kept
  only when it found a booking: a file sent again after nothing was
  found is asked again, as `inbox.rs` already promised.
- **A delivery answer is kept only when it settled the matter**: a cost
  the page bears out, or a plain no. One that left the terms open is
  asked again, since the desk re-reads those after two days because the
  model gets them wrong.
- **A kept answer counts as a hit once its caller has read it**, not
  when it is found.
- **The table also holds the provider**, for the `cached` row.
- **A hit's row** has the tier and model of the first call, no tries, no
  tokens, no cost, and the first call's input and output tokens as
  tokens saved.
- **Side calls carry no account**, so neither do kept answers.
- **The hourly prune takes each table on its own**: one that fails no
  longer leaves the others unpruned.
