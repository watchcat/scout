//! The offers of a run, kept so one tap can re-rank them.
//!
//! A re-rank needs every candidate, not just the six the reply showed: the
//! best flight under another priority is usually a row the model never saw.
//! Each search therefore adds its deduplicated offers here, keyed by run,
//! and [`RankableRuns::take`] hands them back within 45 minutes.
//!
//! One run's searches pool only when they all asked for the same journey —
//! same dates, party and cabin, with each end the same place by
//! [`crate::metro::covers`], so a search for `MIL` pools with one for `MXP`.
//! A run that priced several legs of a trip, or a flexible window, keeps
//! nothing: ranking one journey's fares against another's would read as one
//! choice when it is two.

use crate::metro::covers;
use crate::tools::duffel::{Flight, FlightQuery};
use dashmap::DashMap;
use std::time::{Duration, Instant};

/// How long a run's offers stay re-rankable.
///
/// The same 45 minutes as `ShownFlights`, for the same reason: fares go
/// stale, and a tap past that must say so rather than rank old numbers.
pub const KEEP_FOR: Duration = Duration::from_secs(45 * 60);
/// Most rows kept per run. A measured Amsterdam–Hong Kong search held 363
/// journeys after deduplication; dominance cuts that hard, and this bounds
/// what a wide-open search can pin in memory.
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
    ///
    /// A window prices several days at once, and pooling them would rank one
    /// day's fares against another's. A missing party and cabin read as the
    /// search's own defaults, so asking twice, with and without them, still
    /// counts as one journey.
    pub fn of(query: &FlightQuery) -> Option<Journey> {
        if query.flex_days.unwrap_or(0) > 0 {
            return None;
        }
        Some(Journey {
            origin: query.origin.trim().to_ascii_uppercase(),
            destination: query.destination.trim().to_ascii_uppercase(),
            departure_date: query.departure_date.trim().to_string(),
            return_date: query
                .return_date
                .as_deref()
                .map(str::trim)
                .filter(|date| !date.is_empty())
                .map(str::to_string),
            adults: query.adults.unwrap_or(1),
            cabin_class: query
                .cabin_class
                .as_deref()
                .map(|cabin| cabin.trim().to_ascii_lowercase())
                .filter(|cabin| !cabin.is_empty())
                .unwrap_or_else(|| "economy".to_string()),
        })
    }

    /// Same dates, party and cabin, and each end the same place: equal
    /// codes, or one covering the other by `crate::metro::covers`.
    pub fn same_as(&self, other: &Journey) -> bool {
        self.departure_date == other.departure_date
            && self.return_date == other.return_date
            && self.adults == other.adults
            && self.cabin_class == other.cabin_class
            && Self::same_place(&self.origin, &other.origin)
            && Self::same_place(&self.destination, &other.destination)
    }

    /// Either code names the other's airport: `covers` answers one way
    /// round only, and a journey must read the same both ways.
    fn same_place(a: &str, b: &str) -> bool {
        covers(a, b) || covers(b, a)
    }
}

/// One run's re-rankable set, as [`RankableRuns::take`] hands it over.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub account_id: i64,
    pub conversation_id: i64,
    pub currency: String,
    pub flights: Vec<Flight>,
}

/// What asking for a run's kept set found.
#[derive(Debug, PartialEq)]
pub enum Taken {
    Ready(Kept),
    /// Never kept, expired, emptied by a restart, or out of taps.
    Gone,
    /// Kept for somebody else's run.
    NotYours,
}

/// One run's entry: who searched it, the first journey and currency, the
/// pooled rows, when the first search landed and how many taps it answered.
struct Entry {
    account_id: i64,
    conversation_id: i64,
    journey: Option<Journey>,
    currency: String,
    flights: Vec<Flight>,
    at: Instant,
    taps: u32,
    spoiled: bool,
}

/// The offers of recent runs, by run id. Empty after a restart, and a tap
/// then says the fares expired rather than ranking nothing.
#[derive(Default)]
pub struct RankableRuns {
    runs: DashMap<i64, Entry>,
}

