//! The browser pod: Scout's renders, and browser sessions, a shop's page
//! driven over HTTP under rules the caller cannot bend.
//!
//! In production this runs as a pod of its own (`deploy/k8s/browser.yaml`)
//! with nothing of Scout's in it, and Scout's renders are asked of it:
//! `POST /render` is scout-core's own renderer, the one-shot `--dump-dom`
//! Scout ran in its own pod before, behind the same check and the same two
//! slots (`server.rs`). The pod's network policy lets in Scout's pod alone
//! and lets out DNS and TCP to the public internet alone, and
//! `scripts/check-browser-fence.sh` proves that after every deploy.
//!
//! The sessions are the other half of the `scout-browser` the shop-browsing
//! spec describes
//! (`docs/superpowers/specs/2026-11-17-price-watch-and-shop-browsing-design.md`).
//! They are served in the pod as well, where only Scout's pod can reach
//! them, and Scout's shop desk is what calls them (`ask_shops`,
//! `scout-core`'s `shops.rs`): one session a product page, to read a price
//! the page shows only after a choice. "Before anything calls this" below
//! is what was known to be missing or untried when it began to.
//!
//! A session is opened on one page of one shop, in a Chrome of its own
//! behind `scout_core::net_guard`. Six actions (`read`, `click`, `type`,
//! `select`, `back`, `open`) each answer with the page as an outline: its
//! title, its address, and its text, less what the page hides in the usual
//! ways, with the things that can be pressed numbered. The rules are
//! against a model led astray by a page:
//!
//! - one shop: the main frame stays on the registrable domain the session
//!   was opened on (`site.rs`), and off its checkout and its sign-in
//!   (`address.rs`);
//! - nothing personal typed: a field is judged by what the page says of
//!   it, and what is typed by its shape, before anything goes in
//!   (`typing.rs`), and it goes into the field that was judged (`tab.rs`);
//! - no side doors: nothing downloaded, nothing uploaded, no permission
//!   given, no second window (`tab.rs`), no datagram sent and nothing
//!   fetched ahead of a press (`chrome.rs`);
//! - a number means what it meant: a press lands on the thing numbered or
//!   is not made, and says what it pressed (`tab.rs`, `in_page.js`);
//! - bounded: three at once, 25 actions, 180 seconds (`limits.rs`), over at
//!   a refusal (`wall.rs`), nothing done for a session that is over
//!   (`session.rs`), and nothing of a page's writing handed on at a length
//!   of the page's choosing (`drive.rs`).
//!
//! The numbers and several of the rules come from a reading of twenty
//! sessions on ten shops, `docs/2026-11-18-shop-reach.md`, made with a
//! prototype, `scripts/shop-reach.mjs`. Where the spec and the reading
//! disagree the reading is later and is followed: the time is 180 seconds
//! and not 120, a session ends itself at a refusal, and a checkout or a
//! sign-in is an address refused and not a sentence in a brief.
//!
//! The calls are in `server.rs`. To try it, with a Chrome on the machine
//! (`SCOUT_CHROME` is the whole path of one that is not where a package
//! puts it):
//!
//! ```text
//! cargo run -p scout-browser        # listens on 127.0.0.1:8091, and only on loopback
//! curl -d '{"url": "https://www.shop.example/p/widget"}' -H 'content-type: application/json' 127.0.0.1:8091/sessions
//! ```
//!
//! # The tests and a machine with no Chrome
//!
//! The tests of the rules themselves need no browser. The rest drive a real
//! Chrome on pages the test serves itself. On a machine with none, each of
//! those writes `SKIPPED, NOT RUN` and its name to stderr and passes, so
//! the run is green and has not tested the browser. Where that must not
//! pass for a pass, set `SCOUT_REQUIRE_CHROME` to anything: every test that
//! wanted a Chrome then fails for the want of one.
//!
//! # Before anything calls this
//!
//! What is known to be missing or untried, for whoever puts this in a pod
//! or in front of a model. None of it is a rule above failing; all of it
//! is outside what this crate was built to be so far.
//!
//! - **Nothing but the fence stands in front of it.** No sign-in, no check
//!   of the `Host` a call names, and so `main.rs` refuses to listen beyond
//!   loopback unless told what fences it. In the pod that is its network
//!   policy, which lets in Scout's pod alone.
//! - **No session has run in the pod itself.** The crate's tests have run
//!   against the image's Chromium, held as the pod holds a session: its
//!   user, no capability, a root that cannot be written, the runtime's
//!   default seccomp profile (`scripts/check-render-chromium.sh`,
//!   2026-12-06, Debian's Chromium 156 in docker on a laptop; and, with
//!   `--on-node`, 191 of 191 on the node a deploy builds on, the pod's own
//!   156.0.8078.108 on x86_64).
//!   A Chrome started there without `--no-sandbox` was gone before it
//!   answered, so a session passes it, and `--disable-dev-shm-usage`, as
//!   the render does. `check-browser-fence.sh` opens a session in the pod
//!   after every deploy, and a deploy fails when it does not open.
//! - **One session has opened a public page**, by hand:
//!   `scout-browser probe session https://example.com/` against a server
//!   on a laptop (2026-12-06, Chrome 158). Every test serves its own pages
//!   on loopback, by address or by a name under `.test`, past the proxy by
//!   a rule only a test can set.
//! - **A stop lets calls under way finish, and then drops the sessions.** A
//!   `SIGTERM`, which is what a pod is sent, or a Ctrl-C starts a graceful
//!   shutdown; what closes a session's Chrome then is its being dropped.
//!   The pod gives a stop 60 seconds, enough for a render, and a session's
//!   call that is waiting for a place can wait 180: it is cut short there.
//!   Nothing sweeps the profiles a killed server leaves in the temporary
//!   directory, which in the pod is memory that goes with the pod. A
//!   Chrome whose holder was killed outright is left to end itself on
//!   finding its pipe closed: one idle Chrome was gone 0.1, 0.4 and 2.7
//!   seconds later in three tries (2026-11-20, Chrome 157, with a stand-in
//!   for the server holding the pipe). A Chrome in the middle of a page
//!   was not tried.
//! - **Calls that wait for a place are not counted.** Three sessions run at
//!   once; any number of calls may wait, each for up to its 180 seconds.
//! - **Letting go of a page can hold a worker for up to three seconds.** A
//!   page dropped unclosed waits, on the thread it is dropped on, for its
//!   Chrome to die (`pipe.rs`, given up after one second) and then for its
//!   profile to stay removed (`chrome.rs`, given up after two). A profile
//!   that is gone at the first try is watched for a tenth of a second.
//! - **A press that opens a window can be answered before the page has
//!   gone on.** The page that asked waits while the window is held and
//!   closed, and a test once saw the press come back with the page as it
//!   stood before. That test now reads again until the page has gone on,
//!   and a caller would have to do the same.
//! - **What is in a frame is not read**, as in the prototype, so a consent
//!   notice that a shop shows in one cannot be put away. Nothing that only
//!   wraps a frame is numbered.
//! - **Enter is pressed in a second call**, after the caret is looked at
//!   again; a page can still move the caret between the two, and what goes
//!   there then is Enter and nothing typed.
//! - **The lists of words are guesses.** What a shop calls its checkout, its
//!   sign-in and a person's own fields is two lists in three languages, a
//!   first one and what a review found it let through. What is typed is
//!   judged by its shape as well, which does not depend on them.
//! - **Chrome talks to its maker.** A fresh profile asked a proxy for seven
//!   of Google's hosts in twenty seconds (measured 2026-11-20, Chrome 157),
//!   and the five flags tried against that removed two of them. The time
//!   and a spelling dictionary are no longer asked for, by the switch and
//!   the preference the render measured (`chrome.rs`); neither was
//!   measured through a session. What the render's Chrome still asks is
//!   what a session's does.
//! - **What is typed can be moved by the page.** A field is judged, and
//!   then typed into; the page's own script can copy what arrived into
//!   another field, or send it anywhere on the shop's own site. Accepted:
//!   what a session types is judged by its shape whatever the field, it
//!   holds a brief and nothing of the person's, and a page's script could
//!   as well have asked for the same text itself. A field that says
//!   nothing of what it is for is no longer typed into (`typing.rs`).
//! - **A window a page opens is held three ways and closed.** Attached to
//!   at birth, set offline, its requests failed, then closed (`tab.rs`).
//!   Each of the last two alone was measured holding on Chrome 158, and
//!   the two together on the image's Chromium 156; a review saw the
//!   failing alone let 4 of 12 through on Chrome 157. The page that
//!   opened the window is told it is offline until the window is closed.

pub mod address;
pub mod chrome;
pub mod drive;
pub mod limits;
pub mod pipe;
pub mod probe;
pub mod server;
pub mod session;
pub mod site;
pub mod tab;
pub mod typing;
pub mod wall;

#[cfg(test)]
mod testing;
