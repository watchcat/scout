# LLM Gateway Step 3 — Stored Answers for Side Calls Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> This repository's owner prefers another executor: one `muse exec` per file-disjoint task, Claude wiring, compiling, reviewing and committing. The waves for that are at the end.

**Goal:** A side call asked the same question twice is answered the second time from the database, with no model call: a PDF's pages when its mail is retried, a booking's extraction, a photo, a shop's delivery page.

**Architecture:** A table `model_answers` holds an answer under a SHA-256 of the call, its tier, the preamble and the whole prompt. `side_call_with` looks there before it builds an agent, and writes there after the caller has read the answer and said it is worth keeping. A hit is written to `model_calls` as `cached`, with the tokens the first call spent as tokens saved. Agents, the flight desk, titles and the continuation check are never stored.

**Tech Stack:** Rust, rig-core 0.40, DuckDB, sha2 0.11, wiremock 0.6.

**Spec:** `docs/superpowers/specs/2026-12-04-llm-gateway-design.md` — "Stored answers for side calls", "`/metrics`".

---

## What was read before this was written

- **A mail is tried three times, five minutes apart** (`MAIL_ATTEMPTS`, `MAIL_RETRY_MINUTES` in `store.rs`). Each try of a drawn PDF asks the model once per page (`inbox.rs:906`), then once for the extraction (`inbox_worker.rs:361`). This is the repeat the store is for.
- **A bad answer is why a mail is retried.** `Extraction::parse_many` failing is `Failure::Reading`, and the mail is tried again. An answer kept blindly would be handed back on each retry, and the retry could never do better.
- **A re-sent file is meant to be asked again.** `a_file_that_held_no_booking_is_read_afresh_when_it_is_sent_again` (`inbox.rs:3307`) says so: "sending it again is asking again".
- **The extraction's prompt begins "Today is {date}"**, so its key changes at midnight UTC on its own.
- **A photo's caption is in its preamble**, so the same photo with another caption is another question.
- **`scout measure` builds a gateway with no store** (`measure.rs:75`), so a measurement is never served a kept answer.
- **Side calls carry no account** (`Ctx::bare`), so a kept answer cannot be tied to one.

## Where this departs from the spec

| the spec says | this plan does | why |
|---|---|---|
| The `GatewayModel` looks in the store and returns a hit | `side_call_with` does, above the model | Only the caller can tell a useful answer from a useless one, and it is `side_call_with` that hands the answer to the caller |
| Any `ok` answer is stored | An answer is stored once its caller has read it and said to keep it | A reply that is not the JSON asked for must be asked again on the retry, not served again |
| No way to demand a fresh answer | A kept answer its caller can no longer read is dropped and the model asked | A deploy can change what a caller accepts |
| `extract` kept 30 days | 1 day, and only when a booking was found | Retries are over in minutes. A file re-sent after "nothing found" must be asked again |
| `page` kept 30 days | 1 day | The same: it serves the retries, and a re-send next day reads the pages afresh |
| The table has "the model that answered" | And its provider | The `cached` row in `model_calls` needs both |
| `scout_model_answer_cache_total` outcomes `hit`, `miss`, `stored` | And `dropped` | The second row of this table |

`photo` (30 days) and `delivery` (7 days) are as the spec has them. A delivery answer is kept only when the check against the page accepted it.

Known and accepted:

- **A page read wrongly is read wrongly for a day.** A file re-sent the same day gets its pages from the store; only the extraction is asked again.
- **A photo described wrongly is described the same for 30 days**, unless its caption changes.
- **The tier is in the key and the model is not**, as the spec decided. With no `LLM_CONFIG` the tier is always `legacy`, so changing `SIDE_LLM_MODEL` does not clear what the old model answered.
- **Kept answers hold what was read**: a page's text, a booking as JSON. They carry no account and are in the same database as the mail they came from.

## File structure

| file | responsibility |
|---|---|
| `crates/scout-core/src/store/model_answers.rs` (new) | `StoredAnswer`; keep, find, drop, prune |
| `crates/scout-core/src/store.rs` | The table, schema step 31, `mod model_answers` |
| `crates/scout-core/src/metrics.rs` | `scout_model_answer_cache_total`; a `cached` model call |
| `crates/scout-core/src/llm/answers.rs` (new) | How long each role is kept; the key; the gateway's four doors to the store |
| `crates/scout-core/src/llm/gateway.rs` | A model remembers who last answered it |
| `crates/scout-core/src/agent.rs` | `side_call_with` looks, asks, has the answer read, keeps |
| `crates/scout-core/src/inbox.rs`, `tools/delivery.rs` | Say what is worth keeping |
| `crates/scout-core/src/core.rs` | The hourly prune |
| `README.md`, the spec, `docs/BOARD.md` | What changed |

---

### Task 1: `model_answers` in the store

**Files:**
- Create: `crates/scout-core/src/store/model_answers.rs`
- Modify: `crates/scout-core/src/store.rs`

- [ ] **Step 1: Write the new file with its failing tests**

`crates/scout-core/src/store/model_answers.rs`:

