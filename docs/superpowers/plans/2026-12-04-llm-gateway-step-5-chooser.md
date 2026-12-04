# LLM Gateway Step 5 — The Chooser (Jev) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> This repository's owner prefers another executor: one `muse exec` per file-disjoint task, Claude wiring, compiling, reviewing and committing. The waves for that are at the end.

**Goal:** Ask Jev, TypeSafe's decision model, which tier a run should go to — once per run for the main agent and once per call of the flight desk — first in shadow, where the answer is only recorded, then live.

**Architecture:** A `Chooser` in `scout-core/src/llm/` speaks Jev's `POST /v1/systemone` over `reqwest`. A `GatewayModel` asks it lazily, on the first model call it makes, with what that call's request holds: the last user message and a little of what came before. The answer is kept for the life of that model, so a run is asked once. `Routes` learns, per chosen role, the hops for each tier Jev may pick. Every decision leaves a `model_choices` row and a `scout_model_choices_total` count.

**Tech Stack:** Rust, rig-core 0.40, reqwest 0.13, DuckDB, wiremock 0.6, TOML config (`LLM_CONFIG`).

**Spec:** `docs/superpowers/specs/2026-12-04-llm-gateway-design.md` — "The pieces" (Chooser), "Failure policy" (Jev), "`model_choices`", "Configuration".

---

## What was measured before this was written

On 2026-12-04, with the owner's key, against `https://api.typesafe.ai`:

- `GET /v1/models` → 200, `{"models":[{"name":"jev-latest",…},{"name":"jev-preview",…}]}`.
- `POST /v1/systemone` with `Authorization: Bearer <key>` and one `choice` question → 200 in **0.19–0.21 s**, three times:

  ```json
  {"model":"jev-1.14.0","answers":{"tier":{"type":"choice","choice":"standard","confidence":1.0,"probabilities":{"cheap":0.0,"standard":1.0}}},"usage":{"input_tokens":394,"output_tokens":31}}
  ```

- An unknown model → 400, `{"detail":{"error_type":"api_usage_error","message":"Unknown model: nope"}}`.
- Price, from TypeSafe's models page: $0.042 per million input tokens, output free. A choice of this size costs about $0.000017.
- The key starts `apikey_`, not the `ts_` third-party guides show.

So the spec's 1 s limit has room to spare, and the request and response below are the real ones.

## Where this departs from the spec

| the spec says | this plan does | why |
|---|---|---|
| `run.rs` asks the chooser when a run starts; the flight desk asks with its brief | The `GatewayModel` asks on its first call, from that call's request | The flight agent is built before its brief exists. The first request holds the message or the brief either way, and `run.rs` and `flights.rs` are not touched |
| A chosen tier that runs out falls to the fallback tier | Chosen tier, then the role's default tier, then its fallback | A role with no fallback would otherwise fail a run its default tier could have answered |
| `[role.x] needs = […]` in the file | Still in code (`Role::needs`), as steps 1–2 left it | Unchanged from the first plan |
| Tiers are described nowhere | `[chooser.describe]` holds one sentence per tier, required for every tier in a `choose_from` | Jev picks between labels by their descriptions; a bare name is a guess |
| Shadow mode is asked and recorded | And never waited for: the question is sent in the background | Shadow must not add even 0.2 s to a run |
| `/stat` gains a line for Jev | Deferred, with the Models section | The first reading is taken from `/metrics` |

One more thing the spec does not say and an operator must know: **the chooser sends the user's message, and up to four earlier turns cut to 400 characters each, to TypeSafe.** The preamble, the profile facts and tool results are not sent. This goes in the README.

## File structure

| file | responsibility |
|---|---|
| `scripts/jev-probe.py` (new) | The measurement above, repeatable |
| `crates/scout-core/src/store/model_choices.rs` (new) | `ModelChoiceRow`, write, read, prune |
| `crates/scout-core/src/store.rs` | Schema step 30; `mod model_choices` |
| `crates/scout-core/src/metrics.rs` | `scout_model_choices_total` |
| `crates/scout-core/src/llm/config.rs` | `[chooser]`, `[chooser.describe]`, `choose_from` |
| `crates/scout-core/src/llm/route.rs` | The hops of each tier a role may be chosen for |
| `crates/scout-core/src/llm/chooser.rs` (new) | Jev's request and response; what is sent |
| `crates/scout-core/src/llm/gateway.rs` | Asks once per model; records; routes by the answer |
| `crates/scout-core/src/llm/mod.rs`, `core.rs` | Wiring; hourly prune |
| `deploy/llm.example.toml`, `.env.example`, `README.md`, the spec, `docs/BOARD.md` | The operator's side |

---

### Task 1: The probe, as a script

**Files:**
- Create: `scripts/jev-probe.py`

- [ ] **Step 1: Write the script**

```python
#!/usr/bin/env python3
"""Ask Jev one routing question three times and print what came back.

The key is read from the environment (JEV_API_KEY, or JDEV_API_KEY):
.env cannot be sourced, so pass it on the line —

    JEV_API_KEY=$(sed -n 's/^JEV_API_KEY=//p' .env) python3 scripts/jev-probe.py

Sends one made-up message and nothing of anyone's. Counts and timings only.
"""
import json
import os
import sys
import time
import urllib.error
import urllib.request

KEY = os.environ.get("JEV_API_KEY") or os.environ.get("JDEV_API_KEY")
BASE = (os.environ.get("JEV_BASE_URL") or "https://api.typesafe.ai").rstrip("/")
MODEL = os.environ.get("JEV_MODEL") or "jev-latest"

QUESTION = {
    "model": MODEL,
    "state": {
        "asked_of": "main",
        "message": "Find me the cheapest return flight from Amsterdam to Lisbon in March, "
                   "flexible by two days, and compare it with taking the train.",
        "earlier": [],
    },
    "questions": {
        "tier": {
            "type": "choice",
            "instructions": "Scout is a shopping and travel assistant that answers with tools. "
                            "Which kind of model should answer this message?",
            "criteria": {
                "cheap": "A short or simple request: one lookup, a greeting, a follow-up that needs little reasoning.",
                "standard": "A request that needs several tool calls, a comparison or a plan.",
            },
        }
    },
}


def call(method, path, body=None):
    request = urllib.request.Request(
        BASE + path,
        data=json.dumps(body).encode() if body else None,
        method=method,
        headers={"Authorization": "Bearer " + KEY, "Content-Type": "application/json", "User-Agent": "scout-probe"},
    )
    started = time.time()
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.read().decode(), time.time() - started
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()[:500], time.time() - started


def main():
    if not KEY:
        sys.exit("set JEV_API_KEY (see the top of this file)")
    status, body, took = call("GET", "/v1/models")
    print(f"models: {status} {took:.2f}s {body[:300]}")
    for _ in range(3):
        status, body, took = call("POST", "/v1/systemone", QUESTION)
        print(f"choice: {status} {took:.2f}s {body[:500]}")


if __name__ == "__main__":
    main()
```

- [ ] **Step 2: Check it parses and refuses politely with no key**

Run: `python3 -m py_compile scripts/jev-probe.py && env -u JEV_API_KEY -u JDEV_API_KEY python3 scripts/jev-probe.py; echo "exit $?"`
Expected: `set JEV_API_KEY (see the top of this file)` and `exit 1`.

If `scripts/scripts-parse.test.sh` lists scripts by name, add this one; run `bash scripts/scripts-parse.test.sh` and expect it to pass.

- [ ] **Step 3: Commit**

