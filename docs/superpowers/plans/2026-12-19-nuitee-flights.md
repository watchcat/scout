# Nuitee Flights Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Nuitee (LiteAPI) answers flight searches beside Duffel and Ignav, labelled `live`, with the airline's own link on request, and can confirm a fare watch.

**Architecture:** One new file, `tools/nuitee.rs`, holds the client, the parser and its errors and touches nothing else. `Source` and `PriceStatus` each gain a variant. `merged_search` takes a `Providers` set in place of two arguments, so its three callers gain the provider together. `flight_booking_links` picks the provider by the shown row's source.

**Tech Stack:** Rust, reqwest, serde, tokio, rig tools, wiremock. Spec: `docs/superpowers/specs/2026-12-19-nuitee-flights-design.md`.

---

## How this plan is executed

Task 1 is done by one worker in the shared files, first, so that Task 2 compiles against it. Task 2 creates one new file and is given to `muse exec`. Task 3 is the wiring, by the first worker again. Task 4 is review and a sandbox check.

All paths are under `crates/scout-core/src/` unless they start with `docs/`, `scripts/` or a file at the root.

House rules an implementer will not guess:

- No model supplies or formats a price or a time. Every value comes out of the provider's JSON through Rust.
- A provider's times are local to the airport and carry no offset. They are never subtracted across airports; a duration is the provider's own number.
- A request goes out through `crate::retry::SendWithRetry::send_with_retry("nuitee")`, as Ignav's do.
- The key is never logged, never put in an error and never in a test's expectation of a message.
- A provider's body in an error is cut to 300 characters.
- Comments say why, in plain sentences. No `TODO`.
- Tests live in `#[cfg(test)] mod tests` at the foot of the file they test, use `wiremock`, and reach no network.

## The contract

### `tools/duffel.rs` (Task 1)

```rust
pub enum Source { Duffel, Ignav, Nuitee }

pub enum PriceStatus {
    Bookable,
    /// Nuitee: a live price in its own system, payable only through its own
    /// checkout, which Scout does not have. The airline's site may ask more.
    Live,
    Approximate,
    Unconfirmed,
}

impl PriceStatus {
    pub fn is_bookable(self) -> bool;      // Bookable only, as before
    /// Which copy of one journey is kept: 3, 2, 1, 0 in the order above.
    pub(crate) fn standing(self) -> u8;
}

/// Every flight provider an install has. Any may be absent.
#[derive(Clone, Copy, Default)]
pub struct Providers<'a> {
    pub duffel: Option<&'a DuffelClient>,
    pub ignav: Option<&'a crate::tools::ignav::IgnavClient>,
    pub nuitee: Option<&'a crate::tools::nuitee::NuiteeClient>,
}

impl Providers<'_> {
    pub fn any(&self) -> bool;
    /// `"duffel+ignav+nuitee"`, the configured ones in that order.
    pub fn names(&self) -> String;
}

pub async fn merged_search(providers: Providers<'_>, day: &FlightQuery) -> Result<Vec<Flight>, DuffelError>;
```

### `tools/nuitee.rs` (Task 2)

```rust
pub const NUITEE_API_BASE: &str = "https://api.liteapi.travel/v3.0";

#[derive(Debug, thiserror::Error)]
pub enum NuiteeError {
    #[error("nuitee request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("nuitee api error (status {status}): {body}")]
    Api { status: u16, body: String },
    #[error("nuitee returned an unexpected response: {detail}")]
    Decode { detail: String },
    #[error("{0}")]
    Refused(String),
}

#[derive(Clone)]
pub struct NuiteeClient { /* http, api_key, base_url, country: Option<String>, currency: String */ }

impl NuiteeClient {
    /// Euros and no country until told otherwise.
    pub fn new(http: reqwest::Client, api_key: String, base_url: String) -> Self;
    /// Two letters, uppercased; anything else leaves it as it was.
    pub fn with_market(self, country: &str) -> Self;
    /// Three ASCII letters, uppercased; anything else leaves it as it was.
    pub fn with_currency(self, currency: &str) -> Self;
    pub fn currency(&self) -> &str;
    /// A key that starts `sand_`: its flights are invented.
    pub fn is_sandbox(&self) -> bool;
    pub async fn search(&self, query: &FlightQuery) -> Result<Vec<Flight>, NuiteeError>;
    pub async fn booking_links(&self, flight: &Flight, adults: u32) -> Result<Vec<AirlineLink>, NuiteeError>;
}

/// One address on an airline's own site, and the price it states there.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AirlineLink {
    pub url: String,
    pub seller: String,
    pub fare_name: Option<String>,
    pub price: f64,
    pub currency: String,
}

/// Public for the tests of the callers.
pub fn parse_rates(body: &str, asked_currency: &str) -> Result<Vec<Flight>, NuiteeError>;
```

