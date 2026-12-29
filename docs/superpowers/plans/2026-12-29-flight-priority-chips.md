# Flight Priority Chips Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Four buttons under a flight answer, in Telegram and the web chat, that re-rank the offers already found for one priority, instantly and without a model call, and remember that priority for the account.

**Architecture:** Three new pure modules in `scout-core` (scoring, the text of a re-ranked answer, the offers kept per run) written against the contract below, then one core entry point, `rerank`, that both channels call. `search_flights` feeds the kept set and applies a saved priority. A finished run reports the chips to offer alongside its text.

**Tech stack:** Rust (tokio, rig, DuckDB through `Store`, teloxide, axum), plain JavaScript modules tested with `node --test`.

**Spec:** `docs/superpowers/specs/2026-12-29-flight-priority-chips-design.md`. Where this plan and the spec disagree, the spec wins and the plan is corrected.

**How it is executed:** Tasks 1–3 and 6 each create new files only and depend on nothing but the contract, so they run in parallel, one `muse exec` each. Tasks 4, 5, 7 and 8 edit shared files and are done in order by the session that owns the branch. Task 9 is an independent review.

Build and test with the shared target directory:

```bash
export CARGO_TARGET_DIR=/Users/watchcat/work/rust/scout/target
```

---

## Contract

Every task codes against these names exactly. Nothing here exists yet.

### `crates/scout-core/src/tools/priority.rs`

```rust
use crate::tools::duffel::Flight;

/// What a traveller said matters most. `None` at a call site means balanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Cheaper,
    Faster,
    FewerStops,
    BetterHours,
}

impl Priority {
    pub const ALL: [Priority; 4] =
        [Priority::Cheaper, Priority::Faster, Priority::FewerStops, Priority::BetterHours];
    /// Stored in `accounts.flight_priority` and sent by the web page:
    /// "cheaper", "faster", "fewer_stops", "better_hours".
    pub fn as_str(self) -> &'static str;
    pub fn parse(s: &str) -> Option<Priority>;
    /// On a button: "Cheaper", "Faster", "Fewer stops", "Better hours".
    pub fn label(self) -> &'static str;
    /// In a sentence: "a lower price", "a shorter journey", "fewer stops",
    /// "better hours". Used as "Ranked for {phrase}".
    pub fn phrase(self) -> &'static str;
    /// One letter for Telegram callback data: 'c', 'f', 's', 'h'.
    pub fn code(self) -> char;
    pub fn from_code(c: char) -> Option<Priority>;
}

/// How much heavier the chosen dimension weighs than the other three.
pub const PRIORITY_WEIGHT: f64 = 2.0;
/// Minutes outside the comfortable window at which the hours cost is 1.0.
pub const HOURS_FULL_COST_MINUTES: f64 = 240.0;
pub const BEST_FOR_YOU: usize = 3;

/// The four costs of one flight, each 0.0 at its best.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Costs {
    pub price: f64,
    pub time: f64,
    pub stops: f64,
    pub hours: f64,
}

/// The anchors a set is measured against: its lowest price and shortest
/// stated duration. `None` when the set is empty.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchors {
    pub cheapest: f64,
    pub quickest_minutes: Option<u32>,
}

pub fn anchors(flights: &[Flight]) -> Option<Anchors>;
pub fn costs(flight: &Flight, anchors: Anchors) -> Costs;
/// Lower is better. sqrt of the sum of squared weighted costs.
pub fn score(costs: Costs, priority: Priority) -> f64;
/// Drops every flight that another beats or equals on all four costs and
/// beats on at least one. Order of the survivors is the order given.
pub fn undominated(flights: Vec<Flight>) -> Vec<Flight>;

/// A re-ranked answer. No flight appears twice.
#[derive(Debug, Clone, PartialEq)]
pub struct PriorityPicks {
    pub priority: Priority,
    /// Up to `BEST_FOR_YOU`, best score first.
    pub best: Vec<Flight>,
    /// The lowest price not already in `best`.
    pub cheapest: Option<Flight>,
    /// The shortest stated duration not already in `best` or `cheapest`.
    pub fastest: Option<Flight>,
}

impl PriorityPicks {
    /// Every flight in it, in the order shown.
    pub fn all(&self) -> Vec<Flight>;
}

/// `None` when `flights` is empty. Expects one currency and one row per
/// journey; the caller has already done both.
pub fn rank_for(flights: &[Flight], priority: Priority) -> Option<PriorityPicks>;
```

