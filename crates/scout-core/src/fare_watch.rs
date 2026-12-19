//! What a fare watch decides, and what it says.
//!
//! A fare watch is read once a day from a calendar of departure dates, and a
//! candidate is confirmed by an exact search before anything is sent. This
//! file is the pure part: which dates are asked for, what a calendar comes
//! to, which dates are confirmed, what a check writes, and every sentence a
//! watch can say. No I/O, no store calls, no async. The daily pass is in
//! `fare_watch_pass.rs`; the rows are in `store/fare_watches.rs`.

use crate::store::FareWatch;

/// Live fare watches an account may hold. Each check is billed, so fares are
/// capped below the ten watches of both kinds an account holds together.
pub(crate) const MAX_LIVE_FARES: i64 = 5;
/// How far under the first fare a drop watch tells its owner, in per cent.
pub(crate) const DROP_PERCENT: i64 = 15;
/// A neighbour is offered when it is cheaper by this share and this much.
/// Both must hold: a share alone names pennies on a dear fare, an amount
/// alone names noise on a cheap one.
pub(crate) const WORTH_MOVING_PERCENT: i64 = 10;
pub(crate) const WORTH_MOVING_AMOUNT: f64 = 15.0;
/// Days either side of exact dates that the daily calendar covers.
pub(crate) const NEIGHBOUR_DAYS: i64 = 15;
/// The outbox key suffix of the other-dates message, `watch:<id>:offer`.
/// The store writes the key; the word lives here so there is one of it.
#[allow(dead_code)]
pub(crate) const OFFER: &str = "offer";

/// One priced departure date off a calendar.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DayFare {
    pub depart: chrono::NaiveDate,
    pub back: Option<chrono::NaiveDate>,
    pub amount: f64,
}

/// What one daily request came to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FareReading {
    /// The watched fare, and for exact dates the other days of the calendar.
    Price { own: DayFare, neighbours: Vec<DayFare> },
    Unreadable(String),
    Failed(String),
}

/// A flight a confirming search found, as a message names it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Found {
    pub depart: chrono::NaiveDate,
    pub back: Option<chrono::NaiveDate>,
    pub price: f64,
    pub bookable: bool,
    pub airline: String,
    /// "KL1693 06:55–09:05", one per leg, already tidied.
    pub legs: Vec<String>,
    pub link: Option<String>,
    /// The `ExactFares::name` that found it.
    pub by: &'static str,
}

/// The dates a calendar is asked for today: `(start, end)`, or `None`
/// when every watched departure has passed.
pub(crate) fn calendar_span(
    watch: &FareWatch,
    today: chrono::NaiveDate,
) -> Option<(chrono::NaiveDate, chrono::NaiveDate)> {
    let tomorrow = today + chrono::Duration::days(1);
    if watch.depart_to < tomorrow {
        return None;
    }
    if !watch.is_exact() {
        // A window is asked for as it stands, less the days gone by.
        return Some((watch.depart_from.max(tomorrow), watch.depart_to));
    }
    // Exact dates sit in the middle of 31, moved later where the month
    // would begin before tomorrow, so the user's own date is always in it.
    let start = (watch.depart_from - chrono::Duration::days(NEIGHBOUR_DAYS)).max(tomorrow);
    Some((start, start + chrono::Duration::days(2 * NEIGHBOUR_DAYS)))
}

/// The length of stay sent with the calendar, for either shape.
pub(crate) fn stay_of(watch: &FareWatch) -> Option<i64> {
    match (watch.is_exact(), watch.return_date) {
        (true, Some(back)) => Some((back - watch.depart_from).num_days()),
        (true, None) => None,
        (false, _) => watch.stay_days,
    }
}

/// The fare a watch is told at or under, in its currency.
pub(crate) fn threshold(target: Option<f64>, first_price: f64) -> f64 {
    match target {
        Some(target) => target,
        // In cents, rounded down: a drop of fifteen per cent is at least that.
        None => ((first_price * 100.0).round() as i64 * (100 - DROP_PERCENT) / 100) as f64 / 100.0,
    }
}