---

### Task 1: The label and the set of providers

**Files:** modify `tools/duffel.rs`, `tools/mod.rs`, and every file the compiler names; create `tools/nuitee.rs` as a stub.

- [ ] **Step 1: A stub so the type exists.** `tools/nuitee.rs` with `NuiteeError`, `NuiteeClient` (fields and `new` only) and a `search` that returns `Ok(vec![])`; `pub mod nuitee;` in `tools/mod.rs`. Task 2 replaces the file whole.

- [ ] **Step 2: Failing tests** in `tools/duffel.rs`:

```rust
#[test]
fn a_live_price_is_not_a_bookable_one() {
    assert!(!PriceStatus::Live.is_bookable());
    assert!(PriceStatus::Bookable.standing() > PriceStatus::Live.standing());
    assert!(PriceStatus::Live.standing() > PriceStatus::Approximate.standing());
    assert!(PriceStatus::Approximate.standing() > PriceStatus::Unconfirmed.standing());
}

#[test]
fn of_two_copies_of_a_journey_the_one_of_higher_standing_is_kept() {
    // The same flights from Ignav at 90 and from Nuitee at 100: the live
    // one stays, at 100, and a note names the cheaper quote.
    let cheap = approximate("i", 90.0);
    let mut live = flight("n", 100.0, "EUR", Some(300));
    live.source = Source::Nuitee;
    live.price_status = PriceStatus::Live;
    live.legs = cheap.legs.clone();
    let ranked = rank(vec![cheap, live]).unwrap();
    let all = ranked.picks.all();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].source, Source::Nuitee);
    assert!(ranked.notes.iter().any(|n| n.contains("90.00")), "{:?}", ranked.notes);
}

#[test]
fn a_live_fare_under_a_bookable_one_is_called_out_as_an_approximate_one_is() {
    // Different flights: Nuitee at 80, Duffel at 120. The note that warns
    // of an approximate fare undercutting a payable one fires for live too.
    let mut live = flight("n", 80.0, "EUR", Some(300));
    live.source = Source::Nuitee;
    live.price_status = PriceStatus::Live;
    let ranked = rank(vec![live, flight("d", 120.0, "EUR", Some(310))]).unwrap();
    assert!(ranked.notes.iter().any(|n| n.contains("Nuitee")), "{:?}", ranked.notes);
}
```

Run `cargo test -p scout-core --lib tools::duffel` and see them fail to compile.

- [ ] **Step 3: The variants and the rule.** Add them as in the contract. `dedupe_itineraries` keeps the copy of higher `standing()`, the cheaper of two equal ones; its note is written when the kept copy outranks the dropped one and names both statuses by word (`bookable`, `live`, `approximate`, `unconfirmed`). `provider(Source::Nuitee)` is `"Nuitee"`. Visit every `match` and every `== PriceStatus::Approximate` the compiler or `grep -n "PriceStatus::\|Source::"` finds across the crate and `scout-web`: wherever a rule asks "can this be paid now", `Live` goes with `Approximate`; wherever a row's status is said to the model, `Live` is said as `live`.

- [ ] **Step 4: `Providers`.** Add the struct; `merged_search` and `merged_search_noting` take it and ask all three with `futures::future::join3`. An empty answer from Nuitee is `Ok(vec![])` and is not a failure. Change the three callers (`FlightSearchTool`, trip finalisation, `fare_watch_pass::MergedExact`) to build a `Providers` with `nuitee: None` for now.

- [ ] **Step 5:** `cargo test -p scout-core --lib` passes; `cargo clippy --workspace --all-targets` is clean. Commit: `feat(flights): a live price, and a set of providers in place of two`.

### Task 2: The client (`muse exec`)

**Files:** replace `tools/nuitee.rs`. Fixtures, already cut from the sandbox and to be read, not changed: `tools/nuitee_fixtures/return_direct.json`, `one_way_connection.json`, `no_included_bags.json`, `empty.json`, `error_400.json`, `error_401.json`, `booking_links.json`.

