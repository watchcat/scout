//! Starting a fare watch, and reading it every day.
//!
//! A fare watch is the price watch's sibling with a route where the address
//! would be: Scout asks a range provider once a day what the route costs on
//! the watched dates, confirms a cheap date with an exact search, and sends
//! one message. The pass below is written against the two provider roles and
//! not against Ignav and Duffel, so a later provider is a new implementation
//! and a line in `fare_pair`, and a watch is never read by a provider it was
//! not started on.
//!
//! What a check writes and every sentence for the user live in `fare_watch`;
//! the rows in `store::fare_watches`. This file starts the watch, reads it,
//! and confirms what the calendar promises.

use crate::core::blocking;
use crate::fare_watch::{
    FareReading, Found, MAX_LIVE_FARES, calendar_span, candidates, dates, decide, read_calendar, route,
    say_already, say_full, say_full_of_fares, say_watching, stay_of, threshold, worth_moving,
};
use crate::metrics::Metrics;
use crate::store::{FareCheck, FareWatch, FareWatchStarted, NewFareWatch, Store};
use crate::tools::duffel::{DuffelClient, Flight, FlightQuery, Leg, Providers, merged_search};
use crate::tools::ignav::{CALENDAR_MAX_DAYS, CalendarDay, IgnavClient};
use crate::watch::{self, Answer, Pass, at_or_under, money, tidy_title};
use std::time::Duration;

/// A provider that prices a span of departure dates in one request.
pub(crate) trait RangeFares: Send + Sync {
    /// What a watch's row calls it: "ignav". Lower case, never changed
    /// once a watch has been started on it.
    fn name(&self) -> &'static str;
    /// The most dates one request prices.
    fn max_days(&self) -> i64;
    fn calendar(
        &self,
        watch: &FareQuery,
        start: chrono::NaiveDate,
        end: chrono::NaiveDate,
    ) -> impl std::future::Future<Output = Result<Vec<CalendarDay>, String>> + Send;
}

/// A provider that prices one journey on given dates and names flights.
pub(crate) trait ExactFares: Send + Sync {
    fn name(&self) -> &'static str;
    /// The cheapest flight in `currency`, or `None` when none was found.
    fn confirm(
        &self,
        watch: &FareQuery,
        depart: chrono::NaiveDate,
        back: Option<chrono::NaiveDate>,
        currency: &str,
    ) -> impl std::future::Future<Output = Result<Option<Found>, String>> + Send;
}

/// The two a watch is read and confirmed by. Generic and not boxed: a
/// trait with an `async fn` is not object-safe, and when there are
/// several of a role the choice becomes an enum that implements it.
pub(crate) struct FarePair<R: RangeFares, E: ExactFares> {
    pub range: R,
    pub exact: E,
}

/// Ignav's cheapest-dates search.
pub(crate) struct IgnavRange(pub IgnavClient);

/// The merged search: Ignav, with Duffel and Nuitee where they are
/// configured. Its name lists them, "duffel+ignav+nuitee" at the fullest.
pub(crate) struct MergedExact {
    pub ignav: IgnavClient,
    pub duffel: Option<DuffelClient>,
    pub nuitee: Option<crate::tools::nuitee::NuiteeClient>,
}

/// The pair this install watches fares with, or `None` when it has no
/// range provider. The one place that chooses: a second provider of
/// either role is added here.
pub(crate) fn fare_pair(
    ignav: Option<&IgnavClient>,
    duffel: Option<&DuffelClient>,
    nuitee: Option<&crate::tools::nuitee::NuiteeClient>,
) -> Option<FarePair<IgnavRange, MergedExact>> {
    let ignav = ignav?;
    Some(FarePair {
        range: IgnavRange(ignav.clone()),
        exact: MergedExact { ignav: ignav.clone(), duffel: duffel.cloned(), nuitee: nuitee.cloned() },
    })
}

/// Both roles for an install that has no fare provider: it is never
/// asked. A watch's `range_provider` is some provider's name and this
/// one's is none of them, so the pass reads every watch as one whose
/// provider is not configured, with no request and no bill, and the week
/// of that ends it with a message. Without this the pass would not run at
/// all, and a watch started while there was a provider would sit live for
/// good: on its owner's list, inside their cap, and never heard of again.
pub(crate) struct NoProvider;

impl RangeFares for NoProvider {
    fn name(&self) -> &'static str {
        "none"
    }

    fn max_days(&self) -> i64 {
        0
    }

    async fn calendar(
        &self,
        _watch: &FareQuery,
        _start: chrono::NaiveDate,
        _end: chrono::NaiveDate,
    ) -> Result<Vec<CalendarDay>, String> {
        Err("no fare provider is configured".to_string())
    }
}

impl ExactFares for NoProvider {
    fn name(&self) -> &'static str {
        "none"
    }

    async fn confirm(
        &self,
        _watch: &FareQuery,
        _depart: chrono::NaiveDate,
        _back: Option<chrono::NaiveDate>,
        _currency: &str,
    ) -> Result<Option<Found>, String> {
        Err("no fare provider is configured".to_string())
    }
}

/// Route, party and filters: what both requests need of a watch.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FareQuery {
    pub origin: String,
    pub destination: String,
    pub adults: i64,
    pub cabin_class: Option<String>,
    pub max_connections: Option<i64>,
    /// The market to ask in, as the watch keeps it; `None` is the provider's own.
    pub market: Option<String>,
    pub stay_days: Option<i64>,
}

/// What both requests need of a watch. The stay is the watch's own length
/// of trip on every date: a return is priced as a return, a window with its
/// fixed nights, a one-way without one.
fn query_of(watch: &FareWatch) -> FareQuery {
    FareQuery {
        origin: watch.origin.clone(),
        destination: watch.destination.clone(),
        adults: watch.adults,
        cabin_class: watch.cabin_class.clone(),
        max_connections: watch.max_connections,
        market: watch.market.clone(),
        stay_days: stay_of(watch),
    }
}

/// A provider's failure as the pass logs it: the cause, not the whole
/// body, which names neither route nor account either way.
fn short(error: impl ToString) -> String {
    error.to_string().chars().take(200).collect()
}

/// The client asking in the watch's own market. The market decides the
/// currency, and a watch reads one currency from its first day to its last.
fn in_market(client: &IgnavClient, watch: &FareQuery) -> IgnavClient {
    match &watch.market {
        Some(market) => client.clone().with_market(market),
        None => client.clone(),
    }
}

impl RangeFares for IgnavRange {
    fn name(&self) -> &'static str {
        "ignav"
    }

    fn max_days(&self) -> i64 {
        CALENDAR_MAX_DAYS
    }

    async fn calendar(
        &self,
        watch: &FareQuery,
        start: chrono::NaiveDate,
        end: chrono::NaiveDate,
    ) -> Result<Vec<CalendarDay>, String> {
        // The calendar prices a return as a fixed stay, so the query's own
        // departure never travels: the stay is counted from the range's
        // first day, and every date is priced with a return that far on.
        let written = |d: chrono::NaiveDate| d.format("%Y-%m-%d").to_string();
        let query = FlightQuery {
            origin: watch.origin.clone(),
            destination: watch.destination.clone(),
            departure_date: written(start),
            return_date: watch.stay_days.map(|n| written(start + chrono::Duration::days(n))),
            adults: Some(watch.adults as u32),
            cabin_class: watch.cabin_class.clone(),
            max_connections: watch.max_connections.map(|n| n as u8),
            flex_days: None,
        };
        in_market(&self.0, watch).cheapest_dates(&query, start, end).await.map_err(short)
    }
}

impl ExactFares for MergedExact {
    fn name(&self) -> &'static str {
        match (&self.duffel, &self.nuitee) {
            (Some(_), Some(_)) => "duffel+ignav+nuitee",
            (Some(_), None) => "duffel+ignav",
            (None, Some(_)) => "ignav+nuitee",
            (None, None) => "ignav",
        }
    }

    async fn confirm(
        &self,
        watch: &FareQuery,
        depart: chrono::NaiveDate,
        back: Option<chrono::NaiveDate>,
        currency: &str,
    ) -> Result<Option<Found>, String> {
        let written = |d: chrono::NaiveDate| d.format("%Y-%m-%d").to_string();
        let query = FlightQuery {
            origin: watch.origin.clone(),
            destination: watch.destination.clone(),
            departure_date: written(depart),
            return_date: back.map(written),
            adults: Some(watch.adults as u32),
            cabin_class: watch.cabin_class.clone(),
            max_connections: watch.max_connections.map(|n| n as u8),
            flex_days: None,
        };
        let mut flights =
            merged_search(
                Providers {
                    duffel: self.duffel.as_ref(),
                    ignav: Some(&in_market(&self.ignav, watch)),
                    // Asked in the watch's own currency and market, as the
                    // range was read: a fare in any other is never compared.
                    nuitee: self
                        .nuitee
                        .clone()
                        .map(|client| match &watch.market {
                            Some(market) => client.with_market(market),
                            None => client,
                        })
                        .map(|client| client.with_currency(currency))
                        .as_ref(),
                },
                &query,
            )
            .await
            .map_err(short)?;
        // One currency is watched; the rest is not compared against it, here
        // as in every ranking.
        let wanted = currency.to_uppercase();
        flights.retain(|flight| flight.currency.to_uppercase() == wanted);
        // One copy of each journey, the firmest: a quote that cannot be
        // paid must not end a watch in place of a payable copy of the same
        // flights, as it could not top the list in a search.
        let mut flights = crate::tools::duffel::firmest_copies(flights);
        // The lowest fare wins; on a tie the traveller leaves earliest.
        flights.sort_by(|a, b| {
            a.price.total_cmp(&b.price).then_with(|| {
                a.legs
                    .first()
                    .map(|leg| &leg.departing_at_local)
                    .cmp(&b.legs.first().map(|leg| &leg.departing_at_local))
            })
        });
        let Some(flight) = flights.into_iter().next() else {
            return Ok(None);
        };
        Ok(Some(Found {
            depart,
            back,
            price: flight.price,
            bookable: flight.price_status.is_bookable(),
            airline: tidy_title(&flight.airline),
            legs: flight.legs.iter().map(leg_line).collect(),
            link: self.booking_link(&flight).await,
            by: self.name(),
        }))
    }
}