impl RankableRuns {
    /// Adds one search's ranked-ready rows to its run. `flights` are in one
    /// currency. A second search for the same journey pools with the first;
    /// a search for a different journey, or `journey == None`, spoils the
    /// run: it will offer no chips and `take` answers `Gone`.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &self,
        run_id: i64,
        account_id: i64,
        conversation_id: i64,
        journey: Option<Journey>,
        currency: &str,
        flights: Vec<Flight>,
        now: Instant,
    ) {
        if let Some(mut entry) = self.runs.get_mut(&run_id) {
            // A spoiled run stays spoiled: a later search for the first
            // journey does not bring the chips back.
            if entry.spoiled {
                return;
            }
            match journey {
                None => {
                    entry.spoiled = true;
                    entry.flights.clear();
                }
                Some(journey) => {
                    let same =
                        entry.journey.as_ref().is_some_and(|first| first.same_as(&journey));
                    if same {
                        let mut combined = std::mem::take(&mut entry.flights);
                        combined.extend(flights);
                        entry.flights = pool(&entry.currency, combined);
                    } else {
                        entry.spoiled = true;
                        entry.flights.clear();
                    }
                }
            }
            return;
        }
        match journey {
            // A flexible window on a fresh run: record the spoiling, so a
            // later fixed search does not open chips over a mixed set.
            None => self.runs.insert(
                run_id,
                Entry {
                    account_id,
                    conversation_id,
                    journey: None,
                    currency: currency.to_string(),
                    flights: Vec::new(),
                    at: now,
                    taps: 0,
                    spoiled: true,
                },
            ),
            Some(journey) => self.runs.insert(
                run_id,
                Entry {
                    account_id,
                    conversation_id,
                    journey: Some(journey),
                    currency: currency.to_string(),
                    flights: pool(currency, flights),
                    at: now,
                    taps: 0,
                    spoiled: false,
                },
            ),
        };
    }

    /// Whether this run can be re-ranked right now.
    pub fn offers_chips(&self, run_id: i64, now: Instant) -> bool {
        self.runs.get(&run_id).is_some_and(|entry| {
            !entry.spoiled
                && !entry.flights.is_empty()
                && entry.taps < MAX_TAPS
                && now.duration_since(entry.at) <= KEEP_FOR
        })
    }

    /// The runs of one account that can be re-ranked right now, oldest
    /// first: what a page reloaded mid-conversation draws chips under.
    pub fn live_runs(&self, account_id: i64, now: Instant) -> Vec<i64> {
        // Collected before `offers_chips` is asked: it takes the map's
        // lock again, and a lock held across that is a deadlock.
        let mut mine: Vec<i64> =
            self.runs.iter().filter(|e| e.value().account_id == account_id).map(|e| *e.key()).collect();
        mine.retain(|run_id| self.offers_chips(*run_id, now));
        mine.sort_unstable();
        mine
    }

    /// The kept set, for the account that owns it. Counts one tap.
    pub fn take(&self, run_id: i64, account_id: i64, now: Instant) -> Taken {
        let mut entry = match self.runs.get_mut(&run_id) {
            None => return Taken::Gone,
            Some(entry) => entry,
        };
        if entry.spoiled || entry.flights.is_empty() {
            return Taken::Gone;
        }
        if now.duration_since(entry.at) > KEEP_FOR {
            return Taken::Gone;
        }
        if entry.account_id != account_id {
            return Taken::NotYours;
        }
        if entry.taps >= MAX_TAPS {
            return Taken::Gone;
        }
        entry.taps += 1;
        Taken::Ready(Kept {
            account_id: entry.account_id,
            conversation_id: entry.conversation_id,
            currency: entry.currency.clone(),
            flights: entry.flights.clone(),
        })
    }

    /// Gives back the tap a `take` counted, for a press that was refused
    /// afterwards and so answered nothing.
    pub fn give_back(&self, run_id: i64) {
        if let Some(mut entry) = self.runs.get_mut(&run_id) {
            entry.taps = entry.taps.saturating_sub(1);
        }
    }

    /// Drops runs whose offers have expired. Called from the maintenance
    /// pass beside `shown`, so the map cannot grow without bound.
    pub fn evict_expired(&self, now: Instant) {
        self.runs.retain(|_, entry| now.duration_since(entry.at) <= KEEP_FOR);
    }
}