Cost definitions, from the spec:

- `price = (flight.price − cheapest) / cheapest`; `0.0` when `cheapest` is not positive.
- `time = (minutes − quickest) / quickest`; `1.0` when the flight states no duration; `0.0` when no flight in the set states one.
- `stops = Σ leg.stops / (2 × legs.len())`, capped at `1.0`; `0.0` with no legs.
- `hours` = the largest cost over every leg's departure and arrival. A departure costs nothing from 07:00 to 22:00 inclusive; an arrival costs nothing from 06:00 to 22:00 inclusive. Outside, the cost is the minutes to the nearest edge of the window, measured around the clock, divided by `HOURS_FULL_COST_MINUTES`, capped at `1.0`. The time of day is characters 11..16 of `departing_at_local` / `arriving_at_local` (`2027-02-26T05:15:00` → `05:15`); a value that does not parse costs `0.0`.
- Ties in `score` go to the lower price, then the smaller `offer_id`.

### `crates/scout-core/src/tools/priority_text.rs`

```rust
use crate::tools::priority::PriorityPicks;

/// The whole message a tap is answered with. English.
pub fn render(picks: &PriorityPicks) -> String;
/// One flight: a line of facts, then one itinerary line per leg.
pub fn flight_lines(flight: &crate::tools::duffel::Flight) -> String;
```

Format, exactly:

```
Ranked for fewer stops

Best for you
Air France, from EUR 870.00 (approximate) · 1 stop out, direct back · 29h 5m
AMS 10:25 26.02 ✈ CDG 1h 30m ✈ HKG 07:05 27.02
HKG 12:40 12.03 ✈ AMS 18:55 12.03

Cheapest
China Southern Airlines, EUR 616.67 · 1 stop each way · 36h 50m · no checked bag
…

Fastest
…

Prices can change; nothing is booked.
```

- The price part by `PriceStatus`: `Bookable` → `EUR 616.67`; `Live` → `from EUR 83.36 (live price, not payable here)`; `Approximate` → `from EUR 870.00 (approximate)`; `Unconfirmed` → `from EUR 870.00 (unconfirmed)`.
- The stops part: one leg → `direct`, `1 stop`, `2 stops`; two legs with equal stops → `direct both ways`, `1 stop each way`; two legs that differ → `1 stop out, direct back`; more than two legs → the legs joined with `, ` as `direct` / `N stop(s)`.
- The duration is `flight.total_duration` as given; the part is left out when it is `None`.
- `· no checked bag` only when `checked_bags == Some(0)`. `· separate tickets` only when `self_transfer`.
- Itinerary lines are `leg.itinerary` unchanged.
- A heading with no flight under it is left out. The last line is always present.

### `crates/scout-core/src/tools/rankable.rs`

```rust
use crate::tools::duffel::{Flight, FlightQuery};
use std::time::{Duration, Instant};

pub const KEEP_FOR: Duration = Duration::from_secs(45 * 60);
pub const MAX_ROWS: usize = 200;
/// Taps one kept set answers before it tells the traveller to ask again.
pub const MAX_TAPS: u32 = 30;

/// What a search asked for, reduced to what makes two searches one journey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Journey {
    pub origin: String,
    pub destination: String,
    pub departure_date: String,
    pub return_date: Option<String>,
    pub adults: u32,
    pub cabin_class: String,
}

impl Journey {
    /// `None` for a flexible window (`flex_days` above zero): no chips there.
    pub fn of(query: &FlightQuery) -> Option<Journey>;
    /// Same dates, party and cabin, and each end the same place: equal
    /// codes, or one covering the other by `crate::metro::covers`.
    pub fn same_as(&self, other: &Journey) -> bool;
}

#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub account_id: i64,
    pub conversation_id: i64,
    pub currency: String,
    pub flights: Vec<Flight>,
}

#[derive(Debug, PartialEq)]
pub enum Taken {
    Ready(Kept),
    /// Never kept, expired, emptied by a restart, or out of taps.
    Gone,
    /// Kept for somebody else's run.
    NotYours,
}

#[derive(Default)]
pub struct RankableRuns { /* DashMap<i64, Entry> */ }

impl RankableRuns {
    /// Adds one search's ranked-ready rows to its run. `flights` are in one
    /// currency. A second search for the same journey pools with the first;
    /// a search for a different journey, or `journey == None`, spoils the
    /// run: it will offer no chips and `take` answers `Gone`.
    pub fn add(&self, run_id: i64, account_id: i64, conversation_id: i64,
               journey: Option<Journey>, currency: &str, flights: Vec<Flight>, now: Instant);
    /// Whether this run can be re-ranked right now.
    pub fn offers_chips(&self, run_id: i64, now: Instant) -> bool;
    /// The kept set, for the account that owns it. Counts one tap.
    pub fn take(&self, run_id: i64, account_id: i64, now: Instant) -> Taken;
    pub fn evict_expired(&self, now: Instant);
}
```

