# Shared Threads — Design

## Purpose

A conversation with Scout can only be read by the person who had it. Someone
who wants to show a friend what Scout found — or show what Scout is to
someone who has never used it — takes screenshots. This gives a thread a
link: a public page that shows the conversation as it stood when it was
shared, to anyone who has the address, with nothing to sign in to.

## What is there today

| what | where |
|---|---|
| A thread is a `conversations` row with scope `direct`; its messages are whole `rig` messages, tool calls and results included | `store.rs`, `conversations`, `messages` |
| What a person sees of a thread is `Vec<Turn>`: their own words and Scout's answers, with tool steps, superseded answers, system notes and the model's thinking removed | `session.rs`, `transcript_of`, `turns_of` |
| A transcript is cut at 400 messages | `session.rs`, `TRANSCRIPT_CAP` |
| An unpinned thread is deleted after 48 quiet hours; anyone can delete their own | `store.rs`, `expire_conversations`, `delete_conversation` |
| Every thread operation takes the account id and matches on it; someone else's thread is not-found | `session.rs`, the threads design |
| A turn is drawn as escaped text with bare addresses made into links. There is no markdown. This lives in the browser only | `chat.js`, `render`, `linkify` |
| A trip's share link is 16 random bytes, base64url, minted by the caller and handed to the core | `sharing.rs`, `link`; `routes/trips.rs` |
| Public pages are server-rendered through one shell | `pages.rs`, `shell`, `escape` |
| The bot knows the site's address from `SCOUT_BASE_URL`, and only uses it when it is https | `scout-telegram/src/main.rs`, `mini_app.rs` |

## Decisions

Settled in conversation; the rest follows from them.

| question | decision |
|---|---|
| What the link gives | Reading, and nothing else. No "continue this in my own Scout", no shared thread. Shared trips already decided on private chats |
| Live or frozen | Frozen. Sharing copies the conversation as it stands. What is said in the thread afterwards is not on the page. To show more, share again |
| How long it lasts | Until its author turns it off. No expiry. It outlives the thread: the 48-hour expiry and Delete do not touch it |
| Where it is made | The browser, from the thread's row in the sidebar; and Telegram, with `/share`, for the current thread |
| What is copied | The turns the author sees, not the stored messages. A public record must not hold tool results (mail, bookings, pages), and a later change to what `turns_of` strips must not rewrite what was already shared |
| Sharing the same thread twice | A second link with a second copy. The first keeps showing what it showed. Nothing is updated in place |
| Turning off | The row is deleted. A link that was turned off and one that never existed get the same answer, and no public copy is kept |
| Who is named on the page | Nobody. Turns are "You" and "Scout" as in the chat; no account name, handle or address |
| The author's own words | Copied whole. They are warned before the link is made; there is no editing or cutting before sharing |
| Search engines | Kept out: `noindex` on the page and in a header, and nothing links to a shared page from the site |

## Data

Schema step 34. One new table, nothing altered, so nothing here can meet
DuckDB's refusal to change a table that has rows.

```sql
CREATE TABLE IF NOT EXISTS shared_threads (
    token           TEXT PRIMARY KEY,
    account_id      BIGINT NOT NULL,
    conversation_id BIGINT NOT NULL,
    title           TEXT,
    turns           TEXT NOT NULL,
    created_at      TIMESTAMP NOT NULL DEFAULT current_timestamp
);
```

- `token` is 16 random bytes, base64url, 22 characters, minted by the
  caller as a trip link's is.
- `account_id` is the author. Every listing and every turning-off matches
  on it.
- `conversation_id` is the thread it was copied from, kept only so the
  sidebar can say a thread has links. It is not a reference: the thread may
  be gone, and nothing reads the thread through it.
- `title` is the thread's title when it was shared, NULL if it had none.
- `turns` is a JSON array of `{"role": "You" | "Scout", "text": "…"}`,
  oldest first — `scout_api::Turn` as serde writes it, without `run_id`,
  which `Turn` already omits when it is `None`. A run id on a public
  page would name a trace; it is dropped when the copy is made, not hidden
  when it is shown.

