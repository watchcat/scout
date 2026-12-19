//! What a cheapest-dates calendar is good for: which days it would send
//! to an exact search, and how that choice holds against a window in
//! which every day was searched.

use crate::tools::duffel::{dominant_currency, Flight, PriceStatus, Source};
use crate::tools::ignav::CalendarDay;
use chrono::NaiveDate;

/// How many days of a window a calendar sends to an exact search: the
/// day asked about and the two it calls cheapest. A starting value; the
/// rows of `flight_calendar_shadow` are what moves it.
pub const CONFIRM_DAYS: usize = 3;

fn read(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day.trim(), "%Y-%m-%d").ok()
}

/// The dates to ask a calendar about for a window of `flex_days` either
/// side of `named`: the window, cut so it does not start before `today`.
///
/// `today` is UTC's, since an origin is known only as a code. `None`
/// when no day of the window is left.
pub fn range(named: &str, flex_days: u8, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    let named = read(named)?;
    let flex = chrono::Duration::days(i64::from(flex_days));
    let (start, end) = ((named - flex).max(today), named + flex);
    (start <= end).then_some((start, end))
}

/// The currency most of a calendar's priced days are in; the first seen
/// where two tie, as `dominant_currency` has it for flights.
fn calendar_currency(days: &[CalendarDay]) -> Option<String> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for currency in days.iter().filter(|d| d.cheapest.is_some()).filter_map(|d| d.currency.as_deref()) {
        match counts.iter_mut().find(|(c, _)| *c == currency) {
            Some((_, n)) => *n += 1,
            None => counts.push((currency, 1)),
        }
    }
    counts.into_iter().reduce(|best, cur| if cur.1 > best.1 { cur } else { best }).map(|(c, _)| c.to_string())
}

/// The days a calendar's answer would send to an exact search, in date
/// order: `named` always, then the cheapest of the others, up to
/// [`CONFIRM_DAYS`] in all.
///
/// The named day is there whatever the calendar says of it: it is the
/// day the traveller asked about, and the calendar is one provider's.
/// The others are compared in one currency only. Days at one price go to
/// the nearer to the named day, and then to the earlier.
pub fn confirm_days(named: &str, days: &[CalendarDay]) -> Vec<String> {
    let currency = calendar_currency(days);
    let away = |day: &str| match (read(named), read(day)) {
        (Some(a), Some(b)) => (b - a).num_days().unsigned_abs(),
        _ => u64::MAX,
    };
    let mut others: Vec<(&CalendarDay, f64)> = days
        .iter()
        .filter(|d| d.date != named && d.currency == currency)
        .filter_map(|d| d.cheapest.map(|price| (d, price)))
        .collect();
    others.sort_by(|(a, pa), (b, pb)| {
        pa.total_cmp(pb).then_with(|| away(&a.date).cmp(&away(&b.date))).then_with(|| a.date.cmp(&b.date))
    });

    let mut chosen = vec![named.to_string()];
    chosen.extend(others.into_iter().take(CONFIRM_DAYS.saturating_sub(1)).map(|(d, _)| d.date.clone()));
    chosen.sort();
    chosen
}

/// One day of a window, as the calendar priced it and as the searches
/// found it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ShadowDay {
    pub date: String,
    /// The calendar's fare; nothing where it had none or did not answer
    /// for the day.
    pub estimate: Option<f64>,
    pub estimate_currency: Option<String>,
    pub estimate_status: Option<PriceStatus>,
    /// The cheapest flight either provider found, in the window's currency.
    pub exact: Option<f64>,
    /// The cheapest Ignav found: the calendar's own provider.
    pub exact_ignav: Option<f64>,
    /// The cheapest price that can be paid.
    pub exact_bookable: Option<f64>,
}

/// How a calendar's choice of days holds against a window in which every
/// day was searched.
#[derive(Debug, Clone, PartialEq)]
pub struct Shadow {
    /// Every searched day, in the order it was given.
    pub days: Vec<ShadowDay>,
    pub would_confirm: Vec<String>,
    /// The cheapest flight on the days it would confirm, less the
    /// cheapest flight of the window: zero when its days held it.
    /// Nothing when either side has no flight at all.
    pub cheapest_miss: Option<f64>,
    /// The same, among prices that can be paid.
    pub bookable_miss: Option<f64>,
}