Pooling in `add`: append, keep one row per journey with
`crate::tools::duffel::firmest_copies`, drop a row in another currency than
the first search's, then `priority::undominated`, then cap at `MAX_ROWS`
keeping the lowest prices. A spoiled run stays spoiled.

### Core entry point, `crates/scout-core/src/rerank.rs`

```rust
use crate::tools::priority::Priority;

/// The chips to draw under an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Chips {
    pub run_id: i64,
    /// The priority now in force for this account, if any.
    pub active: Option<Priority>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Reranked {
    pub text: String,
    pub chips: Chips,
}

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

/// `choice` is `None` for the Balanced chip.
pub async fn rerank(core: &crate::core::Core, account_id: i64, run_id: i64,
                    choice: Option<Priority>) -> Result<Reranked, RerankError>;
```

### Changed types

```rust
// crates/scout-core/src/run.rs
pub enum RunOutcome {
    Answered { reply: String, chips: Option<crate::rerank::Chips> },
    Busy,
    Overloaded,
}

// crates/scout-core/src/tools/duffel.rs
pub struct Picks {
    pub cheapest: Vec<Flight>,
    pub fastest: Vec<Flight>,
    pub balanced: Vec<Flight>,
    /// Filled only when the traveller has a saved priority; `balanced` is
    /// then empty and `cheapest` and `fastest` hold one flight each.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub best_for_you: Vec<Flight>,
}
// Picks::all() returns best_for_you first, then the other three.

// crates/scout-core/src/store.rs
impl Store {
    pub fn flight_priority(&self, account_id: i64) -> Result<Option<Priority>>;
    pub fn set_flight_priority(&self, account_id: i64, priority: Option<Priority>) -> Result<()>;
}
```

### On the wire

- Telegram callback data: `pr:<run_id>:<code>` with code `c`, `f`, `s`, `h`, or `b` for Balanced.
- Web: `POST /chat/runs/{id}/rerank` with JSON `{"priority":"fewer_stops"}` or `{"priority":null}`. `200` with `{"text": "...", "chips": {"run_id": 12, "active": "fewer_stops"}}`; `410` with `{"message": "..."}` for `Expired`; `403` for `NotYours`; `409` for `Busy`.
- The stream's end frame: `{"status":"ok","answer":"...","chips":{"run_id":12,"active":null}}`; `chips` is absent when there are none.
- `scout_api::Turn` gains `chips: Option<Chips>`-shaped JSON under the same name, present only on a Scout turn whose run can still be re-ranked.

---

## Task 1: Scoring (`tools/priority.rs`)

**Files:**
- Create: `crates/scout-core/src/tools/priority.rs`
- Modify: `crates/scout-core/src/tools/mod.rs` (add `pub mod priority;`)

New file, written by Muse from this task and the contract. The tests come first and must fail before the functions are filled in.

