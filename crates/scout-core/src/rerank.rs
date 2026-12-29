//! A tap on a priority chip.
//!
//! The one entry point both channels call. Nothing here reaches a provider
//! or a model: the offers were found by the search the chips sit under, and
//! all that is left is to order them again and say so. That is why a tap
//! answers at once, costs nothing, and counts against nobody's allowance.

use crate::core::{blocking, Core};
use crate::tools::duffel::{rank, Picks};
use crate::tools::priority::rank_for;
/// Re-exported: `tools` is private to this crate, and a channel has to
/// name a priority to draw its chip and to say which one was pressed.
pub use crate::tools::priority::Priority;
use crate::tools::priority_text::{flight_lines, render};
use crate::tools::rankable::Taken;
use rig::completion::Message as LlmMessage;

/// The chips to draw under an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Chips {
    /// The run whose search found the offers. Stays the search's through
    /// any number of taps: the kept set hangs off it.
    pub run_id: i64,
    /// The priority now in force for this account, if any.
    pub active: Option<Priority>,
}

/// What a tap is answered with.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Reranked {
    pub text: String,
    pub chips: Chips,
    /// The thread the two turns were written to: the search's, which is
    /// not always the one the presser has open by now. For the mirror.
    #[serde(skip)]
    pub conversation_id: i64,
}

