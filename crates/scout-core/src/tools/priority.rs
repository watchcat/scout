//! Ranking one set of flight offers for one stated priority.
//!
//! A tap on a priority chip re-ranks the offers a search already found,
//! with no new search and no model call, so everything here is pure and
//! instant: costs measured against the set's own best, a weighted score,
//! and a dominance filter that keeps whatever could win under any of the
//! four priorities. The caller keeps one currency and one row per journey;
//! this module trusts both and never re-checks them.

use crate::tools::duffel::{Flight, Leg};
use std::cmp::Ordering;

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
    /// Every priority there is, for the chip row and for round-trip tests.
    pub const ALL: [Priority; 4] =
        [Priority::Cheaper, Priority::Faster, Priority::FewerStops, Priority::BetterHours];

    /// Stored in `accounts.flight_priority` and sent by the web page:
    /// "cheaper", "faster", "fewer_stops", "better_hours".
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Cheaper => "cheaper",
            Priority::Faster => "faster",
            Priority::FewerStops => "fewer_stops",
            Priority::BetterHours => "better_hours",
        }
    }

    /// Reads back [`Priority::as_str`]. Anything else is `None`, including
    /// "balanced", which is the absence of a priority rather than one.
    pub fn parse(s: &str) -> Option<Priority> {
        match s {
            "cheaper" => Some(Priority::Cheaper),
            "faster" => Some(Priority::Faster),
            "fewer_stops" => Some(Priority::FewerStops),
            "better_hours" => Some(Priority::BetterHours),
            _ => None,
        }
    }

    /// On a button: "Cheaper", "Faster", "Fewer stops", "Better hours".
    pub fn label(self) -> &'static str {
        match self {
            Priority::Cheaper => "Cheaper",
            Priority::Faster => "Faster",
            Priority::FewerStops => "Fewer stops",
            Priority::BetterHours => "Better hours",
        }
    }

    /// In a sentence: "a lower price", "a shorter journey", "fewer stops",
    /// "better hours". Used as "Ranked for {phrase}".
    pub fn phrase(self) -> &'static str {
        match self {
            Priority::Cheaper => "a lower price",
            Priority::Faster => "a shorter journey",
            Priority::FewerStops => "fewer stops",
            Priority::BetterHours => "better hours",
        }
    }

    /// One letter for Telegram callback data: 'c', 'f', 's', 'h'.
    /// Balanced travels as 'b', which belongs to the chips layer, not here.
    pub fn code(self) -> char {
        match self {
            Priority::Cheaper => 'c',
            Priority::Faster => 'f',
            Priority::FewerStops => 's',
            Priority::BetterHours => 'h',
        }
    }

    /// Reads back [`Priority::code`]. Anything else is `None`.
    pub fn from_code(c: char) -> Option<Priority> {
        match c {
            'c' => Some(Priority::Cheaper),
            'f' => Some(Priority::Faster),
            's' => Some(Priority::FewerStops),
            'h' => Some(Priority::BetterHours),
            _ => None,
        }
    }
}

/// How much heavier price, time or stops weighs than the other three
/// when it is the traveller's priority.
///
/// Measured on two live searches (Amsterdam–Hong Kong and
/// Amsterdam–Barcelona, 28 Feb–14 Mar 2027). At 2 Cheaper listed an €869
/// fare above a bookable €630 one, and €142 above €139; at 3 both come out
/// in price order, and Faster and Fewer stops pick the same flights as at 2.
pub const PRIORITY_WEIGHT: f64 = 3.0;
/// The same for Better hours, which gets less.
///
/// The hours cost is zero for any journey that keeps to the window however
/// long it is, so at 3 it put a 42h 35m journey first on the Hong Kong
/// search. At 2 it only breaks near ties.
pub const HOURS_WEIGHT: f64 = 2.0;
/// Minutes outside the comfortable window at which the hours cost is 1.0.
pub const HOURS_FULL_COST_MINUTES: f64 = 240.0;
/// How many flights "Best for you" holds.
pub const BEST_FOR_YOU: usize = 3;

/// A departure between 07:00 and 22:00 still lets the traveller sleep at
/// home; past 22:00 the night is lost at both ends. Minutes since midnight.
const DEPARTURE_WINDOW: (u32, u32) = (7 * 60, 22 * 60);
/// Arrivals get an earlier start: landing at 06:00 still leaves a whole
/// day. Minutes since midnight.
const ARRIVAL_WINDOW: (u32, u32) = (6 * 60, 22 * 60);