```rust
//! Answers of side calls, kept to be given again.

use super::Store;
use anyhow::Result;
use duckdb::{params, OptionalExt};

/// One kept answer. The prompt is not here, only its hash.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredAnswer {
    /// SHA-256 of the call, its tier, the preamble and the prompt, in hex.
    pub key: String,
    pub role: String,
    pub tier: String,
    /// Who answered the first time.
    pub provider: String,
    pub model: String,
    pub answer: String,
    /// Input and output tokens the first call spent.
    pub tokens: i64,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub written_at: String,
    pub expires_at: String,
}

impl Store {
    /// Keeps an answer, in place of whatever was under its key.
    pub fn keep_answer(&self, row: &StoredAnswer) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO model_answers (key, role, tier, provider, model, answer, tokens, written_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMP), CAST(? AS TIMESTAMP))",
            params![row.key, row.role, row.tier, row.provider, row.model, row.answer, row.tokens, row.written_at, row.expires_at],
        )?;
        Ok(())
    }

    /// The answer under `key`, unless it expired at or before `now`.
    pub fn stored_answer(&self, key: &str, now: &str) -> Result<Option<StoredAnswer>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT key, role, tier, provider, model, answer, tokens,
                        strftime(written_at, '%Y-%m-%d %H:%M:%S.%g'), strftime(expires_at, '%Y-%m-%d %H:%M:%S.%g')
                 FROM model_answers WHERE key = ? AND expires_at > CAST(? AS TIMESTAMP)",
                params![key, now],
                |r| {
                    Ok(StoredAnswer {
                        key: r.get(0)?, role: r.get(1)?, tier: r.get(2)?, provider: r.get(3)?, model: r.get(4)?,
                        answer: r.get(5)?, tokens: r.get(6)?, written_at: r.get(7)?, expires_at: r.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    /// Forgets the answer under `key`. Whether there was one.
    pub fn drop_answer(&self, key: &str) -> Result<bool> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_answers WHERE key = ?", params![key])? > 0)
    }

    /// Drops what expired at or before `now`. Returns how many went.
    pub fn prune_model_answers(&self, now: &str) -> Result<usize> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_answers WHERE expires_at <= CAST(? AS TIMESTAMP)", params![now])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, expires_at: &str) -> StoredAnswer {
        StoredAnswer {
            key: key.into(),
            role: "page".into(),
            tier: "standard".into(),
            provider: "api.minimax.io".into(),
            model: "minimax-m4".into(),
            answer: "Hotel Mashuk\nCheck-in 21.10.2026".into(),
            tokens: 1840,
            written_at: "2026-12-06 10:00:00.250".into(),
            expires_at: expires_at.into(),
        }
    }

    fn store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Store::open(dir.path().join("answers.duckdb")).unwrap(), dir)
    }

    #[test]
    fn an_answer_is_found_as_it_was_kept_until_it_expires() {
        let (store, _dir) = store();
        let kept = row("k1", "2026-12-07 10:00:00.250");
        store.keep_answer(&kept).unwrap();

        assert_eq!(store.stored_answer("k1", "2026-12-06 10:00:01.000").unwrap(), Some(kept));
        assert_eq!(store.stored_answer("k2", "2026-12-06 10:00:01.000").unwrap(), None, "another key");
        assert_eq!(store.stored_answer("k1", "2026-12-07 10:00:00.250").unwrap(), None, "at the moment it expires it is gone");
        assert_eq!(store.stored_answer("k1", "2026-12-08 00:00:00.000").unwrap(), None);
    }

    #[test]
    fn keeping_under_a_key_again_replaces_what_was_there() {
        let (store, _dir) = store();
        store.keep_answer(&row("k1", "2026-12-07 10:00:00.250")).unwrap();
        let mut newer = row("k1", "2026-12-09 10:00:00.250");
        newer.answer = "Hotel Elbrus".into();
        newer.tokens = 7;
        store.keep_answer(&newer).unwrap();

        assert_eq!(store.stored_answer("k1", "2026-12-08 00:00:00.000").unwrap(), Some(newer));
    }

    #[test]
    fn a_dropped_answer_is_gone_and_dropping_nothing_says_so() {
        let (store, _dir) = store();
        store.keep_answer(&row("k1", "2026-12-07 10:00:00.250")).unwrap();

        assert!(store.drop_answer("k1").unwrap());
        assert!(!store.drop_answer("k1").unwrap());
        assert_eq!(store.stored_answer("k1", "2026-12-06 10:00:01.000").unwrap(), None);
    }

    #[test]
    fn pruning_takes_what_expired_and_leaves_the_rest() {
        let (store, _dir) = store();
        store.keep_answer(&row("old", "2026-12-06 09:00:00.000")).unwrap();
        store.keep_answer(&row("due", "2026-12-06 12:00:00.000")).unwrap();
        store.keep_answer(&row("new", "2026-12-07 10:00:00.000")).unwrap();

        assert_eq!(store.prune_model_answers("2026-12-06 12:00:00.000").unwrap(), 2);
        assert!(store.stored_answer("new", "2026-12-06 12:00:00.000").unwrap().is_some());
        assert_eq!(store.prune_model_answers("2026-12-06 12:00:00.000").unwrap(), 0);
    }
}
```

- [ ] **Step 2: Declare the module**

In `crates/scout-core/src/store.rs`, after the two lines for `model_choices` near the top:

```rust
mod model_answers;
pub use model_answers::StoredAnswer;
```

- [ ] **Step 3: Run the tests to see them fail**

Run: `cargo test -p scout-core --lib store::model_answers`
Expected: FAIL, each with a DuckDB error that table `model_answers` does not exist.

- [ ] **Step 4: Add the table for a fresh database**

In `store.rs`, inside the `MIGRATIONS` string, directly after the `CREATE TABLE IF NOT EXISTS model_choices (…);` statement and before the closing `"#;`:

```sql
CREATE TABLE IF NOT EXISTS model_answers (
    key TEXT PRIMARY KEY,
    role TEXT NOT NULL, tier TEXT NOT NULL,
    provider TEXT NOT NULL, model TEXT NOT NULL,
    answer TEXT NOT NULL, tokens BIGINT NOT NULL,
    written_at TIMESTAMP NOT NULL, expires_at TIMESTAMP NOT NULL
);
```

- [ ] **Step 5: Add schema step 31**

In `store.rs`, after the `STEP_30_MODEL_CHOICES` constant:

```rust
/// Answers of side calls, kept to be given again. A new table and nothing
/// else, so the step is the version bump and the backup that comes with
/// it; see `STEP_18_MAIL_PARTS` for why it still builds the table
/// `MIGRATIONS` does.
const STEP_31_MODEL_ANSWERS: &str = r#"
CREATE TABLE IF NOT EXISTS model_answers (
    key TEXT PRIMARY KEY,
    role TEXT NOT NULL, tier TEXT NOT NULL,
    provider TEXT NOT NULL, model TEXT NOT NULL,
    answer TEXT NOT NULL, tokens BIGINT NOT NULL,
    written_at TIMESTAMP NOT NULL, expires_at TIMESTAMP NOT NULL
);
"#;
```

and in `steps()`, after the line for 30:

```rust
        (30, Step::Sql(STEP_30_MODEL_CHOICES)),
        (31, Step::Sql(STEP_31_MODEL_ANSWERS)),
```

- [ ] **Step 6: Bring the version assertions to 31**

Every `schema_version().unwrap(), 30` in `store.rs` becomes `31` (seventeen places; `grep -n 'schema_version().unwrap(), 30' crates/scout-core/src/store.rs` lists them), and the one backup name `"migration-v30"` becomes `"migration-v31"`.

Run: `grep -n 'unwrap(), 30\|migration-v30' crates/scout-core/src/store.rs`
Expected: no output.

- [ ] **Step 7: Run the store's tests**

Run: `cargo test -p scout-core --lib store::`
Expected: PASS, the four new tests included.

- [ ] **Step 8: Commit**

```bash
git add crates/scout-core/src/store.rs crates/scout-core/src/store/model_answers.rs
git commit -m "feat(store): model_answers, where a side call's answer is kept (schema step 31)"
```

---

### Task 2: The series

**Files:**
- Modify: `crates/scout-core/src/metrics.rs`

- [ ] **Step 1: Write the failing test**

In the `tests` module of `metrics.rs`, beside `a_model_choice_is_counted_by_role_tier_and_what_came_of_it`:

```rust
    #[test]
    fn a_kept_answer_is_counted_by_call_and_what_happened_and_a_hit_is_a_cached_model_call() {
        let m = Metrics::default();
        m.model_answer("page", "miss");
        m.model_answer("page", "stored");
        m.model_answer("page", "hit");
        m.model_answer("page", "hit");
        m.model_call_cached("page", "api.minimax.io", "minimax-m4");

        let out = m.render();
        assert!(out.contains("scout_model_answer_cache_total{call=\"page\",outcome=\"hit\"} 2\n"), "{out}");
        assert!(out.contains("scout_model_answer_cache_total{call=\"page\",outcome=\"miss\"} 1\n"), "{out}");
        assert!(out.contains("scout_model_answer_cache_total{call=\"page\",outcome=\"stored\"} 1\n"), "{out}");
        assert!(out.contains("scout_model_calls_total{role=\"page\",provider=\"api.minimax.io\",model=\"minimax-m4\",outcome=\"cached\"} 1\n"), "{out}");
        assert!(!out.contains("scout_model_call_ms_total{role=\"page\""), "a hit took no model's time: {out}");
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib metrics::tests::a_kept_answer`
Expected: FAIL to compile, `no method named model_answer`.

