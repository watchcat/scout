# Shared Threads — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> This repository's owner prefers another executor: one `muse exec` per file-disjoint task, Claude wiring, compiling, reviewing and committing. The waves for that are at the end.

**Goal:** A thread can be given a public, read-only link that shows the conversation as it stood when it was shared, made from the browser's sidebar or with `/share` on Telegram, and turned off on the account page.

**Architecture:** Sharing copies the turns a person sees (`session::transcript_of`, run ids dropped) as JSON into a new table, `shared_threads`, under a 22-character random token. A new core module, `shared_threads`, owns making, reading, listing and turning off. The site serves the copy at `GET /s/{token}` as a server-rendered page with no script; the browser and the bot are two callers of the same core function.

**Tech Stack:** Rust (axum, duckdb, tokio, teloxide, chrono, serde_json), plain JavaScript for the chat client, `node --test` for its tests.

**Spec:** `docs/superpowers/specs/2026-12-17-shared-threads-design.md`.

---

## Where this departs from the spec

| the spec says | this plan does | why |
|---|---|---|
| `/s/{token}` is "on the public router" | It is mounted with the signed-in half, as `/join/{token}` is, and needs no session | The public router's state has no `Core`. Only `AuthState` reaches the store. A deployment with no auth keys has no chat either, so nothing to share |
| `Referrer-Policy: no-referrer` on the page | The page keeps the half's `strict-origin` | `security_headers` sets it on every response of that half, unconditionally. `strict-origin` sends `https://goodscout.fyi/` and never the path, so the token does not leave. Making one page `no-referrer` buys nothing |
| `Cache-Control: no-store` is added | Nothing is added | The same layer already sends it |
| A turn's text goes through `pages::escape` | A new `pages::escape_text`, which escapes `&`, `<`, `>` only | `chat.js` escapes those three. `pages::escape` also turns `"` into `&quot;`, and the link rule then reads `&quot` as part of an address: `"https://a.b"` would link to `https://a.b&quot`. The text goes into element content, where a quote needs no escaping |
| The page is "in the reader's theme (`theme.js`)" | It uses `pages::shell` as it is: one dark palette | The small pages (`/join`, `/account`, `/sign-in`) share that shell and none has a theme picker. Theming the shell is its own piece of work |
| Share opens a dialog with Cancel and Make link, then shows the address with Copy | `window.confirm` with the warning, then the address is copied and shown in the notice line | It is how this sidebar already asks (Delete) and how a trip's link is handed over (copy, then say so). No dialog component exists to reuse |
| `GET /account/shared` (JSON) and `POST /account/shared/{token}/off` | The account page renders the list itself; turning off is a form, `POST /account/shared/off`, with `token` and `csrf` fields, answered 303 to `/account` | The account page is server-rendered forms with no script. A JSON list would have no reader |
| The store gains `count_shared_threads` | The count is inside `insert_shared_thread` | Count and insert must be under one lock; a separate method invites calling them apart |
| The token is "minted by the caller as a trip link's is" | `shared_threads::fresh_token` and `is_token` live in core | Two callers mint it, the site and the bot, and the bot has neither `rand` nor `base64` |
| "Turn off" on the account page is behind a confirm | The form posts on one press | The page runs no script and the site's policy allows no inline one; a confirm would be a second page. Turning off is the safe direction, and sharing again makes a new link |
| `/share` answers with the address and the warning | It also names what it shared: the thread's title and how many messages | Found in review: "the current thread" is the one last used anywhere, the browser included, and on this channel the link exists before anyone is asked |
| Linkify cases: "one JSON file, read by a Rust test and by `chat.test.mjs`" | The same, at `crates/scout-web/src/linkify_cases.json` | — |

## What is there today

Read on 2026-12-17, at `d3ae18c`.

- `crates/scout-core/src/store.rs`: `MIGRATIONS` (the finished shape, near line 436–660); `STEP_n_…` constants and `steps()` (last is 33, near line 1957–2006); `Store::open` runs `MIGRATIONS` then `apply_steps`; `fn conn(&self)` is private and usable from child modules; `ThreadRow` (line 2108) and `threads_of` (line 2950); `owns_thread`, `thread_title`, `delete_conversation`, `expire_conversations(older_than_secs, except)`; tests' `test_store()` and `shape(conn, table)`.
- `crates/scout-core/src/store/`: one file per newer table (`model_answers.rs` is the model to copy), declared at the top of `store.rs` as `mod x; pub use x::Row;`.
- `crates/scout-core/src/session.rs`: `pub(crate) fn transcript_of(store, conversation_id) -> Vec<Turn>`, `pub(crate) fn latest_direct(store, account_id) -> Option<i64>`, `threads(core, account)` builds `scout_api::Thread` (line 426), `seed_exchange_for_tests(core, account, scope, you, scout) -> i64`, `save_history(store, id, &[LlmMessage])`.
- `crates/scout-api/src/lib.rs`: `Role { You, Scout }`, `Turn { role, text, run_id }` (`run_id` skipped when `None`), `Thread { id, title, pinned, updated_at, current }`, and a test that builds a `Thread` (line 476).
- `crates/scout-core/src/core.rs`: `Core::store()` is `pub(crate)`; `crate::core::blocking(closure).await`.
- `crates/scout-web/src/pages.rs`: `SHELL`, `shell(title, body)` (title unescaped), `escape`, `Account<'a>` and `account(&Account)`, `sorry()`.
- `crates/scout-web/src/lib.rs`: `AuthState` and `AuthState::new` (the limiters), `router` (the `signed_in` merge chain near line 222), `security_headers`, tests' helpers in `mod tests` (`test_app`, `test_app_with_a_round`, `admitted(core, "777")`, `get`, `get_with_cookie`, `post_with_cookie`, `post_json_with_cookie(app, uri, cookie, Some(&csrf), body)`, `body_of`, `TEST_KEY`, `DAY`).
- `crates/scout-web/src/routes/chat.rs`: `routes` (line 30), `thread_caller(&auth, &headers) -> Result<i64, Response>` (session + admission + CSRF header), `suggest_title` (the `by_account` use at line 749), tests `someone_elses_thread_is_not_found_on_every_route` (line 1739) and `threads_json`.
- `crates/scout-web/src/routes/account.rs`: `routes`, `account` handler, `sign_out` (a form with a `csrf` field checked by `session::csrf_ok_for`), tests' `form_token(app, cookie)`.
- `crates/scout-web/src/routes/auth.rs`: `pub(crate) fn client_bucket(&HeaderMap) -> String`.
- `crates/scout-web/src/chat.js`: `escapeHtml`, `linkify` (line 53–72), the sidebar row's tools (line 4581–4587), `post(path, body)`, `showNotice`, `hideNotice`, `vanished()`, `refreshThreads()`, `threadLabel(thread).text`, `deleteThread` (line 4741).
- `crates/scout-telegram/src/bot.rs`: `enum Command` (line 136), `HELP` (line 159), `handle_command` (line 449), the `Command::Metrics` arm (private-chat check) and its source-reading test (line 1841); `App { core, mini_app: Option<url::Url>, … }`. `mini_app` is `https://host/tg` and is `None` without an https `SCOUT_BASE_URL`.
- `cargo test --workspace` passes 2,027 tests. The README states that number at lines 970 and 1140.