- [ ] **Step 1: Write the tests.** In a `tests` module, with a local helper `fn flight(id, price, minutes: Option<u32>, legs: &[(stops, departs, arrives)]) -> Flight` that fills every other field with a fixed value. Tests, by name:
  - `a_priority_round_trips_through_its_string_and_its_code` — all four, plus `parse("balanced") == None` and `from_code('b') == None`.
  - `price_and_time_are_measured_from_the_best_and_are_not_capped` — cheapest 100: a fare of 100 costs 0.0, 150 costs 0.5, 500 costs 4.0; quickest 600 minutes: 900 costs 0.5.
  - `a_flight_with_no_duration_costs_one_on_time_and_none_stating_one_costs_nothing`.
  - `stops_count_both_directions` — direct both ways 0.0; 1+0 is 0.25; 1+1 is 0.5; 2+2 is 1.0; 3+3 is still 1.0.
  - `hours_cost_nothing_inside_the_window_and_one_four_hours_out` — departures at 07:00 and 22:00 cost 0.0, at 06:00 cost 0.25, at 05:00 cost 0.5, at 03:00 cost 1.0, at 23:00 cost 0.25, at 02:00 cost 1.0; arrivals at 06:00 and 22:00 cost 0.0, at 23:30 cost 0.375, at 05:00 cost 0.25.
  - `hours_take_the_worst_moment_of_any_leg_and_skip_what_does_not_parse` — a return whose way back leaves at 05:00 costs 0.5; `departing_at_local: ""` costs 0.0.
  - `the_chosen_dimension_weighs_twice_as_much` — `Costs { price: 0.0, time: 0.0, stops: 0.5, hours: 0.0 }` scores 1.0 under `FewerStops` and 0.5 under `Cheaper`.
  - `under_fewer_stops_a_nonstop_beats_a_one_stop_at_the_same_price`.
  - `under_cheaper_a_nonstop_at_double_the_price_does_not_beat_the_cheapest`.
  - `the_measured_hong_kong_search_ranks_as_the_spec_says` — the four rows of the spec's table (616.67 / 2210 min / 1+1; 814.30 / 1865 / 1+1; 1272.96 / 1565 / 0+0; 870.00 / 1745 / 1+0), all with in-window times; under `FewerStops`, `best` is the 870 row, then the 1272.96 row, then the 814.30 row.
  - `dominance_needs_all_four` — dearer and slower but with fewer stops survives; worse on all four is dropped; two identical rows both survive.
  - `no_flight_is_shown_twice_and_the_anchors_skip_what_best_already_holds`.
  - `ties_go_to_the_lower_price_and_then_the_smaller_id`.
  - `an_empty_set_ranks_to_nothing`.
- [ ] **Step 2: Run them and see them fail.** `cargo test -p scout-core --lib tools::priority` — expected: does not compile or fails, because the functions are `todo!()`.
- [ ] **Step 3: Implement** every item in the contract. No `unwrap` outside tests; float comparisons with `total_cmp`.
- [ ] **Step 4: Run them and see them pass.** Same command; expected: all pass. Then `cargo clippy -p scout-core --all-targets -- -D warnings`.
- [ ] **Step 5: Commit.** `feat(flights): score a flight for one priority`

## Task 2: The text of a re-ranked answer (`tools/priority_text.rs`)

**Files:**
- Create: `crates/scout-core/src/tools/priority_text.rs`
- Modify: `crates/scout-core/src/tools/mod.rs` (add `pub mod priority_text;`)

New file, by Muse. It builds `PriorityPicks` values by hand in its tests, so it does not wait for Task 1's functions, only its types.

- [ ] **Step 1: Write the tests**, each comparing the whole string:
  - `a_return_with_all_three_headings` — the example in the contract, complete.
  - `a_one_way_says_direct_or_counts_its_stops`.
  - `each_price_status_has_its_own_words` — four flights, one per status.
  - `a_fare_with_no_checked_bag_and_one_on_separate_tickets_say_so` — and a flight with `checked_bags: None` says nothing about bags.
  - `a_missing_duration_leaves_its_part_out` — no stray ` · ` separators.
  - `a_heading_with_nothing_under_it_is_left_out` — `cheapest: None`, `fastest: None`.
  - `the_first_line_names_the_priority` — all four phrases.