impl MergedExact {
    /// Where the flight found can be bought. A bookable price needs none:
    /// Duffel's checkout opens on its own search box, so the message asks
    /// for a reply instead. An Ignav fare names its first seller, kept only
    /// when it is an address the message may carry.
    async fn booking_link(&self, flight: &Flight) -> Option<String> {
        // Only an Ignav fare has a link asked for here. Nuitee's takes
        // eleven seconds and draws on an allowance, for a page whose price
        // is its own; the message says "from" and the desk fetches the link
        // when the traveller asks.
        if flight.source != crate::tools::duffel::Source::Ignav || flight.offer_id.trim().is_empty() {
            return None;
        }
        let links = self.ignav.booking_links(flight.offer_id.trim()).await.ok()?;
        let url = links.options.into_iter().next().map(|option| option.url)?;
        // The address as the parser wrote it back, never the provider's
        // own string: that one can carry a line break and a sentence
        // after it, which a parse forgives and a message would send. One
        // with a name or a password in it is not a shop's page.
        reqwest::Url::parse(&url)
            .ok()
            .filter(|parsed| parsed.scheme() == "https" && parsed.username().is_empty() && parsed.password().is_none())
            .map(|parsed| parsed.to_string())
    }
}

/// One leg as a message names it: "KL1693 06:55–09:05". The times are the
/// HH:MM in the local stamps both providers write ("2026-09-14T09:15:00"),
/// and the line is tidied like any provider text a message carries.
fn leg_line(leg: &Leg) -> String {
    let at = |stamped: &str| stamped.chars().skip(11).take(5).collect::<String>();
    tidy_title(&format!(
        "{} {}–{}",
        leg.flights.join("/"),
        at(&leg.departing_at_local),
        at(&leg.arriving_at_local)
    ))
}

pub(crate) struct FareAsk<'a> {
    pub account_id: i64,
    pub reply_to: &'a scout_api::ReplyTo,
    pub origin: &'a str,
    pub destination: &'a str,
    pub depart_from: chrono::NaiveDate,
    pub depart_to: Option<chrono::NaiveDate>,
    pub return_date: Option<chrono::NaiveDate>,
    pub stay_days: Option<i64>,
    pub adults: Option<u32>,
    pub cabin_class: Option<&'a str>,
    pub max_connections: Option<u8>,
    /// The traveller's market, two letters, where the run knows one.
    pub market: Option<&'a str>,
    pub target: Option<f64>,
    pub currency: Option<&'a str>,
}

/// A code as the watch keeps it. The providers take IATA codes only, so a
/// place by any other name is refused before anything is asked or billed.
fn iata(label: &str, value: &str) -> anyhow::Result<String> {
    let code = value.trim().to_ascii_uppercase();
    if code.len() == 3 && code.chars().all(|c| c.is_ascii_alphabetic()) {
        Ok(code)
    } else {
        anyhow::bail!(
            "{label} must be a 3-letter IATA airport or city code (AMS, LHR, NYC), not {value:?}"
        )
    }
}

/// The dates have gone by: said with the first of them, so the person sees
/// which.
fn say_past(depart_from: chrono::NaiveDate) -> String {
    format!(
        "I cannot watch this fare: {} has already passed. Ask again with dates in the future.",
        depart_from.format("%-d %B")
    )
}

/// A range provider's name as a sentence says it: "ignav" reads "Ignav".
/// The sentence names whoever reads the watch, so a second provider's
/// silence is never blamed on the first.
fn provider_name(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => "No fare provider".to_string(),
    }
}

/// Records one billed request against the account that caused it. A failure
/// here is logged and swallowed: the request has already been paid for, and
/// losing the answer as well would make a bookkeeping problem into a
/// user-facing one.
async fn bill(store: &Store, account_id: i64) {
    let theirs = store.clone();
    if let Err(error) = blocking(move || theirs.log_request(account_id, Store::FARE_WATCH)).await {
        tracing::warn!(error = %error, "could not record a fare watch's request for /stat");
    }
}

/// Starts a fare watch, if today's fare can be read and there is anything
/// to wait for.
///
/// The refusals are answers, not errors: each is a sentence for the person
/// that says why. An error is a request no watch could be built from, which
/// is the caller's mistake, or the store's own failure.
/// The longest stay a window is priced with, and how far ahead any date
/// of a watch may lie. Airlines sell about a year out; past that a
/// request is billed and prices nothing.
const MAX_STAY_DAYS: i64 = 60;
const MAX_DAYS_AHEAD: i64 = 360;