/// Why a tap changed nothing. Each sentence is what the presser is shown.
#[derive(Debug, thiserror::Error)]
pub enum RerankError {
    #[error("Those fares have expired. Ask me again and I'll search afresh.")]
    Expired,
    #[error("That search was somebody else's. Ask me yourself and I'll rank it for you.")]
    NotYours,
    #[error("I'm still working on your last message — one moment.")]
    Busy,
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

/// What the traveller is written down as having said.
fn said(choice: Option<Priority>) -> String {
    match choice {
        Some(p) => format!("{} first", p.label()),
        None => "Balanced".to_string(),
    }
}

/// The message for no priority: the three ordinary headings, in the same
/// lines a priority's answer uses, so the two read as one kind of message.
fn render_balanced(picks: &Picks) -> String {
    let mut groups = vec!["Ranked for balance".to_string()];
    for (heading, flights) in
        [("Cheapest", &picks.cheapest), ("Fastest", &picks.fastest), ("Best balance", &picks.balanced)]
    {
        if !flights.is_empty() {
            let lines: Vec<String> = flights.iter().map(flight_lines).collect();
            groups.push(format!("{heading}\n{}", lines.join("\n")));
        }
    }
    groups.push("Prices can change; nothing is booked.".to_string());
    groups.join("\n\n")
}

/// The chips a finished run should offer, if its searches were one journey.
pub(crate) async fn chips_for(core: &Core, account_id: i64, run_id: i64) -> Option<Chips> {
    let now = std::time::Instant::now();
    // Here as well as in the search tool: a pod nobody searches on would
    // otherwise hold its last sets for as long as it runs.
    core.deps.rankable.evict_expired(now);
    if !core.deps.rankable.offers_chips(run_id, now) {
        return None;
    }
    Some(Chips { run_id, active: saved_priority(core, account_id).await })
}

/// The chips to draw after a reload: one for each of this account's runs
/// that can still be re-ranked, all naming the same saved priority.
pub async fn live_chips(core: &Core, account_id: i64) -> Vec<Chips> {
    let runs = core.deps.rankable.live_runs(account_id, std::time::Instant::now());
    if runs.is_empty() {
        return Vec::new();
    }
    let active = saved_priority(core, account_id).await;
    runs.into_iter().map(|run_id| Chips { run_id, active }).collect()
}

/// What this account said matters most in a flight, for the account page.
/// A failed read is logged and shown as none.
pub async fn saved_priority(core: &Core, account_id: i64) -> Option<Priority> {
    let store = core.deps.store.clone();
    match blocking(move || store.flight_priority(account_id)).await {
        Ok(saved) => saved,
        Err(e) => {
            tracing::warn!(error = %e, account_id, "could not read a saved flight priority");
            None
        }
    }
}

/// Back to balanced, from the account page: no ranking is drawn and no
/// turn is written, only the next search ranks as it did before any chip.
pub async fn clear_priority(core: &Core, account_id: i64) -> anyhow::Result<()> {
    let store = core.deps.store.clone();
    blocking(move || store.set_flight_priority(account_id, None)).await
}

/// Re-ranks what `run_id`'s search found for `choice`, or for balance when
/// `choice` is `None`, and remembers the choice for the account.
///
/// Nothing is written unless everything can be: an expired set, somebody
/// else's set or a thread with a run in flight leaves the priority, the
/// conversation and the counters of every other outcome alone.
pub async fn rerank(
    core: &Core,
    account_id: i64,
    run_id: i64,
    choice: Option<Priority>,
) -> Result<Reranked, RerankError> {
    let label = choice.map_or("balanced", Priority::as_str);
    let result = rerank_inner(core, account_id, run_id, choice).await;
    core.deps.metrics.flight_rerank(
        label,
        match &result {
            Ok(_) => "ok",
            Err(RerankError::Expired) => "expired",
            Err(RerankError::NotYours | RerankError::Busy) => "refused",
            Err(RerankError::Failed(_)) => "failed",
        },
    );
    result
}

async fn rerank_inner(
    core: &Core,
    account_id: i64,
    run_id: i64,
    choice: Option<Priority>,
) -> Result<Reranked, RerankError> {
    let now = std::time::Instant::now();
    let kept = match core.deps.rankable.take(run_id, account_id, now) {
        Taken::Ready(kept) => kept,
        Taken::Gone => return Err(RerankError::Expired),
        Taken::NotYours => return Err(RerankError::NotYours),
    };
    // A run writes its history back when it ends, from a snapshot it took
    // when it began. Two turns slipped in between would be written over.
    let Some(_guard) = crate::run::begin_run(&core.deps.running, kept.conversation_id) else {
        // The press answered nothing, so it is not one of the set's taps.
        core.deps.rankable.give_back(run_id);
        return Err(RerankError::Busy);
    };

    let (text, shown) = match choice {
        Some(priority) => {
            let picks = rank_for(&kept.flights, priority).ok_or(RerankError::Expired)?;
            (render(&picks), picks.all())
        }
        None => {
            let ranked = rank(kept.flights.clone()).ok_or(RerankError::Expired)?;
            (render_balanced(&ranked.picks), ranked.picks.all())
        }
    };

    let store = core.deps.store.clone();
    let conversation_id = kept.conversation_id;
    let turns = [LlmMessage::user(said(choice)), LlmMessage::assistant(&text)];
    let said_again = text.clone();
    blocking(move || {
        store.set_flight_priority(account_id, choice)?;
        // Pressing the chip that is already in force draws the ranking
        // already at the foot of the thread. Writing it down again, up to
        // thirty times, would fill the history the model reads next with
        // copies of one answer.
        let last = crate::session::transcript_of(&store, conversation_id)?.pop();
        if last.is_some_and(|turn| turn.role == scout_api::Role::Scout && turn.text == said_again) {
            return Ok(());
        }
        let tap = store.open_run(account_id, conversation_id)?;
        crate::session::append_history(&store, conversation_id, Some(tap), &turns)?;
        store.close_run(tap, "reranked", None, None)
    })
    .await?;
    // After the write: a flight nobody was shown must not become bindable.
    core.deps.shown.remember(conversation_id, shown, now);

    Ok(Reranked { text, chips: Chips { run_id, active: choice }, conversation_id })
}

/// Keeps three made-up flights for a new run in a new thread of
/// `account_id`, and returns the run and the thread. For another crate's
/// tests, which cannot build a flight: its type is private to this one.
#[doc(hidden)]
pub fn keep_sample_for_test(core: &Core, account_id: i64) -> anyhow::Result<(i64, i64)> {
    use crate::tools::duffel::{Flight, Leg, PriceStatus, Source};
    let store = core.store();
    let conversation_id = store.start_conversation(account_id, "direct")?;
    let run_id = store.open_run(account_id, conversation_id)?;
    let flight = |id: &str, price: f64, minutes: u32, stops: u32| Flight {
        offer_id: id.to_string(),
        source: Source::Duffel,
        price_status: PriceStatus::Bookable,
        self_transfer: false,
        airline: format!("Air {id}"),
        price,
        currency: "EUR".to_string(),
        legs: vec![Leg {
            origin: "AMS".into(),
            destination: "HKG".into(),
            departing_at_local: "2027-02-26T10:00:00".into(),
            arriving_at_local: "2027-02-27T09:00:00".into(),
            duration_minutes: Some(minutes),
            duration: Some(format!("{minutes}m")),
            stops,
            flights: vec![format!("XX{id}")],
            connections: Vec::new(),
            itinerary: format!("AMS ✈ HKG via {id}"),
        }],
        total_minutes: Some(minutes),
        total_duration: Some(format!("{minutes}m")),
        checked_bags: Some(1),
        carry_on_bags: Some(1),
        expires_at: None,
    };
    let journey = crate::tools::rankable::Journey {
        origin: "AMS".into(),
        destination: "HKG".into(),
        departure_date: "2027-02-26".into(),
        return_date: None,
        adults: 1,
        cabin_class: "economy".into(),
    };
    core.deps.rankable.add(
        run_id,
        account_id,
        conversation_id,
        Some(journey),
        "EUR",
        vec![flight("cheap", 400.0, 900, 1), flight("nonstop", 520.0, 600, 0), flight("mid", 450.0, 800, 1)],
        std::time::Instant::now(),
    );
    Ok((run_id, conversation_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::{Flight, Leg, PriceStatus, Source};
    use crate::tools::rankable::Journey;
    use scout_api::Role;

    fn flight(id: &str, price: f64, minutes: u32, stops: u32) -> Flight {
        Flight {
            offer_id: id.to_string(),
            source: Source::Duffel,
            price_status: PriceStatus::Bookable,
            self_transfer: false,
            airline: format!("Air {id}"),
            price,
            currency: "EUR".to_string(),
            legs: vec![Leg {
                origin: "AMS".into(),
                destination: "HKG".into(),
                departing_at_local: "2027-02-26T10:00:00".into(),
                arriving_at_local: "2027-02-27T09:00:00".into(),
                duration_minutes: Some(minutes),
                duration: Some(format!("{minutes}m")),
                stops,
                flights: vec![format!("XX{id}")],
                connections: Vec::new(),
                itinerary: format!("AMS ✈ HKG via {id}"),
            }],
            total_minutes: Some(minutes),
            total_duration: Some(format!("{minutes}m")),
            checked_bags: Some(1),
            carry_on_bags: Some(1),
            expires_at: None,
        }
    }

    fn journey() -> Journey {
        Journey {
            origin: "AMS".into(),
            destination: "HKG".into(),
            departure_date: "2027-02-26".into(),
            return_date: None,
            adults: 1,
            cabin_class: "economy".into(),
        }
    }

    /// A core, an account with a thread, and a run in it that found three
    /// flights: a cheap one with a stop, a dear nonstop and one in between.
    fn searched(dir: &tempfile::TempDir) -> (Core, &'static crate::metrics::Metrics, i64, i64, i64) {
        let cfg = crate::config::Config::for_test(dir.path().join("rerank.duckdb").to_str().unwrap());
        let mut core = Core::start(cfg, None).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        core.deps.metrics = metrics;
        let store = core.store();
        let account_id = store.account_for_telegram(4242).unwrap();
        let conversation_id = store.start_conversation(account_id, "direct").unwrap();
        let run_id = store.open_run(account_id, conversation_id).unwrap();
        core.deps.rankable.add(
            run_id,
            account_id,
            conversation_id,
            Some(journey()),
            "EUR",
            vec![flight("cheap", 400.0, 900, 1), flight("nonstop", 520.0, 600, 0), flight("mid", 450.0, 800, 1)],
            std::time::Instant::now(),
        );
        (core, metrics, account_id, conversation_id, run_id)
    }

    fn counted(metrics: &crate::metrics::Metrics, line: &str) -> bool {
        metrics.render().lines().any(|l| l == line)
    }

    #[tokio::test]
    async fn a_tap_reranks_saves_the_priority_and_writes_both_turns() {
        let dir = tempfile::tempdir().unwrap();
        let (core, metrics, account_id, conversation_id, run_id) = searched(&dir);

        let out = rerank(&core, account_id, run_id, Some(Priority::FewerStops)).await.unwrap();

        assert!(out.text.starts_with("Ranked for fewer stops\n\nBest for you\nAir nonstop, EUR 520.00"), "{}", out.text);
        assert_eq!(out.chips, Chips { run_id, active: Some(Priority::FewerStops) });
        let store = core.store();
        assert_eq!(store.flight_priority(account_id).unwrap(), Some(Priority::FewerStops));
        let turns = crate::session::transcript_of(&store, conversation_id).unwrap();
        let said: Vec<(Role, &str)> = turns.iter().map(|t| (t.role, t.text.as_str())).collect();
        assert_eq!(said, vec![(Role::You, "Fewer stops first"), (Role::Scout, out.text.as_str())]);
        let tap = turns[1].run_id.expect("the answer names the run that wrote it");
        assert_ne!(tap, run_id, "a row of its own, not the search's");
        assert!(counted(metrics, "scout_flight_rerank_total{priority=\"fewer_stops\",outcome=\"ok\"} 1"), "{}", metrics.render());
    }

    #[tokio::test]
    async fn the_flights_it_shows_can_be_bound_afterwards() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, conversation_id, run_id) = searched(&dir);
        let now = std::time::Instant::now();
        assert!(core.deps.shown.find(conversation_id, "nonstop", now).is_none());

        rerank(&core, account_id, run_id, Some(Priority::Faster)).await.unwrap();

        for id in ["cheap", "nonstop", "mid"] {
            assert!(core.deps.shown.find(conversation_id, id, std::time::Instant::now()).is_some(), "{id}");
        }
    }

    #[tokio::test]
    async fn balanced_clears_the_priority_and_shows_the_three_ordinary_headings() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, _conversation_id, run_id) = searched(&dir);
        rerank(&core, account_id, run_id, Some(Priority::Cheaper)).await.unwrap();