- [ ] **Step 3: Add the counter and its two methods**

In the `Metrics` struct, after `model_choices: Counter,`:

```rust
    model_answers: Counter,
```

In the constructor, after `model_choices: Counter::new(&["role", "tier", "outcome"]),`:

```rust
            model_answers: Counter::new(&["call", "outcome"]),
```

After the `model_choice` method:

```rust
    /// A side call's kept answer: `hit` when one was served, `miss` when
    /// none was there, `stored` when a new one was kept, `dropped` when a
    /// kept one could no longer be read by its caller.
    pub fn model_answer(&self, call: &str, outcome: &str) {
        self.model_answers.add(&[call, outcome]);
    }

    /// A model call a kept answer served: counted as `cached` under the
    /// model that answered the first time, with no tokens, time or cost.
    pub fn model_call_cached(&self, role: &str, provider: &str, model: &str) {
        self.model_calls.add(&[role, provider, model, "cached"]);
    }
```

In `render`, after the line that renders `model_choices`:

```rust
        self.model_answers.render(&mut out, "scout_model_answer_cache_total", "Kept answers of side calls, by call and what happened: hit (served with no model call), miss (none kept), stored (a new answer kept), dropped (a kept answer its caller could not read).");
```

- [ ] **Step 4: Run the test**

Run: `cargo test -p scout-core --lib metrics::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/metrics.rs
git commit -m "feat(metrics): scout_model_answer_cache_total, and a cached model call"
```

---

### Task 3: How long, and under what key

**Files:**
- Create: `crates/scout-core/src/llm/answers.rs`
- Modify: `crates/scout-core/src/llm/mod.rs`

- [ ] **Step 1: Write the file with its tests**

`crates/scout-core/src/llm/answers.rs`:

```rust
//! Answers of side calls, kept to be given again.
//!
//! A side call asked the same question twice is answered the second time
//! from `model_answers`. Which calls, for how long and under what key is
//! here; when to look and when to keep is `agent::side_call_with`'s, since
//! only a caller knows whether an answer was any use.

use super::route::Role;
use rig::completion::Message;
use sha2::{Digest, Sha256};
use std::time::Duration;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// How long an answer to `role` is kept; `None` for a role whose answers
/// never are.
///
/// A page and an extraction are kept for the retries of one mail, which
/// are over in minutes: a file sent again another day is read afresh. A
/// title's input never repeats, a continuation check depends on the
/// moment, and an agent's turn is never a question asked twice.
pub fn kept_for(role: Role) -> Option<Duration> {
    match role {
        Role::Page | Role::Extract => Some(DAY),
        Role::Photo => Some(30 * DAY),
        Role::Delivery => Some(7 * DAY),
        Role::Main | Role::Flight | Role::WrapUp | Role::Title | Role::Continuation => None,
    }
}

/// Who gave an answer, and what it cost them.
#[derive(Debug, Clone, PartialEq)]
pub struct Answered {
    pub provider: String,
    pub model: String,
    /// Input and output tokens together.
    pub tokens: u64,
}

/// The key a question's answer is kept under: SHA-256, in hex, over the
/// call, the tier, the preamble and the whole prompt, a picture's bytes
/// included. The tier is in it and the model is not: the targets of one
/// tier are taken to be interchangeable. `None` when the prompt cannot be
/// written out, which keeps nothing.
pub fn key(role: Role, tier: &str, preamble: &str, prompt: &Message) -> Option<String> {
    let prompt = serde_json::to_vec(prompt).ok()?;
    let mut hash = Sha256::new();
    // Each part behind its length, so no two splits of the same bytes
    // hash alike.
    for part in [role.as_str().as_bytes(), tier.as_bytes(), preamble.as_bytes(), prompt.as_slice()] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    // `finalize()`'s output has no `LowerHex` in this sha2 release.
    Some(hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rig::completion::message::Image;
    use rig::message::{DocumentSourceKind, ImageDetail, ImageMediaType};

    fn text(s: &str) -> Message {
        Message::from(s)
    }

    fn picture(base64: &str) -> Message {
        Message::from(Image {
            data: DocumentSourceKind::base64(base64),
            media_type: Some(ImageMediaType::JPEG),
            detail: Some(ImageDetail::High),
            ..Default::default()
        })
    }

    #[test]
    fn only_the_four_repeating_side_calls_are_kept() {
        let kept: Vec<Role> = Role::ALL.into_iter().filter(|role| kept_for(*role).is_some()).collect();
        assert_eq!(kept, vec![Role::Extract, Role::Photo, Role::Page, Role::Delivery]);
        assert_eq!(kept_for(Role::Page), Some(Duration::from_secs(86_400)));
        assert_eq!(kept_for(Role::Extract), Some(Duration::from_secs(86_400)));
        assert_eq!(kept_for(Role::Photo), Some(Duration::from_secs(30 * 86_400)));
        assert_eq!(kept_for(Role::Delivery), Some(Duration::from_secs(7 * 86_400)));
    }

    #[test]
    fn the_same_question_has_the_same_key_and_any_part_changed_has_another() {
        let asked = key(Role::Page, "standard", "Write out the text.", &text("page one")).unwrap();
        assert_eq!(asked.len(), 64);
        assert!(asked.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{asked}");
        assert_eq!(key(Role::Page, "standard", "Write out the text.", &text("page one")).unwrap(), asked);

        for other in [
            key(Role::Photo, "standard", "Write out the text.", &text("page one")),
            key(Role::Page, "cheap", "Write out the text.", &text("page one")),
            key(Role::Page, "standard", "Write out the text!", &text("page one")),
            key(Role::Page, "standard", "Write out the text.", &text("page two")),
        ] {
            assert_ne!(other.unwrap(), asked);
        }
    }

    #[test]
    fn where_one_part_ends_and_the_next_begins_is_in_the_key() {
        assert_ne!(
            key(Role::Page, "ab", "c", &text("x")).unwrap(),
            key(Role::Page, "a", "bc", &text("x")).unwrap(),
        );
    }

    #[test]
    fn a_pictures_bytes_are_in_the_key() {
        let one = key(Role::Photo, "standard", "What is this?", &picture("AAAA")).unwrap();
        assert_eq!(key(Role::Photo, "standard", "What is this?", &picture("AAAA")).unwrap(), one);
        assert_ne!(key(Role::Photo, "standard", "What is this?", &picture("AAAB")).unwrap(), one);
    }
}
```

- [ ] **Step 2: Declare the module**

In `crates/scout-core/src/llm/mod.rs`, the first line of the `mod` list:

```rust
mod answers;
mod backend;
```

- [ ] **Step 3: Run the tests**

Run: `cargo test -p scout-core --lib llm::answers`
Expected: PASS, four tests. (`kept_for`, `Answered` and `key` are unused outside tests until Task 4; a `dead_code` warning here is expected and goes with Task 4.)

- [ ] **Step 4: Commit**

```bash
git add crates/scout-core/src/llm/answers.rs crates/scout-core/src/llm/mod.rs
git commit -m "feat(llm): which side calls are kept, for how long, and the key of a question"
```

---

### Task 4: The gateway's four doors to the store