pub(crate) async fn start<R: RangeFares, E: ExactFares>(
    store: &Store,
    pair: &FarePair<R, E>,
    ask: FareAsk<'_>,
    now: chrono::NaiveDateTime,
) -> anyhow::Result<Answer> {
    let origin = iata("origin", ask.origin)?;
    let destination = iata("destination", ask.destination)?;
    let adults = ask.adults.unwrap_or(1);
    if adults == 0 || adults > 9 {
        anyhow::bail!("adults must be between 1 and 9, got {adults}");
    }
    let currency = ask.currency.map(|c| c.trim().to_ascii_uppercase()).filter(|c| !c.is_empty());
    if ask.target.is_some() != currency.is_some() {
        anyhow::bail!(
            "target and currency go together: pass both when the user named an amount, \
             neither for a drop watch"
        );
    }
    if let Some(target) = ask.target {
        // A cent is the least anything prices in, and the comparison is made
        // in cents: under one there is nothing for a fare to come down to.
        if !target.is_finite() || target < 0.01 {
            anyhow::bail!("target must be an amount of one cent or more, as the user named it");
        }
    }
    if ask.return_date.is_some() && ask.depart_to.is_some() {
        anyhow::bail!(
            "return_date is for exact dates and depart_to for a window: \
             pass one or the other, not both"
        );
    }
    if ask.stay_days.is_some() && ask.depart_to.is_none() {
        anyhow::bail!("stay_days is for a window of departures: pass depart_to with it");
    }
    if let Some(back) = ask.return_date {
        if back < ask.depart_from {
            anyhow::bail!(
                "return_date {} is before depart_from {}",
                back.format("%Y-%m-%d"),
                ask.depart_from.format("%Y-%m-%d")
            );
        }
    }
    if let Some(nights) = ask.stay_days {
        if !(0..=MAX_STAY_DAYS).contains(&nights) {
            anyhow::bail!("stay_days must be between 0 and {MAX_STAY_DAYS}, got {nights}");
        }
    }
    // What the providers would refuse, refused here with words the model
    // can act on: a request that never leaves is not billed, and is not
    // said to the user as a provider that did not answer.
    let written = |d: chrono::NaiveDate| d.format("%Y-%m-%d").to_string();
    FlightQuery {
        origin: ask.origin.trim().to_string(),
        destination: ask.destination.trim().to_string(),
        departure_date: written(ask.depart_from),
        return_date: ask.return_date.map(written),
        adults: Some(adults),
        cabin_class: ask.cabin_class.map(str::to_string),
        max_connections: ask.max_connections,
        flex_days: None,
    }
    .validate()
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let last_day = ask.return_date.or(ask.depart_to).unwrap_or(ask.depart_from);
    if (last_day - now.date()).num_days() > MAX_DAYS_AHEAD {
        anyhow::bail!("fares are sold about a year ahead: no date may be more than {MAX_DAYS_AHEAD} days from today");
    }
    if ask.depart_from <= now.date() {
        return Ok(Answer::not_started("in_the_past", say_past(ask.depart_from)));
    }
    let depart_to = ask.depart_to.unwrap_or(ask.depart_from);
    if let Some(to) = ask.depart_to {
        let days = (to - ask.depart_from).num_days() + 1;
        let max = pair.range.max_days();
        if !(2..=max).contains(&days) {
            return Ok(Answer::not_started(
                "window_too_long",
                format!(
                    "I can watch a window of 2 to {max} departure dates, not {days}. \
                     Ask again with a shorter one."
                ),
            ));
        }
    }
    // Kept lower case: the store compares the kept text, and "Business" and
    // "business" are one cabin.
    let cabin = ask.cabin_class.map(|c| c.trim().to_ascii_lowercase()).filter(|c| !c.is_empty());
    let max_connections = ask.max_connections.map(i64::from);
    let market = ask.market.map(|m| m.trim().to_ascii_uppercase()).filter(|m| m.len() == 2);
    let adults = i64::from(adults);

    // Before the provider is asked for anything. The store decides all three
    // again under its lock when the watch is written; this is what spares a
    // billed request for a watch that could not start.
    let (theirs, account_id) = (store.clone(), ask.account_id);
    let (fares, prices) = blocking(move || {
        Ok((theirs.live_fare_watches(account_id)?, theirs.live_watches(account_id)?))
    })
    .await?;
    if let Some(there) = fares.iter().find(|watch| {
        watch.origin == origin
            && watch.destination == destination
            && watch.depart_from == ask.depart_from
            && watch.depart_to == depart_to
            && watch.return_date == ask.return_date
            && watch.stay_days == ask.stay_days
            && watch.adults == adults
            && watch.cabin_class == cabin
            && watch.max_connections == max_connections
    }) {
        return Ok(Answer::not_started("watching_already", say_already(there)));
    }
    if fares.len() as i64 >= MAX_LIVE_FARES {
        return Ok(Answer::not_started("at_fare_cap", say_full_of_fares()));
    }
    if fares.len() as i64 + prices.len() as i64 >= watch::MAX_LIVE {
        return Ok(Answer::not_started("at_cap", say_full()));
    }

    // The watch as it would be written, read once before it is: the span,
    // the stay and the sentences below all take a watch, not an ask.
    let memory = FareWatch {
        id: 0,
        account_id: ask.account_id,
        channel: ask.reply_to.channel.clone(),
        address: ask.reply_to.address.clone(),
        origin: origin.clone(),
        destination: destination.clone(),
        depart_from: ask.depart_from,
        depart_to,
        return_date: ask.return_date,
        stay_days: ask.stay_days,
        adults,
        cabin_class: cabin.clone(),
        max_connections,
        currency: currency.clone().unwrap_or_default(),
        target: ask.target,
        first_price: 0.0,
        last_price: 0.0,
        lowest_price: 0.0,
        lowest_on: None,
        range_provider: pair.range.name().to_string(),
        market: market.clone(),
        confirmed_price: None,
        confirmed_by: None,
        offered: None,
        last_checked_at: now,
        last_read_at: now,
        unreadable_streak: 0,
        unreached_since: None,
        created_at: now,
        expires_at: now,
        ended: None,
    };
    let Some((start, end)) = calendar_span(&memory, now.date()) else {
        // Past the in_the_past check above, every span has dates in it; this
        // is the same refusal, for the watch whose dates went by meanwhile.
        return Ok(Answer::not_started("in_the_past", say_past(ask.depart_from)));
    };
    let query = FareQuery {
        origin: origin.clone(),
        destination: destination.clone(),
        adults,
        cabin_class: cabin.clone(),
        max_connections,
        market: market.clone(),
        stay_days: stay_of(&memory),
    };
    let days = pair.range.calendar(&query, start, end).await;
    // Billed whatever came of it: the request was made, and how the account
    // spent is what this counts.
    bill(store, ask.account_id).await;
    let days = match days {
        Ok(days) => days,
        // Not the error's own words: they name the provider's internals, and
        // the person is owed what happened, not its status code.
        Err(_) => {
            return Ok(Answer::not_started(
                "failed",
                format!(
                    "I cannot watch this fare: {} did not answer. \
                     A watch that cannot be checked is not started.",
                    provider_name(pair.range.name())
                ),
            ));
        }
    };
    // A drop watch is priced in whatever the calendar prices in: there is no
    // target currency to ask it in, so the first priced day names it.
    let currency = match currency {
        Some(currency) => currency,
        None => {
            days.iter()
                .filter(|day| day.cheapest.is_some())
                .find_map(|day| day.currency.clone())
                .unwrap_or_default()
                .to_uppercase()
        }
    };
    // The provider's own word, and it is written into every sentence about
    // this watch: three letters, or it is not a currency.
    if !(currency.len() == 3 && currency.chars().all(|c| c.is_ascii_uppercase())) {
        return Ok(Answer::not_started(
            "no_price",
            "I cannot watch this fare: no fare came back in a currency I can name. \
             A watch that cannot be checked is not started."
                .to_string(),
        ));
    }
    let (own, neighbours) = match read_calendar(memory.depart_from, memory.depart_to, &currency, &days) {
        FareReading::Price { own, neighbours } => (own, neighbours),
        FareReading::Unreadable(why) | FareReading::Failed(why) => {
            return Ok(Answer::not_started(
                "no_price",
                format!(
                    "I cannot watch this fare: {why}. A watch that cannot be checked is not started."
                ),
            ));
        }
    };
    if let Some(target) = ask.target {
        if at_or_under(own.amount, target) {
            // At it to the cent, or under: said as it is, with the fare that
            // was read beside the amount asked about.
            let how = if at_or_under(target, own.amount) { "exactly" } else { "under" };
            return Ok(Answer::not_started(
                "already_under",
                format!(
                    "{}, {} is already from {}, {how} the {} you asked about, \
                     so there is nothing to watch for. \
                     Ask me to search it and I will show the flights.",
                    route(&memory),
                    dates(&memory),
                    money(own.amount, &currency),
                    money(target, &currency),
                ),
            ));
        }
    }

    // Sixty days, or the last departure at midnight: a watch outlives neither.
    let last_departure =
        depart_to.and_hms_opt(0, 0, 0).unwrap_or(now + chrono::Duration::days(watch::DAYS));
    let expires_at = (now + chrono::Duration::days(watch::DAYS)).min(last_departure);
    // The store checks the caps and the double ask again under its own lock;
    // the range name is hoisted because the write below must own all it holds.
    let range_provider = pair.range.name();
    let (theirs, reply_to) = (store.clone(), ask.reply_to.clone());
    let lowest_on = if memory.is_exact() {
        // An exact watch has only the one date, which the row already names;
        // a window keeps the departure its fare was read on.
        None
    } else {
        Some(own.depart)
    };
    let started = blocking(move || {
        theirs.start_fare_watch(
            &NewFareWatch {
                account_id: ask.account_id,
                channel: &reply_to.channel,
                address: &reply_to.address,
                origin: &origin,
                destination: &destination,
                depart_from: ask.depart_from,
                depart_to,
                return_date: ask.return_date,
                stay_days: ask.stay_days,
                adults,
                cabin_class: cabin.as_deref(),
                max_connections,
                currency: &currency,
                target: ask.target,
                price: own.amount,
                lowest_on,
                range_provider,
                market: market.as_deref(),
                now,
                expires_at,
            },
            watch::MAX_LIVE,
            MAX_LIVE_FARES,
        )
    })
    .await?;
    Ok(match started {
        FareWatchStarted::Started(watch) => Answer {
            started: Some(watch.id),
            say: say_watching(&watch, &neighbours),
            outcome: "started",
        },
        FareWatchStarted::Already(there) => {
            Answer::not_started("watching_already", say_already(&there))
        }
        FareWatchStarted::FullOfFares => Answer::not_started("at_fare_cap", say_full_of_fares()),
        FareWatchStarted::Full => Answer::not_started("at_cap", say_full()),
    })
}

/// How long after a check a watch is due its next: twenty hours, as a price
/// watch's is. The tick that looks is hourly, so a watch is read every
/// twenty hours or twenty-one.
const CHECK_EVERY_HOURS: i64 = 20;

/// How long one reading of a calendar may take. Past it the check counts as
/// a request that failed: one silent provider must not hold the pass.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// The wait between two watches of a pass. One provider answers every read,
/// so a pass does not arrive as a burst.
const BETWEEN_WATCHES: Duration = Duration::from_secs(1);

/// One watch's daily reading. No request where none is owed one: a watch
/// started on another range provider is never asked of this one, and a
/// watch whose dates have come ends on the span rule with nothing asked.
async fn read_one<R: RangeFares>(
    store: &Store,
    range: &R,
    watch: &FareWatch,
    now: chrono::NaiveDateTime,
) -> FareReading {
    if watch.range_provider != range.name() {
        // Two providers price one route differently, and a drop watch sets
        // today's fare against the first: asking another provider would
        // compare fares nobody can compare. The week of failures ends it
        // with a message, as any week nothing could be read.
        return FareReading::Failed("its fare provider is not configured".to_string());
    }
    let Some((start, end)) = calendar_span(watch, now.date()) else {
        return FareReading::Unreadable("its dates have passed".to_string());
    };
    let query = query_of(watch);
    let read = std::panic::AssertUnwindSafe(async {
        match tokio::time::timeout(READ_TIMEOUT, range.calendar(&query, start, end)).await {
            Ok(Ok(days)) => read_calendar(watch.depart_from, watch.depart_to, &watch.currency, &days),
            Ok(Err(error)) => FareReading::Failed(error),
            Err(_) => {
                let secs = READ_TIMEOUT.as_secs();
                FareReading::Failed(format!("it did not answer in time ({secs} s)"))
            }
        }
    });
    let reading = match futures::FutureExt::catch_unwind(read).await {
        Ok(reading) => reading,
        Err(_) => {
            tracing::error!(
                watch = watch.id,
                "reading a fare watch's calendar panicked; counted as a request that failed"
            );
            FareReading::Failed("reading it panicked".to_string())
        }
    };
    bill(store, watch.account_id).await;
    reading
}

/// One candidate's confirming search, billed to the watch's account.
///
/// The return is the watch's own and not the calendar's echo of it: the
/// user's return date for their own departure, the watch's length of stay
/// after any other. A provider that left the return off a day would
/// otherwise have a return watch confirmed, and announced, on a one-way
/// fare.
///
/// Guarded as the reading is: given up on after `READ_TIMEOUT`, and a
/// panic in it caught, so one search cannot hold or end the pass.
async fn confirm_one<E: ExactFares>(
    store: &Store,
    exact: &E,
    watch: &FareWatch,
    depart: chrono::NaiveDate,
) -> Result<Option<Found>, String> {
    let back = match watch.return_date {
        Some(back) if watch.is_exact() && depart == watch.depart_from => Some(back),
        _ => stay_of(watch).map(|nights| depart + chrono::Duration::days(nights)),
    };
    let query = query_of(watch);
    let search = std::panic::AssertUnwindSafe(async {
        match tokio::time::timeout(READ_TIMEOUT, exact.confirm(&query, depart, back, &watch.currency)).await {
            Ok(found) => found,
            Err(_) => Err(format!("it did not answer in time ({} s)", READ_TIMEOUT.as_secs())),
        }
    });
    let found = match futures::FutureExt::catch_unwind(search).await {
        Ok(found) => found,
        Err(_) => {
            tracing::error!(watch = watch.id, "confirming a fare watch's candidate panicked");
            Err("confirming it panicked".to_string())
        }
    };
    bill(store, watch.account_id).await;
    // The same search reached Nuitee where it is one of the pair, and
    // `/stat` counts what was asked of it apart.
    if exact.name().contains("nuitee") {
        crate::tools::duffel::note_request(store.clone(), watch.account_id, Store::NUITEE_SEARCH).await;
    }
    found
}