        let out = rerank(&core, account_id, run_id, None).await.unwrap();

        assert!(out.text.starts_with("Ranked for balance\n\nCheapest\nAir cheap, EUR 400.00"), "{}", out.text);
        assert!(out.text.contains("\n\nFastest\nAir nonstop"), "{}", out.text);
        assert!(!out.text.contains("Best for you"), "{}", out.text);
        assert!(out.text.ends_with("Prices can change; nothing is booked."));
        assert_eq!(out.chips.active, None);
        assert_eq!(core.store().flight_priority(account_id).unwrap(), None);
    }

    #[tokio::test]
    async fn an_expired_set_is_expired_and_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (core, metrics, account_id, conversation_id, run_id) = searched(&dir);

        let err = rerank(&core, account_id, run_id + 50, Some(Priority::Cheaper)).await.unwrap_err();

        assert!(matches!(err, RerankError::Expired));
        assert_eq!(err.to_string(), "Those fares have expired. Ask me again and I'll search afresh.");
        let store = core.store();
        assert_eq!(store.flight_priority(account_id).unwrap(), None);
        assert!(crate::session::transcript_of(&store, conversation_id).unwrap().is_empty());
        assert!(counted(metrics, "scout_flight_rerank_total{priority=\"cheaper\",outcome=\"expired\"} 1"));
    }

    #[tokio::test]
    async fn somebody_elses_run_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (core, metrics, account_id, conversation_id, run_id) = searched(&dir);
        let other = core.store().account_for_telegram(5151).unwrap();

        let err = rerank(&core, other, run_id, Some(Priority::Cheaper)).await.unwrap_err();

        assert!(matches!(err, RerankError::NotYours));
        let store = core.store();
        assert_eq!(store.flight_priority(other).unwrap(), None);
        assert!(crate::session::transcript_of(&store, conversation_id).unwrap().is_empty());
        assert!(counted(metrics, "scout_flight_rerank_total{priority=\"cheaper\",outcome=\"refused\"} 1"));
        // And the owner can still press.
        rerank(&core, account_id, run_id, Some(Priority::Cheaper)).await.unwrap();
    }

    #[tokio::test]
    async fn a_conversation_with_a_run_in_flight_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, conversation_id, run_id) = searched(&dir);
        let running = crate::run::begin_run(&core.deps.running, conversation_id).unwrap();

        let err = rerank(&core, account_id, run_id, Some(Priority::Cheaper)).await.unwrap_err();
        assert!(matches!(err, RerankError::Busy));
        assert_eq!(core.store().flight_priority(account_id).unwrap(), None);

        drop(running);
        rerank(&core, account_id, run_id, Some(Priority::Cheaper)).await.unwrap();
        // And the tap let go of the thread when it was done.
        assert!(crate::run::begin_run(&core.deps.running, conversation_id).is_some());
    }

    #[tokio::test]
    async fn pressing_the_chip_already_in_force_writes_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, conversation_id, run_id) = searched(&dir);

        let first = rerank(&core, account_id, run_id, Some(Priority::FewerStops)).await.unwrap();
        for _ in 0..3 {
            let again = rerank(&core, account_id, run_id, Some(Priority::FewerStops)).await.unwrap();
            assert_eq!(again.text, first.text);
        }
        assert_eq!(crate::session::transcript_of(&core.store(), conversation_id).unwrap().len(), 2);

        // A different chip is a different answer, and is written down.
        rerank(&core, account_id, run_id, Some(Priority::Cheaper)).await.unwrap();
        assert_eq!(crate::session::transcript_of(&core.store(), conversation_id).unwrap().len(), 4);
        // And going back is too: the last thing said was something else.
        rerank(&core, account_id, run_id, Some(Priority::FewerStops)).await.unwrap();
        assert_eq!(crate::session::transcript_of(&core.store(), conversation_id).unwrap().len(), 6);
    }

    #[tokio::test]
    async fn a_press_refused_as_busy_is_not_one_of_the_sets_taps() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, conversation_id, run_id) = searched(&dir);
        let running = crate::run::begin_run(&core.deps.running, conversation_id).unwrap();
        for _ in 0..(crate::tools::rankable::MAX_TAPS + 5) {
            assert!(matches!(rerank(&core, account_id, run_id, None).await, Err(RerankError::Busy)));
        }
        drop(running);
        rerank(&core, account_id, run_id, Some(Priority::Cheaper)).await.unwrap();
    }

    #[tokio::test]
    async fn balanced_from_a_tap_names_the_flights_the_search_named() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, _conversation_id, run_id) = searched(&dir);
        let searched = crate::tools::duffel::rank(vec![
            flight("cheap", 400.0, 900, 1),
            flight("nonstop", 520.0, 600, 0),
            flight("mid", 450.0, 800, 1),
        ])
        .unwrap();

        let out = rerank(&core, account_id, run_id, None).await.unwrap();

        for shown in searched.picks.all() {
            assert!(out.text.contains(&format!("Air {}", shown.offer_id)), "{} is missing from:\n{}", shown.offer_id, out.text);
        }
        assert_eq!(out.conversation_id, _conversation_id);
    }

    #[tokio::test]
    async fn a_tap_does_not_count_against_the_daily_cap() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, _conversation_id, run_id) = searched(&dir);
        let before = core.store().requests_today(account_id).unwrap();

        for choice in [Some(Priority::Cheaper), Some(Priority::BetterHours), None] {
            rerank(&core, account_id, run_id, choice).await.unwrap();
        }

        assert_eq!(core.store().requests_today(account_id).unwrap(), before);
    }

    #[tokio::test]
    async fn a_run_that_searched_one_journey_offers_chips_naming_the_saved_priority() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, _conversation_id, run_id) = searched(&dir);

        assert_eq!(chips_for(&core, account_id, run_id).await, Some(Chips { run_id, active: None }));
        assert_eq!(chips_for(&core, account_id, run_id + 1).await, None, "a run that searched nothing");

        core.store().set_flight_priority(account_id, Some(Priority::Faster)).unwrap();
        assert_eq!(
            chips_for(&core, account_id, run_id).await,
            Some(Chips { run_id, active: Some(Priority::Faster) })
        );
    }

    #[tokio::test]
    async fn a_reload_is_told_which_runs_still_take_a_tap_and_the_account_page_can_clear() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _metrics, account_id, _conversation_id, run_id) = searched(&dir);
        let other = core.store().account_for_telegram(5151).unwrap();

        assert_eq!(live_chips(&core, account_id).await, vec![Chips { run_id, active: None }]);
        assert!(live_chips(&core, other).await.is_empty());

        rerank(&core, account_id, run_id, Some(Priority::BetterHours)).await.unwrap();
        assert_eq!(live_chips(&core, account_id).await, vec![Chips { run_id, active: Some(Priority::BetterHours) }]);
        assert_eq!(saved_priority(&core, account_id).await, Some(Priority::BetterHours));

        clear_priority(&core, account_id).await.unwrap();
        assert_eq!(saved_priority(&core, account_id).await, None);
        assert_eq!(live_chips(&core, account_id).await, vec![Chips { run_id, active: None }]);
    }

    #[test]
    fn chips_go_down_the_wire_with_the_priority_in_its_own_word() {
        let json = serde_json::to_string(&Chips { run_id: 12, active: Some(Priority::FewerStops) }).unwrap();
        assert_eq!(json, r#"{"run_id":12,"active":"fewer_stops"}"#);
        let json = serde_json::to_string(&Chips { run_id: 12, active: None }).unwrap();
        assert_eq!(json, r#"{"run_id":12,"active":null}"#);
    }
}