```bash
git add scripts/jev-probe.py scripts/scripts-parse.test.sh
git commit -m "chore(llm): the probe that asked Jev one routing question"
```

---

### Task 2: `model_choices` in the store

**Files:**
- Create: `crates/scout-core/src/store/model_choices.rs`
- Modify: `crates/scout-core/src/store.rs` (line 8–9 `mod`/`use`; `MIGRATIONS` after the `model_calls` table near line 612; a new step constant after `STEP_29_MODEL_CALLS` near line 1867; the step list near line 1914; every `schema_version().unwrap(), 29`)

- [ ] **Step 1: Write the failing tests** — the whole new file, tests included

```rust
//! One row per question put to the chooser.

use super::{minutes_ago, Store};
use anyhow::Result;
use duckdb::params;

/// What the chooser was asked for one run, and what came of it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelChoiceRow {
    pub run_id: Option<i64>,
    pub account_id: Option<i64>,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub asked_at: String,
    pub role: String,
    /// `shadow` or `on`.
    pub mode: String,
    /// The tier the role uses when nobody chooses.
    pub default_tier: String,
    /// What the chooser picked; nothing when it never answered.
    pub tier: Option<String>,
    pub confidence: Option<f64>,
    /// Every tier's probability, as the JSON object the chooser sent.
    pub scores: Option<String>,
    /// Whether the run went where the chooser said.
    pub used: bool,
    /// Why not, when it did not: `shadow`, `unsure`, `timeout`, `error`.
    pub reason: Option<String>,
    pub took_ms: i64,
    pub input_tokens: i64,
    pub cost_usd: f64,
}

impl Store {
    pub fn record_model_choice(&self, row: &ModelChoiceRow) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO model_choices (run_id, account_id, asked_at, role, mode, default_tier, tier, confidence, scores,
                                        used, reason, took_ms, input_tokens, cost_usd)
             VALUES (?, ?, CAST(? AS TIMESTAMP), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row.run_id, row.account_id, row.asked_at, row.role, row.mode, row.default_tier, row.tier, row.confidence, row.scores,
                row.used, row.reason, row.took_ms, row.input_tokens, row.cost_usd
            ],
        )?;
        Ok(())
    }

    /// Every row, oldest first.
    pub fn model_choices(&self) -> Result<Vec<ModelChoiceRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT run_id, account_id, strftime(asked_at, '%Y-%m-%d %H:%M:%S.%g'), role, mode, default_tier, tier, confidence, scores,
                    used, reason, took_ms, input_tokens, cost_usd
             FROM model_choices ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ModelChoiceRow {
                run_id: r.get(0)?, account_id: r.get(1)?, asked_at: r.get(2)?, role: r.get(3)?, mode: r.get(4)?,
                default_tier: r.get(5)?, tier: r.get(6)?, confidence: r.get(7)?, scores: r.get(8)?,
                used: r.get(9)?, reason: r.get(10)?, took_ms: r.get(11)?, input_tokens: r.get(12)?, cost_usd: r.get(13)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Drops rows older than `keep_days`. Returns how many went.
    pub fn prune_model_choices(&self, keep_days: i64) -> Result<usize> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_choices WHERE asked_at < CAST(? AS TIMESTAMP)", params![minutes_ago(keep_days * 1440)])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn row() -> ModelChoiceRow {
        ModelChoiceRow {
            run_id: Some(7),
            account_id: Some(3),
            asked_at: "2026-12-04 10:00:00.250".into(),
            role: "main".into(),
            mode: "shadow".into(),
            default_tier: "standard".into(),
            tier: Some("cheap".into()),
            confidence: Some(0.82),
            scores: Some(r#"{"cheap":0.82,"standard":0.18}"#.into()),
            used: false,
            reason: Some("shadow".into()),
            took_ms: 190,
            input_tokens: 394,
            cost_usd: 0.0000165,
        }
    }

    #[test]
    fn a_choice_is_kept_as_it_was_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("choices.duckdb")).unwrap();

        store.record_model_choice(&row()).unwrap();
        let mut silent = row();
        (silent.tier, silent.confidence, silent.scores, silent.reason) = (None, None, None, Some("timeout".into()));
        silent.run_id = None;
        store.record_model_choice(&silent).unwrap();

        let kept = store.model_choices().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], row(), "in the order they were written");
        assert_eq!((kept[1].tier.as_deref(), kept[1].reason.as_deref(), kept[1].run_id), (None, Some("timeout"), None));
    }

    #[test]
    fn choices_past_their_keep_are_pruned_and_the_rest_stay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("choices.duckdb")).unwrap();
        let mut old = row();
        old.asked_at = "2020-01-01 00:00:00.000".into();
        store.record_model_choice(&old).unwrap();
        let mut fresh = row();
        fresh.asked_at = chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
        store.record_model_choice(&fresh).unwrap();

        assert_eq!(store.prune_model_choices(90).unwrap(), 1);
        assert_eq!(store.model_choices().unwrap().len(), 1);
    }
}
```

In `store.rs`, beside the existing pair at lines 8–9:

```rust
mod model_choices;
pub use model_choices::ModelChoiceRow;
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib store::model_choices`
Expected: FAIL — `Catalog Error: Table with name model_choices does not exist`.

- [ ] **Step 3: Add the table, twice, and the step**

In `MIGRATIONS`, straight after the `model_calls` table's closing `);` (near line 630), and again as a new constant after `STEP_29_MODEL_CALLS`:

```rust
const STEP_30_MODEL_CHOICES: &str = r#"
CREATE SEQUENCE IF NOT EXISTS model_choices_id_seq;
CREATE TABLE IF NOT EXISTS model_choices (
    id BIGINT PRIMARY KEY DEFAULT nextval('model_choices_id_seq'),
    run_id BIGINT, account_id BIGINT,
    asked_at TIMESTAMP NOT NULL,
    role TEXT NOT NULL, mode TEXT NOT NULL, default_tier TEXT NOT NULL,
    tier TEXT, confidence DOUBLE, scores TEXT,
    used BOOLEAN NOT NULL, reason TEXT,
    took_ms BIGINT NOT NULL,
    input_tokens BIGINT NOT NULL, cost_usd DOUBLE NOT NULL
);
"#;
```

(The copy inside `MIGRATIONS` is the same SQL without the `const` wrapper, as `model_calls` is written there.)

In the step list, after `(29, Step::Sql(STEP_29_MODEL_CALLS)),`:

```rust
        (30, Step::Sql(STEP_30_MODEL_CHOICES)),
```

Then bring every version assertion along:

```bash
sed -i '' 's/schema_version().unwrap(), 29/schema_version().unwrap(), 30/' crates/scout-core/src/store.rs
grep -n '"29"\|, 29)\|== 29' crates/scout-core/src/store.rs
```

Expected from the grep: nothing that names 29 as the latest step. Whatever it does print is brought to 30 by hand.

- [ ] **Step 4: Run the store's tests**

