//! The words of a re-ranked answer.
//!
//! A tap on a priority chip is answered here, by Rust, not by the model:
//! no new search, no provider call, an instant reply. The message therefore
//! has to be built from the ranked flights in fixed English wording — the
//! model's own answers stay in the traveller's language, but this one never
//! sees the model.

use crate::tools::duffel::{Flight, Leg, PriceStatus};
use crate::tools::priority::PriorityPicks;

/// The whole message a tap is answered with. English.
///
/// One line naming the priority, then the groups that hold flights — a
/// heading with nothing under it is left out — then the fixed last line,
/// each part separated from the next by a blank line.
pub fn render(picks: &PriorityPicks) -> String {
    let mut groups = vec![format!("Ranked for {}", picks.priority.phrase())];
    if !picks.best.is_empty() {
        let mut best = String::from("Best for you");
        for flight in &picks.best {
            best.push('\n');
            best.push_str(&flight_lines(flight));
        }
        groups.push(best);
    }
    if let Some(flight) = &picks.cheapest {
        groups.push(format!("Cheapest\n{}", flight_lines(flight)));
    }
    if let Some(flight) = &picks.fastest {
        groups.push(format!("Fastest\n{}", flight_lines(flight)));
    }
    groups.push(String::from("Prices can change; nothing is booked."));
    groups.join("\n\n")
}

/// One flight: a line of facts, then one itinerary line per leg.
///
/// Only the parts that say something are joined, so a missing duration
/// leaves no gap and every `·` has words on both sides. The itinerary
/// lines are printed unchanged: retyping a departure time is how one gets
/// misquoted.
pub fn flight_lines(flight: &Flight) -> String {
    let mut first = format!("{}, {}", flight.airline, price_part(flight));
    if let Some(stops) = stops_part(&flight.legs) {
        first.push_str(" · ");
        first.push_str(&stops);
    }
    if let Some(duration) = flight.total_duration.as_deref() {
        first.push_str(" · ");
        first.push_str(duration);
    }
    if flight.checked_bags == Some(0) {
        first.push_str(" · no checked bag");
    }
    if flight.self_transfer {
        first.push_str(" · separate tickets");
    }
    let mut lines = first;
    for leg in &flight.legs {
        lines.push('\n');
        lines.push_str(&leg.itinerary);
    }
    lines
}

/// The price as a reply may state it: a bookable fare is a plain number,
/// every other status says "from" and names what kind of number it is.
fn price_part(flight: &Flight) -> String {
    let amount = format!("{} {:.2}", flight.currency, flight.price);
    match flight.price_status {
        PriceStatus::Bookable => amount,
        PriceStatus::Live => format!("from {amount} (live price, not payable here)"),
        PriceStatus::Approximate => format!("from {amount} (approximate)"),
        PriceStatus::Unconfirmed => format!("from {amount} (unconfirmed)"),
    }
}

/// How the stops read. Two equal legs share one phrase — "1 stop each way"
/// rather than the same count twice — and anything longer is read leg by
/// leg, since a third leg is neither out nor back.
fn stops_part(legs: &[Leg]) -> Option<String> {
    match legs {
        [] => None,
        [one] => Some(one_leg(one.stops)),
        [out, back] if out.stops == back.stops => Some(match out.stops {
            0 => "direct both ways".to_string(),
            1 => "1 stop each way".to_string(),
            stops => format!("{stops} stops each way"),
        }),
        [out, back] => Some(format!("{} out, {} back", one_leg(out.stops), one_leg(back.stops))),
        many => Some(many.iter().map(|leg| one_leg(leg.stops)).collect::<Vec<_>>().join(", ")),
    }
}