/// The four costs of one flight, each 0.0 at its best.
///
/// Price and time are uncapped on purpose: with a cap, a nonstop at five
/// times the cheapest fare would cost the same as one at double.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Costs {
    pub price: f64,
    pub time: f64,
    pub stops: f64,
    pub hours: f64,
}

/// The anchors a set is measured against: its lowest price and shortest
/// stated duration. `None` when the set is empty.
///
/// Anchored on the best offer only, never on the worst: one expensive
/// outlier must not compress every other fare towards zero.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchors {
    pub cheapest: f64,
    pub quickest_minutes: Option<u32>,
}

/// The lowest price and shortest stated duration of the set.
pub fn anchors(flights: &[Flight]) -> Option<Anchors> {
    let first = flights.first()?;
    let mut cheapest = first.price;
    let mut quickest_minutes = first.total_minutes;
    for flight in &flights[1..] {
        if flight.price.total_cmp(&cheapest).is_lt() {
            cheapest = flight.price;
        }
        if let Some(minutes) = flight.total_minutes {
            quickest_minutes = Some(quickest_minutes.map_or(minutes, |quickest| quickest.min(minutes)));
        }
    }
    Some(Anchors { cheapest, quickest_minutes })
}

/// The four costs of one flight against the set's anchors.
pub fn costs(flight: &Flight, anchors: Anchors) -> Costs {
    Costs {
        price: price_cost(flight.price, anchors.cheapest),
        time: time_cost(flight.total_minutes, anchors.quickest_minutes),
        stops: stops_cost(&flight.legs),
        hours: hours_cost(&flight.legs),
    }
}

/// How much dearer the fare is than the cheapest, as a fraction of it.
fn price_cost(price: f64, cheapest: f64) -> f64 {
    if cheapest > 0.0 { (price - cheapest) / cheapest } else { 0.0 }
}

/// How much longer the flight is than the quickest, as a fraction of it.
///
/// A flight that states no duration cannot be placed on the scale, so it
/// costs a whole 1.0 — unless nothing in the set states one, in which case
/// there is no scale and nobody pays. A zero quickest is degenerate
/// anchors and likewise costs nothing, rather than dividing by zero.
fn time_cost(minutes: Option<u32>, quickest_minutes: Option<u32>) -> f64 {
    match (minutes, quickest_minutes) {
        (Some(m), Some(q)) if q > 0 => (f64::from(m) - f64::from(q)) / f64::from(q),
        (None, Some(_)) => 1.0,
        _ => 0.0,
    }
}

/// Stops summed over the legs, over two per leg — a return with one stop
/// each way costs 0.5 — capped at 1.0 so a milk run cannot outshout price.
fn stops_cost(legs: &[Leg]) -> f64 {
    if legs.is_empty() {
        return 0.0;
    }
    let stops: f64 = legs.iter().map(|leg| f64::from(leg.stops)).sum();
    (stops / (2.0 * legs.len() as f64)).min(1.0)
}

/// The worst moment of any leg: one 05:15 departure ruins otherwise
/// comfortable hours, so the maximum, not the average, is what counts.
fn hours_cost(legs: &[Leg]) -> f64 {
    let mut worst: f64 = 0.0;
    for leg in legs {
        worst = worst.max(moment_cost(&leg.departing_at_local, DEPARTURE_WINDOW));
        worst = worst.max(moment_cost(&leg.arriving_at_local, ARRIVAL_WINDOW));
    }
    worst
}

/// The cost of one departure or arrival: nothing inside the window, rising
/// linearly to 1.0 at four hours out, measured the short way round the
/// clock. A time that does not parse costs nothing and is not guessed.
fn moment_cost(local: &str, window: (u32, u32)) -> f64 {
    let Some(minutes) = minutes_of_day(local) else {
        return 0.0;
    };
    let (open, close) = window;
    if minutes >= open && minutes <= close {
        return 0.0;
    }
    let away = around_clock(minutes, open).min(around_clock(minutes, close));
    (f64::from(away) / HOURS_FULL_COST_MINUTES).min(1.0)
}