- [ ] **Step 2: Run and see them fail.** `cargo test -p scout-core --lib tools::priority_text`
- [ ] **Step 3: Implement** `render` and `flight_lines`.
- [ ] **Step 4: Run and see them pass**, then clippy as in Task 1.
- [ ] **Step 5: Commit.** `feat(flights): the words of a re-ranked answer`

## Task 3: The offers kept per run (`tools/rankable.rs`)

**Files:**
- Create: `crates/scout-core/src/tools/rankable.rs`
- Modify: `crates/scout-core/src/tools/mod.rs` (add `pub mod rankable;`)

New file, by Muse. Uses `crate::metro::covers`, `duffel::firmest_copies` and `priority::undominated`.

- [ ] **Step 1: Write the tests:**
  - `a_flexible_window_is_no_journey` — `Journey::of` with `flex_days: Some(1)` is `None`; with `None` or `Some(0)` it is `Some`. Missing `adults` reads as 1, missing `cabin_class` as `"economy"`.
  - `milan_and_malpensa_are_one_journey_and_rome_is_another` — `same_as` both ways round for `MIL`/`MXP`; false for `MXP`/`LIN`, for another date, another party and another cabin.
  - `one_search_offers_chips_and_hands_its_flights_to_its_owner`.
  - `two_searches_for_one_journey_pool_and_keep_one_row_per_journey`.
  - `a_second_journey_spoils_the_run_and_it_stays_spoiled` — a third `add` for the first journey does not bring it back.
  - `a_search_with_no_journey_spoils_the_run`.
  - `somebody_else_is_told_it_is_not_theirs`.
  - `after_45_minutes_it_is_gone` — and `offers_chips` is false one second past `KEEP_FOR`.
  - `the_thirty_first_tap_is_gone`.
  - `a_dominated_row_is_not_kept_and_no_more_than_200_are`.
  - `an_empty_search_keeps_nothing_and_offers_no_chips`.
  - `evicting_drops_only_what_has_expired`.
- [ ] **Step 2: Run and see them fail.** `cargo test -p scout-core --lib tools::rankable`
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run and see them pass**, then clippy.
- [ ] **Step 5: Commit.** `feat(flights): the offers of a run, kept for re-ranking`

## Task 4: The saved priority, and the search that honours it

**Files:**
- Modify: `crates/scout-core/src/store.rs` — schema, migration, getter, setter, tests
- Modify: `crates/scout-core/src/agent.rs` — `AgentDeps.rankable: Arc<RankableRuns>`
- Modify: `crates/scout-core/src/core.rs` — build it, and evict in the maintenance pass beside `shown`
- Modify: `crates/scout-core/src/tools/duffel.rs` — `Picks.best_for_you`, `FlightSearchTool { rankable, run_id }`, feeding the set, applying the priority
- Modify: `crates/scout-core/src/flights.rs` — pass `rankable` and `observer.run_id`; guidance for `best_for_you`
- Modify: every other `FlightSearchTool { … }` and `Picks { … }` literal the compiler names