/// One pooled set: a single row per journey, in the first search's
/// currency, with dominated rows dropped and the cheapest survivors kept.
fn pool(currency: &str, flights: Vec<Flight>) -> Vec<Flight> {
    // The currency first: a copy in another currency must not displace a
    // kept row as the firmer one and then be dropped itself.
    let priced: Vec<Flight> =
        flights.into_iter().filter(|flight| flight.currency == currency).collect();
    let single = crate::tools::duffel::firmest_copies(priced);
    let mut kept = crate::tools::priority::undominated(single);
    if kept.len() > MAX_ROWS {
        // Cut by how far each row is from good on every count, not by
        // price: the cheapest 200 would lose the quick, direct, dear end,
        // which is exactly what Faster and Fewer stops are pressed for.
        // The cheapest and the quickest of all are kept whatever they
        // score, so no later answer names a different extreme.
        if let Some(set) = crate::tools::priority::anchors(&kept) {
            let far = |f: &Flight| crate::tools::priority::plain_score(crate::tools::priority::costs(f, set));
            let cheapest = kept.iter().min_by(|a, b| a.price.total_cmp(&b.price)).map(|f| f.offer_id.clone());
            let quickest = kept
                .iter()
                .filter(|f| f.total_minutes.is_some())
                .min_by_key(|f| f.total_minutes)
                .map(|f| f.offer_id.clone());
            let held = |f: &Flight| Some(&f.offer_id) == cheapest.as_ref() || Some(&f.offer_id) == quickest.as_ref();
            kept.sort_by(|a, b| {
                held(b).cmp(&held(a)).then_with(|| far(a).total_cmp(&far(b))).then_with(|| a.offer_id.cmp(&b.offer_id))
            });
            kept.truncate(MAX_ROWS);
        }
    }
    kept.sort_by(|a, b| a.price.total_cmp(&b.price).then_with(|| a.offer_id.cmp(&b.offer_id)));
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::{Leg, PriceStatus, Source};

    /// One search's question, fixed: Milan to Hong Kong and back, party and
    /// cabin left for the defaults to fill.
    fn query() -> FlightQuery {
        FlightQuery {
            origin: "MIL".to_string(),
            destination: "HKG".to_string(),
            departure_date: "2027-03-01".to_string(),
            return_date: Some("2027-03-15".to_string()),
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    fn journey(origin: &str) -> Journey {
        Journey {
            origin: origin.to_string(),
            destination: "HKG".to_string(),
            departure_date: "2027-03-01".to_string(),
            return_date: Some("2027-03-15".to_string()),
            adults: 2,
            cabin_class: "economy".to_string(),
        }
    }

    /// One priced row. Every flight number is its own, so `firmest_copies`
    /// never merges two of these unless a test clones one's legs on purpose.
    fn flight(n: u32, price: f64, minutes: u32, stops: u32, departs: &str) -> Flight {
        let day = 1 + n % 28;
        Flight {
            offer_id: format!("offer-{n}"),
            source: Source::Duffel,
            price_status: PriceStatus::Bookable,
            self_transfer: false,
            airline: "KLM".to_string(),
            price,
            currency: "EUR".to_string(),
            legs: vec![Leg {
                origin: "AMS".to_string(),
                destination: "HKG".to_string(),
                departing_at_local: format!("2027-03-{day:02}T{departs}:00"),
                arriving_at_local: format!("2027-03-{day:02}T12:00:00"),
                duration_minutes: Some(minutes),
                duration: None,
                stops,
                flights: vec![format!("KL{n}")],
                connections: Vec::new(),
                itinerary: format!("AMS {departs} 01.03 ✈ HKG 12:00 01.03"),
            }],
            total_minutes: Some(minutes),
            total_duration: None,
            checked_bags: None,
            carry_on_bags: None,
            expires_at: None,
        }
    }

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn a_flexible_window_is_no_journey() {
        // A window prices several days at once, and pooling them would rank
        // one day's fares against another's — so a flexible search gets no
        // chips.
        assert!(Journey::of(&query()).is_some());
        let mut zero = query();
        zero.flex_days = Some(0);
        let fixed = Journey::of(&zero).unwrap();
        assert_eq!(fixed.adults, 1, "a missing party is one traveller");
        assert_eq!(fixed.cabin_class, "economy");
        let mut window = query();
        window.flex_days = Some(1);
        assert!(Journey::of(&window).is_none());
        window.flex_days = Some(3);
        assert!(Journey::of(&window).is_none());

        let mut party = query();
        party.adults = Some(2);
        party.cabin_class = Some("Business".to_string());
        let stated = Journey::of(&party).unwrap();
        assert_eq!(stated.adults, 2);
        assert_eq!(stated.cabin_class, "business");
    }

    #[test]
    fn milan_and_malpensa_are_one_journey_and_rome_is_another() {
        let mil = journey("MIL");
        let mxp = journey("MXP");
        assert!(mil.same_as(&mxp));
        assert!(mxp.same_as(&mil), "a journey reads the same both ways round");
        assert!(!journey("MXP").same_as(&journey("LIN")), "two airports, not a city");
        assert!(!journey("MIL").same_as(&journey("FCO")), "Rome is another journey");

        let mut other_day = journey("MIL");
        other_day.departure_date = "2027-03-02".to_string();
        assert!(!journey("MIL").same_as(&other_day));
        let mut other_back = journey("MIL");
        other_back.return_date = Some("2027-03-16".to_string());
        assert!(!journey("MIL").same_as(&other_back));
        let mut other_party = journey("MIL");
        other_party.adults = 3;
        assert!(!journey("MIL").same_as(&other_party));
        let mut other_cabin = journey("MIL");
        other_cabin.cabin_class = "business".to_string();
        assert!(!journey("MIL").same_as(&other_cabin));
    }

    #[test]
    fn the_live_runs_are_this_accounts_and_only_those_still_rankable() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        let two = || vec![flight(1, 100.0, 600, 0, "10:00"), flight(2, 200.0, 500, 0, "10:00")];
        runs.add(15, 7, 9, Some(journey("MIL")), "EUR", two(), now);
        runs.add(12, 7, 9, Some(journey("MIL")), "EUR", two(), now);
        runs.add(13, 8, 4, Some(journey("MIL")), "EUR", two(), now);
        runs.add(14, 7, 9, None, "EUR", two(), now);

        assert_eq!(runs.live_runs(7, now), vec![12, 15]);
        assert_eq!(runs.live_runs(8, now), vec![13]);
        assert!(runs.live_runs(7, now + KEEP_FOR + Duration::from_secs(1)).is_empty());
        assert!(runs.live_runs(99, now).is_empty());
    }

    #[test]
    fn one_search_offers_chips_and_hands_its_flights_to_its_owner() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        // The dearer row is quicker, so neither dominates the other and both
        // are kept.
        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00"), flight(2, 200.0, 500, 0, "10:00")],
            now,
        );
        assert!(runs.offers_chips(12, now));
        let Taken::Ready(kept) = runs.take(12, 7, now) else {
            panic!("the owner's first tap should answer");
        };
        assert_eq!(kept.account_id, 7);
        assert_eq!(kept.conversation_id, 9);
        assert_eq!(kept.currency, "EUR");
        assert_eq!(kept.flights.len(), 2);
    }

    #[test]
    fn two_searches_for_one_journey_pool_and_keep_one_row_per_journey() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        let mut cheaper_copy = flight(2, 200.0, 700, 0, "10:00");
        cheaper_copy.price_status = PriceStatus::Approximate;
        // Same flights, same day, firmer price: one journey, two quotes.
        let mut firmer_copy = cheaper_copy.clone();
        firmer_copy.offer_id = "offer-2-firm".to_string();
        firmer_copy.price = 250.0;
        firmer_copy.price_status = PriceStatus::Bookable;

        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 900, 0, "10:00"), cheaper_copy],
            now,
        );
        // Milan one way, Malpensa the other: the same journey, pooled.
        runs.add(
            12,
            7,
            9,
            Some(journey("MXP")),
            "EUR",
            vec![firmer_copy, flight(3, 300.0, 500, 0, "10:00")],
            now,
        );

        let Taken::Ready(kept) = runs.take(12, 7, now) else {
            panic!("a pooled run should hand its flights over");
        };
        let ids: Vec<&str> = kept.flights.iter().map(|flight| flight.offer_id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&"offer-1"), "the first search's row survives: {ids:?}");
        assert!(ids.contains(&"offer-2-firm"), "the firmer copy wins: {ids:?}");
        assert!(!ids.contains(&"offer-2"), "one row per journey: {ids:?}");
        assert!(ids.contains(&"offer-3"), "the second search's row joins: {ids:?}");
    }

    #[test]
    fn a_second_journey_spoils_the_run_and_it_stays_spoiled() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00")],
            now,
        );
        assert!(runs.offers_chips(12, now));
        // The run went on to price another leg of the trip: no chips.
        runs.add(
            12,
            7,
            9,
            Some(journey("FCO")),
            "EUR",
            vec![flight(2, 200.0, 500, 0, "10:00")],
            now,
        );
        assert!(!runs.offers_chips(12, now));
        assert_eq!(runs.take(12, 7, now), Taken::Gone);
        // Circling back to Milan does not unspoil it.
        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(3, 150.0, 550, 0, "10:00")],
            now,
        );
        assert!(!runs.offers_chips(12, now));
        assert_eq!(runs.take(12, 7, now), Taken::Gone);
    }

    #[test]
    fn a_search_with_no_journey_spoils_the_run() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00")],
            now,
        );
        assert!(runs.offers_chips(12, now));
        // A flexible window joined the run: the pooled set would mix days.
        runs.add(12, 7, 9, None, "EUR", vec![flight(2, 200.0, 500, 0, "10:00")], now);
        assert!(!runs.offers_chips(12, now));
        assert_eq!(runs.take(12, 7, now), Taken::Gone);
    }

    #[test]
    fn somebody_else_is_told_it_is_not_theirs() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00")],
            now,
        );
        assert_eq!(runs.take(12, 8, now), Taken::NotYours);
        assert!(
            matches!(runs.take(12, 7, now), Taken::Ready(_)),
            "a refused tap spends nothing of the owner's thirty"
        );
    }

    #[test]
    fn after_45_minutes_it_is_gone() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00")],
            now,
        );
        assert!(runs.offers_chips(12, now + KEEP_FOR), "a set lives its full 45 minutes");
        let late = now + KEEP_FOR + Duration::from_secs(1);
        assert!(!runs.offers_chips(12, late));
        assert_eq!(runs.take(12, 7, late), Taken::Gone);
    }

    #[test]
    fn the_thirty_first_tap_is_gone() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        runs.add(
            12,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00")],
            now,
        );
        for tap in 1..=MAX_TAPS {
            assert!(matches!(runs.take(12, 7, now), Taken::Ready(_)), "tap {tap} should answer");
        }
        assert_eq!(runs.take(12, 7, now), Taken::Gone);
        assert!(!runs.offers_chips(12, now));
    }

    #[test]
    fn a_dominated_row_is_not_kept_and_no_more_than_200_are() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        // Dearer, slower, with a stop, and out at 03:00: beaten on all four
        // costs, so it is nobody's re-rank.
        runs.add(
            1,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00"), flight(2, 500.0, 1200, 1, "03:00")],
            now,
        );
        let Taken::Ready(kept) = runs.take(1, 7, now) else {
            panic!("the run should keep its one surviving row");
        };
        assert_eq!(kept.flights.len(), 1);
        assert_eq!(kept.flights[0].offer_id, "offer-1");

        // 250 fares, each dearer than the last but quicker: none dominates
        // another, so the cap is what cuts them to 200.
        let mut many = Vec::new();
        for i in 0..250u32 {
            many.push(flight(1000 + i, 100.0 + f64::from(i), 10_000 - i, 0, "10:00"));
        }
        runs.add(2, 7, 9, Some(journey("MIL")), "EUR", many, now);
        let Taken::Ready(kept) = runs.take(2, 7, now) else {
            panic!("the run should keep 200 rows");
        };
        assert_eq!(kept.flights.len(), MAX_ROWS);
        // Cut by distance from good on every count, with both extremes
        // held: the cheapest of all and the quickest of all both survive,
        // which a cut by price alone would not manage.
        assert!(approx_eq(kept.flights[0].price, 100.0), "the cheapest of all is kept");
        assert!(
            kept.flights.iter().any(|flight| flight.total_minutes == Some(10_000 - 249)),
            "the quickest of all is kept"
        );
        assert!(kept.flights.windows(2).all(|pair| pair[0].price <= pair[1].price), "handed over cheapest first");
    }

    #[test]
    fn an_empty_search_keeps_nothing_and_offers_no_chips() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        runs.add(12, 7, 9, Some(journey("MIL")), "EUR", Vec::new(), now);
        assert!(!runs.offers_chips(12, now));
        assert_eq!(runs.take(12, 7, now), Taken::Gone);
    }

    #[test]
    fn evicting_drops_only_what_has_expired() {
        let runs = RankableRuns::default();
        let now = Instant::now();
        runs.add(
            1,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(1, 100.0, 600, 0, "10:00")],
            now,
        );
        runs.add(
            2,
            7,
            9,
            Some(journey("MIL")),
            "EUR",
            vec![flight(2, 200.0, 500, 0, "10:00")],
            now + KEEP_FOR,
        );
        let at = now + KEEP_FOR + Duration::from_secs(1);
        runs.evict_expired(at);
        assert_eq!(runs.take(1, 7, at), Taken::Gone);
        assert!(runs.offers_chips(2, at), "the fresh run stays");
    }
}