/// Counts a candidate that did not become a message. A search that found
/// the date dearer, or found nothing, is `unconfirmed`: the number that
/// says whether a calendar's estimates can be trusted. A search that
/// failed says nothing about the estimate and is only logged.
fn not_confirmed(metrics: &Metrics, watch: i64, found: &Result<Option<Found>, String>) {
    match found {
        Err(why) => tracing::info!(watch, why, "a fare watch's confirming search failed"),
        Ok(_) => metrics.fare_watch_unconfirmed(),
    }
}

/// The fare read for the user's own dates, where the check read one: what a
/// confirmed neighbour is set against for the other-dates message.
fn own_amount(reading: &FareReading) -> Option<f64> {
    match reading {
        FareReading::Price { own, .. } => Some(own.amount),
        FareReading::Unreadable(_) | FareReading::Failed(_) => None,
    }
}

/// Checks every fare watch that is due at `now`: reads its calendar,
/// confirms a cheap date, and writes what came of it. One watch at a time,
/// a second apart.
///
/// The shape of the price pass in `watch.rs`: the store's lock is held to
/// list the watches and again to write each check, and never while a
/// provider is being asked; a watch is stamped as checked before its
/// calendar is asked for; a read that panics is caught here and counted as
/// a request that came to nothing. Uncaught it would take the pass with it,
/// and that calendar would be asked for first, and panic first, at every
/// pass after.
///
/// What differs is the reading: a watch whose provider is not this pair's
/// is not asked at all, a watch whose dates have passed ends without a
/// request, and a candidate is confirmed before anything is sent — two
/// confirming searches a watch at most. Every request is billed to the
/// watch's account, each check counted by how it went, and each watch the
/// pass ends, or offers other dates to, by why.
pub(crate) async fn check_due<R: RangeFares, E: ExactFares>(
    store: &Store,
    metrics: &Metrics,
    pair: &FarePair<R, E>,
    now: chrono::NaiveDateTime,
    pass_budget: Duration,
) -> anyhow::Result<Pass> {
    let theirs = store.clone();
    let checked_before = now - chrono::Duration::hours(CHECK_EVERY_HOURS);
    let due = blocking(move || theirs.due_fare_watches(now, checked_before)).await?;
    let began = tokio::time::Instant::now();
    let mut pass = Pass { due: due.len(), ..Pass::default() };
    for (n, watch) in due.iter().enumerate() {
        if began.elapsed() >= pass_budget {
            pass.left = due.len() - n;
            tracing::warn!(
                left = pass.left,
                "the fare-watch pass ran out of time; the rest wait for the next tick"
            );
            break;
        }
        if n > 0 {
            tokio::time::sleep(BETWEEN_WATCHES).await;
        }
        let id = watch.id;
        let theirs = store.clone();
        match blocking(move || theirs.mark_fare_watch_checking(id, now)).await {
            Ok(true) => {}
            // Stopped since the pass listed it: the provider is not asked.
            Ok(false) => continue,
            Err(error) => {
                tracing::warn!(
                    watch = id,
                    error = %error,
                    "could not stamp a fare watch as checked; left for the next tick"
                );
                continue;
            }
        }
        let reading = read_one(store, &pair.range, watch, now).await;
        let limit = threshold(watch.target, watch.first_price);
        let sought = candidates(watch, &reading);
        let mut hit: Option<Found> = None;
        let mut also: Option<Found> = None;
        let mut offer: Option<Found> = None;
        if watch.is_exact() {
            // The user's own dates first; the second entry, where there is
            // one, is the neighbour worth naming beside the hit.
            if let Some(day) = sought.hits.first() {
                match confirm_one(store, &pair.exact, watch, day.depart).await {
                    Ok(Some(found)) if at_or_under(found.price, limit) => hit = Some(found),
                    other => not_confirmed(metrics, id, &other),
                }
            }
            if let (Some(confirmed), Some(day)) = (hit.as_ref(), sought.hits.get(1)) {
                // Beside a hit, not instead of one: the search runs only once
                // the hit is known, and the neighbour is named only when it
                // confirms cheaper still.
                match confirm_one(store, &pair.exact, watch, day.depart).await {
                    // Cheaper by enough to move a trip for, as the
                    // calendar's figure had to be: a cent is not a reason.
                    Ok(Some(found)) if worth_moving(found.price, confirmed.price) => also = Some(found),
                    other => not_confirmed(metrics, id, &other),
                }
            }
            if let (Some(day), Some(own)) = (sought.offer.as_ref(), own_amount(&reading)) {
                match confirm_one(store, &pair.exact, watch, day.depart).await {
                    Ok(Some(found))
                        if at_or_under(found.price, limit) && worth_moving(found.price, own) =>
                    {
                        offer = Some(found);
                    }
                    other => not_confirmed(metrics, id, &other),
                }
            }
        } else {
            // Every date of a window is the user's own: the cheapest first,
            // and the next when it does not confirm. Two at most.
            for day in sought.hits.iter().take(2) {
                match confirm_one(store, &pair.exact, watch, day.depart).await {
                    Ok(Some(found)) if at_or_under(found.price, limit) => {
                        hit = Some(found);
                        break;
                    }
                    other => not_confirmed(metrics, id, &other),
                }
            }
        }
        let verdict = decide(watch, &reading, hit.as_ref(), also.as_ref(), offer.as_ref(), now);
        // Counted as a check whatever becomes of the write below: the
        // request was made, and how providers answer is what this counts.
        metrics.fare_watch_checked(verdict.outcome);
        // And said, where no fare was read: which watch, how it went and
        // why. Not the route, which is one person's business; the watch's
        // number finds it for whoever may look.
        if let FareReading::Unreadable(why) | FareReading::Failed(why) = &reading {
            tracing::info!(
                watch = id,
                outcome = verdict.outcome,
                why,
                "a fare watch's check read no fare"
            );
        }
        let (theirs, decided) = (store.clone(), verdict.clone());
        let written = blocking(move || {
            theirs.record_fare_check(&FareCheck {
                id,
                now,
                depart_from: decided.depart_from,
                last_price: decided.last_price,
                lowest_price: decided.lowest_price,
                lowest_on: decided.lowest_on,
                last_read_at: decided.last_read_at,
                unreadable_streak: decided.unreadable_streak,
                unreached_since: decided.unreached_since,
                confirmed_price: decided.confirmed_price,
                confirmed_by: decided.confirmed_by.as_deref(),
                ended: decided.ended.as_ref().map(|(why, say)| (*why, say.as_str())),
                offered: decided.offered.as_ref().map(|(on, price, say)| (*on, *price, say.as_str())),
            })
        })
        .await;
        match written {
            Ok(true) => {
                pass.checked += 1;
                // An offer queued a message as an ending did, and the caller
                // wakes the outbox on either.
                if verdict.ended.is_some() || verdict.offered.is_some() {
                    pass.ended += 1;
                }
                if let Some((why, _)) = &verdict.ended {
                    metrics.fare_watch_ended(why);
                    tracing::info!(watch = id, why, "a fare watch ended");
                }
                if verdict.offered.is_some() {
                    metrics.fare_watch_offered();
                    tracing::info!(watch = id, "a fare watch offered other dates");
                }
            }
            Ok(false) => tracing::info!(
                watch = id,
                "a fare watch was stopped while its calendar was read; nothing written"
            ),
            Err(error) => tracing::warn!(
                watch = id,
                error = %error,
                "could not write a fare watch's check; it was stamped, so the next is in a day"
            ),
        }
    }
    pass.took = began.elapsed();
    // How many are running after the pass, for `/metrics`: counted here,
    // once an hour, so the number is as old as the last pass and costs
    // the page nothing to show.
    let theirs = store.clone();
    match blocking(move || theirs.count_live_fare_watches()).await {
        Ok(live) => metrics.fare_watches_live(live),
        Err(error) => tracing::warn!(error = %error, "could not count the live fare watches"),
    }
    Ok(pass)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{NewFareWatch, NewWatch, Store};
    use crate::tools::duffel::PriceStatus;
    use scout_api::ReplyTo;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::{Mutex, atomic::AtomicBool};
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn date(text: &str) -> chrono::NaiveDate {
        chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn at(text: &str) -> chrono::NaiveDateTime {
        chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    /// Now, held: the 2nd of May 2027, morning. Every departure below is
    /// counted from it.
    fn clock() -> chrono::NaiveDateTime {
        at("2027-05-02 09:00:00")
    }

    fn a_store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Store::open(dir.path().join("fare.duckdb")).unwrap(), dir)
    }

    const PASS_BUDGET: Duration = Duration::from_secs(600);

    /// AMS–LIS on exact dates, 12 May out and 16 May back, two adults,
    /// told at €120.
    fn ask(reply_to: &ReplyTo) -> FareAsk<'_> {
        FareAsk {
            account_id: 1,
            reply_to,
            origin: "AMS",
            destination: "LIS",
            depart_from: date("2027-05-12"),
            depart_to: None,
            return_date: Some(date("2027-05-16")),
            stay_days: None,
            adults: Some(2),
            cabin_class: None,
            max_connections: None,
            market: None,
            target: Some(120.0),
            currency: Some("EUR"),
        }
    }

    fn priced(date: &str, back: Option<&str>, amount: f64, currency: &str) -> CalendarDay {
        CalendarDay {
            date: date.to_string(),
            return_date: back.map(str::to_string),
            cheapest: Some(amount),
            currency: Some(currency.to_string()),
            price_status: None,
        }
    }

    fn unpriced(date: &str) -> CalendarDay {
        CalendarDay {
            date: date.to_string(),
            return_date: None,
            cheapest: None,
            currency: None,
            price_status: None,
        }
    }

    fn found_on(depart: &str, back: Option<&str>, price: f64, bookable: bool) -> Found {
        Found {
            depart: date(depart),
            back: back.map(date),
            price,
            bookable,
            airline: "KLM".to_string(),
            legs: vec!["KL1693 06:55–09:05".to_string()],
            link: None,
            by: "fake",
        }
    }

    /// Both roles at once, answering from queues the test filled: calendars
    /// in the order they are asked for, confirmations by departure date.
    #[derive(Default)]
    struct Fake {
        calendar: Mutex<Vec<Result<Vec<CalendarDay>, String>>>,
        confirms: Mutex<HashMap<chrono::NaiveDate, Option<Found>>>,
        asked: Mutex<Vec<String>>,
    }

    impl Fake {
        fn queue(&self, answer: Result<Vec<CalendarDay>, String>) {
            self.calendar.lock().unwrap().push(answer);
        }

        fn confirm_on(&self, depart: chrono::NaiveDate, found: Option<Found>) {
            self.confirms.lock().unwrap().insert(depart, found);
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }

        fn pair(&self) -> FarePair<&Fake, &Fake> {
            FarePair { range: self, exact: self }
        }
    }

    impl RangeFares for &Fake {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn max_days(&self) -> i64 {
            31
        }

        async fn calendar(
            &self,
            _watch: &FareQuery,
            _start: chrono::NaiveDate,
            _end: chrono::NaiveDate,
        ) -> Result<Vec<CalendarDay>, String> {
            self.asked.lock().unwrap().push("calendar".to_string());
            let mut queued = self.calendar.lock().unwrap();
            match queued.is_empty() {
                // A test that asks for more calendars than it queued is
                // missing a day, and fails loudly rather than reading one.
                true => panic!("the fake was asked for a calendar it was not given"),
                false => queued.remove(0),
            }
        }
    }

    impl ExactFares for &Fake {
        fn name(&self) -> &'static str {
            "fake"
        }

        async fn confirm(
            &self,
            _watch: &FareQuery,
            depart: chrono::NaiveDate,
            _back: Option<chrono::NaiveDate>,
            _currency: &str,
        ) -> Result<Option<Found>, String> {
            let when = depart.format("%Y-%m-%d").to_string();
            self.asked.lock().unwrap().push(format!("confirm {when}"));
            Ok(self.confirms.lock().unwrap().get(&depart).cloned().unwrap_or(None))
        }
    }

    /// A range provider that blows up on its first read and answers after:
    /// the pass must count the panic as a failed request and read on. Named
    /// for the fake, whose watches it reads: the panic comes from reading,
    /// not from a provider the pass does not know.
    struct Panics {
        fail_first: AtomicBool,
        days: Vec<CalendarDay>,
    }

    impl RangeFares for &Panics {
        fn name(&self) -> &'static str {
            "fake"
        }

        fn max_days(&self) -> i64 {
            31
        }

        async fn calendar(
            &self,
            _watch: &FareQuery,
            _start: chrono::NaiveDate,
            _end: chrono::NaiveDate,
        ) -> Result<Vec<CalendarDay>, String> {
            if self.fail_first.swap(false, std::sync::atomic::Ordering::Relaxed) {
                panic!("boom");
            }
            Ok(self.days.clone())
        }
    }

    impl ExactFares for &Panics {
        fn name(&self) -> &'static str {
            "fake"
        }

        async fn confirm(
            &self,
            _watch: &FareQuery,
            _depart: chrono::NaiveDate,
            _back: Option<chrono::NaiveDate>,
            _currency: &str,
        ) -> Result<Option<Found>, String> {
            Ok(None)
        }
    }

    /// What is waiting to be sent, as (key, address, body).
    fn waiting(store: &Store) -> Vec<(String, String, String)> {
        store
            .pending_mirror(crate::mirror::TELEGRAM, 100)
            .unwrap()
            .into_iter()
            .map(|m| (m.turn_key, m.address, m.body))
            .collect()
    }

    fn row(store: &Store, id: i64) -> FareWatch {
        store.fare_watch_for_tests(id).unwrap().unwrap()
    }

    /// Billed fare-watch requests for one account: every calendar and every
    /// confirmation made for it.
    fn billed(store: &Store, account_id: i64) -> i64 {
        store
            .conn_for_tests()
            .query_row(
                "SELECT count(*) FROM request_log WHERE account_id = ? AND kind = 'fare_watch'",
                duckdb::params![account_id],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A set of counters nobody reads, for the tests that are not about
    /// what `/metrics` says.
    fn counters() -> &'static Metrics {
        Box::leak(Box::default())
    }

    #[tokio::test]
    async fn a_watch_starts_from_the_fare_read_and_says_it() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![
            priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR"),
            priced("2027-05-09", Some("2027-05-13"), 84.0, "EUR"),
        ]));
        let pair = fake.pair();

        let answer = start(&store, &pair, ask(&chat), now).await.unwrap();

        assert_eq!(answer.outcome, "started");
        let watch = row(&store, answer.started.unwrap());
        assert_eq!((watch.origin.as_str(), watch.destination.as_str()), ("AMS", "LIS"));
        assert_eq!(
            (watch.depart_from, watch.depart_to),
            (date("2027-05-12"), date("2027-05-12"))
        );
        assert!(watch.is_exact());
        assert_eq!(watch.return_date, Some(date("2027-05-16")));
        assert_eq!(watch.adults, 2);
        assert_eq!(watch.currency.as_str(), "EUR");
        assert_eq!(watch.target, Some(120.0));
        assert_eq!((watch.first_price, watch.last_price, watch.lowest_price), (158.0, 158.0, 158.0));
        assert_eq!(watch.lowest_on, None);
        assert_eq!(watch.range_provider.as_str(), "fake");
        assert_eq!(watch.expires_at, at("2027-05-12 00:00:00"));
        assert_eq!((watch.created_at, watch.last_checked_at, watch.last_read_at), (now, now, now));
        assert_eq!((watch.channel.as_str(), watch.address.as_str()), ("telegram", "4242"));
        assert_eq!(watch.ended, None);
        assert!(answer.say.contains("Watching AMS–LIS"), "got: {}", answer.say);
        assert!(answer.say.contains("€158.00"), "got: {}", answer.say);
        assert!(answer.say.contains("€120.00"), "got: {}", answer.say);
        // The neighbour worth moving to is named in the first answer.
        assert!(answer.say.contains("Leaving 9 May instead is from €84.00"), "got: {}", answer.say);
    }

    #[tokio::test]
    async fn a_drop_watch_takes_the_calendars_currency() {
        let (store, _dir) = a_store();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![
            priced("2027-05-12", Some("2027-05-16"), 175.0, "USD"),
            priced("2027-05-09", Some("2027-05-13"), 140.0, "USD"),
        ]));
        let pair = fake.pair();
        let ask = FareAsk { target: None, currency: None, ..ask(&chat) };

        let answer = start(&store, &pair, ask, clock()).await.unwrap();

        assert_eq!(answer.outcome, "started");
        let watch = row(&store, answer.started.unwrap());
        assert_eq!(watch.currency.as_str(), "USD");
        assert_eq!(watch.target, None);
        assert_eq!(watch.first_price, 175.0);
        // The drop is from the fare read today, in the calendar's own money.
        assert!(answer.say.contains("148.75 USD"), "got: {}", answer.say);
        assert!(answer.say.contains("15% under today's fare"), "got: {}", answer.say);
    }

    #[tokio::test]
    async fn a_fare_already_under_the_target_starts_nothing() {
        // A window whose cheapest departure is already under the target: the
        // trip can be searched now, and there is nothing to wait for.
        let (store, _dir) = a_store();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![
            priced("2027-05-12", None, 158.0, "EUR"),
            priced("2027-05-13", None, 99.0, "EUR"),
            priced("2027-05-14", None, 162.0, "EUR"),
        ]));
        let pair = fake.pair();
        let ask = FareAsk { depart_to: Some(date("2027-05-14")), return_date: None, ..ask(&chat) };

        let answer = start(&store, &pair, ask, clock()).await.unwrap();

        assert_eq!((answer.started, answer.outcome), (None, "already_under"));
        assert!(answer.say.contains("€99.00"), "got: {}", answer.say);
        assert!(store.live_fare_watches(1).unwrap().is_empty());
        assert!(waiting(&store).is_empty());
    }

    #[tokio::test]
    async fn starting_is_billed_once_to_the_account() {
        let (store, _dir) = a_store();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();

        start(&store, &pair, ask(&chat), clock()).await.unwrap();

        assert_eq!(billed(&store, 1), 1);
        assert_eq!(billed(&store, 2), 0, "another account's bill");
        // A refusal before any request bills nothing.
        let past = FareAsk { depart_from: date("2027-04-20"), ..ask(&chat) };
        start(&store, &pair, past, clock()).await.unwrap();
        assert_eq!(billed(&store, 1), 1);
    }

    #[tokio::test]
    async fn every_refusal_has_its_sentence_and_starts_nothing() {
        let chat = ReplyTo::telegram(4242);
        // Dates gone by, today included: a watch leaves tomorrow at the earliest.
        for from in ["2027-05-02", "2027-04-20"] {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            let pair = fake.pair();
            let ask = FareAsk { depart_from: date(from), ..ask(&chat) };
            let answer = start(&store, &pair, ask, clock()).await.unwrap();
            assert_eq!((answer.started, answer.outcome), (None, "in_the_past"));
            assert!(answer.say.contains("has already passed"), "got: {}", answer.say);
            assert!(store.live_fare_watches(1).unwrap().is_empty());
            assert!(fake.asked().is_empty(), "nothing is asked for a watch that cannot start");
        }
        // A window that is not 2 to 31 dates.
        for (to, n) in [("2027-05-12", 1), ("2027-06-20", 40)] {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            let pair = fake.pair();
            let ask =
                FareAsk { depart_to: Some(date(to)), return_date: None, ..ask(&chat) };
            let answer = start(&store, &pair, ask, clock()).await.unwrap();
            assert_eq!((answer.started, answer.outcome), (None, "window_too_long"));
            assert_eq!(
                answer.say,
                format!(
                    "I can watch a window of 2 to 31 departure dates, not {n}. \
                     Ask again with a shorter one."
                )
            );
            assert!(fake.asked().is_empty());
        }
        // The same route, dates and party twice.
        {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
            let pair = fake.pair();
            let first = start(&store, &pair, ask(&chat), clock()).await.unwrap().started.unwrap();
            let again = start(&store, &pair, ask(&chat), clock()).await.unwrap();
            assert_eq!((again.started, again.outcome), (None, "watching_already"));
            assert!(again.say.contains(&first.to_string()), "got: {}", again.say);
            assert_eq!(store.live_fare_watches(1).unwrap().len(), 1);
            assert_eq!(fake.asked().len(), 1, "the second ask reads nothing");
        }
        // Five fares are as many as an account holds.
        {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            for day in 12..=16 {
                let from = format!("2027-05-{day}");
                fake.queue(Ok(vec![priced(&from, None, 158.0, "EUR")]));
                let ask = FareAsk { depart_from: date(&from), return_date: None, ..ask(&chat) };
                assert!(start(&store, &fake.pair(), ask, clock()).await.unwrap().started.is_some());
            }
            let pair = fake.pair();
            let ask =
                FareAsk { depart_from: date("2027-05-17"), return_date: None, ..ask(&chat) };
            let answer = start(&store, &pair, ask, clock()).await.unwrap();
            assert_eq!((answer.started, answer.outcome), (None, "at_fare_cap"));
            assert_eq!(store.live_fare_watches(1).unwrap().len(), 5);
            assert_eq!(fake.asked().len(), 5, "the sixth ask reads nothing");
        }
        // Ten watches of both kinds together.
        {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
            let pair = fake.pair();
            start(&store, &pair, ask(&chat), clock()).await.unwrap();
            for n in 0..9 {
                let url = format!("https://shop.example/p/{n}");
                store
                    .start_watch(
                        &NewWatch {
                            account_id: 1,
                            channel: "telegram",
                            address: "4242",
                            url: &url,
                            title: "Widget",
                            currency: "EUR",
                            target: 300.0,
                            price: 329.0,
                            now: clock(),
                            expires_at: clock() + chrono::Duration::days(60),
                        },
                        10,
                    )
                    .unwrap();
            }
            let ask = FareAsk { destination: "LHR", ..ask(&chat) };
            let answer = start(&store, &pair, ask, clock()).await.unwrap();
            assert_eq!((answer.started, answer.outcome), (None, "at_cap"));
            assert_eq!(fake.asked().len(), 1);
        }
        // The provider did not answer: billed, like any request made, and no watch.
        {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            fake.queue(Err("it answered HTTP 503".to_string()));
            let pair = fake.pair();
            let answer = start(&store, &pair, ask(&chat), clock()).await.unwrap();
            assert_eq!((answer.started, answer.outcome), (None, "failed"));
            assert_eq!(
                answer.say,
                "I cannot watch this fare: Fake did not answer. \
                 A watch that cannot be checked is not started."
            );
            assert!(store.live_fare_watches(1).unwrap().is_empty());
            assert_eq!(billed(&store, 1), 1);
        }
        // Answered, and priced nothing.
        {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            fake.queue(Ok(vec![unpriced("2027-05-12"), unpriced("2027-05-13")]));
            let pair = fake.pair();
            let answer = start(&store, &pair, ask(&chat), clock()).await.unwrap();
            assert_eq!((answer.started, answer.outcome), (None, "no_price"));
            assert_eq!(
                answer.say,
                "I cannot watch this fare: Ignav priced none of the dates. \
                 A watch that cannot be checked is not started."
            );
            assert_eq!(billed(&store, 1), 1);
        }
        // Already under the target, and exactly at it.
        for (fare, how) in [(112.0, "under"), (120.0, "exactly")] {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), fare, "EUR")]));
            let pair = fake.pair();
            let answer = start(&store, &pair, ask(&chat), clock()).await.unwrap();
            assert_eq!((answer.started, answer.outcome), (None, "already_under"));
            let fare = format!("€{fare:.2}");
            assert!(
                answer.say.contains(&format!("already from {fare}, {how} the €120.00 you asked about")),
                "got: {}",
                answer.say
            );
            assert!(store.live_fare_watches(1).unwrap().is_empty());
        }
        // Not requests at all: the caller's mistake, refused with an error.
        let bad: Vec<(FareAsk<'_>, &str)> = vec![
            (FareAsk { origin: "Amsterdam", ..ask(&chat) }, "IATA"),
            (FareAsk { destination: "XX", ..ask(&chat) }, "IATA"),
            (FareAsk { adults: Some(0), ..ask(&chat) }, "adults"),
            (FareAsk { adults: Some(10), ..ask(&chat) }, "adults"),
            (FareAsk { target: Some(0.005), ..ask(&chat) }, "cent"),
            (FareAsk { target: Some(f64::NAN), ..ask(&chat) }, "cent"),
            (FareAsk { currency: None, ..ask(&chat) }, "currency"),
            (FareAsk { target: None, ..ask(&chat) }, "currency"),
            (
                FareAsk { depart_to: Some(date("2027-05-14")), ..ask(&chat) },
                "return_date",
            ),
            (FareAsk { stay_days: Some(4), ..ask(&chat) }, "stay_days"),
            (FareAsk { return_date: Some(date("2027-05-10")), ..ask(&chat) }, "return_date"),
        ];
        for (ask, word) in bad {
            let (store, _dir) = a_store();
            let fake = Fake::default();
            let pair = fake.pair();
            let error = start(&store, &pair, ask, clock()).await.unwrap_err();
            assert!(error.to_string().contains(word), "got: {error}");
            assert!(store.live_fare_watches(1).unwrap().is_empty());
            assert!(fake.asked().is_empty());
            assert_eq!(billed(&store, 1), 0);
        }
    }

    #[tokio::test]
    async fn a_candidate_that_confirms_ends_the_watch_with_one_message() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        let next = now + chrono::Duration::days(1);
        fake.queue(Ok(vec![
            priced("2027-05-12", Some("2027-05-16"), 112.0, "EUR"),
            priced("2027-05-09", Some("2027-05-13"), 111.0, "EUR"),
        ]));
        fake.confirm_on(
            date("2027-05-12"),
            Some(found_on("2027-05-12", Some("2027-05-16"), 112.40, true)),
        );

        let pass = check_due(&store, counters(), &pair, next, PASS_BUDGET).await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 1));
        let watch = row(&store, id);
        assert_eq!(watch.ended, Some((next, "hit".to_string())));
        assert_eq!(watch.confirmed_price, Some(112.40));
        assert_eq!(
            fake.asked(),
            ["calendar", "calendar", "confirm 2027-05-12"].map(str::to_string)
        );
        let said = waiting(&store);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, format!("watch:{id}:hit"));
        assert_eq!(said[0].1, "4242");
        // The message names the fare the search found, not the estimate.
        assert!(said[0].2.contains("€112.40"), "got: {}", said[0].2);
        assert!(!said[0].2.contains("€112.00"), "got: {}", said[0].2);
    }

    #[tokio::test]
    async fn a_candidate_that_does_not_confirm_sends_nothing_and_the_watch_goes_on() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        let next = now + chrono::Duration::days(1);
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 112.0, "EUR")]));
        fake.confirm_on(date("2027-05-12"), None);
        let metrics = counters();

        let pass = check_due(&store, metrics, &pair, next, PASS_BUDGET).await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 0));
        let watch = row(&store, id);
        assert_eq!(watch.ended, None);
        // The reading is written all the same: the calendar was read.
        assert_eq!((watch.last_price, watch.lowest_price), (112.0, 112.0));
        assert_eq!(watch.last_read_at, next);
        assert!(waiting(&store).is_empty());
        let page = metrics.render();
        assert!(page.contains("scout_fare_watch_checks_total{outcome=\"read\"} 1\n"), "{page}");
        assert!(page.contains("scout_fare_watch_unconfirmed_total{} 1\n"), "{page}");
    }

    #[tokio::test]
    async fn a_window_tries_its_second_date_once_and_no_third() {
        // Three dates under the threshold: the cheapest is tried, then the
        // next, and the third is never asked for.
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![
            priced("2027-05-12", None, 158.0, "EUR"),
            priced("2027-05-13", None, 155.0, "EUR"),
            priced("2027-05-14", None, 160.0, "EUR"),
        ]));
        let pair = fake.pair();
        let ask = FareAsk { depart_to: Some(date("2027-05-14")), return_date: None, ..ask(&chat) };
        let id = start(&store, &pair, ask, now).await.unwrap().started.unwrap();
        let next = now + chrono::Duration::days(1);
        fake.queue(Ok(vec![
            priced("2027-05-12", None, 105.0, "EUR"),
            priced("2027-05-13", None, 100.0, "EUR"),
            priced("2027-05-14", None, 110.0, "EUR"),
        ]));
        fake.confirm_on(date("2027-05-13"), None);
        fake.confirm_on(date("2027-05-12"), Some(found_on("2027-05-12", None, 104.0, true)));

        let pass = check_due(&store, counters(), &pair, next, PASS_BUDGET).await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 1));
        assert_eq!(row(&store, id).confirmed_price, Some(104.0));
        assert_eq!(
            fake.asked(),
            ["calendar", "calendar", "confirm 2027-05-13", "confirm 2027-05-12"].map(str::to_string)
        );
        // The date that confirmed, on the row and in the message: the
        // calendar's cheapest was the 13th, and nobody can book that.
        assert_eq!(row(&store, id).lowest_on, Some(date("2027-05-12")));
        let said = &store.pending_mirror("telegram", 10).unwrap()[0].body;
        assert!(said.contains("leaving 12 May, one way is €104.00"), "got: {said}");
    }

    #[tokio::test]
    async fn a_cheap_neighbour_is_said_once_and_the_watch_stays_live() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        let offer_day = || {
            vec![
                priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR"),
                priced("2027-05-09", Some("2027-05-13"), 100.0, "EUR"),
            ]
        };
        fake.queue(Ok(offer_day()));
        fake.confirm_on(
            date("2027-05-09"),
            Some(found_on("2027-05-09", Some("2027-05-13"), 100.0, true)),
        );
        let metrics = counters();
        let first = now + chrono::Duration::days(1);

        let pass = check_due(&store, metrics, &pair, first, PASS_BUDGET).await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 1));
        let watch = row(&store, id);
        assert_eq!(watch.ended, None, "the watch stays live");
        assert_eq!(watch.offered, Some((first, date("2027-05-09"), 100.0)));
        let said = waiting(&store);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, format!("watch:{id}:offer"));
        assert!(said[0].2.contains("Leaving 9 May and back 13 May"), "got: {}", said[0].2);
        assert!(said[0].2.contains("€100.00"), "got: {}", said[0].2);
        assert!(said[0].2.contains("still watching"), "got: {}", said[0].2);
        let page = metrics.render();
        assert!(page.contains("scout_fare_watch_offers_total{} 1\n"), "{page}");
        // A day later, with the same cheap neighbour: said already, and no
        // confirmation is spent on it again.
        fake.queue(Ok(offer_day()));
        let second = now + chrono::Duration::days(2);
        let pass = check_due(&store, metrics, &pair, second, PASS_BUDGET).await.unwrap();
        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 0));
        assert_eq!(waiting(&store).len(), 1);
        assert_eq!(row(&store, id).offered, Some((first, date("2027-05-09"), 100.0)));
        assert_eq!(
            fake.asked(),
            ["calendar", "calendar", "confirm 2027-05-09", "calendar"].map(str::to_string)
        );
        assert!(metrics.render().contains("scout_fare_watch_offers_total{} 1\n"));
    }

    #[tokio::test]
    async fn a_neighbour_that_does_not_confirm_leaves_the_one_message_unspent() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        let offer_day = || {
            vec![
                priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR"),
                priced("2027-05-09", Some("2027-05-13"), 100.0, "EUR"),
            ]
        };
        fake.queue(Ok(offer_day()));
        fake.confirm_on(date("2027-05-09"), None);
        let first = now + chrono::Duration::days(1);

        check_due(&store, counters(), &pair, first, PASS_BUDGET).await.unwrap();

        let watch = row(&store, id);
        assert_eq!((watch.ended, watch.offered), (None, None));
        assert!(waiting(&store).is_empty());
        // And the message is still to send: the next day it confirms and goes.
        fake.queue(Ok(offer_day()));
        fake.confirm_on(
            date("2027-05-09"),
            Some(found_on("2027-05-09", Some("2027-05-13"), 100.0, true)),
        );
        let second = now + chrono::Duration::days(2);
        check_due(&store, counters(), &pair, second, PASS_BUDGET).await.unwrap();
        assert_eq!(waiting(&store).len(), 1);
        assert_eq!(row(&store, id).offered, Some((second, date("2027-05-09"), 100.0)));
    }

    #[tokio::test]
    async fn after_an_offer_the_users_own_dates_can_still_hit() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        fake.queue(Ok(vec![
            priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR"),
            priced("2027-05-09", Some("2027-05-13"), 100.0, "EUR"),
        ]));
        fake.confirm_on(
            date("2027-05-09"),
            Some(found_on("2027-05-09", Some("2027-05-13"), 100.0, true)),
        );
        let first = now + chrono::Duration::days(1);
        check_due(&store, counters(), &pair, first, PASS_BUDGET).await.unwrap();
        assert_eq!(waiting(&store).len(), 1);
        // The user's own dates come down the next day.
        fake.queue(Ok(vec![
            priced("2027-05-12", Some("2027-05-16"), 112.0, "EUR"),
            priced("2027-05-09", Some("2027-05-13"), 160.0, "EUR"),
        ]));
        fake.confirm_on(
            date("2027-05-12"),
            Some(found_on("2027-05-12", Some("2027-05-16"), 110.0, true)),
        );
        let second = now + chrono::Duration::days(2);

        let pass = check_due(&store, counters(), &pair, second, PASS_BUDGET).await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 1));
        let watch = row(&store, id);
        assert_eq!(watch.ended, Some((second, "hit".to_string())));
        assert_eq!(watch.confirmed_price, Some(110.0));
        assert!(watch.offered.is_some(), "the offer stands beside the hit");
        let said = waiting(&store);
        assert_eq!(said.len(), 2);
        assert!(said.iter().any(|m| m.0 == format!("watch:{id}:offer")));
        assert!(said.iter().any(|m| m.0 == format!("watch:{id}:hit")));
        assert_eq!(
            fake.asked(),
            ["calendar", "calendar", "confirm 2027-05-09", "calendar", "confirm 2027-05-12"]
                .map(str::to_string)
        );
    }

    #[tokio::test]
    async fn a_calendar_that_fails_changes_no_price_and_a_week_of_it_ends_the_watch() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        for _ in 0..8 {
            fake.queue(Err("it answered HTTP 503".to_string()));
        }
        for day in 1..=7 {
            let day_at = now + chrono::Duration::days(day);
            let pass = check_due(&store, counters(), &pair, day_at, PASS_BUDGET).await.unwrap();
            assert_eq!((pass.checked, pass.ended), (1, 0), "day {day}");
            let watch = row(&store, id);
            assert_eq!(watch.ended, None);
            assert_eq!((watch.last_price, watch.lowest_price), (158.0, 158.0));
            assert_eq!(watch.last_read_at, now, "no fare was read");
            assert!(waiting(&store).is_empty());
        }
        let end = now + chrono::Duration::days(8);
        let pass = check_due(&store, counters(), &pair, end, PASS_BUDGET).await.unwrap();
        assert_eq!((pass.checked, pass.ended), (1, 1));
        assert_eq!(row(&store, id).ended, Some((end, "unreached".to_string())));
        let said = waiting(&store);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, format!("watch:{id}:unreached"));
        assert_eq!(fake.asked().len(), 9, "the start and eight failing days");
    }

    #[tokio::test]
    async fn a_watch_whose_dates_have_come_ends_with_no_request_made() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        let after = at("2027-05-13 09:00:00");

        let pass = check_due(&store, counters(), &pair, after, PASS_BUDGET).await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 1));
        assert_eq!(row(&store, id).ended, Some((after, "expired".to_string())));
        assert_eq!(fake.asked(), ["calendar"].map(str::to_string));
        assert_eq!(billed(&store, 1), 1, "the start only");
        let said = waiting(&store);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, format!("watch:{id}:expired"));
    }

    #[tokio::test]
    async fn a_source_that_panics_does_not_take_the_pass_down() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        fake.queue(Ok(vec![priced("2027-05-13", Some("2027-05-17"), 158.0, "EUR")]));
        let started = fake.pair();
        let first = start(&store, &started, ask(&chat), now).await.unwrap().started.unwrap();
        let other = FareAsk {
            depart_from: date("2027-05-13"),
            return_date: Some(date("2027-05-17")),
            ..ask(&chat)
        };
        let second = start(&store, &started, other, now).await.unwrap().started.unwrap();
        // The panic takes the first read of the pass; the second watch reads
        // on the same provider.
        let panics = Panics {
            fail_first: AtomicBool::new(true),
            days: vec![
                priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR"),
                priced("2027-05-13", Some("2027-05-17"), 155.0, "EUR"),
            ],
        };
        let pair = FarePair { range: &panics, exact: &panics };
        let next = now + chrono::Duration::days(1);

        let pass = check_due(&store, counters(), &pair, next, PASS_BUDGET).await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (2, 2, 0));
        // The panic counted as a request that failed: no price moved.
        let after = row(&store, first);
        assert_eq!((after.last_price, after.last_read_at, after.ended), (158.0, now, None));
        assert!(after.unreached_since.is_some());
        // And the pass read on to the second watch.
        assert_eq!(row(&store, second).last_price, 155.0);
    }

    #[tokio::test]
    async fn every_request_of_a_pass_is_logged_against_the_watchs_account() {
        // One calendar and two confirmations: three rows, all the watch's
        // account's.
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![
            priced("2027-05-12", None, 158.0, "EUR"),
            priced("2027-05-13", None, 155.0, "EUR"),
            priced("2027-05-14", None, 160.0, "EUR"),
        ]));
        let pair = fake.pair();
        let ask = FareAsk { depart_to: Some(date("2027-05-14")), return_date: None, ..ask(&chat) };
        start(&store, &pair, ask, now).await.unwrap();
        assert_eq!(billed(&store, 1), 1);
        let next = now + chrono::Duration::days(1);
        fake.queue(Ok(vec![
            priced("2027-05-12", None, 105.0, "EUR"),
            priced("2027-05-13", None, 100.0, "EUR"),
            priced("2027-05-14", None, 110.0, "EUR"),
        ]));
        fake.confirm_on(date("2027-05-13"), None);
        fake.confirm_on(date("2027-05-12"), Some(found_on("2027-05-12", None, 104.0, true)));

        check_due(&store, counters(), &pair, next, PASS_BUDGET).await.unwrap();

        assert_eq!(billed(&store, 1), 4);
        assert_eq!(billed(&store, 2), 0);
    }

    #[tokio::test]
    async fn a_watch_started_on_another_range_provider_is_not_read_by_this_one() {
        let (store, _dir) = a_store();
        let now = clock();
        // Straight into the store: `start` would write this pair's name.
        let id = match store
            .start_fare_watch(
                &NewFareWatch {
                    account_id: 1,
                    channel: "telegram",
                    address: "4242",
                    origin: "AMS",
                    destination: "LIS",
                    depart_from: date("2027-05-12"),
                    depart_to: date("2027-05-12"),
                    return_date: Some(date("2027-05-16")),
                    stay_days: None,
                    adults: 2,
                    cabin_class: None,
                    max_connections: None,
                    currency: "EUR",
                    target: Some(120.0),
                    price: 158.0,
                    lowest_on: None,
                    range_provider: "other",
                    market: None,
                    now,
                    expires_at: at("2027-05-12 00:00:00"),
                },
                10,
                5,
            )
            .unwrap()
        {
            FareWatchStarted::Started(watch) => watch.id,
            other => panic!("{other:?}"),
        };
        let fake = Fake::default();
        let pair = fake.pair();
        for day in 1..=8 {
            check_due(&store, counters(), &pair, now + chrono::Duration::days(day), PASS_BUDGET)
                .await
                .unwrap();
        }

        assert!(fake.asked().is_empty(), "never asked: {:?}", fake.asked());
        assert_eq!(billed(&store, 1), 0, "never billed");
        let watch = row(&store, id);
        assert_eq!(watch.last_price, 158.0, "no other provider's fare is ever compared");
        assert_eq!(watch.ended, Some((now + chrono::Duration::days(8), "unreached".to_string())));
        let said = waiting(&store);
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].0, format!("watch:{id}:unreached"));
    }

    #[tokio::test]
    async fn a_hit_keeps_which_exact_provider_confirmed_it() {
        let (store, _dir) = a_store();
        let now = clock();
        let chat = ReplyTo::telegram(4242);
        let fake = Fake::default();
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 158.0, "EUR")]));
        let pair = fake.pair();
        let id = start(&store, &pair, ask(&chat), now).await.unwrap().started.unwrap();
        let next = now + chrono::Duration::days(1);
        fake.queue(Ok(vec![priced("2027-05-12", Some("2027-05-16"), 112.0, "EUR")]));
        let found =
            Found { by: "duffel+ignav", ..found_on("2027-05-12", Some("2027-05-16"), 112.40, true) };
        fake.confirm_on(date("2027-05-12"), Some(found));
        check_due(&store, counters(), &pair, next, PASS_BUDGET).await.unwrap();

        let watch = row(&store, id);
        assert_eq!(watch.confirmed_price, Some(112.40));
        assert_eq!(watch.confirmed_by.as_deref(), Some("duffel+ignav"));
    }

    #[test]
    fn there_is_no_pair_without_a_range_provider() {
        let http = reqwest::Client::new();
        let ignav = IgnavClient::new(http.clone(), "key".to_string(), "http://127.0.0.1:9".to_string());
        let duffel = DuffelClient::new(http, "key".to_string(), "http://127.0.0.1:9".to_string());
        assert!(fare_pair(None, None, None).is_none());
        assert!(fare_pair(None, Some(&duffel), None).is_none(), "Duffel alone confirms but never reads");
        let alone = fare_pair(Some(&ignav), None, None).unwrap();
        assert_eq!((alone.range.name(), alone.exact.name()), ("ignav", "ignav"));
        let both = fare_pair(Some(&ignav), Some(&duffel), None).unwrap();
        assert_eq!((both.range.name(), both.exact.name()), ("ignav", "duffel+ignav"));
        assert_eq!(alone.range.max_days(), CALENDAR_MAX_DAYS);
    }

    #[tokio::test]
    async fn ignav_range_calendar_sends_departure_date_range_and_stay_days() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .and(body_json(json!({
                "origin": "AMS", "destination": "LIS", "market": "NL",
                "departure_date_range": {"start": "2027-05-03", "end": "2027-06-01"},
                "stay_days": 4, "adults": 2
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": [
                {"departure_date": "2027-05-12", "return_date": "2027-05-16",
                 "price": {"amount": 158.0, "currency": "EUR", "status": "verified"}}
            ]})))
            .expect(1)
            .mount(&server)
            .await;
        // The client is the daily pass's: nobody's market, Ignav's own
        // default of dollars. The market the request goes out in is the
        // watch's, or its euro fares would be read as no fare at all.
        let client = IgnavClient::new(reqwest::Client::new(), "key".to_string(), server.uri());
        let range = IgnavRange(client);
        let query = FareQuery {
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            adults: 2,
            cabin_class: None,
            max_connections: None,
            market: Some("NL".to_string()),
            stay_days: Some(4),
        };

        let days = range.calendar(&query, date("2027-05-03"), date("2027-06-01")).await.unwrap();

        assert_eq!(
            days,
            vec![CalendarDay {
                date: "2027-05-12".to_string(),
                return_date: Some("2027-05-16".to_string()),
                cheapest: Some(158.0),
                currency: Some("EUR".to_string()),
                price_status: Some(PriceStatus::Approximate),
            }]
        );
    }

    #[tokio::test]
    async fn merged_exact_confirm_picks_the_cheapest_flight_in_the_watchs_currency() {
        // Duffel answers in two currencies, Ignav in two kinds of price: the
        // watch's own euro fare wins, and a Duffel fare is bookable, so no
        // booking lookup follows it.
        let duffel_server = MockServer::start().await;
        let slice = || {
            json!({
                "duration": "PT2H5M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                "segments": [{
                    "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                    "departing_at": "2027-05-12T09:15:00", "arriving_at": "2027-05-12T11:20:00",
                    "marketing_carrier": {"name": "KLM", "iata_code": "KL"},
                    "marketing_carrier_flight_number": "1693", "stops": [],
                    "passengers": [{"baggages": [{"type": "checked", "quantity": 1}]}]
                }]
            })
        };
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {
                "id": "orq_1",
                "offers": [
                    {"id": "off_eur", "total_amount": "112.40", "total_currency": "EUR",
                     "owner": {"name": "KLM", "iata_code": "KL"}, "slices": [slice()]},
                    {"id": "off_usd", "total_amount": "90.00", "total_currency": "USD",
                     "owner": {"name": "Whoever", "iata_code": "ZZ"}, "slices": [slice()]}
                ]
            }})))
            .expect(1)
            .mount(&duffel_server)
            .await;
        let ignav_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/one-way"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": [
                {"price": {"amount": 80.0, "currency": "USD", "status": "verified"}, "ignav_id": "u1"},
                {"price": {"amount": 130.0, "currency": "EUR", "status": "verified"}, "ignav_id": "e1"}
            ]})))
            .expect(1)
            .mount(&ignav_server)
            .await;
        let ignav = IgnavClient::new(reqwest::Client::new(), "key".to_string(), ignav_server.uri());
        let exact = MergedExact {
            ignav,
            duffel: Some(DuffelClient::new(
                reqwest::Client::new(),
                "key".to_string(),
                duffel_server.uri(),
            )),
            nuitee: None,
        };
        let query = FareQuery {
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            adults: 1,
            cabin_class: None,
            max_connections: None,
            market: None,
            stay_days: None,
        };

        let found = exact.confirm(&query, date("2027-05-12"), None, "EUR").await.unwrap().unwrap();

        assert_eq!(found.depart, date("2027-05-12"));
        assert_eq!(found.back, None);
        assert_eq!(found.price, 112.40);
        assert!(found.bookable, "a Duffel fare is payable as stated");
        assert_eq!(found.airline, "KLM");
        assert_eq!(found.legs, ["KL1693 09:15–11:20".to_string()]);
        assert_eq!(found.link, None);
        assert_eq!(found.by, "duffel+ignav");
        for asked in ignav_server.received_requests().await.unwrap() {
            assert_eq!(asked.url.path(), "/fares/one-way", "no booking lookup for a bookable fare");
        }
    }

    #[tokio::test]
    async fn a_fare_only_nuitee_finds_confirms_as_a_from_price_with_no_link() {
        // Ignav finds nothing that day and Nuitee does: the hit is real,
        // its price is not one Scout can sell, and no link is asked for.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/round-trip"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": []})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/flights/rates"))
            .and(wiremock::matchers::body_partial_json(json!({"currency": "EUR", "country": "NL", "adults": 1})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(include_str!("tools/nuitee_fixtures/return_direct.json"), "application/json"),
            )
            .expect(1)
            .mount(&server)
            .await;
        let exact = MergedExact {
            ignav: IgnavClient::new(reqwest::Client::new(), "key".to_string(), server.uri()),
            duffel: None,
            // Its own default is dollars here, to show the watch's currency wins.
            nuitee: Some(
                crate::tools::nuitee::NuiteeClient::new(reqwest::Client::new(), "sand_k".to_string(), server.uri())
                    .with_currency("USD"),
            ),
        };
        assert_eq!(exact.name(), "ignav+nuitee");
        let query = FareQuery {
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            adults: 1,
            cabin_class: None,
            max_connections: None,
            market: Some("NL".to_string()),
            stay_days: None,
        };

        let found =
            exact.confirm(&query, date("2027-03-10"), Some(date("2027-03-17")), "EUR").await.unwrap().unwrap();

        assert_eq!(found.price, 111.67);
        assert!(!found.bookable, "a live price is not one that can be paid here");
        assert_eq!(found.airline, "Transavia");
        assert_eq!(found.link, None);
        assert_eq!(found.by, "ignav+nuitee");
        for asked in server.received_requests().await.unwrap() {
            assert!(!asked.url.path().contains("booking-links"), "no link is asked for: {}", asked.url.path());
        }
    }
}