**Files:**
- Modify: `crates/scout-core/src/llm/gateway.rs`
- Modify: `crates/scout-core/src/llm/answers.rs`

- [ ] **Step 1: A model remembers who last answered it**

In `gateway.rs`, add to the imports:

```rust
use super::answers::Answered;
```

In `struct GatewayModel`, after the `chosen` field:

```rust
    /// Who gave this model's last whole answer, shared by every clone:
    /// what `side_call_with` writes beside an answer it keeps.
    answered: Arc<std::sync::Mutex<Option<Answered>>>,
```

In `Gateway::model`, after `chosen: Arc::new(tokio::sync::Mutex::new(None)),`:

```rust
            answered: Arc::new(std::sync::Mutex::new(None)),
```

In `impl GatewayModel`, after `stuck_to`:

```rust
    /// Who gave this model's last whole answer, and what it cost.
    pub(crate) fn answered(&self) -> Option<Answered> {
        self.answered.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
```

In `completion`, the branch that today reads

```rust
                        self.healthy(hop);
                        self.stick(hop, failed_first.as_deref());
                        open.finish("ok", None, answer.usage).await;
                        return Ok(answer);
```

becomes

```rust
                        self.healthy(hop);
                        self.stick(hop, failed_first.as_deref());
                        *self.answered.lock().unwrap_or_else(|e| e.into_inner()) = Some(Answered {
                            provider: hop.target.provider.clone(),
                            model: hop.target.model.clone(),
                            tokens: answer.usage.input_tokens.saturating_add(answer.usage.output_tokens),
                        });
                        open.finish("ok", None, answer.usage).await;
                        return Ok(answer);
```

- [ ] **Step 2: Let the gateway's test helpers be used from `answers.rs`**

In `gateway.rs`, the line `mod tests {` under `#[cfg(test)]` becomes:

```rust
pub(super) mod tests {
```

- [ ] **Step 3: Write the failing tests**

In `answers.rs`, add to the `tests` module:

```rust
    use crate::llm::gateway::tests::{gateway_over, metrics, store, target, Say, Scripted};
    use crate::llm::gateway::Ctx;
    use crate::store::StoredAnswer;

    fn by_a() -> Answered {
        Answered { provider: "a.example".into(), model: "a-model".into(), tokens: 12 }
    }

    #[tokio::test]
    async fn only_a_kept_role_with_a_store_has_a_key() {
        let (db, _dir) = store();
        let a = target("a", Scripted::new(&[Say::Text("ok")]));
        let with = gateway_over(&[a.clone()], Some(db));
        let without = gateway_over(&[a], None);

        assert_eq!(with.answer_key(Role::Page, "p", &text("x")), key(Role::Page, "standard", "p", &text("x")));
        assert!(with.answer_key(Role::Page, "p", &text("x")).is_some());
        assert_eq!(with.answer_key(Role::Title, "p", &text("x")), None, "a title is never kept");
        assert_eq!(with.answer_key(Role::Main, "p", &text("x")), None);
        assert_eq!(without.answer_key(Role::Page, "p", &text("x")), None, "nowhere to keep it");
    }

    #[tokio::test]
    async fn a_kept_answer_is_served_and_written_down_as_a_call_that_cost_nothing() {
        let (db, _dir) = store();
        let gateway = gateway_over(&[target("a", Scripted::new(&[]))], Some(db.clone()));
        let counts = metrics();
        let ctx = Ctx::bare(counts);
        let key = gateway.answer_key(Role::Page, "p", &text("x")).unwrap();

        assert_eq!(gateway.stored_answer(Role::Page, &ctx, &key).await, None);
        gateway.keep_answer(Role::Page, &ctx, &key, "Hotel Mashuk", by_a()).await;
        assert_eq!(gateway.stored_answer(Role::Page, &ctx, &key).await.as_deref(), Some("Hotel Mashuk"));

        let rows = db.model_calls().unwrap();
        assert_eq!(rows.len(), 1, "the miss wrote nothing: {rows:?}");
        let row = &rows[0];
        assert_eq!(
            (row.role.as_str(), row.tier.as_str(), row.provider.as_str(), row.model.as_str(), row.outcome.as_str()),
            ("page", "standard", "a.example", "a-model", "cached"),
        );
        assert_eq!((row.tries, row.input_tokens, row.output_tokens, row.tokens_saved), (0, 0, 0, 12));
        assert_eq!(row.cost_usd, 0.0);

        let page = counts.render();
        for line in [
            "scout_model_answer_cache_total{call=\"page\",outcome=\"miss\"} 1",
            "scout_model_answer_cache_total{call=\"page\",outcome=\"stored\"} 1",
            "scout_model_answer_cache_total{call=\"page\",outcome=\"hit\"} 1",
            "scout_model_calls_total{role=\"page\",provider=\"a.example\",model=\"a-model\",outcome=\"cached\"} 1",
        ] {
            assert!(page.contains(&format!("{line}\n")), "{line} is missing:\n{page}");
        }
    }

    #[tokio::test]
    async fn an_answer_is_kept_for_as_long_as_its_role_says() {
        let (db, _dir) = store();
        let gateway = gateway_over(&[target("a", Scripted::new(&[]))], Some(db.clone()));
        let ctx = Ctx::bare(metrics());
        let key = gateway.answer_key(Role::Delivery, "p", &text("x")).unwrap();

        gateway.keep_answer(Role::Delivery, &ctx, &key, "{}", by_a()).await;

        let in_six_days = (chrono::Utc::now().naive_utc() + chrono::Duration::days(6)).to_string();
        let in_eight_days = (chrono::Utc::now().naive_utc() + chrono::Duration::days(8)).to_string();
        let kept: StoredAnswer = db.stored_answer(&key, &in_six_days).unwrap().expect("still there on the sixth day");
        assert_eq!((kept.role.as_str(), kept.tier.as_str(), kept.tokens), ("delivery", "standard", 12));
        assert_eq!(db.stored_answer(&key, &in_eight_days).unwrap(), None, "gone by the eighth");
    }

    #[tokio::test]
    async fn a_dropped_answer_is_not_served_again() {
        let (db, _dir) = store();
        let gateway = gateway_over(&[target("a", Scripted::new(&[]))], Some(db));
        let counts = metrics();
        let ctx = Ctx::bare(counts);
        let key = gateway.answer_key(Role::Extract, "p", &text("x")).unwrap();
        gateway.keep_answer(Role::Extract, &ctx, &key, "not json", by_a()).await;

        gateway.drop_answer(Role::Extract, &ctx, &key).await;

        assert_eq!(gateway.stored_answer(Role::Extract, &ctx, &key).await, None);
        assert!(counts.render().contains("scout_model_answer_cache_total{call=\"extract\",outcome=\"dropped\"} 1\n"));
    }
```

- [ ] **Step 4: Run them to see them fail**

Run: `cargo test -p scout-core --lib llm::answers`
Expected: FAIL to compile, `no method named answer_key found for struct Arc<Gateway>`.

- [ ] **Step 5: Write the four doors**

In `answers.rs`, add to the imports at the top:

```rust
use super::gateway::{Ctx, Gateway};
use super::record::now_text;
use crate::store::{ModelCallRow, StoredAnswer};
```

and after the `key` function, before the tests:

```rust
/// A moment, in the form `model_answers` is written in.
fn stamp(at: chrono::NaiveDateTime) -> String {
    at.format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

impl Gateway {
    /// The key `role`'s answer to this question is kept under. `None`
    /// when it is not kept: the role's answers never are, or this gateway
    /// has nowhere to keep them.
    pub(crate) fn answer_key(&self, role: Role, preamble: &str, prompt: &Message) -> Option<String> {
        kept_for(role)?;
        self.store.as_ref()?;
        key(role, self.routes.default_tier(role), preamble, prompt)
    }

    /// The answer kept under `key`, if one is there and has not expired.
    /// A hit is written down as a model call that cost nothing and saved
    /// what the first call spent. A store that cannot be read is a miss.
    pub(crate) async fn stored_answer(&self, role: Role, ctx: &Ctx, key: &str) -> Option<String> {
        let store = self.store.clone()?;
        let began = std::time::Instant::now();
        let found = {
            let (store, key, now) = (store.clone(), key.to_string(), now_text());
            match crate::core::blocking(move || store.stored_answer(&key, &now)).await {
                Ok(found) => found,
                Err(e) => {
                    tracing::warn!(error = %e, "could not look for a kept answer");
                    None
                }
            }
        };
        let Some(found) = found else {
            ctx.metrics.model_answer(role.as_str(), "miss");
            return None;
        };
        ctx.metrics.model_answer(role.as_str(), "hit");
        ctx.metrics.model_call_cached(role.as_str(), &found.provider, &found.model);
        let row = ModelCallRow {
            run_id: ctx.run_id,
            account_id: ctx.account_id,
            started_at: now_text(),
            role: role.as_str().to_string(),
            tier: found.tier.clone(),
            picked: self.routes.of(role).first().map(|hop| hop.picked).unwrap_or("fixed").to_string(),
            provider: found.provider.clone(),
            model: found.model.clone(),
            api: "chat".to_string(),
            hop: 0,
            outcome: "cached".to_string(),
            error_kind: None,
            tries: 0,
            first_byte_ms: None,
            total_ms: began.elapsed().as_millis().min(i64::MAX as u128) as i64,
            input_tokens: 0,
            cached_tokens: 0,
            output_tokens: 0,
            reasoning_tokens: 0,
            tokens_saved: found.tokens,
            cost_usd: 0.0,
        };
        if let Err(e) = crate::core::blocking(move || store.record_model_call(&row)).await {
            tracing::warn!(error = %e, "could not record a model call served from a kept answer");
        }
        Some(found.answer)
    }

    /// Keeps `answer` under `key` for as long as `role`'s answers are
    /// kept. Never fails its caller: the answer is already in hand.
    pub(crate) async fn keep_answer(&self, role: Role, ctx: &Ctx, key: &str, answer: &str, by: Answered) {
        let (Some(store), Some(keep)) = (self.store.clone(), kept_for(role)) else {
            return;
        };
        let now = chrono::Utc::now().naive_utc();
        let until = now + chrono::Duration::from_std(keep).unwrap_or_else(|_| chrono::Duration::zero());
        let row = StoredAnswer {
            key: key.to_string(),
            role: role.as_str().to_string(),
            tier: self.routes.default_tier(role).to_string(),
            provider: by.provider,
            model: by.model,
            answer: answer.to_string(),
            tokens: i64::try_from(by.tokens).unwrap_or(i64::MAX),
            written_at: stamp(now),
            expires_at: stamp(until),
        };
        match crate::core::blocking(move || store.keep_answer(&row)).await {
            Ok(()) => ctx.metrics.model_answer(role.as_str(), "stored"),
            Err(e) => tracing::warn!(error = %e, "could not keep a side call's answer"),
        }
    }

    /// Forgets the answer under `key`: its caller could not read it.
    pub(crate) async fn drop_answer(&self, role: Role, ctx: &Ctx, key: &str) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let key = key.to_string();
        match crate::core::blocking(move || store.drop_answer(&key)).await {
            Ok(_) => ctx.metrics.model_answer(role.as_str(), "dropped"),
            Err(e) => tracing::warn!(error = %e, "could not drop a kept answer"),
        }
    }
}
```

- [ ] **Step 6: Run the tests**

Run: `cargo test -p scout-core --lib llm::`
Expected: PASS, the gateway's own tests included.

- [ ] **Step 7: Commit**

```bash
git add crates/scout-core/src/llm/gateway.rs crates/scout-core/src/llm/answers.rs
git commit -m "feat(llm): the gateway finds, keeps and drops a side call's answer; a hit is a cached call"
```

---

### Task 5: A side call looks before it asks, and keeps what its caller could read

**Files:**
- Modify: `crates/scout-core/src/agent.rs`
- Modify: `crates/scout-core/src/inbox.rs`
- Modify: `crates/scout-core/src/tools/delivery.rs`
- Modify: `crates/scout-core/src/llm/answers.rs` (tests only)

- [ ] **Step 1: Write the failing tests**

In `answers.rs`, add to the `tests` module:

```rust
    use crate::agent::{side_call_with, Read, Unread, SIDE_PAGE, SIDE_TITLE};

    const BUDGET: Duration = Duration::from_secs(5);

    fn whole(answer: &str) -> anyhow::Result<Read<String>> {
        Ok(Read::Keep(answer.to_string()))
    }

    #[tokio::test]
    async fn the_same_page_read_twice_asks_the_model_once() {
        let (db, _dir) = store();
        let a = Scripted::new(&[Say::Text("<think>a voucher</think>Hotel Mashuk")]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db.clone()));
        let counts = metrics();

        let first = side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "Write out the text.", "page one", whole).await.unwrap();
        let second = side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "Write out the text.", "page one", whole).await.unwrap();

        assert_eq!((first.as_str(), second.as_str()), ("Hotel Mashuk", "Hotel Mashuk"), "kept without its reasoning");
        assert_eq!(a.times_asked(), 1);
        let rows = db.model_calls().unwrap();
        assert_eq!(rows.iter().map(|r| r.outcome.as_str()).collect::<Vec<_>>(), vec!["ok", "cached"]);
        assert_eq!(rows[1].tokens_saved, 12, "the 10 in and 2 out the first call spent");
    }

    #[tokio::test]
    async fn another_page_or_another_preamble_is_another_question() {
        let (db, _dir) = store();
        let a = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db));
        let counts = metrics();

        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "Write out the text.", "page one", whole).await.unwrap();
        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "Write out the text.", "page two", whole).await.unwrap();
        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "Write it all out.", "page one", whole).await.unwrap();

        assert_eq!(a.times_asked(), 3);
    }

    #[tokio::test]
    async fn a_title_is_asked_for_every_time() {
        let (db, _dir) = store();
        let a = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db));
        let counts = metrics();

        side_call_with(&gateway, counts, SIDE_TITLE, BUDGET, "Name it.", "a thread", whole).await.unwrap();
        side_call_with(&gateway, counts, SIDE_TITLE, BUDGET, "Name it.", "a thread", whole).await.unwrap();

        assert_eq!(a.times_asked(), 2);
        assert!(!counts.render().contains("scout_model_answer_cache_total{call=\"title\""), "not even looked for");
    }

    #[tokio::test]
    async fn with_nowhere_to_keep_it_every_call_asks() {
        let a = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone())], None);
        let counts = metrics();

        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.unwrap();
        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.unwrap();

        assert_eq!(a.times_asked(), 2);
    }

    #[tokio::test]
    async fn an_answer_its_caller_could_not_read_comes_back_as_it_was_said_and_is_asked_again() {
        let (db, _dir) = store();
        let a = Scripted::new(&[Say::Text("I could not find a table."), Say::Text("{\"ok\":true}")]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db));
        let counts = metrics();
        let json = |answer: &str| -> anyhow::Result<Read<serde_json::Value>> { Ok(Read::Keep(serde_json::from_str(answer)?)) };

        let first = side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", json).await.unwrap_err();
        let unread = first.downcast_ref::<Unread>().expect("the caller can tell an answer it could not read from no answer");
        assert_eq!(unread.answer, "I could not find a table.");
        assert_eq!(first.to_string(), unread.why.to_string(), "worded as the reader worded it");

        let second = side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", json).await.unwrap();
        assert_eq!(second, serde_json::json!({"ok": true}));
        assert_eq!(a.times_asked(), 2, "nothing was kept of the first");
    }

    #[tokio::test]
    async fn an_answer_read_for_this_once_is_not_kept() {
        let (db, _dir) = store();
        let a = Scripted::new(&[]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db));
        let counts = metrics();
        let once = |answer: &str| -> anyhow::Result<Read<String>> { Ok(Read::Once(answer.to_string())) };

        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", once).await.unwrap();
        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", once).await.unwrap();

        assert_eq!(a.times_asked(), 2);
        assert!(!counts.render().contains("outcome=\"stored\""));
    }

    #[tokio::test]
    async fn a_kept_answer_its_caller_no_longer_reads_is_dropped_and_the_model_asked() {
        let (db, _dir) = store();
        let a = Scripted::new(&[Say::Text("old shape"), Say::Text("new shape")]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db));
        let counts = metrics();
        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.unwrap();

        let only_new = |answer: &str| -> anyhow::Result<Read<String>> {
            anyhow::ensure!(answer == "new shape", "not the shape this build reads");
            Ok(Read::Keep(answer.to_string()))
        };
        let read = side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", only_new).await.unwrap();

        assert_eq!(read, "new shape");
        assert_eq!(a.times_asked(), 2);
        assert!(counts.render().contains("scout_model_answer_cache_total{call=\"page\",outcome=\"dropped\"} 1\n"));
        // And the new one took its place.
        assert_eq!(side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", only_new).await.unwrap(), "new shape");
        assert_eq!(a.times_asked(), 2);
    }

    #[tokio::test]
    async fn an_answer_that_was_all_thinking_is_not_kept() {
        let (db, _dir) = store();
        let a = Scripted::new(&[Say::Text("<think>hm</think>"), Say::Text("Hotel Mashuk")]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db));
        let counts = metrics();

        assert!(side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.is_err());
        assert_eq!(side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.unwrap(), "Hotel Mashuk");
        assert_eq!(a.times_asked(), 2);
    }

    #[tokio::test]
    async fn an_expired_answer_is_asked_again() {
        let (db, _dir) = store();
        let a = Scripted::new(&[Say::Text("fresh")]);
        let gateway = gateway_over(&[target("a", a.clone())], Some(db.clone()));
        let counts = metrics();
        let key = gateway.answer_key(Role::Page, "p", &text("x")).unwrap();
        db.keep_answer(&StoredAnswer {
            key,
            role: "page".into(),
            tier: "standard".into(),
            provider: "a.example".into(),
            model: "a-model".into(),
            answer: "stale".into(),
            tokens: 12,
            written_at: "2026-01-01 00:00:00.000".into(),
            expires_at: "2026-01-02 00:00:00.000".into(),
        })
        .unwrap();

        assert_eq!(side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.unwrap(), "fresh");
        assert_eq!(a.times_asked(), 1);
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib llm::answers`
Expected: FAIL to compile, `unresolved imports crate::agent::Read, crate::agent::Unread`.

- [ ] **Step 3: Rewrite `side_call` and `side_call_with`**

In `agent.rs`, replace `side_call` and `side_call_with` (and their doc comments) with:

```rust
/// What a side call's caller read in an answer, and whether the answer
/// is worth keeping for the next time the same question is asked.
pub(crate) enum Read<T> {
    /// Read, and good for as long as this call's answers are kept.
    Keep(T),
    /// Read, and to be asked again next time: nothing was found in it.
    Once(T),
}

impl<T> Read<T> {
    fn into_inner(self) -> T {
        match self {
            Read::Keep(value) | Read::Once(value) => value,
        }
    }
}

/// The model answered and its caller could not read the answer. Worded as
/// the reader worded it, and holding what the model said, so a caller can
/// tell this from a model that gave no answer.
#[derive(Debug)]
pub(crate) struct Unread {
    pub answer: String,
    pub why: anyhow::Error,
}

impl std::fmt::Display for Unread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.why.fmt(f)
    }
}

impl std::error::Error for Unread {}

/// One tool-less side call: `preamble` and `prompt` to the model of
/// `call`'s role, bounded by `budget`. The gateway times and counts it;
/// `/metrics` carries its tokens (reasoning apart), its time and how it
/// ended, by model. The answer comes back with its reasoning stripped;
/// one that was all reasoning — the pattern `text.rs` describes — is an
/// error here and `empty` on the page.
///
/// An answer to `page` or `photo` is kept and given again to the same
/// question (`llm::answers`); any answer that says something is worth
/// keeping.
pub(crate) async fn side_call(
    d: &AgentDeps,
    call: &'static str,
    budget: std::time::Duration,
    preamble: &str,
    prompt: impl Into<rig::completion::Message> + Send,
) -> Result<String> {
    side_call_with(&d.gateway, d.metrics, call, budget, preamble, prompt, |answer| Ok(Read::Keep(answer.to_string()))).await
}

/// `side_call` for a caller that reads the answer into something, or that
/// cannot hold the deps: a rig tool owns its fields, and `AgentDeps` is
/// only ever borrowed.
///
/// `read` turns the answer into what the caller wanted. For a call whose
/// answers are kept, a kept answer is handed to `read` and the model is
/// not asked; a kept answer `read` refuses is dropped and the model asked
/// after all. A new answer is kept only when `read` says `Keep`: what a
/// caller could not read, or found nothing in, is asked again next time.
/// An answer `read` refuses comes back as `Unread`.
pub(crate) async fn side_call_with<T>(
    gateway: &std::sync::Arc<crate::llm::Gateway>,
    metrics: &'static crate::metrics::Metrics,
    call: &'static str,
    budget: std::time::Duration,
    preamble: &str,
    prompt: impl Into<rig::completion::Message> + Send,
    read: impl Fn(&str) -> Result<Read<T>> + Send + Sync,
) -> Result<T> {
    use rig::completion::Prompt;
    let role = crate::llm::Role::named(call).expect("a side call's name is one of the roles");
    let ctx = crate::llm::Ctx::bare(metrics);
    let prompt: rig::completion::Message = prompt.into();
    let key = gateway.answer_key(role, preamble, &prompt);
    if let Some(key) = &key {
        if let Some(kept) = gateway.stored_answer(role, &ctx, key).await {
            match read(&kept) {
                Ok(read) => return Ok(read.into_inner()),
                // Kept by a build that read answers differently.
                Err(_) => gateway.drop_answer(role, &ctx, key).await,
            }
        }
    }
    // The budget covers every try on every target together: the gateway
    // starts none it cannot finish, and the timeout below is the backstop.
    let model = gateway.model(role, ctx.clone()).until(std::time::Instant::now() + budget);
    let asked = model.clone();
    let agent = rig::agent::AgentBuilder::new(model).preamble(preamble).build();
    let text = match tokio::time::timeout(budget, agent.prompt(prompt)).await {
        Ok(Ok(answer)) => {
            let text = crate::text::strip_thinking(&answer);
            if text.trim().is_empty() {
                return Err(anyhow::anyhow!("the model answered with nothing besides thinking"));
            }
            text
        }
        Ok(Err(e)) => return Err(e.into()),
        Err(_) => return Err(anyhow::anyhow!("the model did not answer in time")),
    };
    match read(&text) {
        Ok(Read::Keep(value)) => {
            if let (Some(key), Some(by)) = (&key, asked.answered()) {
                gateway.keep_answer(role, &ctx, key, &text, by).await;
            }
            Ok(value)
        }
        Ok(Read::Once(value)) => Ok(value),
        Err(why) => Err(Unread { answer: text, why }.into()),
    }
}
```