/// Holds `calendar` against `searched`: each day of the window with the
/// flights its exact search found.
pub fn compare(named: &str, calendar: &[CalendarDay], searched: &[(String, Vec<Flight>)]) -> Shadow {
    // One currency, as `rank` compares: the one most flights are in.
    let all: Vec<Flight> = searched.iter().flat_map(|(_, flights)| flights.iter().cloned()).collect();
    let currency = dominant_currency(&all);
    let lowest = |flights: &[Flight], keep: &dyn Fn(&Flight) -> bool| {
        flights
            .iter()
            .filter(|f| Some(&f.currency) == currency.as_ref() && keep(f))
            .map(|f| f.price)
            .min_by(f64::total_cmp)
    };

    let days: Vec<ShadowDay> = searched
        .iter()
        .map(|(date, flights)| {
            let said = calendar.iter().find(|d| &d.date == date);
            ShadowDay {
                date: date.clone(),
                estimate: said.and_then(|d| d.cheapest),
                estimate_currency: said.and_then(|d| d.currency.clone()),
                estimate_status: said.and_then(|d| d.price_status),
                exact: lowest(flights, &|_| true),
                exact_ignav: lowest(flights, &|f| f.source == Source::Ignav),
                exact_bookable: lowest(flights, &|f| f.price_status.is_bookable()),
            }
        })
        .collect();

    let would_confirm = confirm_days(named, calendar);
    let miss = |price: &dyn Fn(&ShadowDay) -> Option<f64>| {
        let best = days.iter().filter_map(price).min_by(f64::total_cmp)?;
        let kept = days.iter().filter(|d| would_confirm.contains(&d.date)).filter_map(price).min_by(f64::total_cmp)?;
        // To the cent: these are differences of prices, not measurements.
        Some(((kept - best) * 100.0).round() / 100.0)
    };
    let cheapest_miss = miss(&|d| d.exact);
    let bookable_miss = miss(&|d| d.exact_bookable);
    Shadow { days, would_confirm, cheapest_miss, bookable_miss }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::{Flight, PriceStatus, Source};
    use crate::tools::ignav::CalendarDay;

    fn date(text: &str) -> chrono::NaiveDate {
        chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn day(date: &str, price: Option<f64>) -> CalendarDay {
        CalendarDay {
            date: date.to_string(),
            return_date: None,
            cheapest: price,
            currency: price.map(|_| "EUR".to_string()),
            price_status: price.map(|_| PriceStatus::Unconfirmed),
        }
    }

    fn flight(price: f64, currency: &str, source: Source) -> Flight {
        Flight {
            offer_id: format!("{source:?}-{price}"),
            source,
            price_status: match source {
                Source::Duffel => PriceStatus::Bookable,
                Source::Ignav => PriceStatus::Approximate,
                Source::Nuitee => PriceStatus::Live,
            },
            self_transfer: false,
            airline: "KLM".to_string(),
            price,
            currency: currency.to_string(),
            legs: Vec::new(),
            total_minutes: None,
            total_duration: None,
            checked_bags: None,
            carry_on_bags: None,
            expires_at: None,
        }
    }

    #[test]
    fn the_range_is_the_window_and_never_starts_before_today() {
        let today = date("2026-09-10");
        assert_eq!(range("2026-09-14", 3, today), Some((date("2026-09-11"), date("2026-09-17"))));
        // The window's first two days are over: they are not asked about.
        assert_eq!(range("2026-09-11", 3, today), Some((date("2026-09-10"), date("2026-09-14"))));
        // A window wholly in the past has nothing to ask.
        assert_eq!(range("2026-09-01", 3, today), None);
        assert_eq!(range("not a date", 3, today), None);
    }

    #[test]
    fn the_named_day_is_confirmed_whatever_it_costs_and_the_cheapest_others_with_it() {
        let days = [
            day("2026-09-11", Some(90.0)),
            day("2026-09-12", Some(300.0)),
            day("2026-09-13", Some(150.0)),
            day("2026-09-14", Some(400.0)), // the day asked about, and the dearest
            day("2026-09-15", Some(80.0)),
            day("2026-09-16", None),
            day("2026-09-17", Some(200.0)),
        ];
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-11", "2026-09-14", "2026-09-15"]);
        // With no fare for it at all, it is still the first to be searched:
        // the calendar is one provider's, and the other may fly that day.
        let mut unpriced = days.to_vec();
        unpriced[3] = day("2026-09-14", None);
        assert_eq!(confirm_days("2026-09-14", &unpriced), vec!["2026-09-11", "2026-09-14", "2026-09-15"]);
    }

    #[test]
    fn days_at_one_price_go_to_the_nearer_and_then_the_earlier() {
        let days = [
            day("2026-09-11", Some(100.0)),
            day("2026-09-13", Some(100.0)),
            day("2026-09-14", Some(250.0)),
            day("2026-09-15", Some(100.0)),
            day("2026-09-17", Some(100.0)),
        ];
        // The 13th and the 15th are both one day off; the 11th and 17th lose.
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-13", "2026-09-14", "2026-09-15"]);

        let days = [day("2026-09-12", Some(100.0)), day("2026-09-13", Some(100.0)), day("2026-09-14", None), day("2026-09-15", Some(100.0))];
        // One day off twice over: the earlier, then the other.
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-13", "2026-09-14", "2026-09-15"]);
    }

    #[test]
    fn a_day_priced_in_another_currency_is_not_ranked_against_the_rest() {
        let mut dollars = day("2026-09-12", Some(1.0));
        dollars.currency = Some("USD".to_string());
        let days = [dollars, day("2026-09-13", Some(150.0)), day("2026-09-14", Some(200.0)), day("2026-09-15", Some(120.0)), day("2026-09-16", Some(180.0))];
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-13", "2026-09-14", "2026-09-15"]);
    }

    #[test]
    fn a_calendar_that_ranked_the_cheapest_day_out_is_said_to_have_missed_by_what_it_would_cost() {
        // Searched: the 12th is the cheapest by far. The calendar called
        // it dear, so its three days are the 13th, the 14th and the 15th.
        let calendar = [
            day("2026-09-12", Some(400.0)),
            day("2026-09-13", Some(175.0)),
            day("2026-09-14", Some(310.0)),
            day("2026-09-15", Some(200.0)),
            day("2026-09-16", None),
        ];
        let searched = vec![
            ("2026-09-12".to_string(), vec![flight(150.0, "EUR", Source::Duffel)]),
            ("2026-09-13".to_string(), vec![flight(180.0, "EUR", Source::Duffel), flight(170.0, "EUR", Source::Ignav)]),
            ("2026-09-14".to_string(), vec![flight(300.0, "EUR", Source::Duffel)]),
            ("2026-09-15".to_string(), vec![]),
            ("2026-09-16".to_string(), vec![flight(220.0, "EUR", Source::Ignav)]),
        ];

        let shadow = compare("2026-09-14", &calendar, &searched);

        assert_eq!(shadow.would_confirm, vec!["2026-09-13", "2026-09-14", "2026-09-15"]);
        // Best of the window 150; best on the calendar's days 170.
        assert_eq!(shadow.cheapest_miss, Some(20.0));
        // Among prices that can be paid: 150 against 180.
        assert_eq!(shadow.bookable_miss, Some(30.0));

        let thirteenth = &shadow.days[1];
        assert_eq!(
            (thirteenth.date.as_str(), thirteenth.estimate, thirteenth.exact, thirteenth.exact_ignav, thirteenth.exact_bookable),
            ("2026-09-13", Some(175.0), Some(170.0), Some(170.0), Some(180.0))
        );
        // No fare by the calendar where a flight was found, and the other way about.
        assert_eq!((shadow.days[4].estimate, shadow.days[4].exact), (None, Some(220.0)));
        assert_eq!((shadow.days[3].estimate, shadow.days[3].exact), (Some(200.0), None));
        assert_eq!(shadow.days.len(), 5, "every searched day, in the order it was given");
    }

    #[test]
    fn a_calendar_whose_days_hold_the_cheapest_missed_by_nothing() {
        let calendar = [day("2026-09-13", Some(100.0)), day("2026-09-14", Some(300.0)), day("2026-09-15", Some(200.0))];
        let searched = vec![
            ("2026-09-13".to_string(), vec![flight(110.0, "EUR", Source::Duffel)]),
            ("2026-09-14".to_string(), vec![flight(290.0, "EUR", Source::Duffel)]),
            ("2026-09-15".to_string(), vec![flight(110.0, "EUR", Source::Ignav)]),
        ];
        let shadow = compare("2026-09-14", &calendar, &searched);
        assert_eq!((shadow.cheapest_miss, shadow.bookable_miss), (Some(0.0), Some(0.0)));
    }

    #[test]
    fn with_no_flight_on_any_day_there_is_nothing_to_have_missed() {
        let calendar = [day("2026-09-14", Some(100.0))];
        let searched = vec![("2026-09-14".to_string(), vec![])];
        let shadow = compare("2026-09-14", &calendar, &searched);
        assert_eq!((shadow.cheapest_miss, shadow.bookable_miss), (None, None));
    }

    #[test]
    fn flights_in_another_currency_than_most_are_left_out_of_a_days_price() {
        let calendar = [day("2026-09-14", Some(100.0))];
        let searched = vec![(
            "2026-09-14".to_string(),
            vec![flight(1.0, "USD", Source::Ignav), flight(120.0, "EUR", Source::Duffel), flight(130.0, "EUR", Source::Duffel)],
        )];
        assert_eq!(compare("2026-09-14", &calendar, &searched).days[0].exact, Some(120.0));
    }
}