- [ ] **Step 1: A failing store test.** `the_flight_priority_is_absent_until_set_and_clears_again`: a new account reads `None`; after `set_flight_priority(id, Some(Priority::FewerStops))` it reads that; after `None` it reads `None`; a stored string nobody recognises reads `None`.
- [ ] **Step 2: The column.** Add `flight_priority TEXT` to the `accounts` table in the current schema, and `ALTER TABLE accounts ADD COLUMN IF NOT EXISTS flight_priority TEXT;` as the next migration, following how `handle` was added at `store.rs:1888`. Raise the schema number the bot logs at startup by one.
- [ ] **Step 3: The getter and setter**, beside `set_debug`. Run the test; it passes.
- [ ] **Step 4: A failing ranking test** in `duffel.rs`: `with_a_saved_priority_the_picks_lead_with_best_for_you` — the four Hong Kong rows; with `Some(Priority::FewerStops)` the output has `best_for_you` of three led by the 870 row, one `cheapest`, one `fastest`, an empty `balanced`, and a note containing `ranked for fewer stops`. With `None` the output equals today's `rank` exactly.
- [ ] **Step 5: `rank_with(flights, priority: Option<Priority>)`.** `rank` becomes `rank_with(flights, None)`. With a priority, after `dedupe_itineraries` the picks come from `priority::rank_for(&rows, p)`: `best_for_you = picks.best`, `cheapest = [picks.cheapest]`, `fastest = [picks.fastest]`, `balanced = []`. Add the note: `the picks under best_for_you are ranked for {phrase}, the traveller's saved priority — present that group first under the heading "Best for you" and say what it was ranked for`. Every other note is produced as today.
- [ ] **Step 6: Feed the kept set.** In `FlightSearchTool::call`, after the flights are merged and before `rank_with`: compute the dominant currency, keep the rows in it, and call `self.rankable.add(self.run_id, self.account_id, self.conversation_id, Journey::of(&args), &currency, rows, now)`. An empty or failed search adds nothing. Read the saved priority with one blocking store call and pass it to `rank_with`; a failed read is logged and treated as `None`.
- [ ] **Step 7: Tests for the tool.** `a_search_keeps_its_offers_for_its_run`, `a_flexible_search_spoils_the_run`, `a_saved_priority_reaches_the_ranking`, each against the wiremock servers the file already uses.
- [ ] **Step 8: Guidance.** In `flights.rs`, where the guidance for the three headings lives (not in `FLIGHT_PREAMBLE`; a test forbids presentation rules there): when `picks.best_for_you` is present, lead with it under "Best for you", then one Cheapest and one Fastest, and say in one line what it was ranked for. Add a test beside the existing guidance tests.
- [ ] **Step 9: Whole suite and clippy.** `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`.
- [ ] **Step 10: Commit.** `feat(flights): a saved priority, and a search that ranks for it`

## Task 5: `rerank`, and a run that reports its chips

**Files:**
- Create: `crates/scout-core/src/rerank.rs`
- Modify: `crates/scout-core/src/lib.rs` (`pub mod rerank;`)
- Modify: `crates/scout-core/src/run.rs` — `RunOutcome::Answered { reply, chips }`
- Modify: `crates/scout-core/src/metrics.rs` — `scout_flight_rerank_total{priority,outcome}`
- Modify: `crates/scout-core/src/session.rs` and `store.rs` — only if Step 2 says the daily cap needs it
- Modify: `crates/scout-telegram/src/bot.rs`, `crates/scout-web/src/routes/chat.rs` — the new shape only, no chips drawn yet

- [ ] **Step 1: The outcome's shape.** Change the variant. In `run_agent`, just before returning: `chips = core.deps.rankable.offers_chips(run_id, now).then(|| Chips { run_id, active })`, where `active` is the account's saved priority. Fix the four places that bind it (`bot.rs` twice, `end_frame`, the tests in `run.rs`) and the test in `bot.rs` that counts the pattern `RunOutcome::Answered(reply)`. Whole suite green before going on.
- [ ] **Step 2: Read how the daily cap counts.** Open `session::over_daily_cap` and the store query behind it. If it counts user rows in `messages`, a tap's appended turn would spend one of a member's 20 requests. In that case exclude turns whose run closed with outcome `reranked`, and add `a_tap_does_not_count_against_the_daily_cap` beside `the_daily_cap_counts_messages_and_only_todays`. If it counts runs or requests logged elsewhere, write down here which, and add the same test against that.
- [ ] **Step 3: Failing tests for `rerank`**, against a temporary store and a `Core` built the way the existing core tests build one:
  - `a_tap_reranks_saves_the_priority_and_writes_both_turns` — the text starts `Ranked for fewer stops`; `flight_priority` is saved; the transcript ends with a You turn `Fewer stops first` and a Scout turn holding the text; the run row's outcome is `reranked`.
  - `the_flights_it_shows_can_be_bound_afterwards` — every id in the picks is found by `ShownFlights::find`.
  - `balanced_clears_the_priority_and_shows_the_three_ordinary_headings` — the text starts `Ranked for balance` and is built from `duffel::rank`'s picks through the same `flight_lines`.
  - `an_expired_set_is_expired_and_changes_nothing` — no turn written, no priority saved.
  - `somebody_elses_run_is_refused`.
  - `a_conversation_with_a_run_in_flight_is_busy` — hold `begin_run`'s guard, tap, expect `Busy`.
  - `each_outcome_is_counted`.