Run: `cargo test -p scout-core --lib store::`
Expected: PASS, the two new tests among them.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/store.rs crates/scout-core/src/store/model_choices.rs
git commit -m "feat(store): model_choices, one row per question put to the chooser"
```

---

### Task 3: The series

**Files:**
- Modify: `crates/scout-core/src/metrics.rs` (the field beside `model_failovers` near line 178; its `Counter::new` near line 210; a method after `model_failover` near line 339; its `render` line near line 392)

- [ ] **Step 1: Write the failing test** — in `metrics.rs`'s `tests` module

```rust
    #[test]
    fn a_model_choice_is_counted_by_role_tier_and_what_came_of_it() {
        let m = Metrics::default();
        m.model_choice("main", "cheap", "used");
        m.model_choice("main", "cheap", "used");
        m.model_choice("flight", "none", "timeout");

        let out = m.render();
        assert!(out.contains("scout_model_choices_total{role=\"main\",tier=\"cheap\",outcome=\"used\"} 2"), "{out}");
        assert!(out.contains("scout_model_choices_total{role=\"flight\",tier=\"none\",outcome=\"timeout\"} 1"), "{out}");
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib a_model_choice_is_counted`
Expected: FAIL to compile — `no method named model_choice`.

- [ ] **Step 3: Add the counter**

The field, after `model_failovers: Counter,`:

```rust
    model_choices: Counter,
```

Its construction, after `model_failovers: Counter::new(&["role", "from", "to"]),`:

```rust
            model_choices: Counter::new(&["role", "tier", "outcome"]),
```

The method, after `model_failover`:

```rust
    /// The chooser was asked for `role` and said `tier` (`none` when it
    /// said nothing): `used`, or why not — `shadow`, `unsure`, `timeout`,
    /// `error`.
    pub fn model_choice(&self, role: &str, tier: &str, outcome: &str) {
        self.model_choices.add(&[role, tier, outcome]);
    }
```

The render line, after the `scout_model_failovers_total` one:

```rust
        self.model_choices.render(&mut out, "scout_model_choices_total", "Questions put to the chooser, by role, the tier it picked (none when it did not answer) and what came of it: used, shadow (recorded only), unsure (under the confidence asked for), timeout, error.");
```

- [ ] **Step 4: Run the metrics tests**

Run: `cargo test -p scout-core --lib metrics::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/metrics.rs
git commit -m "feat(metrics): scout_model_choices_total"
```

---

### Task 4: The file learns `[chooser]` and `choose_from`

**Files:**
- Modify: `crates/scout-core/src/llm/config.rs`

- [ ] **Step 1: Write the failing tests** — in `config.rs`'s `tests` module

```rust
    const CHOSEN: &str = r#"
[chooser]
mode = "shadow"
key_env = "JEV_API_KEY"
confidence = 0.7

[chooser.describe]
cheap = "A short or simple request."
standard = "Several tool calls, a comparison or a plan."

[role.main]
default = "standard"
choose_from = ["cheap", "standard"]
"#;

    fn chosen(extra: &str) -> String {
        TWO.replace("[role.main]\ndefault = \"standard\"\n", "") + CHOSEN + extra
    }

    fn keys_with_jev(name: &str) -> Option<String> {
        if name == "JEV_API_KEY" { Some("jk".into()) } else { keys(name) }
    }

    #[test]
    fn a_chooser_is_read_with_its_defaults_and_what_each_tier_is_for() {
        let layout = Layout::parse(&chosen(""), &keys_with_jev).unwrap();
        let chooser = layout.chooser.expect("the file names a chooser");

        assert!(!chooser.live, "shadow only records");
        assert_eq!((chooser.api_key.as_str(), chooser.base_url.as_str(), chooser.model.as_str()), ("jk", "https://api.typesafe.ai", "jev-latest"));
        assert!((chooser.confidence - 0.7).abs() < 1e-9);
        assert_eq!(chooser.timeout, Duration::from_millis(1000));
        assert!((chooser.price_input - 0.042).abs() < 1e-9);
        assert_eq!(chooser.describe["cheap"], "A short or simple request.");
        assert_eq!(layout.roles["main"].choose_from, vec!["cheap".to_string(), "standard".to_string()]);
        assert!(layout.roles["title"].choose_from.is_empty());
    }

    #[test]
    fn a_chooser_that_is_off_is_no_chooser_and_needs_no_key() {
        let text = chosen("").replace("mode = \"shadow\"", "mode = \"off\"").replace("JEV_API_KEY", "NO_SUCH_KEY");
        assert!(Layout::parse(&text, &keys_with_jev).unwrap().chooser.is_none());
        assert!(Layout::parse(TWO, &keys).unwrap().chooser.is_none(), "nor is a file that never mentions one");
    }

    #[test]
    fn what_is_wrong_with_a_chooser_is_said_at_start_up() {
        let broken = |from: &str, to: &str| Layout::parse(&chosen("").replace(from, to), &keys_with_jev).err().map(|e| format!("{e:#}")).unwrap_or_default();

        assert!(broken("mode = \"shadow\"", "mode = \"maybe\"").contains("maybe"));
        assert!(broken("key_env = \"JEV_API_KEY\"", "key_env = \"NO_SUCH_KEY\"").contains("NO_SUCH_KEY"));
        assert!(broken("confidence = 0.7", "confidence = 1.7").contains("confidence"));
        assert!(broken("confidence = 0.7", "confidence = 0.7\ntimeout_ms = 0").contains("timeout_ms"));
        assert!(broken("confidence = 0.7", "confidence = 0.7\nbase_url = \"typesafe\"").contains("base_url"));
        assert!(broken("mode = \"shadow\"", "mode = \"on\"").is_empty(), "on is a mode");
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib llm::config`
Expected: FAIL to compile — `no field chooser on type Layout`.

- [ ] **Step 3: Implement**

New public types, after `RoleSpec`:

```rust
/// The chooser as the file describes it, its key already looked up. A
/// file whose chooser is `off` has none.
#[derive(Debug, Clone, PartialEq)]
pub struct ChooserSpec {
    /// Whether a run goes where the chooser says. Otherwise the answer is
    /// only written down: shadow.
    pub live: bool,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    /// The least confidence an answer is followed at.
    pub confidence: f64,
    /// How long the one try may take.
    pub timeout: Duration,
    /// USD per million input tokens; output is free.
    pub price_input: f64,
    /// What each tier is for, in a sentence the chooser reads.
    pub describe: BTreeMap<String, String>,
}
```

`RoleSpec` gains a field:

```rust
pub struct RoleSpec {
    pub default: String,
    pub fallback: Option<String>,
    /// The tiers the chooser may send this role to. Empty: never asked.
    pub choose_from: Vec<String>,
}
```

`Layout` gains a field:

```rust
    pub chooser: Option<ChooserSpec>,
```

`FileToml` gains, after `limits`:

```rust
    chooser: Option<ChooserToml>,
```

New private types:

```rust
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChooserToml {
    mode: String,
    key_env: String,
    base_url: Option<String>,
    model: Option<String>,
    confidence: Option<f64>,
    timeout_ms: Option<u64>,
    price_input: Option<f64>,
    #[serde(default)]
    describe: BTreeMap<String, String>,
}
```

`RoleToml` gains:

```rust
    #[serde(default)]
    choose_from: Vec<String>,
```

In `Layout::parse`, before the `let roles = …` line:

```rust
        let chooser = match file.chooser {
            None => None,
            Some(c) => {
                let live = match c.mode.as_str() {
                    "off" => None,
                    "shadow" => Some(false),
                    "on" => Some(true),
                    other => bail!("[chooser] mode = {other:?}; it is off, shadow or on"),
                };
                match live {
                    None => None,
                    Some(live) => {
                        let base_url = c.base_url.unwrap_or_else(|| "https://api.typesafe.ai".to_string());
                        url::Url::parse(&base_url).with_context(|| format!("[chooser] base_url {base_url:?} is no address"))?;
                        let api_key = get(&c.key_env).filter(|v| !v.trim().is_empty()).with_context(|| format!("[chooser] {} is not set", c.key_env))?;
                        let confidence = c.confidence.unwrap_or(0.6);
                        if !(0.0..=1.0).contains(&confidence) {
                            bail!("[chooser] confidence = {confidence}; it is a share, from 0 to 1");
                        }
                        let timeout = Duration::from_millis(c.timeout_ms.unwrap_or(1000));
                        if timeout.is_zero() {
                            bail!("[chooser] timeout_ms = 0 would fail every question at once");
                        }
                        Some(ChooserSpec {
                            live,
                            base_url,
                            api_key,
                            model: c.model.unwrap_or_else(|| "jev-latest".to_string()),
                            confidence,
                            timeout,
                            price_input: c.price_input.unwrap_or(0.042),
                            describe: c.describe,
                        })
                    }
                }
            }
        };
```

And the last two lines of `parse` become:

```rust
        let roles =
            file.role.into_iter().map(|(name, r)| (name, RoleSpec { default: r.default, fallback: r.fallback, choose_from: r.choose_from })).collect();
        Ok(Self { targets, tiers: file.tier, roles, limits, chooser })
```

Any other place that writes a `RoleSpec { … }` or `Layout { … }` literal (search `crates/` for both) gains `choose_from: Vec::new()` or `chooser: None`.

- [ ] **Step 4: Run the config tests**

Run: `cargo test -p scout-core --lib llm::config`
Expected: PASS, the example-file test among them.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm/config.rs
git commit -m "feat(llm): the routes file names a chooser and the tiers it may pick"
```

---

### Task 5: The hops of a chosen tier

**Files:**
- Modify: `crates/scout-core/src/llm/route.rs`
- Test: `crates/scout-core/src/llm/config.rs` (its tests build `Routes` from text; the `CHOSEN` constant of Task 4 is reused)

- [ ] **Step 1: Write the failing tests** — in `config.rs`'s `tests` module

```rust
    #[test]
    fn a_chosen_tier_is_tried_first_then_the_default_then_the_fallback() {
        let text = chosen("").replace("choose_from = [\"cheap\", \"standard\"]", "choose_from = [\"cheap\", \"standard\"]\nfallback = \"standard\"");
        let routes = Routes::from_layout(&Layout::parse(&text, &keys_with_jev).unwrap()).unwrap();
        let names = |hops: &[crate::llm::route::Hop]| hops.iter().map(|h| (h.target.name.clone(), h.tier.clone(), h.picked)).collect::<Vec<_>>();

        assert_eq!(routes.choices(Role::Main), vec!["cheap".to_string(), "standard".to_string()]);
        assert_eq!(routes.choices(Role::Flight), routes.choices(Role::Main), "the flight desk uses main's when the file does not name it");
        assert!(routes.choices(Role::Title).is_empty() && routes.choices(Role::WrapUp).is_empty(), "nothing else is chosen for");
        assert_eq!(routes.default_tier(Role::Main), "standard");

        assert_eq!(
            names(routes.of_tier(Role::Main, "cheap").unwrap()),
            vec![("muse".into(), "cheap".into(), "jev"), ("m3".into(), "cheap".into(), "jev")],
            "the default tier adds nothing the chosen one already holds",
        );
        assert_eq!(names(routes.of_tier(Role::Main, "standard").unwrap())[0], ("m3".into(), "standard".into(), "jev"));
        assert!(routes.of_tier(Role::Main, "strong").is_none());
        assert!(routes.of_tier(Role::Title, "cheap").is_none());
    }

    #[test]
    fn what_is_wrong_with_a_choice_is_said_at_start_up() {
        let broken = |from: &str, to: &str| {
            let layout = Layout::parse(&chosen("").replace(from, to), &keys_with_jev).unwrap();
            Routes::from_layout(&layout).err().map(|e| format!("{e:#}")).unwrap_or_default()
        };

        assert!(broken("choose_from = [\"cheap\", \"standard\"]", "choose_from = [\"cheap\", \"strong\"]").contains("strong"));
        assert!(broken("choose_from = [\"cheap\", \"standard\"]", "choose_from = [\"cheap\"]").contains("two"));
        assert!(broken("cheap = \"A short or simple request.\"\n", "").contains("cheap"), "a tier the chooser may pick must be described");
        assert!(
            broken("[role.title]\ndefault = \"cheap\"", "[role.title]\ndefault = \"cheap\"\nchoose_from = [\"cheap\", \"standard\"]").contains("title"),
            "only main and flight are chosen for",
        );
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib llm::config`
Expected: FAIL to compile — `no method named choices`.

- [ ] **Step 3: Implement** — in `route.rs`

On `Role`, after `needs`:

```rust
    /// Whether a chooser may be asked which tier this role goes to: the
    /// two that run tools on a person's question. A side call's tier is
    /// fixed.
    pub fn chosen(self) -> bool {
        matches!(self, Role::Main | Role::Flight)
    }
```

`Routes` gains a map, and its doc comment a line:

```rust
/// Every role's targets, in the order they are tried — and, for a role a
/// chooser may be asked about, the order under each tier it may pick.
pub struct Routes {
    by_role: HashMap<Role, Vec<Hop>>,
    chosen: HashMap<(Role, String), Vec<Hop>>,
}
```

`Routes::new` and three new methods:

```rust
    pub fn new(by_role: HashMap<Role, Vec<Hop>>) -> Self {
        Self { by_role, chosen: HashMap::new() }
    }

    /// The same, with the hops of each tier a role may be chosen for.
    pub fn choosing(by_role: HashMap<Role, Vec<Hop>>, chosen: HashMap<(Role, String), Vec<Hop>>) -> Self {
        Self { by_role, chosen }
    }

    /// The tiers a chooser may send `role` to, by name. Empty for a role
    /// that is never chosen for.
    pub fn choices(&self, role: Role) -> Vec<String> {
        let mut tiers: Vec<String> = self.chosen.keys().filter(|(r, _)| *r == role).map(|(_, tier)| tier.clone()).collect();
        tiers.sort();
        tiers
    }

    /// `role`'s targets when `tier` was chosen for it.
    pub fn of_tier(&self, role: Role, tier: &str) -> Option<&[Hop]> {
        self.chosen.get(&(role, tier.to_string())).map(Vec::as_slice)
    }

    /// The tier `role` uses when nobody chooses.
    pub fn default_tier(&self, role: Role) -> &str {
        self.of(role).first().map(|hop| hop.tier.as_str()).unwrap_or("")
    }
```

In `from_layout`, replace everything from `let mut by_role = HashMap::new();` to the final `Ok(Self::new(by_role))` with:

```rust
        // One role's way through some tiers, in order: every target of
        // each that can serve the role, none of them twice.
        let through = |role: Role, tiers: &[(&String, &'static str)]| -> anyhow::Result<Vec<Hop>> {
            let mut hops: Vec<Hop> = Vec::new();
            for (tier, picked) in tiers {
                let names = layout.tiers.get(*tier).with_context(|| format!("role {} uses tier {tier}, which is no tier", role.as_str()))?;
                let able: Vec<&Arc<Target>> =
                    names.iter().map(|name| &targets[name.as_str()]).filter(|t| role.needs().iter().all(|need| t.can(*need))).collect();
                if able.is_empty() {
                    bail!("tier {tier} holds no target that can serve {} (it needs {:?})", role.as_str(), role.needs());
                }
                for target in able {
                    if !hops.iter().any(|hop| Arc::ptr_eq(&hop.target, target)) {
                        hops.push(Hop { target: target.clone(), tier: (*tier).clone(), picked });
                    }
                }
            }
            Ok(hops)
        };

        let mut by_role = HashMap::new();
        let mut chosen = HashMap::new();
        for role in Role::ALL {
            let named = layout.roles.get(role.as_str());
            let spec = named.unwrap_or(main);
            let mut usual: Vec<(&String, &'static str)> = vec![(&spec.default, "default")];
            usual.extend(spec.fallback.iter().map(|tier| (tier, "fallback")));
            by_role.insert(role, through(role, &usual)?);

            if !role.chosen() {
                // An unnamed side call inherits main's table, its
                // `choose_from` included, and is simply never asked about.
                if named.is_some_and(|spec| !spec.choose_from.is_empty()) {
                    bail!("[role.{}] has choose_from, and only main and flight are chosen for", role.as_str());
                }
                continue;
            }
            if spec.choose_from.is_empty() {
                continue;
            }
            if spec.choose_from.len() < 2 {
                bail!("role {} may be chosen one tier; a choice takes two or more", role.as_str());
            }
            for tier in &spec.choose_from {
                if layout.chooser.as_ref().is_some_and(|chooser| !chooser.describe.contains_key(tier)) {
                    bail!("[chooser.describe] says nothing of tier {tier}, which {} may be sent to", role.as_str());
                }
                let mut way: Vec<(&String, &'static str)> = vec![(tier, "jev")];
                way.extend(usual.iter().copied());
                chosen.insert((role, tier.clone()), through(role, &way)?);
            }
        }
        Ok(Self::choosing(by_role, chosen))
```

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib llm::`
Expected: PASS — the older route and config tests unchanged, the two new ones with them.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm/route.rs crates/scout-core/src/llm/config.rs
git commit -m "feat(llm): a role's way under each tier a chooser may pick"
```

---

### Task 6: The chooser

**Files:**
- Create: `crates/scout-core/src/llm/chooser.rs`
- Modify: `crates/scout-core/src/llm/mod.rs` (add `mod chooser;` after `mod breaker;`)

- [ ] **Step 1: Write the file, tests first in mind** — the whole file

```rust
//! Asks Jev, TypeSafe's decision model, which tier a run should go to.
//!
//! One question, one try, a short limit. Whatever goes wrong, the answer
//! is "the role's own tier", with the reason written down.

use super::config::ChooserSpec;
use super::route::Role;
use rig::completion::CompletionRequest;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The most of the message itself that is sent.
const MESSAGE_CHARS: usize = 4000;
/// How many earlier turns go with it, and how much of each.
const EARLIER_TURNS: usize = 4;
const EARLIER_CHARS: usize = 400;

pub struct Chooser {
    http: reqwest::Client,
    url: String,
    key: String,
    model: String,
    /// Whether a run goes where this says, or the answer is only kept.
    pub live: bool,
    confidence: f64,
    timeout: Duration,
    price_input: f64,
    describe: BTreeMap<String, String>,
}

/// What came of one question.
#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
    /// The tier picked, when one of those offered was.
    pub tier: Option<String>,
    pub confidence: Option<f64>,
    /// Every tier's probability, as JSON.
    pub scores: Option<String>,
    /// Why the answer is not to be followed: `unsure`, `timeout`, `error`.
    pub reason: Option<&'static str>,
    pub took: Duration,
    pub input_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Deserialize)]
struct Reply {
    answers: BTreeMap<String, Answer>,
    usage: Option<Used>,
}

#[derive(Deserialize)]
struct Answer {
    choice: Option<String>,
    confidence: Option<f64>,
    probabilities: Option<BTreeMap<String, f64>>,
}

#[derive(Deserialize)]
struct Used {
    #[serde(default)]
    input_tokens: u64,
}

impl Chooser {
    pub fn new(spec: &ChooserSpec) -> Arc<Self> {
        Arc::new(Self {
            http: reqwest::Client::new(),
            url: format!("{}/v1/systemone", spec.base_url.trim_end_matches('/')),
            key: spec.api_key.clone(),
            model: spec.model.clone(),
            live: spec.live,
            confidence: spec.confidence,
            timeout: spec.timeout,
            price_input: spec.price_input,
            describe: spec.describe.clone(),
        })
    }

    /// A chooser at `base_url` that knows `cheap` and `standard`, wants
    /// 0.6, and waits 150 ms.
    #[cfg(test)]
    pub fn for_tests(base_url: &str, live: bool) -> Arc<Self> {
        Self::new(&ChooserSpec {
            live,
            base_url: base_url.to_string(),
            api_key: "jk".to_string(),
            model: "jev-latest".to_string(),
            confidence: 0.6,
            timeout: Duration::from_millis(150),
            price_input: 0.042,
            describe: [("cheap", "A short or simple request."), ("standard", "Several tool calls, a comparison or a plan.")]
                .into_iter()
                .map(|(tier, what)| (tier.to_string(), what.to_string()))
                .collect(),
        })
    }

    /// Asks which of `options` should serve `role`, given `state`. Never
    /// fails: what went wrong is the answer's `reason`.
    pub async fn ask(&self, role: Role, options: &[String], state: serde_json::Value) -> Asked {
        let criteria: serde_json::Map<String, serde_json::Value> =
            options.iter().map(|tier| (tier.clone(), serde_json::json!(self.describe.get(tier)))).collect();
        let body = serde_json::json!({
            "model": self.model,
            "state": state,
            "questions": { "tier": { "type": "choice", "instructions": instructions(role), "criteria": criteria } },
        });
        let started = Instant::now();
        let sent = tokio::time::timeout(self.timeout, async {
            let response = self.http.post(&self.url).bearer_auth(&self.key).json(&body).send().await?.error_for_status()?;
            response.json::<Reply>().await
        })
        .await;
        let took = started.elapsed();
        let nothing = |reason| Asked { tier: None, confidence: None, scores: None, reason: Some(reason), took, input_tokens: 0, cost_usd: 0.0 };

        let reply = match sent {
            Err(_) => return nothing("timeout"),
            Ok(Err(e)) => {
                // `without_url`: the address is ours, but the habit of
                // keeping addresses out of logs is worth keeping.
                tracing::warn!(error = %e.without_url(), "the chooser could not be asked");
                return nothing("error");
            }
            Ok(Ok(reply)) => reply,
        };
        let input_tokens = reply.usage.map(|used| used.input_tokens).unwrap_or(0);
        let cost_usd = input_tokens as f64 * self.price_input / 1_000_000.0;
        let Some(answer) = reply.answers.get("tier") else {
            return Asked { input_tokens, cost_usd, ..nothing("error") };
        };
        let tier = answer.choice.clone().filter(|tier| options.contains(tier));
        let reason = match (&tier, answer.confidence) {
            (None, _) => Some("error"),
            (Some(_), Some(confidence)) if confidence >= self.confidence => None,
            (Some(_), _) => Some("unsure"),
        };
        Asked {
            tier,
            confidence: answer.confidence,
            scores: answer.probabilities.as_ref().and_then(|scores| serde_json::to_string(scores).ok()),
            reason,
            took,
            input_tokens,
            cost_usd,
        }
    }
}

fn instructions(role: Role) -> &'static str {
    match role {
        Role::Flight => "Scout's flight and trip desk is about to work on this brief, using tools. Which kind of model should do it?",
        _ => "Scout is a shopping and travel assistant that answers with tools. Which kind of model should answer this message?",
    }
}

/// What the chooser is shown of a request: who is asking, the last thing
/// the user said, and a little of what came before. Never the preamble —
/// the profile is in it — and never a tool's result.
pub fn state_of(role: Role, request: &CompletionRequest) -> serde_json::Value {
    use rig::completion::message::{AssistantContent, Message, UserContent};
    let mut said: Vec<(&'static str, String)> = Vec::new();
    for message in request.chat_history.iter() {
        let (from, text) = match message {
            Message::User { content } => {
                let parts: Vec<&str> = content.iter().filter_map(|part| if let UserContent::Text(t) = part { Some(t.text.as_str()) } else { None }).collect();
                ("user", parts.join("\n"))
            }
            Message::Assistant { content, .. } => {
                let parts: Vec<&str> = content.iter().filter_map(|part| if let AssistantContent::Text(t) = part { Some(t.text.as_str()) } else { None }).collect();
                ("scout", crate::text::strip_thinking(&parts.join("\n")).to_string())
            }
            Message::System { .. } => continue,
        };
        if !text.trim().is_empty() {
            said.push((from, text));
        }
    }
    let (earlier, message) = match said.iter().rposition(|(from, _)| *from == "user") {
        Some(at) => (&said[..at], said[at].1.as_str()),
        None => (&said[..], ""),
    };
    let from = earlier.len().saturating_sub(EARLIER_TURNS);
    let earlier: Vec<serde_json::Value> =
        earlier[from..].iter().map(|(from, text)| serde_json::json!({ "from": from, "text": cut(text, EARLIER_CHARS) })).collect();
    serde_json::json!({ "asked_of": role.as_str(), "message": cut(message, MESSAGE_CHARS), "earlier": earlier })
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig::completion::message::Message;
    use rig::completion::CompletionModel;
    use rig::OneOrMany;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn options() -> Vec<String> {
        vec!["cheap".to_string(), "standard".to_string()]
    }

    async fn jev(reply: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST")).and(path("/v1/systemone")).and(header("authorization", "Bearer jk")).respond_with(reply).mount(&server).await;
        server
    }

    fn picked(tier: &str, confidence: f64) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "jev-1.14.0",
            "answers": { "tier": { "type": "choice", "choice": tier, "confidence": confidence, "probabilities": { tier: confidence } } },
            "usage": { "input_tokens": 400, "output_tokens": 30 },
        }))
    }

    #[tokio::test]
    async fn a_sure_answer_is_the_tier_with_its_score_and_its_cost() {
        let server = jev(picked("cheap", 0.9)).await;

        let asked = Chooser::for_tests(&server.uri(), true).ask(Role::Main, &options(), serde_json::json!({ "message": "hi" })).await;

        assert_eq!((asked.tier.as_deref(), asked.confidence, asked.reason), (Some("cheap"), Some(0.9), None));
        assert_eq!(asked.scores.as_deref(), Some(r#"{"cheap":0.9}"#));
        assert_eq!(asked.input_tokens, 400);
        assert!((asked.cost_usd - 0.0000168).abs() < 1e-9, "400 tokens at $0.042 a million");

        let sent: serde_json::Value = server.received_requests().await.unwrap()[0].body_json().unwrap();
        assert_eq!(sent["model"], "jev-latest");
        assert_eq!(sent["state"]["message"], "hi");
        assert_eq!(sent["questions"]["tier"]["type"], "choice");
        assert_eq!(sent["questions"]["tier"]["criteria"]["cheap"], "A short or simple request.");
        assert_eq!(sent["questions"]["tier"]["criteria"]["standard"], "Several tool calls, a comparison or a plan.");
    }

    #[tokio::test]
    async fn an_answer_under_the_confidence_asked_for_is_unsure_and_still_says_what_it_was() {
        let server = jev(picked("cheap", 0.4)).await;
        let asked = Chooser::for_tests(&server.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await;
        assert_eq!((asked.tier.as_deref(), asked.reason), (Some("cheap"), Some("unsure")));
    }

    #[tokio::test]
    async fn a_slow_answer_a_refusal_and_a_tier_nobody_offered_each_say_why() {
        let slow = jev(picked("cheap", 0.9).set_delay(Duration::from_secs(2))).await;
        let asked = Chooser::for_tests(&slow.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await;
        assert_eq!((asked.tier, asked.reason), (None, Some("timeout")));
        assert!(asked.took < Duration::from_secs(1), "it did not wait the two seconds out");

        let down = jev(ResponseTemplate::new(529)).await;
        assert_eq!(Chooser::for_tests(&down.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await.reason, Some("error"));

        let odd = jev(picked("strong", 0.9)).await;
        let asked = Chooser::for_tests(&odd.uri(), true).ask(Role::Main, &options(), serde_json::json!({})).await;
        assert_eq!((asked.tier, asked.reason, asked.input_tokens), (None, Some("error"), 400));
    }

    #[test]
    fn the_chooser_is_shown_the_message_and_a_little_before_it_and_never_the_preamble() {
        let mut request = rig::test_utils::MockCompletionModel::default().completion_request("unused").build();
        request.preamble = Some("PROFILE: lives at 1 Secret Street".to_string());
        let long = "x".repeat(900);
        request.chat_history = OneOrMany::many(vec![
            Message::user("one"),
            Message::assistant("two"),
            Message::user("three"),
            Message::assistant("four"),
            Message::user(long.as_str()),
            Message::assistant("<think>hidden</think>six"),
            Message::user("the cheapest flight to Lisbon?"),
        ])
        .unwrap();

        let state = state_of(Role::Flight, &request);

        assert_eq!(state["asked_of"], "flight");
        assert_eq!(state["message"], "the cheapest flight to Lisbon?");
        let earlier = state["earlier"].as_array().unwrap();
        assert_eq!(earlier.len(), 4, "the four turns before it, and no more");
        assert_eq!((earlier[0]["from"].as_str(), earlier[0]["text"].as_str()), (Some("user"), Some("three")));
        assert_eq!(earlier[2]["text"].as_str().unwrap().len(), 400, "a long turn is cut");
        assert_eq!((earlier[3]["from"].as_str(), earlier[3]["text"].as_str().map(str::trim)), (Some("scout"), Some("six")));
        assert!(!state.to_string().contains("Secret"), "the preamble holds the profile and is not sent");
    }
}
```

- [ ] **Step 2: Wire the module and run**

In `llm/mod.rs`, after `mod breaker;`:

```rust
mod chooser;
```

Run: `cargo test -p scout-core --lib llm::chooser`
Expected: PASS, four tests. Until Task 7 uses it the module warns as dead code; put `#![allow(dead_code)] // until the gateway asks it` at the top of `chooser.rs` and take it out in Task 7.

Two things to check against the tree rather than this page, since they were written from memory of the crates:
- `crate::text::strip_thinking` returns something `to_string()` works on (the gateway already calls `.trim()` on its result).
- `Message::user` and `Message::assistant` exist in rig 0.40's `completion::message`. If `assistant` does not, build `Message::Assistant { id: None, content: OneOrMany::one(AssistantContent::text("…")) }`.

- [ ] **Step 3: Commit**

```bash
git add crates/scout-core/src/llm/chooser.rs crates/scout-core/src/llm/mod.rs
git commit -m "feat(llm): the chooser asks Jev one question, once, and says why when it cannot"
```

---

### Task 7: The gateway asks, once per model

**Files:**
- Modify: `crates/scout-core/src/llm/gateway.rs`

- [ ] **Step 1: Write the failing tests** — in `gateway.rs`'s `tests` module

```rust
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

    /// Every role goes to `standard`; main may be chosen `cheap`, which
    /// is `cheap` and then `standard`.
    fn choosing(cheap: &Arc<Target>, standard: &Arc<Target>, chooser: Arc<Chooser>, store: Option<Store>) -> Arc<Gateway> {
        let hop = |target: &Arc<Target>, tier: &str, picked| Hop { target: target.clone(), tier: tier.to_string(), picked };
        let by_role: HashMap<Role, Vec<Hop>> = Role::ALL.into_iter().map(|role| (role, vec![hop(standard, "standard", "default")])).collect();
        let mut chosen = HashMap::new();
        chosen.insert((Role::Main, "cheap".to_string()), vec![hop(cheap, "cheap", "jev"), hop(standard, "standard", "default")]);
        chosen.insert((Role::Main, "standard".to_string()), vec![hop(standard, "standard", "jev")]);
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
        let choices = store.model_choices().unwrap();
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
            let choice = &store.model_choices().unwrap()[0];
            assert_eq!((choice.used, choice.reason.as_deref(), choice.tier.as_deref()), (false, Some(reason), tier));
        }
    }

    #[tokio::test]
    async fn in_shadow_jev_is_asked_and_written_down_and_nothing_waits_for_it() {
        let (store, _dir) = store();
        // Slow enough that the run's answer is back first: the row is not
        // there when the answer is, and turns up a moment later.
        let jev = jev_picks("cheap", 0.9, Duration::from_millis(100)).await;
        let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), false), Some(store.clone()));

        let (text, _) = drained(&gateway.model(Role::Main, of_a_run())).await;

        assert_eq!(text, "ok");
        assert_eq!((cheap.times_asked(), standard.times_asked()), (0, 1), "shadow changes nothing");
        assert!(store.model_choices().unwrap().is_empty(), "the answer was not waited for");
        let choices = choices_once_written(&store).await;
        let choice = &choices[0];
        assert_eq!((choice.mode.as_str(), choice.tier.as_deref(), choice.used, choice.reason.as_deref()), ("shadow", Some("cheap"), false, Some("shadow")));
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
    async fn a_side_call_and_a_role_with_no_choice_never_ask_jev() {
        let jev = jev_picks("cheap", 0.9, Duration::ZERO).await;
        let (cheap, standard) = (Scripted::new(&[]), Scripted::new(&[]));
        let gateway = choosing(&target("cheap", cheap.clone()), &target("standard", standard.clone()), Chooser::for_tests(&jev.uri(), true), None);

        gateway.model(Role::Title, Ctx::bare(metrics())).completion(request()).await.unwrap();
        drained(&gateway.model(Role::WrapUp, of_a_run())).await;
        drained(&gateway.model(Role::Flight, of_a_run())).await;

        assert!(jev.received_requests().await.unwrap().is_empty());
        assert_eq!(cheap.times_asked(), 0);
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib llm::gateway`
Expected: FAIL to compile — `no function build` on `Gateway`.

- [ ] **Step 3: Implement**

Imports at the top of `gateway.rs`:

```rust
use super::chooser::{self, Chooser};
use crate::store::{ModelCallRow, ModelChoiceRow, Store};
```

(replacing the existing `use crate::store::{ModelCallRow, Store};`).

`Gateway` gains a field and two constructors; `new` keeps its signature:

```rust
pub struct Gateway {
    pub(super) routes: Routes,
    pub(super) limits: Limits,
    pub(super) store: Option<Store>,
    pub(super) breaker: super::breaker::Breaker,
    /// Who is asked which tier a run goes to; nobody, unless a file says.
    pub(super) chooser: Option<Arc<Chooser>>,
}
```

```rust
    pub fn new(routes: Routes, limits: Limits, store: Option<Store>) -> Arc<Self> {
        Self::build(routes, limits, store, None)
    }

    pub(super) fn build(routes: Routes, limits: Limits, store: Option<Store>, chooser: Option<Arc<Chooser>>) -> Arc<Self> {
        let breaker = super::breaker::Breaker::new(limits.breaker_after, limits.breaker_open, limits.breaker_max, Box::new(std::time::Instant::now));
        Arc::new(Self { routes, limits, store, breaker, chooser })
    }

    /// The gateway a routes file describes, its chooser included.
    pub fn from_layout(layout: &super::Layout, store: Option<Store>) -> anyhow::Result<Arc<Self>> {
        let chooser = layout.chooser.as_ref().map(Chooser::new);
        Ok(Self::build(Routes::from_layout(layout)?, layout.limits, store, chooser))
    }
```

In `Gateway::model`, the literal gains:

```rust
            chosen: Arc::new(tokio::sync::OnceCell::new()),
```

`GatewayModel` gains:

```rust
    /// The tier this run was chosen, asked for once and shared by every
    /// clone: `None` inside is "the role's own".
    chosen: Arc<tokio::sync::OnceCell<Option<String>>>,
```

New methods on `GatewayModel`, after `stuck_to`:

```rust
    /// The tier this run goes to, when a chooser said so. Asked on the
    /// run's first call, with that call's request, and kept: a run is one
    /// question, and its later turns stay where the first went.
    async fn tier(&self, request: &CompletionRequest) -> Option<String> {
        self.chosen.get_or_init(|| self.choose(request)).await.clone()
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
            return self.chose(&asked, true).await;
        }
        // Shadow: the question is put and its answer written down, and
        // nothing waits for either.
        let this = self.clone();
        tokio::spawn(async move {
            let asked = chooser.ask(this.role, &options, state).await;
            this.chose(&asked, false).await;
        });
        None
    }

    /// Writes down what the chooser said, and returns the tier to use
    /// when it is to be used.
    async fn chose(&self, asked: &chooser::Asked, live: bool) -> Option<String> {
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
            };
            if let Err(e) = crate::core::blocking(move || store.record_model_choice(&row)).await {
                tracing::warn!(error = %e, "could not record a model choice");
            }
        }
        if !used {
            return None;
        }
        if let (Some(observer), Some(tier)) = (&self.ctx.observer, &asked.tier) {
            observer.event(&format!("model tier {tier} chosen ({:.2})", asked.confidence.unwrap_or(0.0)), false);
        }
        asked.tier.clone()
    }
```

`order` and `to_try` take the tier:

```rust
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
```

```rust
    fn to_try(&self, tier: Option<&str>) -> Vec<(usize, Hop)> {
        let hops = self.order(tier);
        // … the rest of the body is unchanged
```

In both `completion` and `stream`, the first lines become:

```rust
        let tier = self.tier(&request).await;
        let mut last = None;
        let mut failed_first: Option<String> = None;
```

and each `for (position, hop) in &self.to_try()` becomes `for (position, hop) in &self.to_try(tier.as_deref())`.

Take the `#![allow(dead_code)]` out of `chooser.rs`.

- [ ] **Step 4: Run the gateway's tests, then the crate's**

Run: `cargo test -p scout-core --lib llm::`
Expected: PASS — the five new tests, and every older gateway test unchanged (none of them has a chooser, so none is asked).

Run: `cargo test -p scout-core --lib`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/llm/gateway.rs crates/scout-core/src/llm/chooser.rs
git commit -m "feat(llm): a run is asked its tier once, on its first call; shadow only writes it down"
```

---

### Task 8: Core builds it, and prunes what it writes

**Files:**
- Modify: `crates/scout-core/src/core.rs` (the gateway near line 137; the hourly tick near line 605; the prune near line 765)

- [ ] **Step 1: Build the gateway from the layout**

Replace the `Some(layout) => { … }` arm near line 138:

```rust
            Some(layout) => {
                tracing::info!(targets = layout.targets.len(), tiers = layout.tiers.len(), "model routes come from LLM_CONFIG");
                if let Some(chooser) = &layout.chooser {
                    tracing::info!(live = chooser.live, model = %chooser.model, "a chooser is asked which tier a run goes to; not live, its answers are only recorded");
                }
                crate::llm::Gateway::from_layout(layout, Some(store.clone()))?
            }
```

- [ ] **Step 2: Prune the choices with the calls**

The body of `prune_model_calls` near line 765 becomes:

```rust
    async fn prune_model_calls(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || Ok(store.prune_model_calls(Self::MODEL_CALLS_KEEP_DAYS)? + store.prune_model_choices(Self::MODEL_CALLS_KEEP_DAYS)?)).await
    }
```

and the comment above `MODEL_CALLS_KEEP_DAYS` gains: `A chooser's rows are kept as long.`

If `blocking`'s closure is not `anyhow::Result`-typed and the `Ok(… ? + … ?)` does not compile, write the two calls as two `blocking` calls and add their counts.

- [ ] **Step 3: Run everything**

Run: `cargo test -p scout-core --lib && cargo test -p scout-web && cargo test -p scout-telegram && cargo clippy --workspace --all-targets -- -D warnings`
Expected: PASS and clean. `Routes::from_layout` is no longer called from `core.rs`; if `mod.rs`'s re-export of `Routes` now warns as unused outside tests, it does not — `Routes::legacy` is still called there.

- [ ] **Step 4: Commit**

```bash
git add crates/scout-core/src/core.rs
git commit -m "feat(llm): LLM_CONFIG's chooser is built with its routes; its rows are kept ninety days"
```

---

### Task 9: The operator's side

**Files:**
- Modify: `deploy/llm.example.toml`, `.env.example`, `README.md`, `docs/superpowers/specs/2026-12-04-llm-gateway-design.md`, `docs/BOARD.md`

- [ ] **Step 1: The example file** — append to `deploy/llm.example.toml`

```toml

# Optional: a chooser. Jev, TypeSafe's decision model, is asked once per
# run which tier main should go to, and once per call of the flight desk.
# What it is sent leaves this server: the user's message and up to four
# earlier turns, each cut short. Never the profile, never a tool's result.
#
#   mode = "shadow"  asks and writes the answer down; the run goes where
#                    it always did. Start here, and read
#                    scout_model_choices_total after a week.
#   mode = "on"      the run goes to the tier picked, when Jev is at
#                    least `confidence` sure and answered within
#                    `timeout_ms`. Otherwise to the role's default tier.
#   mode = "off"     the same as leaving this out.
#
# Every tier in a `choose_from` needs a sentence under [chooser.describe]:
# it is all Jev knows of the tier.
#
#[chooser]
#mode = "shadow"
#key_env = "JEV_API_KEY"
#confidence = 0.6       # the default
#timeout_ms = 1000      # the default
#
#[chooser.describe]
#cheap = "A short or simple request: one lookup, a greeting, a follow-up that needs little reasoning."
#standard = "A request that needs several tool calls, a comparison or a plan."
#
# And in the role (flight uses main's unless it has a table of its own):
#
#[role.main]
#default = "standard"
#choose_from = ["cheap", "standard"]
```

Run: `cargo test -p scout-core --lib the_example_file`
Expected: PASS — the block is all comments.

- [ ] **Step 2: `.env.example`** — after the `#LLM_CONFIG=` line

```
# The key of the chooser, when LLM_CONFIG's file has a [chooser]; the
# file names the variable, and this is the name its example uses.
#JEV_API_KEY=
```

- [ ] **Step 3: README** — in the configuration table, after the `LLM_CONFIG` row

```
| `JEV_API_KEY` | no | — | the key of the chooser a `[chooser]` in the `LLM_CONFIG` file turns on: [Jev](https://docs.typesafe.ai), asked once per run which tier of models should answer. In `shadow` its answer is only recorded. The user's message and a little of the thread are sent to TypeSafe for it |
```

- [ ] **Step 4: The spec** — append a section to `docs/superpowers/specs/2026-12-04-llm-gateway-design.md`

```markdown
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
- **What is sent**: the last user message, to 4,000 characters, and the
  four turns before it, to 400 each. Not the preamble, not tool results.
- **Left for later**: the `/stat` line for Jev.
```

- [ ] **Step 5: The board** — add a done entry to `docs/BOARD.md` in the form its neighbours use, naming the commits of Tasks 6 and 7.

- [ ] **Step 6: Commit**

```bash
git add deploy/llm.example.toml .env.example README.md docs/superpowers/specs/2026-12-04-llm-gateway-design.md docs/BOARD.md
git commit -m "docs(llm): the chooser, for an operator"
```

---

## After the code: shadow, a reading, then on

These are the operator's, not a commit.

1. **Give the tiers different first targets.** A choice between two tiers that both start on the same model changes nothing. In `deploy/llm.toml`, for example: `cheap = ["ember", "m4"]`, `standard = ["m4", "spark"]`.
2. **Turn shadow on** in `deploy/llm.toml`: the `[chooser]` block with `mode = "shadow"` and `key_env` naming the variable the key is in (`JDEV_API_KEY` in this deployment's `.env`), `[chooser.describe]`, and `choose_from` on `[role.main]`. Deploy.
3. **After a week, read it**: `scout_model_choices_total` by `tier` and `outcome`. What to look for: the share Jev would send to `cheap`; the share of `timeout` and `error` (should be near none at 0.2 s); the share of `unsure`.
4. **Then `mode = "on"`**, deploy, and watch `scout_model_calls_total{outcome!="ok"}` for the cheap tier's targets, and the cached share of input tokens by model — the spec's test of whether switching loses more in cache than it saves in price.

To back out at any point: `mode = "off"` and deploy.

## Waves, for one `muse exec` per task

Muse cannot run cargo; Claude compiles, tests, wires and commits after each wave, then reviews the range.

| wave | tasks | why together |
|---|---|---|
| A | 1, 2, 3, 4, 6 | Disjoint files. Task 6's `mod chooser;` line in `mod.rs` and Task 2's two lines at the top of `store.rs` are small; Muse may make them, or Claude does |
| B | 5 | Needs Task 4's `ChooserSpec` and `choose_from`; touches `route.rs` and `config.rs`'s tests |
| C | 7 | Needs 2, 3, 5 and 6 |
| D | 8, 9 | Claude's: wiring and prose |

## Self-review

- **Spec coverage.** Chooser (Tasks 6, 7); once per run and per flight call (Task 7's `OnceCell` per model); side calls not chosen (Task 5's `Role::chosen`, Task 7's test); one try, 1 s, no retry, default on timeout, error or low confidence (Task 6); `model_choices` with tier, score, all scores, used, reason, time, cost (Task 2); shadow / off / on (Tasks 4, 7); `scout_model_choices_total` (Task 3); config shape (Task 4); the chooser's three tests — slow, unsure, shadow (Task 7). Not covered, and said so above: the `/stat` line.
- **Types across tasks.** `ChooserSpec { live, base_url, api_key, model, confidence, timeout, price_input, describe }` (Task 4) is what `Chooser::new` reads (Task 6). `Routes::choices`, `of_tier`, `default_tier`, `choosing` (Task 5) are what Task 7 calls. `ModelChoiceRow`'s fourteen fields (Task 2) are the fourteen Task 7 fills. `Metrics::model_choice(role, tier, outcome)` (Task 3) is called once, in `chose`.
- **Known soft spots**, each marked where it occurs: two rig constructors and `strip_thinking`'s return type in Task 6; `blocking`'s closure type in Task 8; whether `scripts-parse.test.sh` lists scripts by name in Task 1.