/// Minutes since midnight for the "HH:MM" at characters 11..16 of a local
/// timestamp (`2027-02-26T05:15:00` → 315). `None` when there is no such
/// slice or it does not hold a clock time — never panics, whatever the
/// provider sent.
fn minutes_of_day(local: &str) -> Option<u32> {
    let slice = local.as_bytes().get(11..16)?;
    if slice[2] != b':' {
        return None;
    }
    let hour = two_digits(slice[0], slice[1])?;
    let minute = two_digits(slice[3], slice[4])?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some(hour * 60 + minute)
}

fn two_digits(hi: u8, lo: u8) -> Option<u32> {
    if !hi.is_ascii_digit() || !lo.is_ascii_digit() {
        return None;
    }
    Some(u32::from(hi - b'0') * 10 + u32::from(lo - b'0'))
}

/// Minutes between two times of day, the short way round the clock, so a
/// 01:00 departure counts from the 22:00 edge it just missed.
fn around_clock(a: u32, b: u32) -> u32 {
    let direct = a.abs_diff(b);
    direct.min(24 * 60 - direct)
}

/// Lower is better. sqrt of the sum of squared weighted costs.
pub fn score(costs: Costs, priority: Priority) -> f64 {
    let weight = PRIORITY_WEIGHT;
    let (price, time, stops, hours) = match priority {
        Priority::Cheaper => (weight, 1.0, 1.0, 1.0),
        Priority::Faster => (1.0, weight, 1.0, 1.0),
        Priority::FewerStops => (1.0, 1.0, weight, 1.0),
        Priority::BetterHours => (1.0, 1.0, 1.0, HOURS_WEIGHT),
    };
    ((price * costs.price).powi(2)
        + (time * costs.time).powi(2)
        + (stops * costs.stops).powi(2)
        + (hours * costs.hours).powi(2))
    .sqrt()
}

/// The score with nothing preferred: every cost weighs the same. What a
/// kept set is cut by when it is too large, so the rows lost are the ones
/// furthest from good on every count, whatever is pressed later.
pub fn plain_score(costs: Costs) -> f64 {
    (costs.price.powi(2) + costs.time.powi(2) + costs.stops.powi(2) + costs.hours.powi(2)).sqrt()
}

/// Drops every flight that another beats or equals on all four costs and
/// beats on at least one. Order of the survivors is the order given.
///
/// Whatever wins under any priority survives this, which is what makes the
/// survivors the right set to keep for re-ranking.
pub fn undominated(flights: Vec<Flight>) -> Vec<Flight> {
    let Some(set) = anchors(&flights) else {
        return flights;
    };
    let each: Vec<Costs> = flights.iter().map(|flight| costs(flight, set)).collect();
    let mut kept = Vec::with_capacity(flights.len());
    for (index, flight) in flights.into_iter().enumerate() {
        let beaten = each
            .iter()
            .enumerate()
            .any(|(other, rival)| other != index && dominates(rival, &each[index]));
        if !beaten {
            kept.push(flight);
        }
    }
    kept
}

/// Whether `a` is no worse than `b` on all four costs and better on one.
fn dominates(a: &Costs, b: &Costs) -> bool {
    let pairs = [(a.price, b.price), (a.time, b.time), (a.stops, b.stops), (a.hours, b.hours)];
    pairs.iter().all(|(x, y)| x.total_cmp(y) != Ordering::Greater)
        && pairs.iter().any(|(x, y)| x.total_cmp(y) == Ordering::Less)
}

/// A re-ranked answer. No flight appears twice.
#[derive(Debug, Clone, PartialEq)]
pub struct PriorityPicks {
    pub priority: Priority,
    /// Up to `BEST_FOR_YOU`, best score first.
    pub best: Vec<Flight>,
    /// The lowest price of all, unless `best` already holds it. Never the
    /// next one down: a heading that says Cheapest over a flight that is
    /// not would be a lie told in a label.
    pub cheapest: Option<Flight>,
    /// The shortest stated duration of all, unless `best` or `cheapest`
    /// already holds it.
    pub fastest: Option<Flight>,
}

impl PriorityPicks {
    /// Every flight in it, in the order shown.
    pub fn all(&self) -> Vec<Flight> {
        self.best.iter().chain(self.cheapest.iter()).chain(self.fastest.iter()).cloned().collect()
    }
}

