//! Answers of side calls, kept to be given again.
//!
//! A side call asked the same question twice is answered the second time
//! from `model_answers`. Which calls, for how long and under what key is
//! here; when to look and when to keep is `agent::side_call_with`'s, since
//! only a caller knows whether an answer was any use.

use super::gateway::{Ctx, Gateway};
use super::record::now_text;
use super::route::Role;
use crate::store::{ModelCallRow, StoredAnswer};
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
        Role::Main | Role::Flight | Role::Shop | Role::WrapUp | Role::Title | Role::Continuation => None,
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
    /// Finding one is not yet a hit: its caller has still to read it, and
    /// says so with `served`. A store that cannot be read is a miss.
    pub(crate) async fn stored_answer(&self, role: Role, ctx: &Ctx, key: &str) -> Option<StoredAnswer> {
        let store = self.store.clone()?;
        let (key, now) = (key.to_string(), now_text());
        let found = match crate::core::blocking(move || store.stored_answer(&key, &now)).await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(error = %e, "could not look for a kept answer");
                None
            }
        };
        if found.is_none() {
            ctx.metrics.model_answer(role.as_str(), "miss");
        }
        found
    }

    /// A kept answer was read by its caller and stood in for a model
    /// call: written down as a call that cost nothing and saved what the
    /// first one spent.
    pub(crate) async fn served(&self, role: Role, ctx: &Ctx, found: &StoredAnswer) {
        ctx.metrics.model_answer(role.as_str(), "hit");
        ctx.metrics.model_call_cached(role.as_str(), &found.provider, &found.model);
        let Some(store) = self.store.clone() else {
            return;
        };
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
            total_ms: 0,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::gateway::Ctx;
    use crate::llm::gateway::tests::{gateway_over, metrics, store, target, Say, Scripted};
    use crate::store::StoredAnswer;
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

    fn by_a() -> Answered {
        Answered { provider: "a.example".into(), model: "a-model".into(), tokens: 12 }
    }

    #[tokio::test]
    async fn only_a_kept_role_with_a_store_has_a_key() {
        let (db, _dir) = store();
        let a = target("a", Scripted::new(&[Say::Text("ok")]));
        let with = gateway_over(std::slice::from_ref(&a), Some(db));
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
        let found = gateway.stored_answer(Role::Page, &ctx, &key).await.expect("kept a moment ago");
        assert_eq!(found.answer, "Hotel Mashuk");
        assert!(db.model_calls().unwrap().is_empty(), "found is not served: its caller has not read it yet");
        gateway.served(Role::Page, &ctx, &found).await;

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

        let week = chrono::Duration::days(7);
        let just_short = (chrono::Utc::now().naive_utc() + week - chrono::Duration::minutes(1)).to_string();
        let just_past = (chrono::Utc::now().naive_utc() + week + chrono::Duration::minutes(1)).to_string();
        let kept: StoredAnswer = db.stored_answer(&key, &just_short).unwrap().expect("still there a minute short of a week");
        assert_eq!((kept.role.as_str(), kept.tier.as_str(), kept.tokens), ("delivery", "standard", 12));
        assert_eq!(db.stored_answer(&key, &just_past).unwrap(), None, "gone a minute past it");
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
        let page = counts.render();
        assert!(page.contains("scout_model_answer_cache_total{call=\"page\",outcome=\"dropped\"} 1\n"));
        assert!(!page.contains("outcome=\"hit\"") && !page.contains("outcome=\"cached\""), "an answer nobody could read saved nothing: {page}");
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
    async fn an_answer_is_kept_under_the_target_that_gave_it_not_the_one_that_failed() {
        let (db, _dir) = store();
        let a = Scripted::new(&[Say::Fail(400)]);
        let b = Scripted::new(&[Say::Text("from b")]);
        let gateway = gateway_over(&[target("a", a), target("b", b)], Some(db.clone()));
        let counts = metrics();

        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.unwrap();
        side_call_with(&gateway, counts, SIDE_PAGE, BUDGET, "p", "x", whole).await.unwrap();

        let rows = db.model_calls().unwrap();
        let cached = rows.last().unwrap();
        assert_eq!((cached.outcome.as_str(), cached.provider.as_str(), cached.model.as_str()), ("cached", "b.example", "b-model"));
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
}