Run from the repository root. One Rust test: `cargo test -p <crate> --lib <part of its name>`. The client's tests: `node --test 'crates/scout-web/src/*.test.mjs'`. Everything: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.

Work on a branch, `feat/shared-threads`, merged to `main` at the end as recent features were. Commits are in the house style: `type(scope): a prose subject`, a blank line, a prose body, and the trailer the session gives.

## File structure

| file | responsibility |
|---|---|
| `crates/scout-api/src/lib.rs` | `SharedThread`, `SharedPage`; `Thread::shared` |
| `crates/scout-core/src/store.rs` | Step 34, the table in `MIGRATIONS`, `ThreadRow::shared`, the `mod` line |
| `crates/scout-core/src/store/shared_threads.rs` (new) | The four statements on `shared_threads` |
| `crates/scout-core/src/shared_threads.rs` (new) | Tokens; share, page, list, turn off; the 50 cap |
| `crates/scout-core/src/session.rs` | `threads` passes `shared` through |
| `crates/scout-web/src/linkify.rs` (new) | The Rust port of `chat.js`' `linkify` |
| `crates/scout-web/src/linkify_cases.json` (new) | The cases both linkifies are held to |
| `crates/scout-web/src/pages.rs` | `escape_text`, `shared_thread`, `shared_dead`, the account page's section, a `__HEAD__` slot in the shell |
| `crates/scout-web/src/routes/shared.rs` (new) | `GET /s/{token}` |
| `crates/scout-web/src/routes/chat.rs` | `POST /chat/threads/{id}/share` |
| `crates/scout-web/src/routes/account.rs` | The list on `/account`, `POST /account/shared/off` |
| `crates/scout-web/src/lib.rs`, `routes/mod.rs` | Wiring: `mod linkify`, `pub mod shared`, the limiter, the merge |
| `crates/scout-web/src/chat.js`, `chat.html`, `chat.test.mjs` | The Share tool, the mark on a shared row |
| `crates/scout-telegram/src/share.rs` (new) | The address and the sentences `/share` answers with |
| `crates/scout-telegram/src/bot.rs`, `main.rs` | The command, its arm, the help line, `mod share` |
| `README.md` | The feature, the command, the test count |

---

### Task 1: The wire types

**Files:**
- Modify: `crates/scout-api/src/lib.rs` (after `Thread`, near line 273; tests at the end)

- [ ] **Step 1: Write the failing test**

In the `tests` module of `crates/scout-api/src/lib.rs`, after `a_thread_serialises_with_the_names_the_page_reads`:

```rust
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
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-api --lib a_shared`
Expected: does not compile, `cannot find struct SharedPage`.

- [ ] **Step 3: Add the types**

After the `Thread` struct:

```rust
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
```

- [ ] **Step 4: Run it to see it pass**

Run: `cargo test -p scout-api --lib a_shared`
Expected: 2 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-api/src/lib.rs
git commit -m "feat(api): a shared thread and the page it shows"
```

---

### Task 2: The table and its four statements

**Files:**
- Create: `crates/scout-core/src/store/shared_threads.rs`
- Modify: `crates/scout-core/src/store.rs` (the `mod` lines at the top; `MIGRATIONS`, after `model_answers` near line 660; a new step after `STEP_33_CALENDAR_SHADOW`; `steps()`; one test in `mod tests`)

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/store/shared_threads.rs` with the tests only, so the first run fails on the missing methods:

```rust
//! Copies of conversations that have a public link.

#[cfg(test)]
mod tests {
    use super::super::tests::test_store;
    use duckdb::params;

    const A: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const B: &str = "BBBBBBBBBBBBBBBBBBBBBB";

    #[test]
    fn a_copy_is_read_back_as_it_was_kept() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let thread = s.start_conversation(me, "direct").unwrap();
        assert!(s.insert_shared_thread(me, thread, A, Some("beans"), "[]", 50).unwrap());

        let row = s.shared_thread(A).unwrap().expect("the copy just kept");
        assert_eq!(row.token, A);
        assert_eq!(row.title.as_deref(), Some("beans"));
        assert_eq!(row.turns, "[]");
        assert!(row.created_at.ends_with('Z'), "not RFC 3339: {}", row.created_at);
        assert_eq!(s.shared_thread(B).unwrap(), None);
    }

    #[test]
    fn the_cap_refuses_the_one_past_it_and_counts_each_account_apart() {
        let (s, _d) = test_store();
        let (me, other) = (s.account_for_telegram(1).unwrap(), s.account_for_telegram(2).unwrap());
        let thread = s.start_conversation(me, "direct").unwrap();
        assert!(s.insert_shared_thread(me, thread, A, None, "[]", 1).unwrap());
        assert!(!s.insert_shared_thread(me, thread, B, None, "[]", 1).unwrap(), "past the cap");
        assert_eq!(s.shared_thread(B).unwrap(), None, "a refused copy was kept");
        let theirs = s.start_conversation(other, "direct").unwrap();
        assert!(s.insert_shared_thread(other, theirs, B, None, "[]", 1).unwrap(), "another account's count");
    }

    #[test]
    fn a_list_is_one_accounts_newest_first() {
        let (s, _d) = test_store();
        let (me, other) = (s.account_for_telegram(1).unwrap(), s.account_for_telegram(2).unwrap());
        let thread = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, thread, A, None, "[]", 50).unwrap();
        s.insert_shared_thread(me, thread, B, None, "[]", 50).unwrap();
        s.conn()
            .execute("UPDATE shared_threads SET created_at = created_at - INTERVAL 1 DAY WHERE token = ?", params![A])
            .unwrap();
        let theirs = s.start_conversation(other, "direct").unwrap();
        s.insert_shared_thread(other, theirs, "CCCCCCCCCCCCCCCCCCCCCC", None, "[]", 50).unwrap();

        let tokens: Vec<String> = s.shared_threads_of(me).unwrap().into_iter().map(|r| r.token).collect();
        assert_eq!(tokens, vec![B.to_string(), A.to_string()]);
    }

    #[test]
    fn only_its_author_turns_a_link_off() {
        let (s, _d) = test_store();
        let (me, other) = (s.account_for_telegram(1).unwrap(), s.account_for_telegram(2).unwrap());
        let thread = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, thread, A, None, "[]", 50).unwrap();

        assert!(!s.delete_shared_thread(other, A).unwrap(), "a stranger turned it off");
        assert!(s.shared_thread(A).unwrap().is_some());
        assert!(s.delete_shared_thread(me, A).unwrap());
        assert_eq!(s.shared_thread(A).unwrap(), None);
        assert!(!s.delete_shared_thread(me, A).unwrap(), "nothing left to turn off");
    }

    #[test]
    fn a_copy_outlives_its_thread_deleted_or_expired() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let deleted = s.start_conversation(me, "direct").unwrap();
        let expired = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, deleted, A, None, "[]", 50).unwrap();
        s.insert_shared_thread(me, expired, B, None, "[]", 50).unwrap();

        assert!(s.delete_conversation(me, deleted).unwrap());
        s.conn()
            .execute("UPDATE conversations SET updated_at = updated_at - INTERVAL 3 DAY WHERE id = ?", params![expired])
            .unwrap();
        assert_eq!(s.expire_conversations(48 * 3600, &[]).unwrap(), 1);

        assert!(s.shared_thread(A).unwrap().is_some(), "Delete took the copy with it");
        assert!(s.shared_thread(B).unwrap().is_some(), "expiry took the copy with it");
    }
}
```

In `crates/scout-core/src/store.rs`, in `mod tests`, next to `step_23_by_itself_builds_what_a_fresh_database_has`:

```rust
    #[test]
    fn step_34_by_itself_builds_the_shared_threads_table_a_fresh_database_has() {
        // Against a database that has conversations and messages in it:
        // the step adds a table and must leave what is there alone.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("v33.duckdb");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(MIGRATIONS).unwrap();
        conn.execute_batch(
            "DROP TABLE shared_threads;
             INSERT INTO accounts (id) VALUES (1);
             INSERT INTO conversations (id, account_id, scope) VALUES (1, 1, 'direct');
             INSERT INTO messages (id, conversation_id, position, body) VALUES (1, 1, 0, '{}');",
        )
        .unwrap();
        conn.execute_batch(STEP_34_SHARED_THREADS).unwrap();
        let (fresh, _d) = test_store();
        assert_eq!(shape(&fresh.conn(), "shared_threads"), shape(&conn, "shared_threads"));
        let kept: i64 = conn.query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 1, "the step touched what was already there");
    }
```

At the top of `store.rs`, after `pub use model_answers::StoredAnswer;`:

```rust
mod shared_threads;
pub use shared_threads::SharedThreadRow;
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib shared_thread`
Expected: does not compile: `SharedThreadRow` unresolved, `STEP_34_SHARED_THREADS` not found, no method `insert_shared_thread`.

- [ ] **Step 3: Add the table, the step and the statements**

In `store.rs`, inside `MIGRATIONS`, directly after the `model_answers` table:

```sql
-- A conversation as it stood when its author shared it. `turns` is the
-- JSON of what they saw, not the stored messages. `conversation_id` is
-- where it was copied from and nothing more: the thread may be gone.
CREATE TABLE IF NOT EXISTS shared_threads (
    token           TEXT PRIMARY KEY,
    account_id      BIGINT NOT NULL,
    conversation_id BIGINT NOT NULL,
    title           TEXT,
    turns           TEXT NOT NULL,
    created_at      TIMESTAMP NOT NULL DEFAULT current_timestamp
);
```

After `STEP_33_CALENDAR_SHADOW`:

```rust
/// Public copies of conversations. A new table and nothing else; see
/// `STEP_18_MAIL_PARTS` for why the step still builds the table
/// `MIGRATIONS` does.
const STEP_34_SHARED_THREADS: &str = r#"
CREATE TABLE IF NOT EXISTS shared_threads (
    token           TEXT PRIMARY KEY,
    account_id      BIGINT NOT NULL,
    conversation_id BIGINT NOT NULL,
    title           TEXT,
    turns           TEXT NOT NULL,
    created_at      TIMESTAMP NOT NULL DEFAULT current_timestamp
);
"#;
```

In `steps()`, after the line for 33:

```rust
        (34, Step::Sql(STEP_34_SHARED_THREADS)),
```

In `crates/scout-core/src/store/shared_threads.rs`, above the tests:

```rust
use super::Store;
use anyhow::Result;
use duckdb::{params, OptionalExt};

/// One copy, as stored. `turns` is JSON and is not parsed here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedThreadRow {
    pub token: String,
    pub title: Option<String>,
    pub turns: String,
    /// RFC 3339, UTC.
    pub created_at: String,
}

const COLUMNS: &str = "token, title, turns, strftime(created_at, '%Y-%m-%dT%H:%M:%SZ')";

fn row(r: &duckdb::Row) -> duckdb::Result<SharedThreadRow> {
    Ok(SharedThreadRow { token: r.get(0)?, title: r.get(1)?, turns: r.get(2)?, created_at: r.get(3)? })
}

impl Store {
    /// Keeps a copy under `token`, unless the account already has `cap`.
    /// `false` is the cap. The count and the insert are under one lock, so
    /// two presses cannot both be the last one allowed.
    pub fn insert_shared_thread(
        &self,
        account_id: i64,
        conversation_id: i64,
        token: &str,
        title: Option<&str>,
        turns: &str,
        cap: i64,
    ) -> Result<bool> {
        let conn = self.conn();
        let have: i64 = conn.query_row(
            "SELECT count(*) FROM shared_threads WHERE account_id = ?",
            params![account_id],
            |r| r.get(0),
        )?;
        if have >= cap {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO shared_threads (token, account_id, conversation_id, title, turns)
             VALUES (?, ?, ?, ?, ?)",
            params![token, account_id, conversation_id, title, turns],
        )?;
        Ok(true)
    }

    /// The copy a token names. Not owner-checked: the token is the key.
    pub fn shared_thread(&self, token: &str) -> Result<Option<SharedThreadRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(&format!("SELECT {COLUMNS} FROM shared_threads WHERE token = ?"), params![token], row)
            .optional()?)
    }

    /// An account's copies, newest first.
    pub fn shared_threads_of(&self, account_id: i64) -> Result<Vec<SharedThreadRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM shared_threads WHERE account_id = ? ORDER BY created_at DESC, token"
        ))?;
        let rows = stmt.query_map(params![account_id], row)?;
        rows.map(|r| r.map_err(Into::into)).collect()
    }

    /// Turns a link off: the row goes. `false` when the account has no
    /// such link, which is also what someone else's token looks like.
    pub fn delete_shared_thread(&self, account_id: i64, token: &str) -> Result<bool> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM shared_threads WHERE token = ? AND account_id = ?", params![token, account_id])? > 0)
    }
}
```

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test -p scout-core --lib shared_thread`
Expected: 6 passed.

Then: `cargo test -p scout-core --lib migrat`
Expected: all pass. If a test pins the last step's number at 33, it now reads 34: change the number, nothing else.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/store.rs crates/scout-core/src/store/shared_threads.rs
git commit -m "feat(store): a table of shared conversations, step 34"
```

---

### Task 3: The core module

**Files:**
- Create: `crates/scout-core/src/shared_threads.rs`
- Modify: `crates/scout-core/src/lib.rs` (one line, after `pub mod session;`)

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/shared_threads.rs`:

```rust
//! A public, read-only copy of a conversation, and the link to it.
//!
//! The copy is the turns a person sees, taken once. It is not the stored
//! messages: those hold what tools returned, and a public record must not.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::save_history;
    use crate::store::tests::test_store;
    use rig::completion::Message as LlmMessage;

    fn token(n: usize) -> String {
        format!("{n:0>22}")
    }

    fn thread(s: &crate::store::Store, account: i64, scope: &str) -> i64 {
        let id = s.start_conversation(account, scope).unwrap();
        save_history(s, id, &[LlmMessage::user("cheapest beans"), LlmMessage::assistant("my reasoning</think>EUR 3 at bol.com")]).unwrap();
        id
    }

    #[test]
    fn a_token_is_22_url_safe_characters_and_never_the_same_twice() {
        let (a, b) = (fresh_token(), fresh_token());
        assert!(is_token(&a), "{a}");
        assert_ne!(a, b);
        for bad in ["", "short", "AAAAAAAAAAAAAAAAAAAAA/", "AAAAAAAAAAAAAAAAAAAAAAA", "AAAAAAAAAAAAAAAAAAAA.."] {
            assert!(!is_token(bad), "{bad:?} passed for a token");
        }
    }

    #[test]
    fn sharing_copies_what_was_said_and_nothing_the_model_thought() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = thread(&s, me, "direct");

        let Shared::Made(made) = share_in(&s, me, id, &token(1)).unwrap() else { panic!("not made") };
        assert_eq!(made.token, token(1));
        assert_eq!(made.turns, 2);

        let page = page_in(&s, &token(1)).unwrap().expect("the page just made");
        assert_eq!(page.turns[0].text, "cheapest beans");
        assert_eq!(page.turns[1].text, "EUR 3 at bol.com", "the reasoning was copied");
        assert!(page.turns.iter().all(|t| t.run_id.is_none()));
        let stored = s.shared_thread(&token(1)).unwrap().unwrap().turns;
        assert!(!stored.contains("run_id") && !stored.contains("reasoning"), "stored: {stored}");
    }

    #[test]
    fn someone_elses_thread_a_group_thread_and_a_missing_one_are_not_found() {
        let (s, _d) = test_store();
        let (me, other) = (s.account_for_telegram(1).unwrap(), s.account_for_telegram(2).unwrap());
        let theirs = thread(&s, other, "direct");
        let group = thread(&s, me, "telegram:-100123");
        assert_eq!(share_in(&s, me, theirs, &token(1)).unwrap(), Shared::NotFound);
        assert_eq!(share_in(&s, me, group, &token(2)).unwrap(), Shared::NotFound);
        assert_eq!(share_in(&s, me, 999_999, &token(3)).unwrap(), Shared::NotFound);
        assert!(list_in(&s, me).unwrap().is_empty());
        assert!(list_in(&s, other).unwrap().is_empty());
    }

    #[test]
    fn a_thread_with_nothing_said_is_not_shared() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = s.start_conversation(me, "direct").unwrap();
        assert_eq!(share_in(&s, me, id, &token(1)).unwrap(), Shared::Empty);
    }

    #[test]
    fn the_copy_does_not_change_when_the_thread_does() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = thread(&s, me, "direct");
        share_in(&s, me, id, &token(1)).unwrap();
        save_history(&s, id, &[LlmMessage::user("something else entirely"), LlmMessage::assistant("a new answer")]).unwrap();

        let page = page_in(&s, &token(1)).unwrap().unwrap();
        assert_eq!(page.turns[0].text, "cheapest beans");

        // A second share is a second copy; the first is not updated.
        share_in(&s, me, id, &token(2)).unwrap();
        assert_eq!(page_in(&s, &token(2)).unwrap().unwrap().turns[0].text, "something else entirely");
        assert_eq!(page_in(&s, &token(1)).unwrap().unwrap().turns[0].text, "cheapest beans");
        assert_eq!(list_in(&s, me).unwrap().len(), 2);
    }

    #[test]
    fn the_fifty_first_is_refused_and_turning_one_off_makes_room() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = thread(&s, me, "direct");
        for n in 0..MAX_LINKS as usize {
            assert!(matches!(share_in(&s, me, id, &token(n)).unwrap(), Shared::Made(_)), "link {n}");
        }
        assert_eq!(share_in(&s, me, id, &token(50)).unwrap(), Shared::Full);
        assert!(s.delete_shared_thread(me, &token(0)).unwrap());
        assert!(matches!(share_in(&s, me, id, &token(50)).unwrap(), Shared::Made(_)));
    }

    #[test]
    fn the_title_is_the_threads_when_it_was_shared() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = thread(&s, me, "direct");
        s.set_thread_title(me, id, "Beans").unwrap();
        share_in(&s, me, id, &token(1)).unwrap();
        s.set_thread_title(me, id, "Renamed later").unwrap();
        assert_eq!(page_in(&s, &token(1)).unwrap().unwrap().title.as_deref(), Some("Beans"));
        assert_eq!(list_in(&s, me).unwrap()[0].title.as_deref(), Some("Beans"));
    }

    #[test]
    fn a_copy_that_will_not_parse_is_an_error_and_not_an_empty_page() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, id, &token(1), None, "not json", 50).unwrap();
        assert!(page_in(&s, &token(1)).is_err());
    }
}
```

In `crates/scout-core/src/lib.rs`, after `pub mod session;`:

```rust
pub mod shared_threads;
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib shared_threads::`
Expected: does not compile: `fresh_token`, `is_token`, `share_in`, `page_in`, `list_in`, `Shared`, `MAX_LINKS` not found.

- [ ] **Step 3: Write the module**

Above the tests in `crates/scout-core/src/shared_threads.rs`:

```rust
use crate::core::{blocking, Core};
use crate::store::{SharedThreadRow, Store};
use scout_api::{SharedPage, SharedThread, Turn};

/// How many links one account may have at once.
pub const MAX_LINKS: i64 = 50;

/// 16 random bytes, base64url: 22 characters.
pub fn fresh_token() -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>())
}

/// Whether a string has a token's shape and nothing else, so it can be put
/// in a path and is worth a lookup.
pub fn is_token(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What asking for a link did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shared {
    Made(SharedThread),
    /// No such thread, someone else's, or a group's.
    NotFound,
    /// Nothing has been said in it.
    Empty,
    /// The account already has `MAX_LINKS`.
    Full,
}

fn summary(row: SharedThreadRow, turns: usize) -> SharedThread {
    SharedThread { token: row.token, title: row.title, created_at: row.created_at, turns }
}

fn turns_in(row: &SharedThreadRow) -> anyhow::Result<Vec<Turn>> {
    serde_json::from_str(&row.turns)
        .map_err(|e| anyhow::anyhow!("the shared copy {} does not parse: {e}", row.token))
}

fn share_in(store: &Store, account_id: i64, conversation_id: i64, fresh: &str) -> anyhow::Result<Shared> {
    if !store.owns_thread(account_id, conversation_id)? {
        return Ok(Shared::NotFound);
    }
    // The run is dropped here, when the copy is made, rather than hidden
    // when it is shown: a run id on a public page names a trace.
    let turns: Vec<Turn> = crate::session::transcript_of(store, conversation_id)?
        .into_iter()
        .map(|t| Turn { run_id: None, ..t })
        .collect();
    if turns.is_empty() {
        return Ok(Shared::Empty);
    }
    let title = store.thread_title(account_id, conversation_id)?;
    let json = serde_json::to_string(&turns)?;
    if !store.insert_shared_thread(account_id, conversation_id, fresh, title.as_deref(), &json, MAX_LINKS)? {
        return Ok(Shared::Full);
    }
    let row = store
        .shared_thread(fresh)?
        .ok_or_else(|| anyhow::anyhow!("a shared copy was not there to read back"))?;
    Ok(Shared::Made(summary(row, turns.len())))
}

fn page_in(store: &Store, token: &str) -> anyhow::Result<Option<SharedPage>> {
    let Some(row) = store.shared_thread(token)? else { return Ok(None) };
    let turns = turns_in(&row)?;
    Ok(Some(SharedPage { title: row.title, created_at: row.created_at, turns }))
}

fn list_in(store: &Store, account_id: i64) -> anyhow::Result<Vec<SharedThread>> {
    store
        .shared_threads_of(account_id)?
        .into_iter()
        .map(|row| {
            let turns = turns_in(&row)?.len();
            Ok(summary(row, turns))
        })
        .collect()
}

/// A link to the thread as it stands now. `fresh` is from `fresh_token`.
pub async fn share(core: &Core, account_id: i64, conversation_id: i64, fresh: String) -> anyhow::Result<Shared> {
    let store = core.store();
    blocking(move || share_in(&store, account_id, conversation_id, &fresh)).await
}

/// The same, for the thread a Telegram message would continue. With no
/// thread at all there is nothing said, which is `Empty`.
pub async fn share_current(core: &Core, account_id: i64, fresh: String) -> anyhow::Result<Shared> {
    let store = core.store();
    blocking(move || match crate::session::latest_direct(&store, account_id)? {
        Some(id) => share_in(&store, account_id, id, &fresh),
        None => Ok(Shared::Empty),
    })
    .await
}

/// What a link shows, or `None` for a token that names nothing.
pub async fn page(core: &Core, token: &str) -> anyhow::Result<Option<SharedPage>> {
    let store = core.store();
    let token = token.to_string();
    blocking(move || page_in(&store, &token)).await
}

/// The account's links, newest first.
pub async fn list(core: &Core, account_id: i64) -> anyhow::Result<Vec<SharedThread>> {
    let store = core.store();
    blocking(move || list_in(&store, account_id)).await
}

/// Turns a link off. `false` when the account has no such link.
pub async fn turn_off(core: &Core, account_id: i64, token: &str) -> anyhow::Result<bool> {
    let store = core.store();
    let token = token.to_string();
    blocking(move || store.delete_shared_thread(account_id, &token)).await
}
```

If `crate::store::Store` or `crate::core::blocking` is imported under another path elsewhere in the crate (compare the `use` lines at the top of `crates/scout-core/src/sharing.rs`), use that path.

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test -p scout-core --lib shared_threads::`
Expected: 8 passed in this module (and the 5 of Task 2's, which share the path).

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/shared_threads.rs crates/scout-core/src/lib.rs
git commit -m "feat(core): share a thread as a frozen copy under a link"
```

---

### Task 4: A thread says how many links it has

**Files:**
- Modify: `crates/scout-api/src/lib.rs` (`Thread`, and the test that builds one near line 476)
- Modify: `crates/scout-core/src/store.rs` (`ThreadRow` near line 2108, `threads_of` near line 2950)
- Modify: `crates/scout-core/src/session.rs` (`threads`, near line 426; one test)

- [ ] **Step 1: Write the failing test**

In `crates/scout-core/src/session.rs`, in `mod tests`:

```rust
    #[test]
    fn a_threads_row_counts_its_live_links_and_only_its_own() {
        let (s, _d) = crate::store::tests::test_store();
        let me = s.account_for_telegram(11).unwrap();
        let shared = s.start_conversation(me, "direct").unwrap();
        let plain = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, shared, "AAAAAAAAAAAAAAAAAAAAAA", None, "[]", 50).unwrap();
        s.insert_shared_thread(me, shared, "BBBBBBBBBBBBBBBBBBBBBB", None, "[]", 50).unwrap();

        let count = |id: i64| s.threads_of(me).unwrap().into_iter().find(|r| r.id == id).unwrap().shared;
        assert_eq!(count(shared), 2);
        assert_eq!(count(plain), 0);

        s.delete_shared_thread(me, "AAAAAAAAAAAAAAAAAAAAAA").unwrap();
        assert_eq!(count(shared), 1, "a link that was turned off is still counted");
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib a_threads_row_counts`
Expected: does not compile, `no field shared on type ThreadRow`.

- [ ] **Step 3: Carry the count through**

`crates/scout-core/src/store.rs`, `ThreadRow` gains a field:

```rust
    /// How many live public links were copied from this thread.
    pub shared: i64,
```

and `threads_of` becomes:

```rust
    /// The account's `direct` threads, pinned first, then newest use first.
    pub fn threads_of(&self, account_id: i64) -> Result<Vec<ThreadRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.title, c.pinned, strftime(c.updated_at, '%Y-%m-%dT%H:%M:%SZ'),
                    (SELECT count(*) FROM shared_threads s
                      WHERE s.conversation_id = c.id AND s.account_id = c.account_id)
             FROM conversations c WHERE c.account_id = ? AND c.scope = 'direct'
             ORDER BY c.pinned DESC, c.updated_at DESC, c.id DESC",
        )?;
        let rows = stmt.query_map(params![account_id], |r| {
            Ok(ThreadRow { id: r.get(0)?, title: r.get(1)?, pinned: r.get(2)?, updated_at: r.get(3)?, shared: r.get(4)? })
        })?;
        rows.map(|r| r.map_err(Into::into)).collect()
    }
```

`crates/scout-api/src/lib.rs`, `Thread` gains, after `current`:

```rust
    /// How many live public links were made from this thread. Absent from
    /// an older server's answer, which is none.
    #[serde(default)]
    pub shared: usize,
```

and the test `a_thread_serialises_with_the_names_the_page_reads` builds its `Thread` with `shared: 0,` after `current: false,`.

`crates/scout-core/src/session.rs`, in `threads`, the struct literal gains:

```rust
                shared: row.shared.max(0) as usize,
```

If the compiler names another place that builds a `ThreadRow` or a `Thread`, give it `shared: 0`.

- [ ] **Step 4: Run it to see it pass**

Run: `cargo test -p scout-core --lib thread && cargo test -p scout-api --lib thread`
Expected: all pass, the new one among them.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-api/src/lib.rs crates/scout-core/src/store.rs crates/scout-core/src/session.rs
git commit -m "feat(core): a thread's row says how many links were made from it"
```

---

### Task 5: Linkify in Rust, held to the browser's

**Files:**
- Create: `crates/scout-web/src/linkify_cases.json`
- Create: `crates/scout-web/src/linkify.rs`
- Modify: `crates/scout-web/src/chat.test.mjs` (one test, after the existing linkify tests near line 38)
- Modify: `crates/scout-web/src/lib.rs` (one line, `mod linkify;`, after `mod inbox_worker;`)

- [ ] **Step 1: Write the cases**

Create `crates/scout-web/src/linkify_cases.json`. Each `in` is text that has already been escaped; `out` is what both linkifies must make of it.

```json
[
  {
    "name": "no address, no change",
    "in": "three brands, cheapest first",
    "out": "three brands, cheapest first"
  },
  {
    "name": "a bare address becomes a link that opens elsewhere and tells the shop nothing",
    "in": "see https://example.com/a?b=1 now",
    "out": "see <a href=\"https://example.com/a?b=1\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/a?b=1</a> now"
  },
  {
    "name": "the full stop that ends the sentence is not part of the address",
    "in": "It is at https://example.com/beans.",
    "out": "It is at <a href=\"https://example.com/beans\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/beans</a>."
  },
  {
    "name": "a run of closing punctuation is all left outside",
    "in": "(https://example.com/a)?!",
    "out": "(<a href=\"https://example.com/a\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/a</a>)?!"
  },
  {
    "name": "punctuation inside the address stays in it",
    "in": "https://example.com/a,b;c:d end",
    "out": "<a href=\"https://example.com/a,b;c:d\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/a,b;c:d</a> end"
  },
  {
    "name": "http as well as https",
    "in": "http://example.com",
    "out": "<a href=\"http://example.com\" rel=\"noopener noreferrer\" target=\"_blank\">http://example.com</a>"
  },
  {
    "name": "two addresses, each its own link",
    "in": "https://a.example and https://b.example",
    "out": "<a href=\"https://a.example\" rel=\"noopener noreferrer\" target=\"_blank\">https://a.example</a> and <a href=\"https://b.example\" rel=\"noopener noreferrer\" target=\"_blank\">https://b.example</a>"
  },
  {
    "name": "an address ends at a newline",
    "in": "https://a.example\nnext line",
    "out": "<a href=\"https://a.example\" rel=\"noopener noreferrer\" target=\"_blank\">https://a.example</a>\nnext line"
  },
  {
    "name": "an address ends at a quote, which is never in an href",
    "in": "say \"https://a.example\" twice",
    "out": "say \"<a href=\"https://a.example\" rel=\"noopener noreferrer\" target=\"_blank\">https://a.example</a>\" twice"
  },
  {
    "name": "an escaped ampersand stays escaped inside the address",
    "in": "https://example.com/?a=1&amp;b=2",
    "out": "<a href=\"https://example.com/?a=1&amp;b=2\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/?a=1&amp;b=2</a>"
  },
  {
    "name": "an escaped angle bracket after an address: the entity's own semicolon is taken for punctuation, in both",
    "in": "https://example.com&gt;",
    "out": "<a href=\"https://example.com&gt\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com&gt</a>;"
  },
  {
    "name": "a scheme with nothing after it is not an address",
    "in": "the prefix https:// alone",
    "out": "the prefix https:// alone"
  },
  {
    "name": "a word that only starts like a scheme",
    "in": "httpx://example.com and https//example.com",
    "out": "httpx://example.com and https//example.com"
  },
  {
    "name": "other schemes are left as text",
    "in": "javascript:alert(1) ftp://example.com",
    "out": "javascript:alert(1) ftp://example.com"
  }
]
```

The case named "an escaped angle bracket" records a wart the browser has today. It is here so the two cannot drift apart, not because it is right.

- [ ] **Step 2: Hold the browser's linkify to them**

In `crates/scout-web/src/chat.test.mjs`, after the existing linkify test (`readFileSync` and `linkify` are already imported):

```js
test('linkify does what the shared cases say, as the server-side port must', () => {
  // The same file is read by `linkify.rs`' test. A shared conversation is
  // rendered on the server; this is what keeps it reading as the chat does.
  const cases = JSON.parse(readFileSync(new URL('./linkify_cases.json', import.meta.url), 'utf8'))
  assert.ok(cases.length >= 10)
  for (const c of cases) assert.equal(linkify(c.in), c.out, c.name)
})
```

Run: `node --test 'crates/scout-web/src/*.test.mjs'`
Expected: all pass, the new test among them. If a case fails here, the case is wrong, not `chat.js`: the browser's behaviour is the reference. Correct the `out` to what `linkify` returns and carry on.

- [ ] **Step 3: Write the failing Rust test**

Create `crates/scout-web/src/linkify.rs`:

```rust
//! Bare addresses into links, on the server.
//!
//! A port of `linkify` in `chat.js`, for the one page that shows a
//! conversation without running a script. The two are held together by
//! `linkify_cases.json`, which both test suites read.

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        #[serde(rename = "in")]
        input: String,
        out: String,
    }

    #[test]
    fn linkify_does_what_the_shared_cases_say_as_the_browsers_does() {
        let cases: Vec<Case> = serde_json::from_str(include_str!("linkify_cases.json")).unwrap();
        assert!(cases.len() >= 10);
        for c in cases {
            assert_eq!(linkify(&c.input), c.out, "{}", c.name);
        }
    }

    #[test]
    fn text_in_other_scripts_is_cut_on_character_boundaries() {
        let out = linkify("смотри https://example.com/кофе, это дёшево");
        assert_eq!(
            out,
            "смотри <a href=\"https://example.com/кофе\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/кофе</a>, это дёшево"
        );
    }
}
```

In `crates/scout-web/src/lib.rs`, after `mod inbox_worker;`:

```rust
mod linkify;
```

Run: `cargo test -p scout-web --lib linkify`
Expected: does not compile, `cannot find function linkify`.

- [ ] **Step 4: Write the port**

Above the tests in `crates/scout-web/src/linkify.rs`:

```rust
/// What ends a sentence rather than an address: `chat.js`'
/// `TRAILING_PUNCTUATION_RE`.
const TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"'];

/// Where an address stops: `chat.js`' `URL_RE` is `https?://[^\s<>"]+`.
fn ends_address(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"')
}

/// Makes each bare `http://` or `https://` address in already-escaped text
/// a link. Must run after escaping, never before: escaping the markup this
/// writes would mangle it.
pub fn linkify(html: &str) -> String {
    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html;
    while let Some(at) = rest.find("http") {
        let after = &rest[at + 4..];
        let scheme = match after.strip_prefix("s://") {
            Some(_) => "https://".len(),
            None if after.starts_with("://") => "http://".len(),
            // "http" in a word. Nothing can start inside these four
            // letters, so the search carries on after them.
            None => {
                out.push_str(&rest[..at + 4]);
                rest = after;
                continue;
            }
        };
        let tail = &rest[at + scheme..];
        let body = tail.find(ends_address).unwrap_or(tail.len());
        if body == 0 {
            out.push_str(&rest[..at + scheme]);
            rest = tail;
            continue;
        }
        let url = &rest[at..at + scheme + body];
        let href = url.trim_end_matches(TRAILING);
        let trail = &url[href.len()..];
        out.push_str(&rest[..at]);
        out.push_str(&format!(
            "<a href=\"{href}\" rel=\"noopener noreferrer\" target=\"_blank\">{href}</a>{trail}"
        ));
        rest = &rest[at + scheme + body..];
    }
    out.push_str(rest);
    out
}
```

- [ ] **Step 5: Run it to see it pass**

Run: `cargo test -p scout-web --lib linkify`
Expected: 2 passed. A failing case names itself; the browser's answer in the JSON is the reference, so fix the Rust.

`linkify` has no caller yet, so `cargo clippy` warns of dead code until Task 6. That is expected between these two tasks; do not silence it.

- [ ] **Step 6: Commit**

```bash
git add crates/scout-web/src/linkify.rs crates/scout-web/src/linkify_cases.json crates/scout-web/src/chat.test.mjs crates/scout-web/src/lib.rs
git commit -m "feat(web): linkify on the server, held to the browser's by shared cases"
```

---

### Task 6: The public page

**Files:**
- Modify: `crates/scout-web/src/pages.rs` (`SHELL`, `shell`; new `escape_text`, `SharedTurn`, `shared_thread`, `shared_dead`; tests)
- Create: `crates/scout-web/src/routes/shared.rs`
- Modify: `crates/scout-web/src/routes/mod.rs` (one line, `pub mod shared;`, after `pub mod join;`)
- Modify: `crates/scout-web/src/lib.rs` (`AuthState`: one field and its initialiser; `router`: one `.merge`)

- [ ] **Step 1: Write the failing page tests**

In `crates/scout-web/src/pages.rs`, in `mod tests`:

```rust
    fn turns() -> Vec<SharedTurn<'static>> {
        vec![
            SharedTurn { scout: false, text: "cheapest <b>beans</b> & \"rice\"?" },
            SharedTurn { scout: true, text: "EUR 3 at https://example.com/beans." },
        ]
    }

    #[test]
    fn a_shared_page_shows_the_turns_in_order_with_markup_made_harmless() {
        let html = shared_thread(Some("Beans <script>"), "17 December 2026", &turns());
        assert!(html.contains("<h1>Beans &lt;script&gt;</h1>"), "the title was not escaped");
        assert!(html.contains("<title>Beans &lt;script&gt; — Scout</title>"));
        assert!(html.contains("cheapest &lt;b&gt;beans&lt;/b&gt; &amp; \"rice\"?"));
        assert!(html.contains(
            "<a href=\"https://example.com/beans\" rel=\"noopener noreferrer\" target=\"_blank\">https://example.com/beans</a>."
        ));
        let (you, scout) = (html.find("class=\"you\"").unwrap(), html.find("class=\"scout\"").unwrap());
        assert!(you < scout, "the turns are out of order");
        assert!(html.contains("Shared on 17 December 2026"));
        assert!(!html.contains("<script"), "a shared page runs no script");
    }

    #[test]
    fn a_shared_page_keeps_crawlers_out_and_an_unfurl_says_nothing_of_what_was_said() {
        let html = shared_thread(Some("my private question"), "17 December 2026", &turns());
        assert!(html.contains(r#"<meta name="robots" content="noindex, nofollow">"#));
        assert!(html.contains(r#"<meta property="og:title" content="A conversation with Scout">"#));
        let og: Vec<&str> = html.lines().filter(|l| l.contains("og:")).collect();
        assert!(og.iter().all(|l| !l.contains("private") && !l.contains("beans")), "an unfurl would show: {og:?}");
    }

    #[test]
    fn a_shared_page_with_no_title_has_one_of_ours_and_no_date_says_none() {
        let html = shared_thread(None, "", &turns());
        assert!(html.contains("<h1>A conversation with Scout</h1>"));
        assert!(!html.contains("Shared on"));
    }

    #[test]
    fn a_link_that_is_not_on_says_so_and_is_not_indexed_either() {
        let html = shared_dead();
        assert!(html.contains("This link is not on"));
        assert!(html.contains(r#"<meta name="robots" content="noindex, nofollow">"#));
    }

    #[test]
    fn the_other_small_pages_are_as_they_were() {
        assert!(!sorry().contains("__HEAD__"));
        assert!(!sorry().contains("noindex"));
    }
```

Run: `cargo test -p scout-web --lib shared`
Expected: does not compile, `SharedTurn`, `shared_thread`, `shared_dead` not found.

- [ ] **Step 2: Write the page**

In `SHELL`, directly after the line `<link rel="icon" href="/icon.svg" type="image/svg+xml">`, add a line holding only:

```
__HEAD__
```

Replace `shell` with:

```rust
/// Wraps a page's markup in the site's shell.
///
/// `title` is substituted unescaped: a literal from this module, or a
/// value the caller has already put through `escape`.
fn shell(title: &str, body: &str) -> String {
    shell_with(title, "", body)
}

/// The same, with markup of the caller's own in `<head>`.
fn shell_with(title: &str, head: &str, body: &str) -> String {
    SHELL.replace("__TITLE__", title).replace("__HEAD__", head).replace("__BODY__", body)
}
```

After `escape`:

```rust
/// The three characters that turn text into markup inside an element.
///
/// For a conversation's turns only, and not `escape`: that one also turns
/// a quote into `&quot;`, which `linkify` would then read as part of an
/// address. `chat.js` escapes exactly these three for the same text, and
/// the two pages must read alike. Never for an attribute value.
pub fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// One turn of a shared conversation.
pub struct SharedTurn<'a> {
    /// Scout's turn; otherwise the person's.
    pub scout: bool,
    pub text: &'a str,
}

/// In `<head>` of a shared page and of the page for a link that is off.
/// The Open Graph lines are the site's own on purpose: a messenger that
/// unfurls the address must not quote the conversation into a chat.
const SHARED_HEAD: &str = r#"<meta name="robots" content="noindex, nofollow">
<meta property="og:title" content="A conversation with Scout">
<meta property="og:description" content="Scout researches products and plans trips. Someone shared a conversation with it.">
<style>
  .wrap{max-width:720px}
  .turns{list-style:none; margin:0 0 30px; padding:0}
  .turns li{margin:0 0 18px}
  .turns .who{display:block; font-size:12px; letter-spacing:.1em; text-transform:uppercase;
    color:var(--base01); font-weight:600; margin:0 0 4px}
  .turns .said{white-space:pre-wrap; overflow-wrap:anywhere; line-height:1.6}
  .turns .you .said{background:var(--base02); border:1px solid #0d4a5a; border-radius:6px;
    padding:12px 14px; color:var(--base2)}
  .turns .scout .said{color:var(--base1)}
</style>"#;

/// A conversation someone shared, as it stood when they did.
///
/// No script, no form, nobody's name. `shared_on` is a date this crate
/// formatted, or empty when it could not; `title` and every turn are
/// somebody's words and are escaped here.
pub fn shared_thread(title: Option<&str>, shared_on: &str, turns: &[SharedTurn]) -> String {
    let title = escape(title.unwrap_or("A conversation with Scout"));
    let when = if shared_on.is_empty() {
        String::new()
    } else {
        format!("  <p class=\"muted\" style=\"margin:0 0 30px\">Shared on {}</p>\n", escape(shared_on))
    };
    let turns: String = turns
        .iter()
        .map(|t| {
            let (class, who) = if t.scout { ("scout", "Scout") } else { ("you", "You") };
            format!(
                "    <li class=\"{class}\"><span class=\"who\">{who}</span><div class=\"said\">{}</div></li>\n",
                crate::linkify::linkify(&escape_text(t.text))
            )
        })
        .collect();
    shell_with(
        &title,
        SHARED_HEAD,
        &format!(
            r#"  <h1>{title}</h1>
{when}  <ol class="turns">
{turns}  </ol>
  <p class="muted">Scout researches products and plans trips, in a chat.
    <a href="/">See what it does</a>.</p>"#
        ),
    )
}

/// A token that names nothing: never made, turned off, or mistyped. One
/// page for all three, so nobody learns which.
pub fn shared_dead() -> String {
    shell_with(
        "This link is not on",
        SHARED_HEAD,
        r#"  <h1>This link is not on</h1>
  <p>Whoever shared it may have turned it off. Check that you copied all of it.</p>
  <p><a class="btn" href="/">What is Scout?</a></p>"#,
    )
}
```

Run: `cargo test -p scout-web --lib pages::`
Expected: all pass, the five new ones among them.

- [ ] **Step 3: Write the failing route tests**

Create `crates/scout-web/src/routes/shared.rs`:

```rust
//! `/s/{token}`: a conversation someone shared. Public, read-only, and
//! the same answer for every token that names nothing.

#[cfg(test)]
mod tests {
    use crate::tests::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    async fn shared_one() -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir, i64, String) {
        let (app, core, dir) = test_app_with_a_round().await;
        let me = admitted(&core, "777").await;
        let id = scout_core::session::seed_exchange_for_tests(&core, me, "direct", "cheapest <b>beans</b>?", "EUR 3 at https://example.com/beans.")
            .await
            .unwrap();
        let token = scout_core::shared_threads::fresh_token();
        let made = scout_core::shared_threads::share(&core, me, id, token.clone()).await.unwrap();
        assert!(matches!(made, scout_core::shared_threads::Shared::Made(_)));
        (app, core, dir, me, token)
    }

    #[tokio::test]
    async fn a_shared_conversation_is_read_with_no_session() {
        let (app, _core, _dir, _me, token) = shared_one().await;
        let res = get(&app, &format!("/s/{token}")).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["x-robots-tag"], "noindex, nofollow");
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert_eq!(res.headers()["referrer-policy"], "strict-origin");
        let body = body_of(res).await;
        assert!(body.contains("cheapest &lt;b&gt;beans&lt;/b&gt;?"), "got: {body}");
        assert!(body.contains("href=\"https://example.com/beans\""));
        assert!(body.contains("Shared on "));
        assert!(!body.contains("run_id") && !body.contains("777"), "the page names a run or its author");
    }

    #[tokio::test]
    async fn every_token_that_names_nothing_gets_the_same_answer() {
        let (app, core, _dir, me, token) = shared_one().await;
        assert!(scout_core::shared_threads::turn_off(&core, me, &token).await.unwrap());

        let mut answers = Vec::new();
        for path in [format!("/s/{token}"), "/s/AAAAAAAAAAAAAAAAAAAAAA".to_string(), "/s/not-a-token".to_string(), "/s/%3Cscript%3E".to_string()] {
            let res = get(&app, &path).await;
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(res.headers()["x-robots-tag"], "noindex, nofollow", "{path}");
            answers.push(body_of(res).await);
        }
        assert!(answers.windows(2).all(|w| w[0] == w[1]), "the answers tell the cases apart");
    }

    #[tokio::test]
    async fn one_address_is_served_sixty_a_minute_and_then_told_to_wait() {
        let (app, _core, _dir, _me, token) = shared_one().await;
        let ask = |ip: &'static str| {
            let app = app.clone();
            let uri = format!("/s/{token}");
            async move {
                app.oneshot(Request::builder().uri(uri).header("x-forwarded-for", ip).body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };
        for n in 0..60 {
            assert_eq!(ask("198.51.100.7").await, StatusCode::OK, "request {n}");
        }
        assert_eq!(ask("198.51.100.7").await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(ask("198.51.100.8").await, StatusCode::OK, "another address shares the bucket");
    }
}
```

In `crates/scout-web/src/routes/mod.rs`, after `pub mod join;`:

```rust
pub mod shared;
```

Run: `cargo test -p scout-web --lib routes::shared`
Expected: the three tests fail with 404 where 200 was expected (the route is not mounted) — or do not compile if `get` is not in scope, in which case compare the `use` lines of the tests in `routes/join.rs`.

- [ ] **Step 4: Write the route and mount it**

Above the tests in `crates/scout-web/src/routes/shared.rs`:

```rust
use super::sorry;
use crate::{pages, AuthState};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;

pub fn routes(auth: AuthState) -> Router {
    Router::new().route("/s/{token}", get(page)).with_state(auth)
}

/// On every answer this route gives, found or not: the page's own `meta`
/// says the same, and a crawler that never parses the page still reads
/// the header.
fn unindexed(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(HeaderName::from_static("x-robots-tag"), HeaderValue::from_static("noindex, nofollow"));
    response
}

fn dead() -> Response {
    unindexed((StatusCode::NOT_FOUND, Html(pages::shared_dead())).into_response())
}

/// "17 December 2026", or nothing when the stored time does not read.
fn shared_on(created_at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .map(|d| d.format("%-d %B %Y").to_string())
        .unwrap_or_default()
}

async fn page(State(auth): State<AuthState>, headers: HeaderMap, Path(token): Path<String>) -> Response {
    // For load, not for guessing: the token is 128 random bits.
    if !auth.shared_by_ip.allow(&super::auth::client_bucket(&headers)) {
        return unindexed(StatusCode::TOO_MANY_REQUESTS.into_response());
    }
    // Before the store is asked: a string that is not a token's shape
    // names nothing, and gets the answer a turned-off link gets.
    if !scout_core::shared_threads::is_token(&token) {
        return dead();
    }
    match scout_core::shared_threads::page(&auth.core, &token).await {
        Ok(Some(shared)) => {
            let turns: Vec<pages::SharedTurn> = shared
                .turns
                .iter()
                .map(|t| pages::SharedTurn { scout: t.role == scout_api::Role::Scout, text: &t.text })
                .collect();
            let html = pages::shared_thread(shared.title.as_deref(), &shared_on(&shared.created_at), &turns);
            unindexed(Html(html).into_response())
        }
        Ok(None) => dead(),
        Err(e) => {
            tracing::error!(error = %e, "could not read a shared conversation");
            unindexed(sorry())
        }
    }
}
```

In `crates/scout-web/src/lib.rs`, `AuthState` gains a field after `handle_by_account`:

```rust
    /// Readers of shared conversations, by address. A page anyone may
    /// open, so the bound is on load: the token is not guessable.
    pub shared_by_ip: Arc<ratelimit::Limiter>,
```

and `AuthState::new` initialises it after `handle_by_account`:

```rust
            shared_by_ip: Arc::new(ratelimit::Limiter::new(60, Duration::from_secs(60))),
```

In `router`, in the `signed_in` chain, after `.merge(routes::join::routes(auth.clone()))`:

```rust
                // No session needed, like `/join`: here because only this
                // half can reach the store, and for its headers.
                .merge(routes::shared::routes(auth.clone()))
```

If `AuthState` is built by hand anywhere else (the compiler will say), add the field there with the same value.

- [ ] **Step 5: Run them to see them pass**

Run: `cargo test -p scout-web --lib shared`
Expected: all pass: five page tests, three route tests.

Run: `cargo clippy -p scout-web --all-targets -- -D warnings`
Expected: clean. The dead-code warning from Task 5 is gone.

- [ ] **Step 6: Commit**

```bash
git add crates/scout-web/src/pages.rs crates/scout-web/src/routes/shared.rs crates/scout-web/src/routes/mod.rs crates/scout-web/src/lib.rs
git commit -m "feat(web): a shared conversation has a public page"
```

---

### Task 7: Making a link from the browser's side of the API

**Files:**
- Modify: `crates/scout-web/src/routes/chat.rs` (`routes`, near line 40; a handler after `suggest_title`; tests)

- [ ] **Step 1: Write the failing tests**

In the tests of `crates/scout-web/src/routes/chat.rs`. First, in `someone_elses_thread_is_not_found_on_every_route`, add a row to the array:

```rust
            ("share", ""),
```

Then, after `rename_pin_and_delete_change_what_the_list_says`:

```rust
    #[tokio::test]
    async fn sharing_a_thread_answers_with_an_address_that_opens() {
        let (app, core, _dir) = test_app_with_a_round().await;
        let account_id = admitted(&core, "777").await;
        let id = scout_core::session::seed_exchange_for_tests(&core, account_id, "direct", "beans", "three").await.unwrap();
        let cookie = crate::session::mint(TEST_KEY, account_id, DAY);
        let csrf = crate::session::csrf_for(TEST_KEY, account_id);

        let res = post_json_with_cookie(&app, &format!("/chat/threads/{id}/share"), &cookie, Some(&csrf), "").await;
        assert_eq!(res.status(), StatusCode::OK);
        let made: serde_json::Value = serde_json::from_str(&body_of(res).await).unwrap();
        let token = made["token"].as_str().unwrap();
        assert!(scout_core::shared_threads::is_token(token));
        assert_eq!(made["url"], format!("https://example.com/s/{token}"));

        let page = get(&app, &format!("/s/{token}")).await;
        assert_eq!(page.status(), StatusCode::OK);
        assert!(body_of(page).await.contains("three"));

        let list = threads_json(&app, &cookie).await;
        assert_eq!(list[0]["shared"], 1, "the sidebar does not know the thread has a link");
    }

    #[tokio::test]
    async fn sharing_needs_the_form_token_and_something_said() {
        let (app, core, _dir) = test_app_with_a_round().await;
        let account_id = admitted(&core, "777").await;
        let id = scout_core::session::seed_exchange_for_tests(&core, account_id, "direct", "beans", "three").await.unwrap();
        let cookie = crate::session::mint(TEST_KEY, account_id, DAY);
        let csrf = crate::session::csrf_for(TEST_KEY, account_id);

        let res = post_json_with_cookie(&app, &format!("/chat/threads/{id}/share"), &cookie, None, "").await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "shared without the form token");

        let empty = post_json_with_cookie(&app, "/chat/threads", &cookie, Some(&csrf), "").await;
        let empty: serde_json::Value = serde_json::from_str(&body_of(empty).await).unwrap();
        let res = post_json_with_cookie(&app, &format!("/chat/threads/{}/share", empty["id"]), &cookie, Some(&csrf), "").await;
        assert_eq!(res.status(), StatusCode::CONFLICT);
        assert_eq!(body_of(res).await, "Nothing has been said here yet.");
        assert!(scout_core::shared_threads::list(&core, account_id).await.unwrap().is_empty());
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-web --lib shar`
Expected: the two new tests fail (404 or 405 for the missing route), and `someone_elses_thread_is_not_found_on_every_route` may pass by accident on a 404: that is fine, it is there for after.

- [ ] **Step 3: Add the route**

In `routes`, after the line for `/chat/threads/{id}/title`:

```rust
        .route("/chat/threads/{id}/share", post(share_thread))
```

After the `suggest_title` handler:

```rust
/// A public link to the thread as it stands. The copy is taken now; the
/// thread is not changed and not made current.
async fn share_thread(
    axum::extract::State(auth): axum::extract::State<AuthState>,
    axum::extract::Path(id): axum::extract::Path<i64>,
    headers: HeaderMap,
) -> Response {
    use scout_core::shared_threads::Shared;
    let account_id = match thread_caller(&auth, &headers).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    // No model call, but a row a stranger can read: a happy clicker is
    // bounded here, and the 50 cap bounds what can pile up.
    if !auth.by_account.allow(&format!("share:{account_id}")) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let token = scout_core::shared_threads::fresh_token();
    match scout_core::shared_threads::share(&auth.core, account_id, id, token).await {
        Ok(Shared::Made(made)) => {
            let base = auth.cfg.base_url.trim_end_matches('/');
            axum::Json(serde_json::json!({
                "url": format!("{base}/s/{}", made.token),
                "token": made.token,
            }))
            .into_response()
        }
        Ok(Shared::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Ok(Shared::Empty) => (StatusCode::CONFLICT, "Nothing has been said here yet.").into_response(),
        Ok(Shared::Full) => (
            StatusCode::CONFLICT,
            "You have 50 shared links. Turn one off on your account page first.",
        )
            .into_response(),
        Err(e) => {
            tracing::error!(error = %e, account_id, "could not share a thread");
            sorry()
        }
    }
}
```

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test -p scout-web --lib thread`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-web/src/routes/chat.rs
git commit -m "feat(web): a thread can be shared from the chat's API"
```

---

### Task 8: The account page lists links and turns them off

**Files:**
- Modify: `crates/scout-web/src/pages.rs` (`Account`, `account`; tests)
- Modify: `crates/scout-web/src/routes/account.rs` (`routes`, `account`, a new handler; tests)

- [ ] **Step 1: Write the failing tests**

In `crates/scout-web/src/routes/account.rs`, in `mod tests`:

```rust
    async fn member_with_a_link() -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir, i64, String) {
        let (app, core, dir) = test_app_with_a_round().await;
        let me = admitted(&core, "777").await;
        let id = scout_core::session::seed_exchange_for_tests(&core, me, "direct", "beans <b>", "three").await.unwrap();
        let token = scout_core::shared_threads::fresh_token();
        scout_core::shared_threads::share(&core, me, id, token.clone()).await.unwrap();
        (app, core, dir, me, token)
    }

    #[tokio::test]
    async fn the_account_page_lists_shared_conversations_with_their_addresses() {
        let (app, _core, _dir, me, token) = member_with_a_link().await;
        let cookie = crate::session::mint(TEST_KEY, me, DAY);
        let page = body_of(get_with_cookie(&app, "/account", &cookie).await).await;
        assert!(page.contains("Shared conversations"));
        assert!(page.contains(&format!("https://example.com/s/{token}")), "the address is not on the page");
        assert!(page.contains("2 turns"));
        assert!(page.contains(&format!(r#"name="token" value="{token}""#)), "no way to turn it off");
    }

    #[tokio::test]
    async fn an_account_with_nothing_shared_is_told_so_in_a_line() {
        let (app, core, _dir) = test_app_with_a_round().await;
        let me = admitted(&core, "777").await;
        let cookie = crate::session::mint(TEST_KEY, me, DAY);
        let page = body_of(get_with_cookie(&app, "/account", &cookie).await).await;
        assert!(page.contains("Nothing is shared."));
    }

    #[tokio::test]
    async fn turning_a_link_off_ends_it_and_lands_back_on_the_account() {
        let (app, core, _dir, me, token) = member_with_a_link().await;
        let cookie = crate::session::mint(TEST_KEY, me, DAY);
        let csrf = form_token(&app, &cookie).await;

        let out = post_with_cookie(&app, "/account/shared/off", &cookie, &format!("csrf={csrf}&token={token}")).await;
        assert_eq!(out.status(), StatusCode::SEE_OTHER);
        assert_eq!(out.headers()["location"], "/account");
        assert_eq!(get(&app, &format!("/s/{token}")).await.status(), StatusCode::NOT_FOUND);
        assert!(scout_core::shared_threads::list(&core, me).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn nobody_turns_off_a_link_without_the_form_token_or_someone_elses_at_all() {
        let (app, core, _dir, me, token) = member_with_a_link().await;
        let cookie = crate::session::mint(TEST_KEY, me, DAY);

        let out = post_with_cookie(&app, "/account/shared/off", &cookie, &format!("csrf=forged&token={token}")).await;
        assert_eq!(out.status(), StatusCode::BAD_REQUEST);

        let other = admitted(&core, "888").await;
        let their_cookie = crate::session::mint(TEST_KEY, other, DAY);
        let their_csrf = form_token(&app, &their_cookie).await;
        let out = post_with_cookie(&app, "/account/shared/off", &their_cookie, &format!("csrf={their_csrf}&token={token}")).await;
        assert_eq!(out.status(), StatusCode::SEE_OTHER, "a stranger is told nothing different");

        assert_eq!(get(&app, &format!("/s/{token}")).await.status(), StatusCode::OK, "the link was turned off");
    }
```

`test_app_with_a_round().await` seats one person. If `admitted(&core, "888")` panics for want of a seat, open a second round first the way the tests of `routes/join.rs` do (`open_round(&core, "winter", 1).await`).

In `crates/scout-web/src/pages.rs`, in `mod tests`:

```rust
    #[test]
    fn a_shared_title_on_the_account_page_cannot_become_markup() {
        let shared = [SharedRow { token: "AAAAAAAAAAAAAAAAAAAAAA", title: Some("<img src=x>"), shared_on: "17 December 2026", turns: 1 }];
        let html = account(&Account {
            member: true,
            kinds: &["email".to_string()],
            chat_url: None,
            widget: None,
            csrf: "t",
            note: None,
            base_url: "https://example.com",
            shared: &shared,
        });
        assert!(html.contains("&lt;img src=x&gt;"));
        assert!(!html.contains("<img"));
        assert!(html.contains("1 turn,"), "one turn is not 'turns'");
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-web --lib account`
Expected: does not compile, `SharedRow` not found and `Account` has no field `shared`.

- [ ] **Step 3: Render the section**

In `crates/scout-web/src/pages.rs`, before `Account`:

```rust
/// One shared conversation on the account page.
pub struct SharedRow<'a> {
    pub token: &'a str,
    /// Somebody's words; escaped where it is rendered.
    pub title: Option<&'a str>,
    /// A date this crate formatted, or empty.
    pub shared_on: &'a str,
    pub turns: usize,
}
```

`Account` gains two fields after `note`:

```rust
    /// The site's own address, with no trailing slash, for the links.
    pub base_url: &'a str,
    /// The account's public links, newest first.
    pub shared: &'a [SharedRow<'a>],
```

In `account`, before the final `shell(` call:

```rust
    // Here rather than in the chat: a link outlives its thread, and this
    // is the one place that still lists it when the thread is gone.
    let shared = if a.shared.is_empty() {
        "    <p class=\"muted\" style=\"margin:0\">Nothing is shared. A conversation is shared from its row in the chat.</p>\n".to_string()
    } else {
        a.shared
            .iter()
            .map(|s| {
                let turns = if s.turns == 1 { "1 turn".to_string() } else { format!("{} turns", s.turns) };
                let on = if s.shared_on.is_empty() { String::new() } else { format!(" shared on {}", escape(s.shared_on)) };
                format!(
                    r#"    <form method="post" action="/account/shared/off" style="margin:0 0 18px">
      <input type="hidden" name="csrf" value="{csrf}">
      <input type="hidden" name="token" value="{token}">
      <p style="margin:0 0 4px; color:var(--base2)">{title}</p>
      <p class="muted" style="margin:0 0 8px">{turns},{on}.
        <a href="{base}/s/{token}">{base}/s/{token}</a></p>
      <button class="btn ghost" type="submit">Turn off</button>
    </form>
"#,
                    csrf = a.csrf,
                    token = escape(s.token),
                    title = escape(s.title.unwrap_or("A conversation with Scout")),
                    base = escape(a.base_url),
                )
            })
            .collect()
    };
```

and the `shell` call's body gains a card between `{add}` and the sign-out form. The format string becomes:

```rust
            r#"  <h1>Your account</h1>
{note}  <div class="card">
{standing}
    <p class="muted">Signed in with {linked}.</p>
  </div>
{add}  <div class="card" style="margin:18px 0">
    <label>Shared conversations</label>
{shared}  </div>
  <form method="post" action="/sign-out">
    <input type="hidden" name="csrf" value="{csrf}">
    <button class="btn ghost" type="submit">Sign out</button>
  </form>"#,
```

Every other place that builds an `Account` (the compiler lists them: the handler, and tests in this file) gains `base_url: "https://example.com", shared: &[],` in tests.

- [ ] **Step 4: Read the list and take the form**

In `crates/scout-web/src/routes/account.rs`, `routes` gains, after `/account/link/email`:

```rust
        .route("/account/shared/off", post(shared_off))
```

In the `account` handler, before `Html(pages::account(`:

```rust
    let links = match scout_core::shared_threads::list(&auth.core, account_id).await {
        Ok(links) => links,
        Err(e) => {
            tracing::error!(error = %e, "could not list an account's shared conversations");
            return sorry();
        }
    };
    let dates: Vec<String> = links
        .iter()
        .map(|l| {
            chrono::DateTime::parse_from_rfc3339(&l.created_at)
                .map(|d| d.format("%-d %B %Y").to_string())
                .unwrap_or_default()
        })
        .collect();
    let shared: Vec<pages::SharedRow> = links
        .iter()
        .zip(&dates)
        .map(|(l, on)| pages::SharedRow { token: &l.token, title: l.title.as_deref(), shared_on: on, turns: l.turns })
        .collect();
```

and the `pages::Account { … }` literal gains:

```rust
        base_url: auth.cfg.base_url.trim_end_matches('/'),
        shared: &shared,
```

After `link_email`:

```rust
#[derive(Deserialize)]
struct Off {
    #[serde(default)]
    token: String,
    #[serde(default)]
    csrf: String,
}

/// Turns a shared conversation's link off. The row goes, so the address
/// answers as one that never existed.
///
/// Lands back on the account whether or not anything was turned off: a
/// token that is not this account's and one already gone look the same,
/// and the page that follows shows what is left.
async fn shared_off(
    State(auth): State<AuthState>,
    headers: HeaderMap,
    Form(form): Form<Off>,
) -> Response {
    let Some(account_id) = signed_in_as(&auth, &headers) else {
        return see_other("/sign-in");
    };
    if !session::csrf_ok_for(&auth.cfg.session_key, &form.csrf, account_id) {
        return stale_form();
    }
    if scout_core::shared_threads::is_token(&form.token) {
        if let Err(e) = scout_core::shared_threads::turn_off(&auth.core, account_id, &form.token).await {
            tracing::error!(error = %e, account_id, "could not turn a shared conversation off");
            return sorry();
        }
    }
    see_other("/account")
}
```

- [ ] **Step 5: Run them to see them pass**

Run: `cargo test -p scout-web --lib account`
Expected: all pass, the five new ones among them.

- [ ] **Step 6: Commit**

```bash
git add crates/scout-web/src/pages.rs crates/scout-web/src/routes/account.rs
git commit -m "feat(web): the account page lists shared conversations and turns them off"
```

---

### Task 9: Share in the sidebar

**Files:**
- Modify: `crates/scout-web/src/chat.js` (two exported helpers near `threadLabel`, line 143; the row near line 4567; the tools near line 4581; a function after `deleteThread`)
- Modify: `crates/scout-web/src/chat.html` (one rule, beside `.threads li .pin`)
- Modify: `crates/scout-web/src/chat.test.mjs` (the import list; three tests)

- [ ] **Step 1: Write the failing tests**

In `crates/scout-web/src/chat.test.mjs`, add `shareQuestion, shareFailure, sharedMark,` to the import from `./chat.js`, and at the end of the file:

```js
test('sharing asks first, and says who will be able to read what', () => {
  const q = shareQuestion('cheapest beans')
  assert.match(q, /^Share "cheapest beans"\?/)
  assert.match(q, /Anyone with the link can read everything said here so far, including what you wrote/)
  assert.match(q, /What is said later is not added/)
  assert.match(q, /account page/)
})

test('a share that was refused says why in the server\'s own words, and otherwise in ours', () => {
  assert.equal(shareFailure(409, 'Nothing has been said here yet.'), 'Nothing has been said here yet.')
  assert.equal(shareFailure(409, ''), 'Could not make a link. Try again.')
  assert.equal(shareFailure(429, 'whatever'), 'Too many links asked for in a row. Give it a few minutes.')
  // A 500 is our `sorry` page: markup, never shown as a sentence.
  assert.equal(shareFailure(500, '<html>'), 'Could not make a link. Try again.')
})

test('a row is marked only when the thread has a live link', () => {
  assert.equal(sharedMark({ shared: 0 }), null)
  assert.equal(sharedMark({}), null)
  assert.equal(sharedMark({ shared: 1 }), 'Shared: 1 public link')
  assert.equal(sharedMark({ shared: 3 }), 'Shared: 3 public links')
})
```

Run: `node --test 'crates/scout-web/src/*.test.mjs'`
Expected: FAIL, `does not provide an export named 'shareQuestion'`.

- [ ] **Step 2: Add the helpers**

In `crates/scout-web/src/chat.js`, after `threadLabel`:

```js
// What a person is told before a link is made. Before, because after is
// too late: the copy is public the moment it exists.
export function shareQuestion(name) {
  return `Share "${name}"?\n\n` +
    'Anyone with the link can read everything said here so far, including what you wrote. ' +
    'What is said later is not added. You can turn the link off on your account page.'
}

// The sentence for a share that did not happen. A 409 carries the
// server's own reason as plain text; anything else may be a page of
// markup and is never shown.
export function shareFailure(status, text) {
  if (status === 409 && text) return text
  if (status === 429) return 'Too many links asked for in a row. Give it a few minutes.'
  return 'Could not make a link. Try again.'
}

// The label of the mark on a row whose thread has public links, or null.
export function sharedMark(thread) {
  const n = thread.shared || 0
  if (n < 1) return null
  return `Shared: ${n} public link${n === 1 ? '' : 's'}`
}
```

Run: `node --test 'crates/scout-web/src/*.test.mjs'`
Expected: all pass.

- [ ] **Step 3: Put it on the row**

In the function that builds a thread's row, directly after the block that begins `if (thread.pinned) {` and appends the pin (near line 4567–4572):

```js
    const mark = sharedMark(thread)
    if (mark) {
      const shared = document.createElement('span')
      shared.className = 'shared'
      shared.textContent = '↗'
      shared.title = mark
      shared.setAttribute('aria-label', mark)
      li.append(shared)
    }
```

In the same function, `tools.append(` gains a line between the name suggestion and Delete:

```js
      toolButton('↗', 'Share', () => shareThread(thread)),
```

After `deleteThread`:

```js
  // Makes a public link to the thread as it stands, after asking. The
  // address is copied when the browser allows it and shown either way.
  async function shareThread(thread) {
    hideNotice()
    if (!window.confirm(shareQuestion(threadLabel(thread).text))) return
    const res = await post(`/chat/threads/${thread.id}/share`)
    if (res.status === 404) return vanished()
    if (!res.ok) {
      showNotice(shareFailure(res.status, await res.text().catch(() => '')))
      return
    }
    const { url } = await res.json()
    try {
      await navigator.clipboard.writeText(url)
      showNotice(`Link copied: ${url}`)
    } catch {
      // No clipboard (an old browser, a denied permission): the address
      // itself, where it can be selected by hand.
      showNotice(url)
    }
    await refreshThreads()
  }
```

In `crates/scout-web/src/chat.html`, beside the rules for `.threads li .pin`:

```css
  .threads li .shared{flex:none; color:var(--base01); font-size:12px}
```

- [ ] **Step 4: Check it in a browser**

`chat.js` and `chat.html` are compiled into the binary. Run the site locally the way the README's "Running it" section says, sign in, and in `/chat`:

1. Hover a thread's row: a fifth tool, ↗, titled Share.
2. Press it, cancel the question: nothing is made (`/account` lists nothing new).
3. Press it, accept: the notice reads `Link copied: …/s/…`; the row gains a ↗ mark.
4. Open the address in a private window: the conversation, no composer, no sign-in.
5. On a thread with nothing said (New thread, then Share): the notice reads "Nothing has been said here yet."

Also run: `cargo test -p scout-web --lib` — any test that reads `chat.js` or `chat.html` as source (class names, tool counts) must still pass; if one counts the row's tools at four, it now counts five.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-web/src/chat.js crates/scout-web/src/chat.html crates/scout-web/src/chat.test.mjs
git commit -m "feat(web): share a thread from its row in the sidebar"
```

---

### Task 10: `/share` on Telegram

**Files:**
- Create: `crates/scout-telegram/src/share.rs`
- Modify: `crates/scout-telegram/src/main.rs` (one line, `mod share;`, after `mod scope;`)
- Modify: `crates/scout-telegram/src/bot.rs` (`Command`, `HELP`, an arm in `handle_command`, one test)

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-telegram/src/share.rs`:

```rust
//! What `/share` answers with. The link itself is made in core; this is
//! the address it has on the site and the sentence around it.

#[cfg(test)]
mod tests {
    use super::*;
    use scout_core::shared_threads::Shared;

    fn launch() -> url::Url {
        crate::mini_app::launch_url("https://goodscout.fyi").unwrap()
    }

    fn made(token: &str) -> Shared {
        Shared::Made(scout_api::SharedThread {
            token: token.to_string(),
            title: None,
            created_at: "2026-12-17T10:00:00Z".to_string(),
            turns: 2,
        })
    }

    #[test]
    fn the_address_is_the_one_the_site_gives_for_the_same_token() {
        // `routes/chat.rs` builds `{base}/s/{token}` from `SCOUT_BASE_URL`;
        // the bot has only the Mini App's launch address, made from the
        // same variable.
        assert_eq!(shared_url(&launch(), "AAAAAAAAAAAAAAAAAAAAAA"), "https://goodscout.fyi/s/AAAAAAAAAAAAAAAAAAAAAA");
        let with_port = crate::mini_app::launch_url("https://scout.example:8443/").unwrap();
        assert_eq!(shared_url(&with_port, "t"), "https://scout.example:8443/s/t");
    }

    #[test]
    fn a_link_comes_with_who_can_read_it_and_where_to_turn_it_off() {
        let text = reply(&made("AAAAAAAAAAAAAAAAAAAAAA"), &launch());
        assert!(text.contains("https://goodscout.fyi/s/AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(text.contains("Anyone with this link can read everything said in this conversation so far"));
        assert!(text.contains("https://goodscout.fyi/account"));
    }

    #[test]
    fn nothing_to_share_and_too_many_are_said_plainly_and_carry_no_link() {
        for outcome in [Shared::Empty, Shared::NotFound] {
            assert_eq!(reply(&outcome, &launch()), "There is nothing to share yet.");
        }
        let full = reply(&Shared::Full, &launch());
        assert!(full.contains("50 shared links") && full.contains("https://goodscout.fyi/account"));
        assert!(!full.contains("/s/"));
    }
}
```

In `crates/scout-telegram/src/main.rs`, after `mod scope;`:

```rust
mod share;
```

In `crates/scout-telegram/src/bot.rs`, in `mod tests`, after `metrics_are_for_the_admin_alone`:

```rust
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
        assert!(super::HELP.contains("/share"));
    }
```

Run: `cargo test -p scout-telegram share`
Expected: does not compile, `shared_url` and `reply` not found.

- [ ] **Step 2: Write the sentences**

Above the tests in `crates/scout-telegram/src/share.rs`:

```rust
use scout_core::shared_threads::Shared;
use url::Url;

/// The site's own address, from where the Mini App starts: scheme, host
/// and port, nothing after.
fn site(launch: &Url) -> String {
    launch.origin().ascii_serialization()
}

/// Where a shared conversation is read.
pub fn shared_url(launch: &Url, token: &str) -> String {
    format!("{}/s/{token}", site(launch))
}

/// What the person is told. The warning comes with the link, in the same
/// message, because on this channel there is no question before it.
pub fn reply(outcome: &Shared, launch: &Url) -> String {
    let account = format!("{}/account", site(launch));
    match outcome {
        Shared::Made(made) => format!(
            "Anyone with this link can read everything said in this conversation so far, \
             including what you wrote:\n{}\n\nWhat is said later is not added. \
             Turn the link off at {account}",
            shared_url(launch, &made.token)
        ),
        Shared::Empty | Shared::NotFound => "There is nothing to share yet.".to_string(),
        Shared::Full => format!("You have 50 shared links. Turn one off at {account} first."),
    }
}
```

- [ ] **Step 3: Add the command**

In `crates/scout-telegram/src/bot.rs`, `enum Command`, after `Reset`:

```rust
    #[command(description = "make a public link to this conversation")]
    Share,
```

In `HELP`, under `Commands:`, after the `/reset` line:

```
/share - a public link to this conversation, as it is now
```

Near `METRICS_IN_PRIVATE`:

```rust
/// What `/share` says in a group: a group's thread is not one person's to
/// make public.
const SHARE_IN_PRIVATE: &str = "I can only share a conversation you have with me directly.";

/// What `/share` says when the bot has no https address for the site, the
/// same condition under which the Mini App has no button.
const SHARE_NOT_SET_UP: &str = "Sharing is not set up here.";
```

In `handle_command`, after the `Command::Reset => { … }` arm:

```rust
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
```

- [ ] **Step 4: Run them to see them pass**

Run: `cargo test -p scout-telegram share`
Expected: 4 passed.

Run: `cargo test -p scout-telegram`
Expected: all pass. A test that lists the commands the router knows, or that pins `HELP`'s text, may need its expectation extended by `/share`.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-telegram/src/share.rs crates/scout-telegram/src/main.rs crates/scout-telegram/src/bot.rs
git commit -m "feat(telegram): /share makes a public link to the current conversation"
```

---

### Task 11: The README, and everything at once

**Files:**
- Modify: `README.md` (the Telegram commands where `/reset` is described; the web chat's section on threads; the two test counts at lines 970 and 1140)

- [ ] **Step 1: Run everything**

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
node --test 'crates/scout-web/src/*.test.mjs'
```

Expected: all pass, clippy clean. Note the number of tests `cargo test --workspace` reports in total (the sum of the `test result: ok. N passed` lines).

- [ ] **Step 2: Say it in the README**

Find where the README describes threads in the browser (search for `pinned` or `48`) and add, in that section's voice:

```markdown
A thread can be **shared**: the ↗ on its row makes a public, read-only
copy at `/s/<token>`, as the conversation stood at that moment. What is
said later is not added, the page names nobody and is kept out of search
engines, and the link works until it is turned off on the account page —
it outlives the thread it was copied from. On Telegram, `/share` does the
same for the current conversation. An account holds at most 50 links.
```

Where the README lists the bot's commands (search for `/reset`), add `/share` with the same one-line description the bot's help gives.

Replace `2,027` at both places with the number from Step 1, written the same way (a comma after the thousands).

- [ ] **Step 3: Commit**

```bash
git add README.md
git commit -m "docs: sharing a conversation, and the tests that pin it"
```

- [ ] **Step 4: Before it is deployed**

Not part of this plan's commits, and not to be done without the owner:

- Step 34 runs on the production database at first start. `apply_steps` takes a backup before it. It adds a table and alters none.
- The bot and the site both need the new binary: `/share` on an old site would hand out links that 404.
- After deploy, by hand: share a thread from the browser, open the link signed out, turn it off on `/account`, open the link again (404); send `/share` to the bot and open what it answers.

---

## Waves, for the `muse exec` executor

Each wave's tasks touch disjoint files and can run in parallel in one working tree. Muse does not run cargo: after each wave Claude adds the wiring lines named below, compiles, runs the tests each task names, runs clippy, and commits per task.

| wave | tasks | wiring Claude adds after | notes |
|---|---|---|---|
| 1 | Task 1 (`scout-api`), Task 2 (`store.rs`, `store/shared_threads.rs`), Task 5 (`linkify.rs`, `linkify_cases.json`, `chat.test.mjs`) | `mod linkify;` in `scout-web/src/lib.rs` | Task 2's `mod` lines at the top of `store.rs` are inside its own file |
| 2 | Task 3 (`shared_threads.rs` in core) | `pub mod shared_threads;` in `scout-core/src/lib.rs` | Alone: everything after needs it |
| 3 | Task 4 (`scout-api`, `store.rs`, `session.rs`), Task 6 (`pages.rs`, `routes/shared.rs`), Task 7 (`routes/chat.rs`), Task 10 (`share.rs`, `bot.rs`) | `pub mod shared;` in `routes/mod.rs`; the `shared_by_ip` field, its initialiser and the `.merge` in `scout-web/src/lib.rs`; `mod share;` in `scout-telegram/src/main.rs` | Task 7's test `sharing_a_thread_answers_with_an_address_that_opens` needs Tasks 4 and 6 in the tree to pass; run it after the wave, not after the task |
| 4 | Task 8 (`pages.rs`, `routes/account.rs`), Task 9 (`chat.js`, `chat.html`, `chat.test.mjs`) | none | Task 8 follows Task 6 because both edit `pages.rs` |
| 5 | Task 11 | — | Claude's own: it is running things and counting |

Each Muse prompt names the task's files and forbids touching `lib.rs`, `mod.rs` and `main.rs`. After wave 4, a reviewer goes over the whole range against the spec before Task 11.