/// One leg's stops on their own: "direct", "1 stop", "2 stops".
fn one_leg(stops: u32) -> String {
    match stops {
        0 => "direct".to_string(),
        1 => "1 stop".to_string(),
        stops => format!("{stops} stops"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::Source;
    use crate::tools::priority::Priority;

    fn leg(stops: u32, itinerary: &str) -> Leg {
        Leg {
            origin: "AMS".to_string(),
            destination: "HKG".to_string(),
            departing_at_local: String::new(),
            arriving_at_local: String::new(),
            duration_minutes: None,
            duration: None,
            stops,
            flights: Vec::new(),
            connections: Vec::new(),
            itinerary: itinerary.to_string(),
        }
    }

    fn flight(airline: &str, price: f64, status: PriceStatus, legs: Vec<Leg>) -> Flight {
        Flight {
            offer_id: format!("{airline}-{price:.0}"),
            source: Source::Duffel,
            price_status: status,
            self_transfer: false,
            airline: airline.to_string(),
            price,
            currency: "EUR".to_string(),
            legs,
            total_minutes: None,
            total_duration: None,
            checked_bags: None,
            carry_on_bags: None,
            expires_at: None,
        }
    }

    #[test]
    fn a_return_with_all_three_headings() {
        let mut best = flight(
            "Air France",
            870.0,
            PriceStatus::Approximate,
            vec![
                leg(1, "AMS 10:25 26.02 ✈ CDG 1h 30m ✈ HKG 07:05 27.02"),
                leg(0, "HKG 12:40 12.03 ✈ AMS 18:55 12.03"),
            ],
        );
        best.total_duration = Some("29h 5m".to_string());
        let mut cheapest = flight(
            "China Southern Airlines",
            616.67,
            PriceStatus::Bookable,
            vec![
                leg(1, "AMS 22:10 26.02 ✈ CAN 3h 05m ✈ HKG 20:35 27.02"),
                leg(1, "HKG 00:25 12.03 ✈ CAN 2h 40m ✈ AMS 07:15 12.03"),
            ],
        );
        cheapest.total_duration = Some("36h 50m".to_string());
        cheapest.checked_bags = Some(0);
        let mut fastest = flight(
            "Cathay Pacific",
            1272.96,
            PriceStatus::Bookable,
            vec![
                leg(0, "AMS 13:20 26.02 ✈ HKG 07:25 27.02"),
                leg(0, "HKG 00:40 12.03 ✈ AMS 06:45 12.03"),
            ],
        );
        fastest.total_duration = Some("26h 5m".to_string());
        let picks = PriorityPicks {
            priority: Priority::FewerStops,
            best: vec![best],
            cheapest: Some(cheapest),
            fastest: Some(fastest),
        };
        assert_eq!(
            render(&picks),
            "Ranked for fewer stops\n\
             \n\
             Best for you\n\
             Air France, from EUR 870.00 (approximate) · 1 stop out, direct back · 29h 5m\n\
             AMS 10:25 26.02 ✈ CDG 1h 30m ✈ HKG 07:05 27.02\n\
             HKG 12:40 12.03 ✈ AMS 18:55 12.03\n\
             \n\
             Cheapest\n\
             China Southern Airlines, EUR 616.67 · 1 stop each way · 36h 50m · no checked bag\n\
             AMS 22:10 26.02 ✈ CAN 3h 05m ✈ HKG 20:35 27.02\n\
             HKG 00:25 12.03 ✈ CAN 2h 40m ✈ AMS 07:15 12.03\n\
             \n\
             Fastest\n\
             Cathay Pacific, EUR 1272.96 · direct both ways · 26h 5m\n\
             AMS 13:20 26.02 ✈ HKG 07:25 27.02\n\
             HKG 00:40 12.03 ✈ AMS 06:45 12.03\n\
             \n\
             Prices can change; nothing is booked."
        );
    }

    #[test]
    fn a_one_way_says_direct_or_counts_its_stops() {
        let mut direct = flight(
            "KLM",
            199.0,
            PriceStatus::Bookable,
            vec![leg(0, "AMS 09:05 26.02 ✈ HKG 07:55 27.02")],
        );
        direct.total_duration = Some("11h 50m".to_string());
        let mut stopping = flight(
            "Lufthansa",
            149.5,
            PriceStatus::Bookable,
            vec![leg(2, "AMS 18:40 26.02 ✈ FRA 1h 10m ✈ PEK 2h 05m ✈ HKG 18:20 27.02")],
        );
        stopping.total_duration = Some("22h 40m".to_string());
        let picks = PriorityPicks {
            priority: Priority::Cheaper,
            best: vec![direct, stopping],
            cheapest: None,
            fastest: None,
        };
        assert_eq!(
            render(&picks),
            "Ranked for a lower price\n\
             \n\
             Best for you\n\
             KLM, EUR 199.00 · direct · 11h 50m\n\
             AMS 09:05 26.02 ✈ HKG 07:55 27.02\n\
             Lufthansa, EUR 149.50 · 2 stops · 22h 40m\n\
             AMS 18:40 26.02 ✈ FRA 1h 10m ✈ PEK 2h 05m ✈ HKG 18:20 27.02\n\
             \n\
             Prices can change; nothing is booked."
        );
    }

    #[test]
    fn each_price_status_has_its_own_words() {
        let mut bookable = flight(
            "KLM",
            100.0,
            PriceStatus::Bookable,
            vec![leg(0, "AMS 09:05 26.02 ✈ LHR 09:20 26.02")],
        );
        bookable.total_duration = Some("1h 15m".to_string());
        let mut live = flight(
            "Emirates",
            83.36,
            PriceStatus::Live,
            vec![leg(0, "AMS 14:30 26.02 ✈ DXB 23:55 26.02")],
        );
        live.total_duration = Some("6h 25m".to_string());
        let mut approximate = flight(
            "Air France",
            120.0,
            PriceStatus::Approximate,
            vec![leg(1, "AMS 10:25 26.02 ✈ CDG 1h 30m ✈ HKG 07:05 27.02")],
        );
        approximate.total_duration = Some("15h 40m".to_string());
        let mut unconfirmed = flight(
            "China Southern Airlines",
            90.0,
            PriceStatus::Unconfirmed,
            vec![leg(1, "AMS 22:10 26.02 ✈ CAN 3h 05m ✈ HKG 20:35 27.02")],
        );
        unconfirmed.total_duration = Some("17h 25m".to_string());
        let picks = PriorityPicks {
            priority: Priority::Cheaper,
            best: vec![bookable, live],
            cheapest: Some(approximate),
            fastest: Some(unconfirmed),
        };
        assert_eq!(
            render(&picks),
            "Ranked for a lower price\n\
             \n\
             Best for you\n\
             KLM, EUR 100.00 · direct · 1h 15m\n\
             AMS 09:05 26.02 ✈ LHR 09:20 26.02\n\
             Emirates, from EUR 83.36 (live price, not payable here) · direct · 6h 25m\n\
             AMS 14:30 26.02 ✈ DXB 23:55 26.02\n\
             \n\
             Cheapest\n\
             Air France, from EUR 120.00 (approximate) · 1 stop · 15h 40m\n\
             AMS 10:25 26.02 ✈ CDG 1h 30m ✈ HKG 07:05 27.02\n\
             \n\
             Fastest\n\
             China Southern Airlines, from EUR 90.00 (unconfirmed) · 1 stop · 17h 25m\n\
             AMS 22:10 26.02 ✈ CAN 3h 05m ✈ HKG 20:35 27.02\n\
             \n\
             Prices can change; nothing is booked."
        );
    }

    #[test]
    fn a_fare_with_no_checked_bag_and_one_on_separate_tickets_say_so() {
        let mut no_bag = flight(
            "Ryanair",
            49.99,
            PriceStatus::Bookable,
            vec![leg(0, "AMS 07:10 26.02 ✈ STN 07:15 26.02")],
        );
        no_bag.total_duration = Some("1h 05m".to_string());
        no_bag.checked_bags = Some(0);
        let mut transfer = flight(
            "Wizz Air",
            79.0,
            PriceStatus::Approximate,
            vec![leg(1, "AMS 06:00 26.02 ✈ BUD 2h 10m ✈ HKG 08:40 27.02")],
        );
        transfer.total_duration = Some("19h 40m".to_string());
        transfer.self_transfer = true;
        // Says nothing about bags: the offer did not say, which is not the
        // same as none included.
        let mut plain = flight(
            "KLM",
            129.0,
            PriceStatus::Bookable,
            vec![leg(0, "AMS 09:05 26.02 ✈ LHR 09:20 26.02")],
        );
        plain.total_duration = Some("1h 15m".to_string());
        let picks = PriorityPicks {
            priority: Priority::Faster,
            best: vec![no_bag],
            cheapest: Some(transfer),
            fastest: Some(plain),
        };
        assert_eq!(
            render(&picks),
            "Ranked for a shorter journey\n\
             \n\
             Best for you\n\
             Ryanair, EUR 49.99 · direct · 1h 05m · no checked bag\n\
             AMS 07:10 26.02 ✈ STN 07:15 26.02\n\
             \n\
             Cheapest\n\
             Wizz Air, from EUR 79.00 (approximate) · 1 stop · 19h 40m · separate tickets\n\
             AMS 06:00 26.02 ✈ BUD 2h 10m ✈ HKG 08:40 27.02\n\
             \n\
             Fastest\n\
             KLM, EUR 129.00 · direct · 1h 15m\n\
             AMS 09:05 26.02 ✈ LHR 09:20 26.02\n\
             \n\
             Prices can change; nothing is booked."
        );
    }

    #[test]
    fn a_missing_duration_leaves_its_part_out() {
        let flight = flight(
            "KLM",
            100.0,
            PriceStatus::Bookable,
            vec![leg(0, "AMS 09:05 26.02 ✈ LHR 09:20 26.02")],
        );
        let picks = PriorityPicks {
            priority: Priority::BetterHours,
            best: vec![flight],
            cheapest: None,
            fastest: None,
        };
        assert_eq!(
            render(&picks),
            "Ranked for better hours\n\
             \n\
             Best for you\n\
             KLM, EUR 100.00 · direct\n\
             AMS 09:05 26.02 ✈ LHR 09:20 26.02\n\
             \n\
             Prices can change; nothing is booked."
        );
    }

    #[test]
    fn a_heading_with_nothing_under_it_is_left_out() {
        let mut best = flight(
            "KLM",
            199.0,
            PriceStatus::Bookable,
            vec![leg(0, "AMS 09:05 26.02 ✈ HKG 07:55 27.02")],
        );
        best.total_duration = Some("11h 50m".to_string());
        let picks = PriorityPicks {
            priority: Priority::FewerStops,
            best: vec![best],
            cheapest: None,
            fastest: None,
        };
        assert_eq!(
            render(&picks),
            "Ranked for fewer stops\n\
             \n\
             Best for you\n\
             KLM, EUR 199.00 · direct · 11h 50m\n\
             AMS 09:05 26.02 ✈ HKG 07:55 27.02\n\
             \n\
             Prices can change; nothing is booked."
        );
    }

    #[test]
    fn the_first_line_names_the_priority() {
        for (priority, phrase) in [
            (Priority::Cheaper, "a lower price"),
            (Priority::Faster, "a shorter journey"),
            (Priority::FewerStops, "fewer stops"),
            (Priority::BetterHours, "better hours"),
        ] {
            let picks = PriorityPicks {
                priority,
                best: Vec::new(),
                cheapest: None,
                fastest: None,
            };
            assert_eq!(
                render(&picks),
                format!("Ranked for {phrase}\n\nPrices can change; nothing is booked."),
                "{priority:?} names itself on the first line"
            );
        }
    }
}