/// Ranks the set for one priority. `None` when `flights` is empty. Expects
/// one currency and one row per journey; the caller has already done both.
///
/// Ties in score go to the lower price, then the smaller `offer_id`, so the
/// same input always ranks the same way.
pub fn rank_for(flights: &[Flight], priority: Priority) -> Option<PriorityPicks> {
    let set = anchors(flights)?;
    let mut scores: Vec<(usize, f64)> = flights
        .iter()
        .enumerate()
        .map(|(index, flight)| (index, score(costs(flight, set), priority)))
        .collect();
    scores.sort_by(|(ia, sa), (ib, sb)| {
        sa.total_cmp(sb)
            .then_with(|| flights[*ia].price.total_cmp(&flights[*ib].price))
            .then_with(|| flights[*ia].offer_id.cmp(&flights[*ib].offer_id))
    });
    let best: Vec<Flight> =
        scores.iter().take(BEST_FOR_YOU).map(|(index, _)| flights[*index].clone()).collect();
    // The anchors stay so the traveller can see what the priority costs.
    // Each is the true extreme of the whole set or it is absent: when the
    // cheapest flight is already under Best for you, there is no Cheapest
    // heading, never the next fare down wearing its name.
    let shown = |flight: &Flight| best.iter().any(|held| held.offer_id == flight.offer_id);
    let cheapest = flights
        .iter()
        .min_by(|a, b| a.price.total_cmp(&b.price).then_with(|| a.offer_id.cmp(&b.offer_id)))
        .filter(|flight| !shown(flight))
        .cloned();
    let fastest = flights
        .iter()
        .filter(|flight| flight.total_minutes.is_some())
        .min_by(|a, b| {
            a.total_minutes
                .cmp(&b.total_minutes)
                .then_with(|| a.price.total_cmp(&b.price))
                .then_with(|| a.offer_id.cmp(&b.offer_id))
        })
        .filter(|flight| {
            !shown(flight) && cheapest.as_ref().is_none_or(|held| held.offer_id != flight.offer_id)
        })
        .cloned();
    Some(PriorityPicks { priority, best, cheapest, fastest })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::{PriceStatus, Source};

    /// A local timestamp on a fixed day, so tests read `at("05:00")`.
    fn at(time: &str) -> String {
        format!("2026-12-29T{time}:00")
    }

    /// Legs with the given stop counts and comfortable times, so only the
    /// stops vary.
    fn legs(stops: &[u32]) -> Vec<(u32, String, String)> {
        stops.iter().map(|&count| (count, at("10:00"), at("12:00"))).collect()
    }

    /// One offer; everything the ranking does not read is a fixed value.
    fn flight(id: &str, price: f64, minutes: Option<u32>, legs: &[(u32, String, String)]) -> Flight {
        Flight {
            offer_id: id.to_string(),
            source: Source::Duffel,
            price_status: PriceStatus::Bookable,
            self_transfer: false,
            airline: "Test Air".to_string(),
            price,
            currency: "EUR".to_string(),
            legs: legs
                .iter()
                .map(|(stops, departs, arrives)| Leg {
                    origin: "AMS".to_string(),
                    destination: "HKG".to_string(),
                    departing_at_local: departs.clone(),
                    arriving_at_local: arrives.clone(),
                    duration_minutes: None,
                    duration: None,
                    stops: *stops,
                    flights: vec!["TA100".to_string()],
                    connections: Vec::new(),
                    itinerary: "AMS 10:00 \u{2718} HKG 12:00".to_string(),
                })
                .collect(),
            total_minutes: minutes,
            total_duration: minutes.map(|m| format!("{}h {:02}m", m / 60, m % 60)),
            checked_bags: None,
            carry_on_bags: None,
            expires_at: None,
        }
    }

    /// Floats are compared with a tolerance, never `==`.
    #[track_caller]
    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-9, "expected {expected}, got {actual}");
    }

    /// The stops cost of legs with the given stop counts.
    fn stops_cost_of(counts: &[u32]) -> f64 {
        let one = [flight("x", 100.0, Some(600), &legs(counts))];
        let set = anchors(&one).expect("one flight anchors");
        costs(&one[0], set).stops
    }

    /// The hours cost of one leg leaving at `departs` and landing at `arrives`.
    fn hours_cost_of(departs: &str, arrives: &str) -> f64 {
        let one = [flight("x", 100.0, Some(600), &[(0, at(departs), at(arrives))])];
        let set = anchors(&one).expect("one flight anchors");
        costs(&one[0], set).hours
    }

    #[test]
    fn a_priority_round_trips_through_its_string_and_its_code() {
        assert_eq!(Priority::ALL.len(), 4);
        for priority in Priority::ALL {
            assert_eq!(Priority::parse(priority.as_str()), Some(priority));
            assert_eq!(Priority::from_code(priority.code()), Some(priority));
        }
        assert_eq!(Priority::parse("balanced"), None);
        assert_eq!(Priority::from_code('b'), None);
        // The exact words on the button, in the sentence, on the wire and in
        // the callback data, pinned.
        assert_eq!(
            Priority::ALL.map(Priority::label),
            ["Cheaper", "Faster", "Fewer stops", "Better hours"]
        );
        assert_eq!(
            Priority::ALL.map(Priority::phrase),
            ["a lower price", "a shorter journey", "fewer stops", "better hours"]
        );
        assert_eq!(
            Priority::ALL.map(Priority::as_str),
            ["cheaper", "faster", "fewer_stops", "better_hours"]
        );
        assert_eq!(Priority::ALL.map(Priority::code), ['c', 'f', 's', 'h']);
    }

    #[test]
    fn price_and_time_are_measured_from_the_best_and_are_not_capped() {
        let flights = vec![
            flight("a", 100.0, Some(600), &legs(&[0])),
            flight("b", 150.0, Some(900), &legs(&[0])),
            flight("c", 500.0, Some(600), &legs(&[0])),
        ];
        let set = anchors(&flights).expect("three flights anchor");
        assert_close(set.cheapest, 100.0);
        assert_eq!(set.quickest_minutes, Some(600));
        assert_close(costs(&flights[0], set).price, 0.0);
        assert_close(costs(&flights[1], set).price, 0.5);
        assert_close(costs(&flights[2], set).price, 4.0);
        assert_close(costs(&flights[0], set).time, 0.0);
        assert_close(costs(&flights[1], set).time, 0.5);
    }

    #[test]
    fn a_flight_with_no_duration_costs_one_on_time_and_none_stating_one_costs_nothing() {
        let flights = vec![
            flight("a", 100.0, Some(600), &legs(&[0])),
            flight("b", 100.0, None, &legs(&[0])),
        ];
        let set = anchors(&flights).expect("two flights anchor");
        assert_eq!(set.quickest_minutes, Some(600));
        assert_close(costs(&flights[1], set).time, 1.0);

        let silent = vec![flight("a", 100.0, None, &[]), flight("b", 200.0, None, &[])];
        let set = anchors(&silent).expect("two flights anchor");
        assert_eq!(set.quickest_minutes, None);
        assert_close(costs(&silent[0], set).time, 0.0);
        assert_close(costs(&silent[1], set).time, 0.0);
    }

    #[test]
    fn stops_count_both_directions() {
        assert_close(stops_cost_of(&[0, 0]), 0.0);
        assert_close(stops_cost_of(&[1, 0]), 0.25);
        assert_close(stops_cost_of(&[1, 1]), 0.5);
        assert_close(stops_cost_of(&[2, 2]), 1.0);
        assert_close(stops_cost_of(&[3, 3]), 1.0);
    }

    #[test]
    fn hours_cost_nothing_inside_the_window_and_one_four_hours_out() {
        // Departures: the window is 07:00 to 22:00.
        assert_close(hours_cost_of("07:00", "12:00"), 0.0);
        assert_close(hours_cost_of("22:00", "12:00"), 0.0);
        assert_close(hours_cost_of("06:00", "12:00"), 0.25);
        assert_close(hours_cost_of("05:00", "12:00"), 0.5);
        assert_close(hours_cost_of("03:00", "12:00"), 1.0);
        assert_close(hours_cost_of("23:00", "12:00"), 0.25);
        assert_close(hours_cost_of("02:00", "12:00"), 1.0);
        // Arrivals: the window opens an hour earlier, at 06:00.
        assert_close(hours_cost_of("10:00", "06:00"), 0.0);
        assert_close(hours_cost_of("10:00", "22:00"), 0.0);
        assert_close(hours_cost_of("10:00", "23:30"), 0.375);
        assert_close(hours_cost_of("10:00", "05:00"), 0.25);
    }

    #[test]
    fn hours_take_the_worst_moment_of_any_leg_and_skip_what_does_not_parse() {
        // The way out is comfortable but the way back leaves at 05:00.
        let one =
            [flight("x", 100.0, Some(600), &[(0, at("10:00"), at("12:00")), (0, at("05:00"), at("12:00"))])];
        let set = anchors(&one).expect("one flight anchors");
        assert_close(costs(&one[0], set).hours, 0.5);

        // A time that does not parse is skipped, never guessed.
        let unreadable =
            [(String::new(), at("12:00")), (at("10:00"), String::new()), ("2026-12-29".to_string(), at("ab:cd"))];
        for (departs, arrives) in unreadable {
            let one = [flight("y", 100.0, Some(600), &[(0, departs, arrives)])];
            let set = anchors(&one).expect("one flight anchors");
            assert_close(costs(&one[0], set).hours, 0.0);
        }
    }

    #[test]
    fn the_chosen_dimension_weighs_more_and_hours_less_than_the_rest() {
        let one_stop = Costs { price: 0.0, time: 0.0, stops: 0.5, hours: 0.0 };
        assert_close(score(one_stop, Priority::FewerStops), 0.5 * PRIORITY_WEIGHT);
        assert_close(score(one_stop, Priority::Cheaper), 0.5);
        let late = Costs { price: 0.0, time: 0.0, stops: 0.0, hours: 0.5 };
        assert_close(score(late, Priority::BetterHours), 0.5 * HOURS_WEIGHT);
        assert_close(score(late, Priority::Faster), 0.5);
        const { assert!(HOURS_WEIGHT < PRIORITY_WEIGHT) };
    }

    #[test]
    fn under_fewer_stops_a_nonstop_beats_a_one_stop_at_the_same_price() {
        let flights = vec![
            flight("one-stop", 500.0, Some(600), &legs(&[1, 1])),
            flight("nonstop", 500.0, Some(600), &legs(&[0, 0])),
        ];
        let picks = rank_for(&flights, Priority::FewerStops).expect("two flights rank");
        assert_eq!(picks.best.len(), 2);
        assert_eq!(picks.best[0].offer_id, "nonstop");
        assert_eq!(picks.best[1].offer_id, "one-stop");
    }

    #[test]
    fn under_cheaper_a_nonstop_at_double_the_price_does_not_beat_the_cheapest() {
        let flights = vec![
            flight("nonstop", 1000.0, Some(600), &legs(&[0, 0])),
            flight("cheapest", 500.0, Some(600), &legs(&[1, 1])),
        ];
        let picks = rank_for(&flights, Priority::Cheaper).expect("two flights rank");
        assert_eq!(picks.best[0].offer_id, "cheapest");
    }

    #[test]
    fn the_measured_hong_kong_search_ranks_as_the_spec_says() {
        let flights = vec![
            flight("china-southern", 616.67, Some(2210), &legs(&[1, 1])),
            flight("lufthansa", 814.30, Some(1865), &legs(&[1, 1])),
            flight("cathay", 1272.96, Some(1565), &legs(&[0, 0])),
            flight("air-france", 870.00, Some(1745), &legs(&[1, 0])),
        ];
        let picks = rank_for(&flights, Priority::FewerStops).expect("four flights rank");
        assert_eq!(picks.priority, Priority::FewerStops);
        let best: Vec<&str> = picks.best.iter().map(|flight| flight.offer_id.as_str()).collect();
        assert_eq!(best, ["air-france", "cathay", "lufthansa"]);
        assert_eq!(picks.cheapest.as_ref().map(|flight| flight.offer_id.as_str()), Some("china-southern"));
        assert!(picks.fastest.is_none());
    }

    #[test]
    fn dominance_needs_all_four() {
        let flights = vec![
            flight("base", 500.0, Some(600), &legs(&[1, 1])),
            flight("roomier", 600.0, Some(700), &legs(&[0, 0])),
            flight(
                "worst",
                700.0,
                Some(800),
                &[(2, at("03:00"), at("12:00")), (2, at("13:00"), at("15:00"))],
            ),
            flight("twin", 550.0, Some(650), &legs(&[1, 0])),
            flight("twin", 550.0, Some(650), &legs(&[1, 0])),
        ];
        let kept = undominated(flights);
        let ids: Vec<&str> = kept.iter().map(|flight| flight.offer_id.as_str()).collect();
        // Dearer and slower, but with fewer stops, survives; worse on all
        // four is dropped; two identical rows both survive.
        assert_eq!(ids, ["base", "roomier", "twin", "twin"]);
    }

    #[test]
    fn no_flight_is_shown_twice_and_the_anchors_skip_what_best_already_holds() {
        let flights = vec![
            flight("a", 100.0, Some(600), &legs(&[0, 0])),
            flight("b", 110.0, Some(610), &legs(&[0, 0])),
            flight("c", 120.0, Some(620), &legs(&[0, 0])),
            flight("d", 500.0, Some(900), &legs(&[1, 1])),
            flight("e", 600.0, Some(1000), &legs(&[1, 1])),
        ];
        let picks = rank_for(&flights, Priority::Cheaper).expect("five flights rank");
        let best: Vec<&str> = picks.best.iter().map(|flight| flight.offer_id.as_str()).collect();
        assert_eq!(best, ["a", "b", "c"]);
        // The cheapest and the fastest of all are already in `best`, so
        // there is no anchor: the 500 fare is not "Cheapest" for being the
        // cheapest one left over.
        assert!(picks.cheapest.is_none());
        assert!(picks.fastest.is_none());
        let all = picks.all();
        let shown: Vec<&str> = all.iter().map(|flight| flight.offer_id.as_str()).collect();
        assert_eq!(shown, ["a", "b", "c"]);
    }

    #[test]
    fn an_anchor_is_the_true_extreme_or_it_is_absent() {
        // Five nonstops and one cheap, slow, two-stop fare. Fewer stops
        // keeps the cheap one out of the best three, so it is the anchor.
        let flights = vec![
            flight("slow", 80.0, Some(2000), &legs(&[2, 2])),
            flight("a", 300.0, Some(600), &legs(&[0, 0])),
            flight("b", 310.0, Some(590), &legs(&[0, 0])),
            flight("c", 320.0, Some(580), &legs(&[0, 0])),
            flight("d", 330.0, Some(570), &legs(&[0, 0])),
        ];
        let picks = rank_for(&flights, Priority::FewerStops).expect("five flights rank");
        assert!(picks.best.iter().all(|f| f.offer_id != "slow"));
        assert_eq!(picks.cheapest.as_ref().map(|f| f.offer_id.as_str()), Some("slow"));
        // The quickest of all is `d`. It is shown under Fastest only if the
        // best three left it out; otherwise the heading is not drawn.
        let d_in_best = picks.best.iter().any(|f| f.offer_id == "d");
        assert_eq!(picks.fastest.as_ref().map(|f| f.offer_id.as_str()), (!d_in_best).then_some("d"));
        for anchor in [&picks.cheapest, &picks.fastest].into_iter().flatten() {
            assert!(picks.best.iter().all(|f| f.offer_id != anchor.offer_id), "nothing twice");
        }
    }

    #[test]
    fn ties_go_to_the_lower_price_and_then_the_smaller_id() {
        // The same score two ways: a fare a quarter above cheapest against
        // a journey half again as long. The lower price wins.
        let flights = vec![
            flight("dear", 125.0, Some(600), &legs(&[0])),
            flight("cheap", 100.0, Some(900), &legs(&[0])),
        ];
        let picks = rank_for(&flights, Priority::Cheaper).expect("two flights rank");
        assert_eq!(picks.best[0].offer_id, "cheap");
        assert_eq!(picks.best[1].offer_id, "dear");

        // The same score at the same price: the smaller id wins.
        let flights = vec![
            flight("m", 100.0, Some(600), &legs(&[0])),
            flight("a", 100.0, Some(600), &legs(&[0])),
        ];
        let picks = rank_for(&flights, Priority::Cheaper).expect("two flights rank");
        assert_eq!(picks.best[0].offer_id, "a");
        assert_eq!(picks.best[1].offer_id, "m");
    }

    #[test]
    fn an_empty_set_ranks_to_nothing() {
        assert!(anchors(&[]).is_none());
        assert!(undominated(Vec::new()).is_empty());
        assert!(rank_for(&[], Priority::Cheaper).is_none());
    }
}