- [ ] **Step 4: Implement**, in this order inside `rerank`: `rankable.take` (map `Gone` → `Expired`, `NotYours` → `NotYours`); claim the conversation with `run::begin_run` or return `Busy`; `set_flight_priority`; rank (`priority::rank_for`, or `duffel::rank` for Balanced) and render; `shown.remember` the picks; `open_run`, `session::append_history` with `LlmMessage::user("{label} first")` and `LlmMessage::assistant(text)`, `close_run(run_id, "reranked", None, None)`; count; return the text with `Chips { run_id, active: choice }`. The `run_id` in the chips is the search's, not the new row's: the kept set stays under the run that found it.
- [ ] **Step 5: Run and see them pass**, whole suite, clippy.
- [ ] **Step 6: Commit.** `feat(flights): a tap re-ranks what a search found`

## Task 6: The buttons themselves, for Telegram (`chips.rs`)

**Files:**
- Create: `crates/scout-telegram/src/chips.rs`
- Modify: `crates/scout-telegram/src/main.rs` or `lib.rs` (`mod chips;`)

New file, by Muse, pure functions only.

```rust
use scout_core::rerank::Chips;
use scout_core::tools::priority::Priority;
use teloxide::types::InlineKeyboardMarkup;

/// What a press asks for. `choice` is `None` for Balanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Press { pub run_id: i64, pub choice: Option<Priority> }

pub fn callback_data(press: Press) -> String;          // "pr:12:s", "pr:12:b"
pub fn parse_callback(data: &str) -> Option<Press>;
/// Two buttons a row: Cheaper, Faster / Fewer stops, Better hours, and a
/// third row with Balanced only when a priority is active. The active one
/// reads "✓ Fewer stops".
pub fn markup(chips: Chips) -> InlineKeyboardMarkup;
```

- [ ] **Step 1: Tests:** `a_press_round_trips`, `data_for_the_largest_run_id_fits_in_64_bytes` (`i64::MAX`), `another_family_and_nonsense_are_not_a_press` (`arr:add:3`, `pr:x:s`, `pr:12:z`, `pr:12`), `with_no_priority_there_are_four_buttons_and_no_balanced`, `the_active_priority_is_ticked_and_balanced_appears`.
- [ ] **Step 2: Run and see them fail.** `cargo test -p scout-telegram chips`
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run and see them pass**, then clippy.
- [ ] **Step 5: Commit.** `feat(telegram): the priority buttons and what a press says`

## Task 7: Telegram wiring

**Files:**
- Modify: `crates/scout-telegram/src/bot.rs`

- [ ] **Step 1: Draw them.** In both handlers that bind `Answered { reply, chips }`, build the keyboard passed to `deliver`: the chips' rows from `chips::markup`, with the existing open-trip button appended as a last row when there is one. A test in `bot.rs`, in the style of the source-reading tests already there, pins that both handlers do it.
- [ ] **Step 2: Hear a press.** In `handle_callback`, try `chips::parse_callback` before `arrivals::parse_callback`. Membership and the account are resolved exactly as for Add and Ignore. Call `scout_core::rerank::rerank`.
- [ ] **Step 3: Answer it.**
  - `Ok`: close the spinner with no text. If the pressed message's text starts with `Ranked for`, edit that message's text and keyboard; otherwise send the text as a new message with the keyboard. Long text goes through `split_message` like any answer, with the keyboard on the last part.
  - `Expired`, `NotYours`, `Busy`: answer the callback with the error's sentence as an alert and change nothing in the chat.
  - `Failed`: log it and answer `Sorry, something went wrong. Try again in a minute.`
- [ ] **Step 4: Tests** for the pure parts pulled out of the handler: `a_press_on_a_reranked_message_edits_it_and_one_on_an_answer_sends_a_new_one` (a function taking the message text and returning which), and the wording of each refusal.
- [ ] **Step 5: Whole suite, clippy, commit.** `feat(telegram): priority buttons under a flight answer`

## Task 8: Web