In the same file's test `a_side_call_needs_only_the_side_model_and_is_counted_under_its_own_name`, the call becomes:

```rust
        let answer = side_call_with(&gateway, metrics, SIDE_DELIVERY, TITLE_BUDGET, "One JSON object.", "Shop: shop.example", |said| {
            Ok(Read::Keep(said.to_string()))
        })
        .await
        .unwrap();
```

- [ ] **Step 4: The extraction says what is worth keeping**

In `inbox.rs`, in `extract`, the two lines

```rust
    let answer = crate::agent::side_call(&core.deps, crate::agent::SIDE_EXTRACT, EXTRACT_BUDGET, EXTRACT_PREAMBLE, prompt).await?;
    Extraction::parse_many(&answer)
```

become

```rust
    // Kept for the retries of this mail, and only when a booking was
    // found: a file sent again after "nothing in it" is asked again.
    crate::agent::side_call_with(
        &core.deps.gateway,
        core.deps.metrics,
        crate::agent::SIDE_EXTRACT,
        EXTRACT_BUDGET,
        EXTRACT_PREAMBLE,
        prompt,
        |answer| {
            let found = Extraction::parse_many(answer)?;
            Ok(if found.iter().any(|e| e.booking) { crate::agent::Read::Keep(found) } else { crate::agent::Read::Once(found) })
        },
    )
    .await
```

- [ ] **Step 5: The delivery desk says what is worth keeping**

In `tools/delivery.rs`, the import becomes

```rust
use crate::agent::{side_call_with, AgentDeps, Read, Unread, SIDE_DELIVERY};
```

and in the function that ends with `reading`, everything from `let asked = side_call_with(` to the closing `reading` becomes:

```rust
        // Kept for a week, and only when the check against the page took
        // it: an answer the check refused is asked again next time.
        let asked = side_call_with(self.gateway, self.metrics, SIDE_DELIVERY, READ_BUDGET, DELIVERY_PREAMBLE, prompt(host, country, &text), |said| {
            let (terms, refused) = checked(read_answer(said)?, &text, host, country);
            let read = (said.to_string(), terms, refused);
            Ok(if refused.is_none() { Read::Keep(read) } else { Read::Once(read) })
        });
        let (said, terms, refused) = match asked.await {
            Ok(read) => read,
            Err(e) => {
                reading.model_failed = true;
                match e.downcast_ref::<Unread>() {
                    Some(unread) => {
                        reading.answer = Some(unread.answer.clone());
                        reading.detail = Some("model: not the JSON asked for".to_string());
                    }
                    None => {
                        // How it ended — failed, timeout, empty — is on `/metrics`.
                        tracing::warn!(host, error = %e, "the side model gave no answer about a delivery page");
                        reading.detail = Some("model: no answer".to_string());
                    }
                }
                return reading;
            }
        };
        reading.answer = Some(said);
        reading.terms = terms;
        reading.detail = refused.map(str::to_string);
        reading
    }
```

- [ ] **Step 6: Run the new tests**

Run: `cargo test -p scout-core --lib llm::answers`
Expected: PASS, seventeen tests.

- [ ] **Step 7: Run everything, and settle what the store changed**

Run: `cargo test -p scout-core --lib && cargo test -p scout-web -p scout-telegram`

A test that asks the same `page`, `photo`, `extract` or `delivery` question twice of a `Core` and counts the model's requests now sees one request where it saw two. For each such failure, decide which it is:

- The test is about something else and repeats a question by accident: make the two questions differ (another page's bytes, another shop's text).
- The test says a repeat must reach the model again: read why. If it is a re-send after nothing was found, or after a failure, it must still pass as written — that is what `Read::Once` and `Unread` are for, and a failure here is a bug in this task.

No test's expectation is weakened to make it pass. List each test changed, and why, in the commit message.

Expected after that: all pass.

- [ ] **Step 8: Clippy**

Run: `cargo clippy --workspace --all-targets`
Expected: no warnings from the crates of this workspace.

- [ ] **Step 9: Commit**

```bash
git add crates/scout-core/src/agent.rs crates/scout-core/src/inbox.rs crates/scout-core/src/tools/delivery.rs crates/scout-core/src/llm/answers.rs
git commit -m "feat(llm): a side call asked the same question twice is answered from the store"
```

---

### Task 6: The hourly prune, and what is written down

**Files:**
- Modify: `crates/scout-core/src/core.rs`
- Modify: `README.md`
- Modify: `docs/superpowers/specs/2026-12-04-llm-gateway-design.md`
- Modify: `docs/BOARD.md`

- [ ] **Step 1: Prune what expired, and let one table's failure not stop the others**

In `core.rs`, `prune_model_calls` and the comment above its constant become:

```rust
    /// How long a model call's row is kept: the longest window `/stat`
    /// is asked for. A chooser's rows are kept as long. A kept answer
    /// goes when it expires, which its own row says.
    const MODEL_CALLS_KEEP_DAYS: i64 = 90;

    async fn prune_model_calls(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || {
            let now = chrono::Utc::now().naive_utc().to_string();
            let (mut gone, mut failed) = (0, None);
            // Each on its own: one table that cannot be pruned today must
            // not leave the other two unpruned.
            for pruned in [
                store.prune_model_calls(Self::MODEL_CALLS_KEEP_DAYS),
                store.prune_model_choices(Self::MODEL_CALLS_KEEP_DAYS),
                store.prune_model_answers(&now),
            ] {
                match pruned {
                    Ok(n) => gone += n,
                    Err(e) => {
                        failed.get_or_insert(e);
                    }
                }
            }
            match failed {
                Some(e) => Err(e),
                None => Ok(gone),
            }
        })
        .await
    }
```

- [ ] **Step 2: Test it**

In the `tests` module of `core.rs`, beside the existing test of `prune_model_calls` (find it with `grep -n 'prune_model_calls' crates/scout-core/src/core.rs`), add:

```rust
    #[tokio::test]
    async fn the_hourly_prune_takes_kept_answers_that_expired() {
        let (core, _dir) = core();
        let answer = |key: &str, expires_at: &str| crate::store::StoredAnswer {
            key: key.into(),
            role: "page".into(),
            tier: "legacy".into(),
            provider: "p".into(),
            model: "m".into(),
            answer: "text".into(),
            tokens: 1,
            written_at: "2026-01-01 00:00:00.000".into(),
            expires_at: expires_at.into(),
        };
        core.store().keep_answer(&answer("old", "2026-01-02 00:00:00.000")).unwrap();
        core.store().keep_answer(&answer("new", "2999-01-01 00:00:00.000")).unwrap();

        assert_eq!(core.prune_model_calls().await.unwrap(), 1);

        let now = chrono::Utc::now().naive_utc().to_string();
        assert!(core.store().stored_answer("new", &now).unwrap().is_some());
        assert!(core.store().drop_answer("new").unwrap());
        assert!(!core.store().drop_answer("old").unwrap(), "already pruned");
    }
```

If the module's helper that builds a test `Core` is not named `core()`, use the one the neighbouring test uses.

Run: `cargo test -p scout-core --lib core::tests::the_hourly_prune`
Expected: PASS.

- [ ] **Step 3: README**

In `README.md`, in "How it works", after the paragraph that begins "A target is one model at one provider." and before the one that begins "With only the `LLM_*` variables set", add:

```markdown
A side call asked the same question twice is not asked of a model the
second time. The answer to a PDF's page, a booking's extraction, a photo
and a shop's delivery page is kept in `model_answers` under a hash of the
call, its tier, the preamble and the whole prompt, and given again: a
page and an extraction for a day, which covers the three tries a mail
gets; a delivery page for a week; a photo for thirty days. An answer is
kept only once its caller could read it, and an extraction only when it
found a booking, so a reply that was not the JSON asked for, or a file
sent again after nothing was found in it, is asked again. A hit is a row
in `model_calls` that says `cached` and how many tokens it saved, and a
count in `scout_model_answer_cache_total`.
```

In the diagram of the gateway in the same section, the line

```
 six side calls ───►│     ▼                                            │
```

is left as it is; the store sits in front of the gateway, in `side_call_with`, and the paragraph above says so.

In "Honest limitations", after the entry that begins "**Failover is between targets you configured.**", add:

```markdown
- **A kept answer is not asked again.** A page read wrongly is read the
  same for a day, and a photo described wrongly for thirty, unless its
  caption changes. Kept answers hold what was read, a page's text or a
  booking, with no account beside them, in the same database as the mail
  they came from.
```

Update the test count in "`cargo test` runs **1,902 tests**" to what this prints:

```bash
cargo test --workspace -- --list 2>/dev/null | grep -c ': test$'
```

- [ ] **Step 4: The spec**

In `docs/superpowers/specs/2026-12-04-llm-gateway-design.md`, append:

```markdown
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
- **A delivery answer is kept only when the check against the page took
  it.**
- **The table also holds the provider**, for the `cached` row.
- **A hit's row** has the tier and model of the first call, no tries, no
  tokens, no cost, and the first call's input and output tokens as
  tokens saved.
- **Side calls carry no account**, so neither do kept answers.
- **The hourly prune takes each table on its own**: one that fails no
  longer leaves the others unpruned.
```

- [ ] **Step 5: The board**

In `docs/BOARD.md`, as the first entry under `## Done` (replace the two hashes with the commits of Tasks 4 and 5, and the count with what the cache tests number):

```markdown
- [x] 2026-12-06 — **The LLM gateway, step 3: stored answers** (`<task 4 hash>`, `<task 5 hash>`): a side call asked the same question twice is answered the second time from `model_answers`, with no model call. Kept: a PDF's page and a booking's extraction for a day, which covers a mail's three tries; a shop's delivery page for a week; a photo for thirty days. Never: titles, the continuation check, an agent's turn. The key is a SHA-256 over the call, its tier, the preamble and the whole prompt, a picture's bytes included; the prompt itself is not stored. An answer is kept only once its caller read it: a reply that was not the JSON asked for is asked again on the retry, an extraction that found no booking is asked again when the file is re-sent, a delivery answer the page check refused is asked again, and a kept answer a later build cannot read is dropped. A hit is a `cached` row in `model_calls` with the first call's tokens as tokens saved, and `scout_model_answer_cache_total` counts hit, miss, stored and dropped by call. Schema step 31. The hourly prune now takes each of its three tables on its own. Departs from the design in where the store sits and in a day, not thirty, for pages and extractions; the design's last section says why. Not deployed
```

- [ ] **Step 6: Run everything once more**

Run: `cargo test -p scout-core --lib && cargo test -p scout-web -p scout-telegram && cargo clippy --workspace --all-targets`
Expected: all pass, no warnings from this workspace.

- [ ] **Step 7: Commit**

```bash
git add crates/scout-core/src/core.rs README.md docs/superpowers/specs/2026-12-04-llm-gateway-design.md docs/BOARD.md
git commit -m "feat(llm): kept answers are pruned hourly; the store, for a reader"
```

---

## After the code

1. **Deploy.** Schema step 31 makes the deploy's migration take its backup first, as every step does. Nothing in `deploy/llm.toml` or `.env` changes.
2. **See it work.** Forward a booking as a PDF with no text layer, twice the same day: the second time `scripts/metrics.sh scout_model_answer_cache_total` shows `call="page",outcome="hit"`. A mail whose booking was found is held on a re-send and never reaches the extractor, so `extract` hits show only when a mail is retried after a later failure.
3. **A week later**, read `hit` against `miss` per call. A call with no hits in a week is being kept for nothing.

## Waves, for one `muse exec` per task

| wave | tasks | files, disjoint within the wave |
|---|---|---|
| A | 1, 2, 3 | `store.rs` + `store/model_answers.rs`; `metrics.rs`; `llm/answers.rs` + `llm/mod.rs` |
| B | 4 | `llm/gateway.rs`, `llm/answers.rs` |
| C | 5 | `agent.rs`, `inbox.rs`, `tools/delivery.rs`, `llm/answers.rs` |
| — | 6 | Claude: `core.rs` and the documents |

After each wave Claude compiles, runs the suites, runs clippy and commits. Step 7 of Task 5 is Claude's, not Muse's: it is a judgement about other tests. One Fable review over the whole range at the end.

## Self-review

- **Spec coverage.** The table, the key, the four kept calls, `cached` rows with tokens saved, the hourly delete and the `/metrics` series each have a task. The two things the spec left out stay out, except that an unreadable kept answer is dropped, which the departures table explains.
- **Types.** `StoredAnswer` (Task 1) is what `keep_answer` and `stored_answer` take and return in Tasks 4 to 6. `Answered` (Task 3) is what `GatewayModel::answered` returns and `Gateway::keep_answer` takes (Task 4), and what `side_call_with` passes between them (Task 5). `Read` and `Unread` (Task 5) are used by `inbox.rs`, `delivery.rs` and the tests of Task 5 only.
- **Not verified by this plan.** That `INSERT OR REPLACE` behaves on DuckDB as written is Task 1's second test. Which existing tests repeat a question is found by running them, in Task 5 Step 7.