The table is added to `MIGRATIONS` as well, so a new database is made in
the finished shape. The migration test runs step 34 against a database
that has conversations and messages in it.

`delete_conversation` and `expire_conversations` are unchanged and do not
read this table.

## Core

In `scout-api`, beside `Thread`:

```rust
pub struct SharedThread {
    pub token: String,
    pub title: Option<String>,
    pub created_at: String,   // RFC 3339, UTC
    pub turns: usize,
}

pub struct SharedPage {
    pub title: Option<String>,
    pub created_at: String,
    pub turns: Vec<Turn>,     // run_id always None
}
```

A new module, `scout-core/src/shared_threads.rs`. `sharing.rs` is about
trips and people and is already 450 lines; this shares nothing with it but
the word. All account-keyed where an account is involved, all through
`blocking`:

| function | does |
|---|---|
| `share(core, account, conversation_id, fresh)` | verifies ownership; builds the turns with `transcript_of`; refuses an empty transcript; refuses when the account already has 50; stores the copy under `fresh`; returns `Shared::Made(SharedThread)` |
| `page(core, token)` | the copy for a token, or `None` |
| `list(core, account)` | the account's links, newest first |
| `turn_off(core, account, token)` | deletes the row if it is this account's; `false` when there was nothing to delete |
| `share_current(core, account, fresh)` | `share` on the thread `latest_direct` returns; for Telegram |

```rust
pub enum Shared {
    Made(SharedThread),
    NotFound,   // no such thread, or someone else's
    Empty,      // nothing said yet
    Full,       // 50 links already
}
```

Ownership is checked the way the other thread operations check it: the
store reads the conversation with `account_id` in the `WHERE`, and only a
`direct` scope. A group thread cannot be shared from anywhere.

A thread with a run in progress is shared as saved. The answer being
written is not in the store yet and is not in the copy.

The store gains `insert_shared_thread`, `shared_thread`,
`shared_threads_of`, `delete_shared_thread` and `count_shared_threads`.
The count and the insert happen under the store lock, so two presses
cannot pass 50.

`Thread` gains `shared: usize`, the number of live links copied from that
thread, so the sidebar can mark it.

## The public page

`GET /s/{token}`, on the public router, with no session and no CSRF.

Rendered on the server through `pages::shell`; it reads without
JavaScript. A turn's text goes through `pages::escape` and then a Rust
`linkify`, a port of the one in `chat.js` with the same rule for trailing
punctuation and the same order — escape first, link second. The two are
held to each other by a shared table of cases: one JSON file of inputs and
expected markup, read by a Rust test and by `chat.test.mjs`.

On the page:

- the title, or "A conversation with Scout" when there is none;
- "Shared on 17 December 2026";
- the turns, labelled You and Scout, styled as the chat's bubbles from the
  same tokens, in the reader's theme (`theme.js`);
- one line under them: what Scout is, and a link to `/`.

No composer, no sidebar, no trace buttons, no author.

Headers: `X-Robots-Tag: noindex, nofollow`, `Referrer-Policy: no-referrer`
(a shared page is full of outbound shop links, and its address is the
secret), `Cache-Control: no-store` (so turning a link off takes effect on
the next request). The page carries `<meta name="robots" content="noindex">`
as well. Its Open Graph title and description are the site's own, never
the conversation's: an unfurl in a messenger shows "A conversation with
Scout", not what was said.

A token that is unknown, turned off, or not 22 base64url characters gets
one 404 page — "This link is not on. Whoever shared it may have turned it
off." — and the lookup is skipped for a malformed one.

Limited by address with the existing `Limiter`: 60 requests a minute per
IP, answered 429 beyond it. With 128 bits in the token this is for load,
not for guessing.

## Sharing from the browser

On the authenticated router, with the CSRF header check on every POST:

| route | does |
|---|---|
| `POST /chat/threads/{id}/share` | makes a link; returns `{"url": "…", "token": "…"}`. 404 for `NotFound`, 409 with a sentence for `Empty` and `Full` |
| `GET /account/shared` | the list, JSON `Vec<SharedThread>` |
| `POST /account/shared/{token}/off` | turns one off; 404 when it is not this account's |

Limited per account by the existing `by_account` limiter.

The thread's row in the sidebar gains a fifth tool, Share, beside Pin,
Rename, Ask Scout for a name and Delete. Pressing it opens a dialog and
makes nothing yet:

> **Share this conversation?**
> Anyone with the link can read everything said here so far, including
> what you wrote. What is said later is not added. You can turn the link
> off on your account page.
>
> [Cancel] [Make link]

"Make link" calls the route, and the dialog becomes the address with a
Copy button. A thread with links shows a small mark on its row, from
`Thread::shared`.

The account page gains a section, "Shared conversations": each link's
title, when it was made, how many turns, the address, and "Turn off"
behind a confirm. It is where a link is turned off when its thread is
long gone. Empty, the section says so in a line.

## Sharing from Telegram

A new command, `/share`, described as "make a public link to this
conversation".

- In a private chat: `share_current` for the sender's account, and the
  reply is the address with the same warning in one sentence, and "Turn it
  off at {base}/account".
- With nothing said yet: "There is nothing to share yet."
- At 50: says so, and where to turn some off.
- In a group: "I can only share a conversation you have with me directly."
- Without an https `SCOUT_BASE_URL`: "Sharing is not set up here." The bot
  has no address to build a link from, the same condition under which the
  Mini App has no button.

The command and its reply are not turns: like `/reset`, `/share` is
answered by the bot without a run, so neither is saved to the thread and
neither appears in this copy or a later one.

`HELP` gains a line.

## Errors

| what | answer |
|---|---|
| Someone else's thread, or one that expired between the list and the press | 404; the dialog says the conversation is gone and the sidebar reloads |
| Empty thread | 409, "Nothing has been said here yet" |
| 50 links | 409, "You have 50 shared links. Turn one off on your account page first" |
| Store failure on share | 500 and the dialog's own failure line; nothing half-made, the insert is one statement |
| Store failure on the public page | the `sorry` page, 500 |
| `turns` that will not parse | logged with the token, answered as the `sorry` page. It cannot happen short of a bad deploy and must not become a blank page |

## Tests

Core:

- someone else's thread, a group thread and a missing one are all `NotFound`;
- the copy has no `run_id`, no tool call, no tool result, no system note,
  no thinking and no superseded answer, from a history that has all six;
- the copy does not change when the thread gains a turn;
- the copy survives `delete_conversation` and `expire_conversations`;
- the 51st share is `Full`, and the 50th is not; turning one off makes room;
- `turn_off` on someone else's token deletes nothing and returns `false`;
- two shares of one thread are two tokens and two rows;
- step 34 applies to a database with conversations in it.

Web:

- the page shows the turns in order and escapes markup in them;
- the linkify cases, from the shared file, in Rust and in `chat.test.mjs`;
- the three headers are on the page and on the 404;
- unknown, turned-off and malformed tokens give byte-identical 404s;
- the page names no account and carries no run id;
- the share and off routes refuse without the CSRF header;
- `Thread::shared` counts live links only.

Telegram:

- `/share` in a group refuses and makes nothing;
- `/share` without an https base URL refuses and makes nothing;
- the address in the reply is the one the web route would have given.

## Not in this

- Continuing a shared conversation in one's own account.
- An expiry on links.
- Sharing part of a thread, or editing before sharing.
- A preview image or a description built from the conversation.
- Turning a link off from Telegram.
- Sharing group threads.
- Deleting an account's links with the account: there is no account
  deletion today. When there is, `shared_threads` is one of the tables it
  must clear.