**The request.** `POST {base}/flights/rates`, headers `X-API-Key` and `Accept: application/json`, body:

```json
{"legs":[{"origin":"AMS","destination":"LIS","date":"2027-03-10","direction":"OUTBOUND"},
         {"origin":"LIS","destination":"AMS","date":"2027-03-17","direction":"INBOUND"}],
 "adults":1,"currency":"EUR","country":"NL","cabinClass":"ECONOMY",
 "filters":{"showCheapestOfferOnly":true,"maxStops":1}}
```

`country`, `cabinClass` and `maxStops` are left out when not set; `maxStops` is `max_connections` capped at 2; `cabinClass` is `cabin_class` uppercased (`economy`, `premium_economy`, `business`, `first`); `adults` is 1 when not given; the second leg only when `return_date` is set. `query.validate()` is called first and its error becomes `Refused`, with no request made.

**The answer.** Read at most 8 MB; more is `Decode`. A status that is not success is `Api`. `parse_rates` reads `data[0].journeys[]` and, for each, builds a `Flight` as the spec's table says:

- the offer is `cheapestOffer`, or `offers[0]` when that is absent;
- `price` is `pricing.display.total`, `currency` is `pricing.display.currency`; a journey in a currency other than `asked_currency` is dropped;
- segments are split by `direction` into at most two `Leg`s, OUTBOUND first. A leg's `origin` is its first segment's `originCode`, `destination` its last's `destinationCode`, `departing_at_local` and `arriving_at_local` the first `departureTime` and last `arrivalTime`, `stops` the segments less one, `flights` each `carrier.marketingCode` joined to `flight.marketingNumber` (`"HV5955"`);
- a leg's `duration_minutes` is the matching `legDurations[].duration.minutes` by direction, and `duration` is `crate::tools::duffel::human_duration` of it;
- a `Connection` for each pair of consecutive segments in a leg: `airport` the first's `destinationCode`, `departs_from` the second's `originCode` when it differs, the two times, `layover_minutes` from `crate::tools::duffel::minutes_between` of those two (they are local to one airport, or to one city), `changes_airport`;
- `itinerary` is built as Ignav's legs build theirs, with `crate::tools::duffel::stamped`; read `tools/ignav.rs` for the exact call and copy its shape;
- `total_minutes` is `totalDuration.minutes`, `total_duration` its `human_duration`;
- `checked_bags` and `carry_on_bags`: the sum of `pieces` of `bagType` `checked` and `cabin` in `baggage.included` for passenger types `ADT` and `ALL`; where there is no such entry, `Some(0)` if the matching `has…Bag` is `false` and `None` otherwise; a `pieces` of null counts as one;
- `self_transfer` is true when any connection changes airport;
- `expires_at` is `expiration`; `airline` is the first segment's `carrier.marketingName`, or its code when the name is empty.

A journey with no segments, no price or no flight number is dropped. If journeys were given and every one was dropped, that is `Decode` naming how many; an empty `journeys` is `Ok(vec![])`.

**Booking links.** `POST {base}/flights/booking-links` with one segment per direction, reduced to `direction`, `originCode`, `destinationCode`, `departureTime`, `carrier.marketingCode`, `flight.marketingNumber`, plus `parameters.adults` and `market` (the country, left out when none). The flight number is split back from `"HV5955"`: the first two characters are the carrier. A flight with a leg of more than one flight is `Refused("…has a connection, and Nuitee gives links for direct flights only")` with no request. Status 402 is `Refused("Nuitee's allowance of booking links is used up")`. A link is kept only when its `url` parses with `url::Url`, is `https` and has no username or password; `url` is the parsed form written back out.

- [ ] **Step 1: Tests first**, one for each of these, named as sentences:
  - the body sent for a one way, and for a return, with and without country, cabin and stops;
  - an invalid query sends nothing;
  - `return_direct.json` gives a flight of two legs, `HV5955` out, price 111.67 EUR, `Live`, `Nuitee`, no bags;
  - `one_way_connection.json` gives one leg, one stop, a connection at DEL of 106 minutes, the party's total of 1257.88;
  - `no_included_bags.json` gives `None` for a bag the offer does not speak of and `Some(0)` for one it denies;
  - a journey in another currency is dropped; all dropped is an error; `empty.json` is no flights and no error;
  - 400 and 401 are `Api` with the status, and the key is not in the message;
  - a body over the limit is `Decode`;
  - the links request carries the reduced segments; a connection is refused unasked; an `http:` address and one with a password are dropped; 402 is said as an allowance.