/// A calendar's days as a reading of this watch.
pub(crate) fn read_calendar(
    watch_from: chrono::NaiveDate,
    watch_to: chrono::NaiveDate,
    currency: &str,
    days: &[crate::tools::ignav::CalendarDay],
) -> FareReading {
    let want = currency.to_uppercase();
    let mut kept: Vec<DayFare> = Vec::new();
    let mut saw_other_currency = false;
    for day in days {
        let Some(amount) = day.cheapest else { continue };
        // A fare that is not a positive amount is no fare, whatever the row says.
        if !amount.is_finite() || amount <= 0.0 {
            continue;
        }
        let theirs = day.currency.as_deref().map(|c| c.to_uppercase());
        if theirs.as_deref() != Some(want.as_str()) {
            // Priced, but not in the watch's currency. Scout does not convert.
            saw_other_currency = true;
            continue;
        }
        let Ok(depart) = chrono::NaiveDate::parse_from_str(&day.date, "%Y-%m-%d") else {
            continue;
        };
        let back = match &day.return_date {
            None => None,
            // A return that will not parse leaves the day unusable: a day
            // trip is not the same journey as a return, so it is dropped
            // rather than read as a one-way.
            Some(back) => match chrono::NaiveDate::parse_from_str(back, "%Y-%m-%d") {
                Ok(back) => Some(back),
                Err(_) => continue,
            },
        };
        kept.push(DayFare { depart, back, amount });
    }
    if kept.is_empty() {
        if saw_other_currency {
            return FareReading::Unreadable("Ignav priced it only in another currency".to_string());
        }
        return FareReading::Unreadable("Ignav priced none of the dates".to_string());
    }
    // Cheapest first, the earliest where two come to the same cents.
    let cents = |a: f64| (a * 100.0).round() as i64;
    if watch_from != watch_to {
        let mut inside: Vec<DayFare> =
            kept.into_iter().filter(|d| d.depart >= watch_from && d.depart <= watch_to).collect();
        if inside.is_empty() {
            return FareReading::Unreadable("Ignav priced none of the dates".to_string());
        }
        inside.sort_by(|a, b| cents(a.amount).cmp(&cents(b.amount)).then(a.depart.cmp(&b.depart)));
        let mut days = inside.into_iter();
        // One inside was just shown, so there is a first.
        let own = days.next().expect("a window with a priced day inside");
        FareReading::Price { own, neighbours: days.collect() }
    } else {
        let own = kept.iter().find(|d| d.depart == watch_from).cloned();
        let Some(own) = own else {
            return FareReading::Unreadable("Ignav priced no fare for the dates watched".to_string());
        };
        let mut neighbours: Vec<DayFare> = kept.into_iter().filter(|d| d.depart != watch_from).collect();
        neighbours.sort_by(|a, b| cents(a.amount).cmp(&cents(b.amount)).then(a.depart.cmp(&b.depart)));
        FareReading::Price { own, neighbours }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Candidates {
    pub hits: Vec<DayFare>,
    pub offer: Option<DayFare>,
}

pub(crate) fn worth_moving(neighbour: f64, own: f64) -> bool {
    let cents = |a: f64| (a * 100.0).round() as i64;
    let saved = cents(own) - cents(neighbour);
    saved >= cents(WORTH_MOVING_AMOUNT) && saved * 100 >= cents(own) * WORTH_MOVING_PERCENT
}

/// The dates to confirm at this check, cheapest first, two at most:
/// `(hit candidates, a neighbour to offer)`.
pub(crate) fn candidates(watch: &FareWatch, reading: &FareReading) -> Candidates {
    let FareReading::Price { own, neighbours } = reading else { return Candidates::default() };
    let limit = threshold(watch.target, watch.first_price);
    let under = |d: &DayFare| crate::watch::at_or_under(d.amount, limit);
    if !watch.is_exact() {
        // Every date of a window is the user's own: the cheapest is the
        // hit, and the next is tried when it does not confirm.
        let hits = std::iter::once(own).chain(neighbours).filter(|d| under(d)).take(2).cloned().collect();
        return Candidates { hits, offer: None };
    }
    let cheaper = neighbours.iter().find(|d| worth_moving(d.amount, own.amount));
    if under(own) {
        // The second search goes to the neighbour worth naming beside the hit.
        return Candidates { hits: std::iter::once(own.clone()).chain(cheaper.cloned()).collect(), offer: None };
    }
    let offer = cheaper.filter(|d| under(d) && watch.offered.is_none()).cloned();
    Candidates { hits: Vec::new(), offer }
}

/// What a check writes; mirrors `watch::Verdict`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FareVerdict {
    pub outcome: &'static str,
    pub depart_from: chrono::NaiveDate,
    pub last_price: f64,
    pub lowest_price: f64,
    pub lowest_on: Option<chrono::NaiveDate>,
    pub last_read_at: chrono::NaiveDateTime,
    pub unreadable_streak: i64,
    pub unreached_since: Option<chrono::NaiveDateTime>,
    pub confirmed_price: Option<f64>,
    pub confirmed_by: Option<String>,
    pub ended: Option<(&'static str, String)>,
    pub offered: Option<(chrono::NaiveDate, f64, String)>,
}

/// Pure. `hit` is a confirmed hit, `offer` a confirmed neighbour; the
/// pass has already made the confirming searches.
pub(crate) fn decide(
    watch: &FareWatch,
    reading: &FareReading,
    hit: Option<&Found>,
    also: Option<&Found>,
    offer: Option<&Found>,
    now: chrono::NaiveDateTime,
) -> FareVerdict {
    // The dates a watch was asked for are never rewritten. A window does
    // shrink as its days go by, but in what is asked for (`calendar_span`
    // clips it to tomorrow), not in the row: a window written back as its
    // last day alone reads as exact dates, one way, and would be asked,
    // confirmed and spoken of as that.
    let depart_from = watch.depart_from;
    let span = calendar_span(watch, now.date());
    let mut verdict = FareVerdict {
        outcome: crate::watch::READ,
        depart_from,
        last_price: watch.last_price,
        lowest_price: watch.lowest_price,
        lowest_on: watch.lowest_on,
        last_read_at: watch.last_read_at,
        unreadable_streak: watch.unreadable_streak,
        unreached_since: watch.unreached_since,
        confirmed_price: watch.confirmed_price,
        confirmed_by: watch.confirmed_by.clone(),
        ended: None,
        offered: None,
    };
    match reading {
        FareReading::Price { own, .. } => {
            verdict.outcome = crate::watch::READ;
            verdict.last_price = own.amount;
            verdict.lowest_price = watch.lowest_price.min(own.amount);
            // `lowest_on` is the date the last fare was read on, for a
            // window, so it follows every reading rather than the lowest.
            if !watch.is_exact() {
                verdict.lowest_on = Some(own.depart);
            }
            verdict.last_read_at = now;
            verdict.unreadable_streak = 0;
            verdict.unreached_since = None;
            if let Some(found) = hit {
                verdict.confirmed_price = Some(found.price);
                verdict.confirmed_by = Some(found.by.to_string());
                // The date that confirmed, which is not always the
                // calendar's cheapest: the second candidate can be the one.
                if !watch.is_exact() {
                    verdict.lowest_on = Some(found.depart);
                }
                verdict.ended = Some((crate::watch::HIT, say_hit(watch, found, also)));
            } else if let Some(found) = offer {
                verdict.offered = Some((found.depart, found.price, say_offer(watch, own.amount, found)));
            }
        }
        // No date left to ask for: nothing was asked, so nothing was
        // found unreadable. The watch ends below, as past its dates.
        FareReading::Unreadable(_) if span.is_none() => {}
        FareReading::Unreadable(_) => {
            verdict.outcome = crate::watch::UNREADABLE;
            verdict.unreadable_streak = watch.unreadable_streak + 1;
            verdict.unreached_since = None;
            if verdict.unreadable_streak >= crate::watch::UNREADABLE_CHECKS {
                verdict.ended = Some((crate::watch::UNREADABLE, say_unreadable(watch)));
            }
        }
        FareReading::Failed(_) => {
            verdict.outcome = crate::watch::FAILED;
            let since = watch.unreached_since.unwrap_or(now);
            verdict.unreached_since = Some(since);
            if now - since >= chrono::Duration::days(crate::watch::UNREACHED_DAYS) {
                verdict.ended = Some((crate::watch::UNREACHED, say_unreached(watch, since)));
            }
        }
    }
    // Past its days, or with no departure left to ask for, the watch ends.
    // A hit on the last day is still a hit, so this runs only while the
    // check has ended nothing.
    if verdict.ended.is_none() && (now >= watch.expires_at || span.is_none()) {
        // And nothing beside it: "I am still watching" in one message and
        // "it did not come down" in the next would both be this check's.
        verdict.offered = None;
        verdict.ended = Some((
            crate::watch::EXPIRED,
            say_expired(watch, verdict.lowest_price, verdict.last_price, verdict.last_read_at),
        ));
    }
    verdict
}

/// The route as a message names it: "AMS–LIS".
pub(crate) fn route(watch: &FareWatch) -> String {
    // IATA codes are uppercase; the message holds to that whatever was kept.
    format!("{}–{}", watch.origin.to_ascii_uppercase(), watch.destination.to_ascii_uppercase())
}

/// The dates as a message names them: "12–16 May" for a return on exact
/// dates, "12 May, one way" without one, "any day 1–31 May, 4 nights" for a
/// window with a stay and "any day 1–31 May, one way" without.
pub(crate) fn dates(watch: &FareWatch) -> String {
    // A day as a fare sentence gives one: "9 May". `watch::day` takes a
    // timestamp; a departure is a date, so it is formatted the same way.
    let on = |d: chrono::NaiveDate| d.format("%-d %B").to_string();
    if watch.is_exact() {
        match watch.return_date {
            Some(back) => {
                if back.format("%Y-%m").to_string() == watch.depart_from.format("%Y-%m").to_string() {
                    format!("{}–{} {}", watch.depart_from.format("%-d"), back.format("%-d"), back.format("%B"))
                } else {
                    format!("{}–{}", on(watch.depart_from), on(back))
                }
            }
            None => format!("{}, one way", on(watch.depart_from)),
        }
    } else {
        let span = if watch.depart_to.format("%Y-%m").to_string() == watch.depart_from.format("%Y-%m").to_string() {
            format!(
                "{}–{} {}",
                watch.depart_from.format("%-d"),
                watch.depart_to.format("%-d"),
                watch.depart_to.format("%B")
            )
        } else {
            format!("{}–{}", on(watch.depart_from), on(watch.depart_to))
        };
        match watch.stay_days {
            Some(nights) => {
                format!("any day {span}, {nights} {}", if nights == 1 { "night" } else { "nights" })
            }
            None => format!("any day {span}, one way"),
        }
    }
}

/// The first answer. It names the fare read today, what will end the watch,
/// and the cheapest neighbours worth moving to, two at most, as calendar
/// estimates said with "from".
pub(crate) fn say_watching(watch: &FareWatch, neighbours: &[DayFare]) -> String {
    let limit = threshold(watch.target, watch.first_price);
    let mut said = format!(
        "Watching {}, {}: from {} now. I will tell you when it is {} or less",
        route(watch),
        dates(watch),
        crate::watch::money(watch.first_price, &watch.currency),
        crate::watch::money(limit, &watch.currency),
    );
    if watch.target.is_none() {
        said.push_str(&format!(", {DROP_PERCENT}% under today's fare"));
    }
    said.push_str(&format!(". I check once a day until {}.", crate::watch::day(watch.expires_at)));
    // The neighbours arrive cheapest first; they are settled here so the two
    // named are the two cheapest whatever order they were handed in.
    let cents = |a: f64| (a * 100.0).round() as i64;
    let mut cheap: Vec<&DayFare> =
        neighbours.iter().filter(|d| worth_moving(d.amount, watch.first_price)).collect();
    cheap.sort_by(|a, b| cents(a.amount).cmp(&cents(b.amount)).then(a.depart.cmp(&b.depart)));
    for neighbour in cheap.into_iter().take(2) {
        said.push_str(&format!(
            " Leaving {} instead is from {}, {} less.",
            neighbour.depart.format("%-d %B"),
            crate::watch::money(neighbour.amount, &watch.currency),
            crate::watch::money(watch.first_price - neighbour.amount, &watch.currency),
        ));
    }
    said
}

pub(crate) fn say_already(there: &FareWatch) -> String {
    let limit = threshold(there.target, there.first_price);
    let mut said = format!(
        "I am already watching {}, {} (watch {}) and will tell you when it is {} or less",
        route(there),
        dates(there),
        there.id,
        crate::watch::money(limit, &there.currency),
    );
    if there.target.is_none() {
        said.push_str(&format!(", {DROP_PERCENT}% under today's fare"));
    }
    said.push_str(". To change that, stop the watch and ask again.");
    said
}

pub(crate) fn say_full() -> String {
    format!(
        "You have {} watches running, which is as many as I keep at once. Stop one and ask again.",
        crate::watch::MAX_LIVE
    )
}

pub(crate) fn say_full_of_fares() -> String {
    format!(
        "You have {MAX_LIVE_FARES} fare watches running, which is as many as I keep at once. Stop one and ask again."
    )
}

pub(crate) fn say_stopped(watch: &FareWatch) -> String {
    format!("Stopped watching {}, {}.", route(watch), dates(watch))
}

/// The carrier and legs as a hit or an offer names them: already tidied by
/// the confirming search, so joined here and nothing else.
fn named_flight(found: &Found) -> String {
    if found.legs.is_empty() {
        found.airline.clone()
    } else {
        format!("{}, {}", found.airline, found.legs.join(", "))
    }
}

/// The hit. It carries the confirming search's flight and price, never the
/// calendar's estimate, and says which kind of price it is: a bookable one
/// is paid as stated, any other is checked at the link.
fn say_hit(watch: &FareWatch, found: &Found, also: Option<&Found>) -> String {
    // A window is many dates and the hit is one of them: the message says
    // which, or nobody could book what it announces.
    let which = if watch.is_exact() {
        dates(watch)
    } else {
        let on = |d: chrono::NaiveDate| d.format("%-d %B").to_string();
        match found.back {
            Some(back) => format!("leaving {} and back {}", on(found.depart), on(back)),
            None => format!("leaving {}, one way", on(found.depart)),
        }
    };
    let mut said = if found.bookable {
        format!(
            "{}, {} is {}, bookable now: {}. It was from {} when you asked.",
            route(watch),
            which,
            crate::watch::money(found.price, &watch.currency),
            named_flight(found),
            crate::watch::money(watch.first_price, &watch.currency),
        )
    } else {
        format!(
            "{}, {} is from {}: {}. It was from {} when you asked.",
            route(watch),
            which,
            crate::watch::money(found.price, &watch.currency),
            named_flight(found),
            crate::watch::money(watch.first_price, &watch.currency),
        )
    };
    if !watch.is_exact() {
        said.push_str(&format!(" You asked about {}.", dates(watch)));
    }
    // A Duffel offer has no address worth sending: its checkout link is
    // single-use and opens on an empty search, so the desk makes one when
    // asked. An Ignav fare links to the live price where there is one.
    if found.bookable {
        said.push_str(" Reply here and I will get you a booking link.");
    } else if let Some(link) = &found.link {
        said.push_str(&format!(" Check the live price: {link}"));
    }
    if let Some(also) = also {
        // A price nobody holds for the traveller is a "from", here as in
        // the hit itself.
        let from = if also.bookable { "" } else { "from " };
        match also.back {
            Some(back) => said.push_str(&format!(
                " Leaving {} and back {} is cheaper still, {from}{}.",
                also.depart.format("%-d %B"),
                back.format("%-d %B"),
                crate::watch::money(also.price, &watch.currency),
            )),
            None => said.push_str(&format!(
                " Leaving {} is cheaper still, {from}{}.",
                also.depart.format("%-d %B"),
                crate::watch::money(also.price, &watch.currency),
            )),
        }
    }
    said
}

/// The other-dates message. It says what the user's dates cost today, the
/// date that is cheaper with its confirmed flight, and that the watch runs
/// on as it was asked.
fn say_offer(watch: &FareWatch, own_amount: f64, found: &Found) -> String {
    let leaving = match found.back {
        Some(back) => {
            format!("Leaving {} and back {}", found.depart.format("%-d %B"), back.format("%-d %B"))
        }
        None => format!("Leaving {}", found.depart.format("%-d %B")),
    };
    let mut said = format!(
        "{}, {} is still from {}. {} is {}",
        route(watch),
        dates(watch),
        crate::watch::money(own_amount, &watch.currency),
        leaving,
        if found.bookable {
            format!("{}, bookable now: {}", crate::watch::money(found.price, &watch.currency), named_flight(found))
        } else {
            format!("from {}: {}", crate::watch::money(found.price, &watch.currency), named_flight(found))
        },
    );
    said.push('.');
    if !found.bookable {
        if let Some(link) = &found.link {
            said.push_str(&format!(" Check the live price: {link}."));
        }
    }
    said.push_str(&format!(" I am still watching {}.", dates(watch)));
    said
}

/// Nothing was priced for three checks running. Said in checks, which is
/// what was counted: they are never closer than forty hours apart.
fn say_unreadable(watch: &FareWatch) -> String {
    format!(
        "I have stopped watching {}, {}: Ignav priced no fare for it at three checks running. \
         The last fare I read was from {} on {}.",
        route(watch),
        dates(watch),
        crate::watch::money(watch.last_price, &watch.currency),
        crate::watch::day(watch.last_read_at),
    )
}

/// Nothing could be read for a week. It does not say why: a wall and a
/// failure read the same from here, and what is true of both is that the
/// fare was not read.
fn say_unreached(watch: &FareWatch, since: chrono::NaiveDateTime) -> String {
    format!(
        "I have stopped watching {}, {}: nothing could be read since {}. \
         The last fare I read was from {} on {}.",
        route(watch),
        dates(watch),
        crate::watch::day(since),
        crate::watch::money(watch.last_price, &watch.currency),
        crate::watch::day(watch.last_read_at),
    )
}

/// The days are up, or the departures have all passed. What is said is what
/// was read: the threshold it never came down to, the lowest fare and the
/// last, with when a fare was last read.
fn say_expired(
    watch: &FareWatch,
    lowest: f64,
    last: f64,
    last_read_at: chrono::NaiveDateTime,
) -> String {
    format!(
        "{}, {} did not come down to {} while I watched. The lowest I read was from {}; the last, from {} on {}.",
        route(watch),
        dates(watch),
        crate::watch::money(threshold(watch.target, watch.first_price), &watch.currency),
        crate::watch::money(lowest, &watch.currency),
        crate::watch::money(last, &watch.currency),
        crate::watch::day(last_read_at),
    )
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ListedFare {
    pub id: i64,
    pub kind: &'static str,
    pub route: String,
    pub dates: String,
    pub told_at: String,
    pub last_fare: String,
    pub last_fare_read: String,
    pub lowest_fare: String,
    pub fare_when_started: String,
    pub started: String,
    pub last_checked: String,
    pub checked_until: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A running watch as `list_watches` hands it to the model: every amount
/// and day written out, so that none is the model's to format.
pub(crate) fn listed(watch: &FareWatch) -> ListedFare {
    let amount = |a: f64| crate::watch::money(a, &watch.currency);
    // Said when the last check did not read a fare, and why not: the row
    // would otherwise read as a fare seen yesterday.
    let note = match watch.unreached_since {
        Some(since) => Some(format!(
            "no check has been able to read the fare since {}; the fare shown was read on {}",
            crate::watch::day(since),
            crate::watch::day(watch.last_read_at)
        )),
        None if watch.unreadable_streak > 0 => Some(format!(
            "the provider gave no fare at the last {} daily checks that read it; after {} in a row the watch ends",
            watch.unreadable_streak,
            crate::watch::UNREADABLE_CHECKS
        )),
        None => None,
    };
    ListedFare {
        id: watch.id,
        kind: "fare",
        route: route(watch),
        dates: dates(watch),
        told_at: amount(threshold(watch.target, watch.first_price)),
        last_fare: amount(watch.last_price),
        last_fare_read: crate::watch::day(watch.last_read_at),
        lowest_fare: amount(watch.lowest_price),
        fare_when_started: amount(watch.first_price),
        started: crate::watch::day(watch.created_at),
        last_checked: crate::watch::day(watch.last_checked_at),
        checked_until: crate::watch::day(watch.expires_at),
        note,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn stamp(year: i32, month: u32, day: u32, hour: u32, min: u32) -> chrono::NaiveDateTime {
        date(year, month, day).and_hms_opt(hour, min, 0).unwrap()
    }

    /// AMS–LIS on exact dates, 12 May out and 16 May back, two adults, EUR,
    /// told at 120, read from 158.
    fn watch() -> FareWatch {
        FareWatch {
            id: 1,
            account_id: 1,
            channel: "telegram".to_string(),
            address: "123".to_string(),
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            depart_from: date(2027, 5, 12),
            depart_to: date(2027, 5, 12),
            return_date: Some(date(2027, 5, 16)),
            stay_days: None,
            adults: 2,
            cabin_class: None,
            max_connections: None,
            currency: "EUR".to_string(),
            target: Some(120.0),
            first_price: 158.0,
            last_price: 158.0,
            lowest_price: 158.0,
            lowest_on: None,
            range_provider: "ignav".to_string(),
            market: None,
            confirmed_price: None,
            confirmed_by: None,
            offered: None,
            last_checked_at: stamp(2027, 5, 2, 12, 0),
            last_read_at: stamp(2027, 5, 2, 12, 0),
            unreadable_streak: 0,
            unreached_since: None,
            created_at: stamp(2027, 5, 2, 12, 0),
            expires_at: stamp(2027, 7, 1, 0, 0),
            ended: None,
        }
    }

    fn window() -> FareWatch {
        let mut watch = watch();
        watch.depart_from = date(2027, 5, 1);
        watch.depart_to = date(2027, 5, 31);
        watch.return_date = None;
        watch.stay_days = Some(4);
        watch
    }

    fn cal(
        day: &str,
        back: Option<&str>,
        cheapest: Option<f64>,
        currency: Option<&str>,
    ) -> crate::tools::ignav::CalendarDay {
        crate::tools::ignav::CalendarDay {
            date: day.to_string(),
            return_date: back.map(str::to_string),
            cheapest,
            currency: currency.map(str::to_string),
            price_status: None,
        }
    }

    fn fare(year: i32, month: u32, day: u32, amount: f64) -> DayFare {
        DayFare { depart: date(year, month, day), back: None, amount }
    }

    fn found(year: i32, month: u32, day: u32, price: f64) -> Found {
        Found {
            depart: date(year, month, day),
            back: None,
            price,
            bookable: true,
            airline: "KLM".to_string(),
            legs: vec!["KL1693 06:55–09:05".to_string()],
            link: None,
            by: "duffel+ignav",
        }
    }

    #[test]
    fn an_exact_watch_far_out_sits_in_the_middle_of_thirty_one() {
        let mut watch = watch();
        watch.depart_from = date(2027, 4, 21);
        watch.depart_to = date(2027, 4, 21);
        watch.return_date = Some(date(2027, 4, 25));
        let span = calendar_span(&watch, date(2027, 3, 12));
        assert_eq!(span, Some((date(2027, 4, 6), date(2027, 5, 6))));
    }

    #[test]
    fn an_exact_watch_close_in_starts_tomorrow_and_holds_its_date() {
        let watch = watch();
        let span = calendar_span(&watch, date(2027, 5, 9));
        assert_eq!(span, Some((date(2027, 5, 10), date(2027, 6, 9))));
        let (start, end) = span.unwrap();
        assert!(start <= watch.depart_from && watch.depart_from <= end);
    }

    #[test]
    fn a_window_half_gone_starts_tomorrow() {
        let mut watch = window();
        watch.depart_from = date(2027, 5, 10);
        watch.depart_to = date(2027, 5, 25);
        let span = calendar_span(&watch, date(2027, 5, 15));
        assert_eq!(span, Some((date(2027, 5, 16), date(2027, 5, 25))));
    }

    #[test]
    fn a_watch_whose_last_date_is_today_has_no_span() {
        let watch = watch();
        assert_eq!(calendar_span(&watch, date(2027, 5, 12)), None);
        let mut window = window();
        window.depart_from = date(2027, 5, 10);
        window.depart_to = date(2027, 5, 12);
        assert_eq!(calendar_span(&window, date(2027, 5, 12)), None);
    }

    #[test]
    fn the_threshold_is_the_target_or_fifteen_per_cent_down() {
        assert_eq!(threshold(Some(120.0), 158.0), 120.0);
        assert!((threshold(None, 158.0) - 134.30).abs() < 1e-9);
    }

    #[test]
    fn stay_of_is_the_trip_length_for_either_shape() {
        assert_eq!(stay_of(&watch()), Some(4));
        let mut one_way = watch();
        one_way.return_date = None;
        assert_eq!(stay_of(&one_way), None);
        assert_eq!(stay_of(&window()), Some(4));
        let mut window_one_way = window();
        window_one_way.stay_days = None;
        assert_eq!(stay_of(&window_one_way), None);
    }

    #[test]
    fn a_calendar_keeps_only_priced_days_in_the_watchs_currency() {
        let days = vec![
            cal("2027-05-12", None, Some(158.0), Some("EUR")),
            cal("2027-05-13", None, Some(100.0), Some("eur")),
            cal("2027-05-14", None, Some(90.0), Some("USD")),
            cal("2027-05-15", None, None, Some("EUR")),
            cal("not-a-date", None, Some(50.0), Some("EUR")),
            cal("2027-05-16", Some("2027-05-20"), Some(120.0), Some("EUR")),
            cal("2027-05-17", Some("bad"), Some(120.0), Some("EUR")),
        ];
        let reading = read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &days);
        match reading {
            FareReading::Price { own, neighbours } => {
                assert_eq!(own.depart, date(2027, 5, 12));
                assert_eq!(own.amount, 158.0);
                assert_eq!(neighbours.len(), 2);
                assert_eq!(neighbours[0].depart, date(2027, 5, 13));
                assert_eq!(neighbours[1].depart, date(2027, 5, 16));
                assert_eq!(neighbours[1].back, Some(date(2027, 5, 20)));
            }
            other => panic!("kept days should read as a price, got {other:?}"),
        }
    }

    #[test]
    fn a_calendar_priced_only_in_another_currency_is_unreadable() {
        let days = vec![cal("2027-05-12", None, Some(100.0), Some("USD"))];
        assert_eq!(
            read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &days),
            FareReading::Unreadable("Ignav priced it only in another currency".to_string()),
        );
    }

    #[test]
    fn a_calendar_with_nothing_priced_is_unreadable() {
        let none: Vec<crate::tools::ignav::CalendarDay> = Vec::new();
        assert_eq!(
            read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &none),
            FareReading::Unreadable("Ignav priced none of the dates".to_string()),
        );
        let unpriced = vec![cal("2027-05-12", None, None, Some("EUR"))];
        assert_eq!(
            read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &unpriced),
            FareReading::Unreadable("Ignav priced none of the dates".to_string()),
        );
    }

    #[test]
    fn a_zero_or_nan_fare_is_no_fare() {
        let days = vec![
            cal("2027-05-12", None, Some(0.0), Some("EUR")),
            cal("2027-05-13", None, Some(f64::NAN), Some("EUR")),
            cal("2027-05-14", None, Some(-5.0), Some("EUR")),
        ];
        assert_eq!(
            read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &days),
            FareReading::Unreadable("Ignav priced none of the dates".to_string()),
        );
        let mixed = vec![
            cal("2027-05-12", None, Some(158.0), Some("EUR")),
            cal("2027-05-13", None, Some(0.0), Some("EUR")),
        ];
        match read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &mixed) {
            FareReading::Price { own, neighbours } => {
                assert_eq!(own.amount, 158.0);
                assert!(neighbours.is_empty());
            }
            other => panic!("the one priced day should read, got {other:?}"),
        }
    }

    #[test]
    fn a_window_reads_its_cheapest_day_inside() {
        let days = vec![
            cal("2027-05-01", None, Some(150.0), Some("EUR")),
            cal("2027-05-03", None, Some(100.0), Some("EUR")),
            cal("2027-05-05", None, Some(100.0), Some("EUR")),
            cal("2027-05-08", None, Some(120.0), Some("EUR")),
            cal("2027-05-15", None, Some(50.0), Some("EUR")),
        ];
        let reading = read_calendar(date(2027, 5, 1), date(2027, 5, 10), "EUR", &days);
        match reading {
            FareReading::Price { own, neighbours } => {
                assert_eq!(own.depart, date(2027, 5, 3));
                assert_eq!(own.amount, 100.0);
                let departs: Vec<chrono::NaiveDate> = neighbours.iter().map(|d| d.depart).collect();
                assert_eq!(departs, vec![date(2027, 5, 5), date(2027, 5, 8), date(2027, 5, 1)]);
            }
            other => panic!("a priced window should read, got {other:?}"),
        }
    }

    #[test]
    fn a_window_with_nothing_priced_inside_is_unreadable() {
        let days = vec![cal("2027-05-15", None, Some(50.0), Some("EUR"))];
        assert_eq!(
            read_calendar(date(2027, 5, 1), date(2027, 5, 10), "EUR", &days),
            FareReading::Unreadable("Ignav priced none of the dates".to_string()),
        );
    }

    #[test]
    fn exact_dates_read_the_watched_day_and_the_rest_as_neighbours() {
        let days = vec![
            cal("2027-05-12", Some("2027-05-16"), Some(158.0), Some("EUR")),
            cal("2027-05-09", Some("2027-05-13"), Some(100.0), Some("EUR")),
            cal("2027-05-15", Some("2027-05-19"), Some(120.0), Some("EUR")),
        ];
        let reading = read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &days);
        match reading {
            FareReading::Price { own, neighbours } => {
                assert_eq!(own.depart, date(2027, 5, 12));
                assert_eq!(own.back, Some(date(2027, 5, 16)));
                let departs: Vec<chrono::NaiveDate> = neighbours.iter().map(|d| d.depart).collect();
                assert_eq!(departs, vec![date(2027, 5, 9), date(2027, 5, 15)]);
            }
            other => panic!("watched dates with a fare should read, got {other:?}"),
        }
    }

    #[test]
    fn exact_dates_with_no_fare_on_the_watched_day_are_unreadable() {
        let days = vec![
            cal("2027-05-09", None, Some(100.0), Some("EUR")),
            cal("2027-05-15", None, Some(120.0), Some("EUR")),
        ];
        assert_eq!(
            read_calendar(date(2027, 5, 12), date(2027, 5, 12), "EUR", &days),
            FareReading::Unreadable("Ignav priced no fare for the dates watched".to_string()),
        );
    }

    #[test]
    fn a_window_names_its_two_cheapest_under_the_limit() {
        let watch = window();
        let reading = FareReading::Price {
            own: fare(2027, 5, 5, 100.0),
            neighbours: vec![fare(2027, 5, 10, 110.0), fare(2027, 5, 15, 115.0), fare(2027, 5, 20, 130.0)],
        };
        let named = candidates(&watch, &reading);
        assert_eq!(named.hits.len(), 2);
        assert_eq!(named.hits[0].depart, date(2027, 5, 5));
        assert_eq!(named.hits[1].depart, date(2027, 5, 10));
        assert_eq!(named.offer, None);
    }

    #[test]
    fn exact_dates_over_the_limit_offer_a_cheap_neighbour() {
        let watch = watch();
        let reading = FareReading::Price {
            own: fare(2027, 5, 12, 158.0),
            neighbours: vec![fare(2027, 5, 9, 110.0)],
        };
        let named = candidates(&watch, &reading);
        assert!(named.hits.is_empty());
        assert_eq!(named.offer, Some(fare(2027, 5, 9, 110.0)));
    }

    #[test]
    fn an_offered_watch_offers_nothing_more() {
        let mut watch = watch();
        watch.offered = Some((stamp(2027, 5, 1, 12, 0), date(2027, 5, 9), 110.0));
        let reading = FareReading::Price {
            own: fare(2027, 5, 12, 158.0),
            neighbours: vec![fare(2027, 5, 9, 110.0)],
        };
        let named = candidates(&watch, &reading);
        assert!(named.hits.is_empty());
        assert_eq!(named.offer, None);
    }

    #[test]
    fn a_neighbour_fourteen_euros_cheaper_is_not_offered() {
        let watch = watch();
        let reading = FareReading::Price {
            own: fare(2027, 5, 12, 130.0),
            neighbours: vec![fare(2027, 5, 9, 116.0)],
        };
        let named = candidates(&watch, &reading);
        assert!(named.hits.is_empty());
        assert_eq!(named.offer, None);
    }

    #[test]
    fn a_neighbour_nine_per_cent_cheaper_is_not_offered() {
        let mut watch = watch();
        watch.target = Some(190.0);
        watch.first_price = 200.0;
        let reading = FareReading::Price {
            own: fare(2027, 5, 12, 200.0),
            neighbours: vec![fare(2027, 5, 9, 182.0)],
        };
        let named = candidates(&watch, &reading);
        assert!(named.hits.is_empty());
        assert_eq!(named.offer, None);
    }

    #[test]
    fn exact_dates_under_the_limit_hit_on_the_users_own_date() {
        let watch = watch();
        let reading = FareReading::Price {
            own: fare(2027, 5, 12, 110.0),
            neighbours: vec![fare(2027, 5, 9, 80.0)],
        };
        let named = candidates(&watch, &reading);
        assert!(!named.hits.is_empty());
        assert_eq!(named.hits[0].depart, date(2027, 5, 12));
        assert_eq!(named.hits[0].amount, 110.0);
        assert_eq!(named.offer, None);
    }

    #[test]
    fn a_hit_ends_the_watch_with_the_confirmed_price() {
        let watch = watch();
        let now = stamp(2027, 5, 2, 12, 0);
        let reading = FareReading::Price { own: fare(2027, 5, 12, 110.0), neighbours: Vec::new() };
        let hit = found(2027, 5, 12, 112.40);
        let verdict = decide(&watch, &reading, Some(&hit), None, None, now);
        assert_eq!(verdict.outcome, crate::watch::READ);
        assert_eq!(verdict.last_price, 110.0);
        assert_eq!(verdict.confirmed_price, Some(112.40));
        assert_eq!(verdict.confirmed_by.as_deref(), Some("duffel+ignav"));
        let (why, say) = verdict.ended.expect("a confirmed hit ends the watch");
        assert_eq!(why, crate::watch::HIT);
        assert!(say.contains("€112.40"), "the message carries the confirmed fare: {say}");
        assert_eq!(verdict.offered, None);
    }

    #[test]
    fn an_unconfirmed_candidate_writes_the_reading_and_ends_nothing() {
        let watch = watch();
        let now = stamp(2027, 5, 3, 12, 0);
        let reading = FareReading::Price { own: fare(2027, 5, 12, 110.0), neighbours: Vec::new() };
        let verdict = decide(&watch, &reading, None, None, None, now);
        assert_eq!(verdict.outcome, crate::watch::READ);
        assert_eq!(verdict.last_price, 110.0);
        assert_eq!(verdict.lowest_price, 110.0);
        assert_eq!(verdict.last_read_at, now);
        assert_eq!(verdict.unreadable_streak, 0);
        assert_eq!(verdict.ended, None);
        assert_eq!(verdict.offered, None);
    }

    #[test]
    fn an_offer_leaves_the_watch_live() {
        let watch = watch();
        let now = stamp(2027, 5, 3, 12, 0);
        let reading = FareReading::Price {
            own: fare(2027, 5, 12, 158.0),
            neighbours: vec![fare(2027, 5, 9, 110.0)],
        };
        let offer = found(2027, 5, 9, 112.40);
        let verdict = decide(&watch, &reading, None, None, Some(&offer), now);
        assert_eq!(verdict.outcome, crate::watch::READ);
        assert_eq!(verdict.ended, None);
        let (on, price, _) = verdict.offered.expect("a confirmed neighbour is offered");
        assert_eq!(on, date(2027, 5, 9));
        assert_eq!(price, 112.40);
    }

    #[test]
    fn a_hit_and_an_offer_together_is_a_hit_only() {
        let watch = watch();
        let now = stamp(2027, 5, 3, 12, 0);
        let reading = FareReading::Price { own: fare(2027, 5, 12, 110.0), neighbours: Vec::new() };
        let hit = found(2027, 5, 12, 112.40);
        let offer = found(2027, 5, 9, 98.20);
        let verdict = decide(&watch, &reading, Some(&hit), None, Some(&offer), now);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::HIT));
        assert_eq!(verdict.offered, None);
    }

    #[test]
    fn a_failed_check_changes_no_price() {
        let mut watch = watch();
        watch.lowest_price = 131.0;
        watch.last_read_at = stamp(2027, 4, 24, 12, 0);
        let now = stamp(2027, 5, 2, 12, 0);
        let verdict = decide(&watch, &FareReading::Failed("boom".to_string()), None, None, None, now);
        assert_eq!(verdict.outcome, crate::watch::FAILED);
        assert_eq!(verdict.last_price, 158.0);
        assert_eq!(verdict.lowest_price, 131.0);
        assert_eq!(verdict.last_read_at, stamp(2027, 4, 24, 12, 0));
        assert_eq!(verdict.unreached_since, Some(now));
        assert_eq!(verdict.ended, None);
    }

    #[test]
    fn the_third_unreadable_check_ends_the_watch_and_the_second_does_not() {
        let now = stamp(2027, 5, 3, 12, 0);
        let reading = FareReading::Unreadable("Ignav priced none of the dates".to_string());
        let mut second = watch();
        second.unreadable_streak = 1;
        let verdict = decide(&second, &reading, None, None, None, now);
        assert_eq!(verdict.unreadable_streak, 2);
        assert_eq!(verdict.ended, None);
        let mut third = watch();
        third.unreadable_streak = 2;
        let verdict = decide(&third, &reading, None, None, None, now);
        assert_eq!(verdict.unreadable_streak, 3);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::UNREADABLE));
    }

    #[test]
    fn seven_days_unreached_end_the_watch_and_six_do_not() {
        let now = stamp(2027, 5, 2, 12, 0);
        let reading = FareReading::Failed("boom".to_string());
        let mut six = watch();
        six.unreached_since = Some(stamp(2027, 4, 26, 12, 0));
        let verdict = decide(&six, &reading, None, None, None, now);
        assert_eq!(verdict.ended, None);
        let mut seven = watch();
        seven.unreached_since = Some(stamp(2027, 4, 25, 12, 0));
        let verdict = decide(&seven, &reading, None, None, None, now);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::UNREACHED));
    }

    #[test]
    fn a_watch_past_its_days_expires_but_a_hit_on_the_last_day_is_a_hit() {
        let now = stamp(2027, 7, 1, 0, 0);
        let mut watch = watch();
        watch.expires_at = now;
        let reading = FareReading::Price { own: fare(2027, 5, 12, 158.0), neighbours: Vec::new() };
        let verdict = decide(&watch, &reading, None, None, None, now);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::EXPIRED));
        let hit = found(2027, 5, 12, 112.40);
        let verdict = decide(&watch, &reading, Some(&hit), None, None, now);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::HIT));
    }

    #[test]
    fn a_watch_whose_dates_have_come_expires() {
        let now = stamp(2027, 5, 12, 12, 0);
        let watch = watch();
        let reading = FareReading::Price { own: fare(2027, 5, 12, 158.0), neighbours: Vec::new() };
        let verdict = decide(&watch, &reading, None, None, None, now);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::EXPIRED));
    }

    #[test]
    fn a_window_is_asked_for_less_its_days_gone_by_and_is_never_rewritten() {
        let mut watch = window();
        watch.depart_from = date(2027, 5, 10);
        watch.depart_to = date(2027, 5, 25);
        let now = stamp(2027, 5, 15, 12, 0);
        assert_eq!(calendar_span(&watch, now.date()), Some((date(2027, 5, 16), date(2027, 5, 25))));
        let reading = FareReading::Price { own: fare(2027, 5, 20, 140.0), neighbours: Vec::new() };
        let verdict = decide(&watch, &reading, None, None, None, now);
        assert_eq!(verdict.depart_from, date(2027, 5, 10), "the row keeps the dates that were asked for");
        assert_eq!(verdict.lowest_on, Some(date(2027, 5, 20)));
    }

    #[test]
    fn a_window_on_its_last_day_is_still_a_window_with_its_stay() {
        // Written back as its last day alone it would read as exact dates
        // and one way: asked one-way, confirmed one-way against a return's
        // target, and announced as "31 May, one way".
        let mut watch = window();
        watch.stay_days = Some(4);
        let now = stamp(2027, 5, 30, 2, 0);
        let reading = FareReading::Price { own: fare(2027, 5, 31, 140.0), neighbours: Vec::new() };
        let verdict = decide(&watch, &reading, None, None, None, now);
        let mut after = watch.clone();
        after.depart_from = verdict.depart_from;
        assert!(!after.is_exact());
        assert_eq!(stay_of(&after), Some(4));
        assert_eq!(calendar_span(&after, now.date()), Some((date(2027, 5, 31), date(2027, 5, 31))));
        assert_eq!(dates(&after), "any day 1–31 May, 4 nights");
        assert!(candidates(&after, &reading).offer.is_none(), "a window never offers other dates");
    }

    #[test]
    fn a_windows_hit_says_which_date_it_is_for_and_keeps_it() {
        let mut watch = window();
        watch.stay_days = Some(4);
        let now = stamp(2027, 4, 20, 12, 0);
        // The calendar's cheapest was the 13th; the one that confirmed is the 9th.
        let reading = FareReading::Price { own: fare(2027, 5, 13, 100.0), neighbours: vec![fare(2027, 5, 9, 105.0)] };
        let mut hit = found(2027, 5, 9, 112.40);
        hit.back = Some(date(2027, 5, 13));
        let verdict = decide(&watch, &reading, Some(&hit), None, None, now);
        let (why, said) = verdict.ended.clone().unwrap();
        assert_eq!(why, crate::watch::HIT);
        assert!(said.starts_with("AMS–LIS, leaving 9 May and back 13 May is €112.40, bookable now"), "got: {said}");
        assert!(said.contains("You asked about any day 1–31 May, 4 nights."), "got: {said}");
        assert_eq!(verdict.lowest_on, Some(date(2027, 5, 9)), "the date that confirmed, not the calendar's cheapest");
    }

    #[test]
    fn dates_gone_by_end_a_watch_as_expired_whatever_its_streak() {
        // Nothing was asked, so nothing was unreadable: with two checks
        // already against it the watch would otherwise end saying no fare
        // was priced at three checks running.
        let mut watch = watch();
        watch.unreadable_streak = 2;
        let now = stamp(2027, 5, 12, 12, 0);
        let verdict = decide(&watch, &FareReading::Unreadable("its dates have passed".to_string()), None, None, None, now);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::EXPIRED));
        assert_eq!(verdict.unreadable_streak, 2);
    }

    #[test]
    fn a_watch_that_expires_offers_nothing_at_the_same_check() {
        let mut watch = watch();
        watch.expires_at = stamp(2027, 5, 1, 0, 0);
        let now = stamp(2027, 5, 1, 12, 0);
        let reading = FareReading::Price { own: fare(2027, 5, 12, 158.0), neighbours: vec![fare(2027, 5, 9, 100.0)] };
        let offer = found(2027, 5, 9, 100.0);
        let verdict = decide(&watch, &reading, None, None, Some(&offer), now);
        assert_eq!(verdict.ended.as_ref().map(|(why, _)| *why), Some(crate::watch::EXPIRED));
        assert!(verdict.offered.is_none(), "not \"I am still watching\" beside \"it did not come down\"");
    }

    #[test]
    fn a_cheaper_date_beside_a_hit_is_a_from_unless_it_can_be_paid() {
        let watch = watch();
        let now = stamp(2027, 4, 20, 12, 0);
        let reading = FareReading::Price { own: fare(2027, 5, 12, 110.0), neighbours: Vec::new() };
        let hit = found(2027, 5, 12, 112.40);
        let mut also = found(2027, 5, 9, 90.0);
        also.bookable = false;
        let said = decide(&watch, &reading, Some(&hit), Some(&also), None, now).ended.unwrap().1;
        assert!(said.contains("Leaving 9 May is cheaper still, from €90.00."), "got: {said}");
        also.bookable = true;
        let said = decide(&watch, &reading, Some(&hit), Some(&also), None, now).ended.unwrap().1;
        assert!(said.contains("Leaving 9 May is cheaper still, €90.00."), "got: {said}");
    }

    #[test]
    fn watching_with_a_target_says_what_will_end_it() {
        let mut watch = watch();
        watch.expires_at = stamp(2027, 5, 11, 0, 0);
        assert_eq!(
            say_watching(&watch, &[]),
            "Watching AMS–LIS, 12–16 May: from €158.00 now. I will tell you when it is €120.00 or less. \
             I check once a day until 11 May."
        );
    }

    #[test]
    fn watching_a_drop_says_fifteen_per_cent() {
        let mut watch = watch();
        watch.target = None;
        watch.expires_at = stamp(2027, 5, 11, 0, 0);
        assert_eq!(
            say_watching(&watch, &[]),
            "Watching AMS–LIS, 12–16 May: from €158.00 now. I will tell you when it is €134.30 or less, \
             15% under today's fare. I check once a day until 11 May."
        );
    }

    #[test]
    fn watching_names_the_two_cheapest_neighbours_worth_moving_to() {
        let mut watch = watch();
        watch.expires_at = stamp(2027, 5, 11, 0, 0);
        let one = vec![fare(2027, 5, 9, 84.0)];
        assert_eq!(
            say_watching(&watch, &one),
            "Watching AMS–LIS, 12–16 May: from €158.00 now. I will tell you when it is €120.00 or less. \
             I check once a day until 11 May. Leaving 9 May instead is from €84.00, €74.00 less."
        );
        let three =
            vec![fare(2027, 5, 9, 84.0), fare(2027, 5, 8, 90.0), fare(2027, 5, 7, 95.0)];
        let said = say_watching(&watch, &three);
        assert!(said.contains("Leaving 9 May instead is from €84.00, €74.00 less."));
        assert!(said.contains("Leaving 8 May instead is from €90.00, €68.00 less."));
        assert!(!said.contains("7 May"));
    }

    #[test]
    fn a_bookable_hit_names_the_flight_and_asks_for_a_reply() {
        let watch = watch();
        let hit = Found {
            depart: date(2027, 5, 12),
            back: Some(date(2027, 5, 16)),
            price: 112.40,
            bookable: true,
            airline: "KLM".to_string(),
            legs: vec!["KL1693 06:55–09:05".to_string(), "KL1698 18:10–22:15".to_string()],
            link: None,
            by: "duffel+ignav",
        };
        assert_eq!(
            say_hit(&watch, &hit, None),
            "AMS–LIS, 12–16 May is €112.40, bookable now: KLM, KL1693 06:55–09:05, KL1698 18:10–22:15. \
             It was from €158.00 when you asked. Reply here and I will get you a booking link."
        );
    }

    #[test]
    fn an_unbookable_hit_names_the_live_price_link() {
        let watch = watch();
        let hit = Found {
            depart: date(2027, 5, 12),
            back: Some(date(2027, 5, 16)),
            price: 112.0,
            bookable: false,
            airline: "TAP".to_string(),
            legs: vec!["TP846 07:10–09:25".to_string()],
            link: Some("https://example.com/book".to_string()),
            by: "ignav",
        };
        assert_eq!(
            say_hit(&watch, &hit, None),
            "AMS–LIS, 12–16 May is from €112.00: TAP, TP846 07:10–09:25. It was from €158.00 when you asked. \
             Check the live price: https://example.com/book"
        );
    }

    #[test]
    fn a_hit_names_a_cheaper_neighbour_beside_it() {
        let watch = watch();
        let hit = found(2027, 5, 12, 112.40);
        let also = Found {
            depart: date(2027, 5, 9),
            back: Some(date(2027, 5, 13)),
            price: 98.20,
            bookable: true,
            airline: "KLM".to_string(),
            legs: vec!["KL1693 06:55–09:05".to_string()],
            link: None,
            by: "duffel+ignav",
        };
        let said = say_hit(&watch, &hit, Some(&also));
        assert!(said.ends_with(" Leaving 9 May and back 13 May is cheaper still, €98.20."));
    }

    #[test]
    fn an_offer_says_what_is_still_watched() {
        let watch = watch();
        let offer = Found {
            depart: date(2027, 5, 9),
            back: Some(date(2027, 5, 13)),
            price: 112.40,
            bookable: true,
            airline: "KLM".to_string(),
            legs: vec!["KL1693 06:55–09:05".to_string()],
            link: None,
            by: "duffel+ignav",
        };
        assert_eq!(
            say_offer(&watch, 158.0, &offer),
            "AMS–LIS, 12–16 May is still from €158.00. Leaving 9 May and back 13 May is €112.40, bookable now: \
             KLM, KL1693 06:55–09:05. I am still watching 12–16 May."
        );
    }

    #[test]
    fn unreadable_says_three_checks_and_what_was_read() {
        let mut watch = watch();
        watch.last_read_at = stamp(2027, 5, 2, 12, 0);
        assert_eq!(
            say_unreadable(&watch),
            "I have stopped watching AMS–LIS, 12–16 May: Ignav priced no fare for it at three checks running. \
             The last fare I read was from €158.00 on 2 May."
        );
    }

    #[test]
    fn unreached_says_since_when_nothing_could_be_read() {
        let mut watch = watch();
        watch.last_read_at = stamp(2027, 4, 24, 12, 0);
        assert_eq!(
            say_unreached(&watch, stamp(2027, 4, 25, 12, 0)),
            "I have stopped watching AMS–LIS, 12–16 May: nothing could be read since 25 April. \
             The last fare I read was from €158.00 on 24 April."
        );
    }

    #[test]
    fn expired_says_what_was_read() {
        let watch = watch();
        assert_eq!(
            say_expired(&watch, 131.0, 149.0, stamp(2027, 5, 10, 12, 0)),
            "AMS–LIS, 12–16 May did not come down to €120.00 while I watched. \
             The lowest I read was from €131.00; the last, from €149.00 on 10 May."
        );
    }

    #[test]
    fn dates_says_returns_one_ways_and_windows() {
        assert_eq!(dates(&watch()), "12–16 May");
        let mut one_way = watch();
        one_way.return_date = None;
        assert_eq!(dates(&one_way), "12 May, one way");
        assert_eq!(dates(&window()), "any day 1–31 May, 4 nights");
        let mut window_one_way = window();
        window_one_way.stay_days = None;
        assert_eq!(dates(&window_one_way), "any day 1–31 May, one way");
    }

    #[test]
    fn no_sentence_links_unless_a_link_was_found() {
        let watch = watch();
        let plain = vec![
            say_watching(&watch, &[]),
            say_hit(&watch, &found(2027, 5, 12, 112.40), None),
            say_offer(&watch, 158.0, &found(2027, 5, 9, 112.40)),
            say_unreadable(&watch),
            say_unreached(&watch, stamp(2027, 4, 25, 12, 0)),
            say_expired(&watch, 131.0, 149.0, stamp(2027, 5, 10, 12, 0)),
        ];
        for said in &plain {
            assert!(!said.contains("http"), "no link without one found: {said}");
        }
        let mut linked = found(2027, 5, 12, 112.0);
        linked.bookable = false;
        linked.link = Some("https://example.com/book".to_string());
        assert!(say_hit(&watch, &linked, None).contains("http"));
    }

    #[test]
    fn already_says_what_is_watched_and_where_it_ends() {
        let mut there = watch();
        there.id = 3;
        assert_eq!(
            say_already(&there),
            "I am already watching AMS–LIS, 12–16 May (watch 3) and will tell you when it is €120.00 or less. \
             To change that, stop the watch and ask again."
        );
    }

    #[test]
    fn full_says_how_many_watches_there_are() {
        assert_eq!(
            say_full(),
            "You have 10 watches running, which is as many as I keep at once. Stop one and ask again."
        );
        assert_eq!(
            say_full_of_fares(),
            "You have 5 fare watches running, which is as many as I keep at once. Stop one and ask again."
        );
    }

    #[test]
    fn stopped_says_route_and_dates() {
        assert_eq!(say_stopped(&watch()), "Stopped watching AMS–LIS, 12–16 May.");
    }

    #[test]
    fn listed_writes_every_amount_and_day() {
        let watch = watch();
        let row = listed(&watch);
        assert_eq!(row.id, 1);
        assert_eq!(row.kind, "fare");
        assert_eq!(row.route, "AMS–LIS");
        assert_eq!(row.dates, "12–16 May");
        assert_eq!(row.told_at, "€120.00");
        assert_eq!(row.last_fare, "€158.00");
        assert_eq!(row.last_fare_read, "2 May");
        assert_eq!(row.lowest_fare, "€158.00");
        assert_eq!(row.fare_when_started, "€158.00");
        assert_eq!(row.note, None);
        let mut stale = watch;
        stale.unreadable_streak = 1;
        assert!(listed(&stale).note.expect("a stale watch says so").contains('1'));
    }
}