**Files:**
- Modify: `crates/scout-web/src/routes/chat.rs` — the route, the end frame
- Modify: `crates/scout-api/src/lib.rs` — `Turn.chips`
- Modify: `crates/scout-core/src/session.rs` — `transcript` marks the live runs
- Modify: `crates/scout-web/src/chat.js`, `crates/scout-web/src/chat.test.mjs`
- Modify: `crates/scout-web/src/chat.html` or its stylesheet — the chip row
- Modify: `crates/scout-web/src/routes/account.rs` and its template — the saved priority

- [ ] **Step 1: The end frame.** `End::Ok { answer, chips }` with `#[serde(skip_serializing_if = "Option::is_none")]`. Extend the existing `end_frame` tests: with chips the JSON carries them, without it does not mention them.
- [ ] **Step 2: The route.** `POST /chat/runs/{id}/rerank`, guarded like `/chat/mirror`: `admitted_account`, then `csrf_header_ok`. Status codes as in the contract. After a success, call `queue_thread` so a mirrored phone sees the two turns. Route tests: no form token → 400; another account's run → 403; an unknown run → 410; a kept run → 200 with the text.
- [ ] **Step 3: History.** `transcript` sets `chips` on a Scout turn when `rankable.offers_chips(run_id, now)`, with `active` from the account. One test in `session.rs`.
- [ ] **Step 4: The chip model, tested without a DOM.** In `chat.js`, exported and pure:
  ```js
  // [{ priority: 'cheaper', label: 'Cheaper', active: false }, …], with a
  // last { priority: null, label: 'Balanced' } only when one is active.
  export function chipRow(chips)
  // What the page does with the answer to a tap.
  export function afterRerank(status, body)  // → { text, chips } | { notice }
  ```
  Tests in `chat.test.mjs`: four chips and no Balanced with nothing active; the active one flagged and Balanced present; `null` chips draw nothing; `afterRerank` for 200, 410, 403, 409 and a network failure.
- [ ] **Step 5: Draw and press.** Under a Scout bubble with chips, a row of buttons before the Trace button. A press posts to the route with the form token the page already sends on `/chat/messages`. On success the first press appends a Scout bubble holding the text and the chips; a press on that bubble replaces its text and chips in place. On a refusal the sentence is shown as the page shows other notices, and the chips on that bubble are removed for 410.
- [ ] **Step 6: The account page.** One line: `Flights are ranked for fewer stops first.` with a `Clear` button posting to `POST /account/flight-priority/clear`; nothing is shown when none is saved. A route test for the clear.
- [ ] **Step 7:** `node --test crates/scout-web/src/*.test.mjs`, whole Rust suite, clippy.
- [ ] **Step 8: Commit.** `feat(web): priority chips under a flight answer`

## Task 9: Measure, document, review

**Files:**
- Modify: `crates/scout-core/src/tools/duffel.rs` — the ignored `live_funnel_of_one_search`
- Modify: `README.md`, `docs/how-flight-search-works.md`, the spec

- [ ] **Step 1: Extend the live test** to print, after `one row per journey`, the count surviving `priority::undominated` and, for each of the four priorities, the picks through `priority_text::render`.
- [ ] **Step 2: Run it once, with the owner's say-so**, on AMS-HKG and on one short route: `FUNNEL=AMS-HKG cargo test -p scout-core --lib live_funnel -- --ignored --nocapture`. It makes one Duffel and one Ignav request per route. Read the four answers. If a priority's first pick is one a traveller would not accept, change `PRIORITY_WEIGHT` or the scale, add the case as a test, and run again.
- [ ] **Step 3: Record what was measured** in the spec under a new heading "Changed while it was built", and correct anything in the spec the build proved wrong.
- [ ] **Step 4: README and the flight-search doc:** what the chips do, that a tap costs no request, the saved priority and where to clear it, the test count.
- [ ] **Step 5: Independent review** of the whole branch against the spec by a reviewer that has not seen this plan's reasoning: give it the diff and the spec. Fix what it finds, with a test for each fix.
- [ ] **Step 6: Commit.** `docs: priority chips`, and one `fix:` commit for the review if there is anything to fix.

---

## What this plan does not decide

- Whether to deploy. Nothing here pushes, merges or deploys; each is asked for separately.
- The final value of `PRIORITY_WEIGHT`. Task 9 settles it from a real search.