- [ ] **Step 2:** Implement until they pass.

The implementer must not edit any other file.

### Task 3: Wiring

**Files:** `config.rs`, `core.rs`, `agent.rs`, `flights.rs`, `fare_watch_pass.rs`, `fare_watch.rs`, `tools/duffel.rs`, `tools/ignav.rs` (the booking-links tool), `store.rs`, `stats.rs`, `metrics.rs`, `.env.example`, `README.md`.

- [ ] **Step 1: Config and deps.** `NUITEE_API_KEY`, `NUITEE_CURRENCY`, `NUITEE_BASE_URL` in `Config`; `nuitee: Option<NuiteeClient>` in `AgentDeps`, built with the currency. A warning at start when `is_sandbox()`. Test: an install with only the Nuitee key is offered `ask_flights`.

- [ ] **Step 2: The search.** `build_flight_agent` gives the client the market as it gives Ignav's; every `Providers` built in Task 1 carries it. Test with three wiremock servers: all answer; each fails alone and the other two's flights come back; all fail and the search fails; Nuitee empty beside two answers raises no "one provider failed" note.

- [ ] **Step 3: What it cost.** `Store::NUITEE_SEARCH = "nuitee_search"` and `Store::NUITEE_LINKS = "nuitee_links"`, logged per request that reached Nuitee (not per cached repeat), from the search tool, finalisation, the links tool and the fare pass (to the watch's account). `/stat` gains a line under the flight searches: the count, at €0.005 each; link requests counted with no price; and, with a sandbox key, a line that Nuitee's flights are invented. Test: a search logged once, a cached repeat not at all, and the `/stat` text.

- [ ] **Step 4: The counter.** `scout_flight_provider_answers_total{provider,outcome}` with `flights`, `empty`, `failed`, counted in `merged_search_noting` for all three. Test the rendered lines.

- [ ] **Step 5: Links.** `BookingLinksTool` holds `ignav: Option<IgnavClient>` and `nuitee: Option<NuiteeClient>`, takes the shown row's `offer_id` (the argument keeps its name for the model), finds the row in `ShownFlights` and asks the provider its `source` names. For a Nuitee row the output carries the links, the shown price, and in Rust the sentence on how the link's price differs. A refused connection is said with the airline and flight numbers. `available_tools` offers the tool when either is configured. Tests: a Nuitee row asks Nuitee and never Ignav; an id not shown is refused before any request; the price difference is stated.

- [ ] **Step 6: The fare watch.** `fare_pair(ignav, duffel, nuitee)`; `MergedExact` holds all three and asks Nuitee in the watch's currency and market; its `name()` is `Providers::names()`. `Found.bookable` stays Duffel-only, so a Nuitee fare is said with "from" and carries no link. Test: a hit confirmed by Nuitee alone is stored with `confirmed_by` `nuitee`, and its message says "from".

- [ ] **Step 7: The words.** The preamble's rule for approximate fares names `live` beside them: say "from", name the source, the airline's own price is checked when a link is asked for. The `search_flights` description stops saying every offer is bookable. `.env.example` and the README: the providers paragraph, the configuration table, and the four limits from the spec.

- [ ] **Step 8:** `cargo test --workspace`, `cargo clippy --workspace --all-targets`, `python3 scripts/injection-probe.test.py`. The README's test count. Commit in three: client, wiring, docs.

### Task 4: Review and a sandbox check

- [ ] A reviewer agent reads the branch's diff against the spec, with no summary of mine.
- [ ] Fix what it finds; write what changed from the spec into the spec.
- [ ] With the user's word: one real search through the built client against the sandbox (`cargo test -- --ignored nuitee_live`, key passed on the line), and one booking-links request.

## Spec coverage

| Spec | Task |
|---|---|
| Third source in the one merge | 1 step 4, 3 step 2 |
| `Live`, its standing, never bookable | 1 steps 2–3 |
| Airline link on request, price difference said | 2, 3 step 5 |
| One offer a journey | 2 |
| Currency and country | 2, 3 steps 1–2 |
| An empty answer is no flights | 1 step 4, 3 steps 2 and 4 |
| Fare watch confirmed by Nuitee | 3 step 6 |
| Sandbox key said aloud | 3 step 1, README |
| Cost recorded, `/stat` | 3 step 3 |
| Limits in the README | 3 step 7 |
