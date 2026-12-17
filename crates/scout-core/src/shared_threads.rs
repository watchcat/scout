//! A public, read-only copy of a conversation, and the link to it.
//!
//! The copy is the turns a person sees, taken once. It is not the stored
//! messages: those hold what tools returned, and a public record must not.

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
    Ok(store
        .shared_threads_of(account_id)?
        .into_iter()
        .map(|row| {
            // Listed all the same, with no turns to count: the list is
            // where a link is turned off, and a copy that cannot be read
            // is one its author may well want gone.
            let turns = turns_in(&row).map(|t| t.len()).unwrap_or_else(|e| {
                tracing::error!(error = %e, "a shared copy is listed without its turns");
                0
            });
            summary(row, turns)
        })
        .collect())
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

    fn a_tool_call(id: &str) -> LlmMessage {
        LlmMessage::Assistant {
            id: None,
            content: rig::OneOrMany::one(rig::message::AssistantContent::ToolCall(rig::message::ToolCall::new(
                id.to_string(),
                rig::message::ToolFunction { name: "web_search".to_string(), arguments: serde_json::json!({"q": "TOOLARGS"}) },
            ))),
        }
    }

    fn a_tool_result(id: &str) -> LlmMessage {
        LlmMessage::User {
            content: rig::OneOrMany::one(rig::message::UserContent::ToolResult(rig::message::ToolResult {
                id: id.to_string(),
                call_id: None,
                content: rig::OneOrMany::one(rig::message::ToolResultContent::text("TOOLOUT from a mailbox")),
            })),
        }
    }

    #[test]
    fn nothing_but_what_was_said_is_in_the_copy() {
        // Everything a stored thread holds that a stranger must not read,
        // in one history: the run, a tool's call and what it returned, an
        // answer that was replaced, the note that replaced it, and the
        // model's thinking.
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = s.start_conversation(me, "direct").unwrap();
        crate::session::append_history(
            &s,
            id,
            Some(4141),
            &[
                LlmMessage::user("cheapest beans"),
                a_tool_call("c1"),
                a_tool_result("c1"),
                LlmMessage::assistant("SUPERSEDED at https://dead.example/404"),
                LlmMessage::user(crate::links::repair_prompt(&["https://dead.example/404".to_string()])),
                LlmMessage::assistant("PRIVATE reasoning</think>EUR 3 at bol.com"),
            ],
        )
        .unwrap();
        // The thread itself names the run. Without this the assertions
        // below would hold of a copy that dropped nothing.
        let own = crate::session::transcript_of(&s, id).unwrap();
        assert!(own.iter().any(|t| t.run_id == Some(4141)), "the fixture has no run to drop: {own:?}");

        assert!(matches!(share_in(&s, me, id, &token(1)).unwrap(), Shared::Made(_)));
        let stored = s.shared_thread(&token(1)).unwrap().unwrap().turns;
        for leak in ["run_id", "4141", "web_search", "TOOLARGS", "TOOLOUT", "SUPERSEDED", "dead.example", "system note", "PRIVATE"] {
            assert!(!stored.contains(leak), "{leak:?} is in the public copy: {stored}");
        }
        let page = page_in(&s, &token(1)).unwrap().unwrap();
        let said: Vec<&str> = page.turns.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(said, vec!["cheapest beans", "EUR 3 at bol.com"]);
    }

    #[test]
    fn a_copy_that_will_not_parse_is_still_listed_so_it_can_be_turned_off() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let id = thread(&s, me, "direct");
        share_in(&s, me, id, &token(1)).unwrap();
        s.insert_shared_thread(me, id, &token(2), None, "not json", 50).unwrap();
        let mut listed: Vec<(String, usize)> = list_in(&s, me).unwrap().into_iter().map(|l| (l.token, l.turns)).collect();
        listed.sort();
        assert_eq!(listed, vec![(token(1), 2), (token(2), 0)]);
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
