//! Building a trip: a named plan the traveller assembles over as many
//! messages as it takes.
//!
//! Nothing here stores an offer id. Offers expire in minutes and a plan
//! outlives the conversation that made it, so a trip holds the itinerary —
//! airports, dates, flight numbers — and finalisation re-prices it.

use crate::store::{Author, ExpectedItem, NewCandidate, NewItem, Store, Trip, TripCandidate, TripItem, Via};
use crate::tools::budget::FlightBudget;
use crate::tools::duffel::{
    dominant_currency, merged_search, DuffelClient, Flight, FlightQuery, MultiCityQuery, Slice, Source,
};
use crate::tools::ignav::IgnavClient;
use crate::tools::purchases::{internal, StoreToolError};
use crate::tools::shown::ShownFlights;
use rig::tool::Tool;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Instant;

/// Less than this between landing and the next departure is the shape of an
/// itinerary somebody misses.
const TIGHT_TURNAROUND_MINUTES: i64 = 180;

/// What is worth saying about an itinerary without refusing it.
///
/// Both of these are legitimate trips, so they are notes rather than
/// errors. Silence would be the actual failure: an itinerary that reads as
/// continuous when it is not is one somebody plans around.
///
/// Runs over consecutive *flights*: a hotel between landing and the next
/// departure is where the traveller sleeps, not a gap in the flying, so
/// the stays and activities in between are skipped rather than compared.
pub fn itinerary_notes(items: &[TripItem]) -> Vec<String> {
    let mut notes = Vec::new();
    let flights: Vec<&TripItem> = items.iter().filter(|i| i.is_flight()).collect();
    for pair in flights.windows(2) {
        let (before, after) = (pair[0], pair[1]);
        let (lands_at, leaves_from) = (
            before.destination.as_deref().unwrap_or(""),
            after.origin.as_deref().unwrap_or(""),
        );
        if lands_at != leaves_from {
            notes.push(format!(
                "segment {} arrives at {} and segment {} leaves from {} — getting between \
                 them is not part of this trip",
                before.position, lands_at, after.position, leaves_from
            ));
            // Two clocks in two places. This codebase does not subtract
            // those, so the gap note is all there is to say.
            continue;
        }
        if let Some(minutes) = turnaround_minutes(before, after) {
            if minutes < 0 {
                // Same airport, so these times are comparable, and the next
                // departure is before the previous arrival. No schedule
                // makes that flyable — say so plainly rather than as a
                // negative number of minutes, which would read as a typo.
                notes.push(format!(
                    "segment {} is scheduled to leave before segment {} lands — this \
                     itinerary cannot be flown as written",
                    after.position, before.position
                ));
            } else if minutes < TIGHT_TURNAROUND_MINUTES {
                notes.push(format!(
                    "only {}h {:02}m at {} between segment {} landing and segment {} leaving",
                    minutes / 60,
                    minutes % 60,
                    before.destination.as_deref().unwrap_or(""),
                    before.position,
                    after.position
                ));
            }
        }
    }
    notes
}

/// The wait between one segment landing and the next leaving, when both are
/// known and at the same airport.
///
/// Same airport is what makes this legitimate: both timestamps are local to
/// that one place, so unlike the two ends of a leg they really are
/// comparable. See `Connection`, which relies on the same fact.
fn turnaround_minutes(before: &TripItem, after: &TripItem) -> Option<i64> {
    let parse = |s: &String| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok();
    let landed = parse(taken(before)?.arriving_at_local.as_ref()?)?;
    let leaves = parse(taken(after)?.departing_at_local.as_ref()?)?;
    Some((leaves - landed).num_minutes())
}

/// The option a segment is going with: the chosen one, or the only one
/// there is. Matches what `ready_to_price` will accept, so the warning and
/// the pricing never disagree about which flight is meant.
fn taken(segment: &TripItem) -> Option<&TripCandidate> {
    segment
        .candidates
        .iter()
        .find(|c| c.chosen)
        .or(match segment.candidates.as_slice() {
            [only] => Some(only),
            _ => None,
        })
}

/// Dates must run forwards before an itinerary can be priced as one ticket.
/// Equal dates are fine: a same-day connection is an ordinary thing.
///
/// Assumes every `date` is zero-padded `YYYY-MM-DD` — the one shape under
/// which comparing them as text agrees with comparing them as dates. That
/// is enforced at the tool boundary before an item is ever stored, not
/// here, so a caller that bypasses it gets a wrong answer instead of an
/// error.
///
/// Every write to the store reorders items by date, so a trip read from
/// it cannot fail this. It stays as a check over *all* items, stays
/// included, because a multi-city request built from a slice somebody
/// assembled by hand is meaningless when its dates go backwards, and the
/// refusal is cheaper than the search.
pub fn dates_run_forwards(items: &[TripItem]) -> Result<(), String> {
    for pair in items.windows(2) {
        // ISO dates compare correctly as text, which is the one place that
        // is true of them.
        if pair[1].date.trim() < pair[0].date.trim() {
            return Err(format!(
                "segment {} leaves on {} but segment {} leaves on {}, which is earlier — \
                 fix the dates or the order before pricing this",
                pair[0].position,
                pair[0].date,
                pair[1].position,
                pair[1].date
            ));
        }
    }
    Ok(())
}

/// What every trip tool hands back: the trip in full, plus anything worth
/// saying about it. The notes travel in the output rather than the preamble
/// for the reason the booking fee taught — a disclosure the model is *told*
/// to make is a disclosure it sometimes doesn't.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct TripView {
    pub trip: Trip,
    /// Where this trip stands with pricing: booked outright, ready to
    /// price named legs, or not ready with the reason why.
    ///
    /// Computed by the same functions `finalise_trip` refuses on, so the
    /// two can never disagree about whether a trip is finished. It rides on
    /// every answer about a trip for a reason: the bot once listed four
    /// legs as decided while holding none of them, because three bindings
    /// had been refused and it described its intent rather than the tool's
    /// reply. A model can forget an instruction to check; it cannot easily
    /// assert "all four are booked" in the same breath as data saying
    /// segment 2 has no flight on it.
    ///
    /// Three states rather than a reason that is present or absent. This
    /// was `not_ready: Option<String>`, and an absent reason is defined by
    /// the guidance as "the trip is complete" — so a trip whose flights
    /// were all already bought arrived here byte-identical to one waiting
    /// to be shopped, which is this card's own bug reachable through chat
    /// while the browser had been fixed.
    pub readiness: Readiness,
    /// What the call that produced this view actually did.
    ///
    /// The trip below is a snapshot, and when a turn makes two edits the
    /// first call's snapshot legitimately predates the second call's write.
    /// Reading it made the bot announce that an edit had not taken effect
    /// when it had. A call is never stale about its own change, so it says
    /// so here — and says so distinctly when there was nothing to change,
    /// which is not a failure either.
    pub changed: Option<String>,
    pub notes: Vec<String>,
    /// Who else is on this trip and whether the asker owns it. Absent on a
    /// trip of one, so a solo trip reads exactly as before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<String>,
}

impl TripView {
    fn of(mut trip: Trip) -> Self {
        // The tickets are the browser's, not the model's, and this is the
        // one funnel every trip tool's answer passes through.
        //
        // Two reasons, and the second is the one that matters.
        // `AttachmentRef` carries a row id, which `Trip::id` and
        // `TripItem::id` are `#[serde(skip)]` precisely to avoid: the model
        // would be handed an id it can address nothing by — there is no
        // tool that takes one. And a filename is bytes a stranger chose,
        // arriving on an email, that never passed the extractor every other
        // field on the item went through. An agent holding tools sees
        // extracted fields only.
        //
        // The web path builds its view with `Plan::from_trip` and keeps
        // them: that is where the download link is built.
        for item in &mut trip.items {
            item.attachments.clear();
        }
        let readiness = Readiness::of(&trip.items);
        let notes = itinerary_notes(&trip.items);
        Self { trip, readiness, changed: None, notes, shared: None }
    }

    /// The same view, with a note of what this call did to get it.
    fn after(trip: Trip, changed: String) -> Self {
        Self { changed: Some(changed), ..Self::of(trip) }
    }
}

/// Duffel and Ignav both take IATA codes only; "Amsterdam" is a 422 and a
/// wasted search fee, so it is rejected at the point it is typed.
pub(crate) fn iata(label: &str, value: &str) -> Result<String, StoreToolError> {
    let code = value.trim();
    match code.len() == 3 && code.chars().all(|c| c.is_ascii_alphabetic()) {
        true => Ok(code.to_ascii_uppercase()),
        false => Err(StoreToolError(format!(
            "{label} must be a 3-letter IATA airport or city code (AMS, LHR, NYC), not {value:?} \
             — use the code for the place the traveller named"
        ))),
    }
}

/// The two ends of one leg, as IATA codes. Validated together rather than
/// by two `iata` calls and a comparison at each call site: a leg from a
/// place to itself is not a flight, and the client and the model must
/// refuse it in the same words — a traveller who sees one wording in chat
/// and another in the browser learns there are two rules.
pub(crate) fn leg_ends(
    origin: &str,
    destination: &str,
) -> Result<(String, String), StoreToolError> {
    let origin = iata("origin", origin)?;
    let destination = iata("destination", destination)?;
    if origin == destination {
        return Err(StoreToolError(format!(
            "origin and destination are both {origin}; a flight needs two different places"
        )));
    }
    Ok((origin, destination))
}

/// The longest note one item may carry, in characters.
///
/// 500 because that is what `tools::memory` already allows a remembered
/// fact, the other free-text field a traveller dictates and the store keeps
/// for good; a second number for the same shape of text would be two rules
/// to remember and one of them arbitrary. It is comfortably more than the
/// longest map link and a sentence about where to meet, which is what this
/// field was asked for.
pub(crate) const MAX_NOTE_CHARS: usize = 500;

/// The traveller's own words about one item, trimmed, with blank read as
/// no note at all.
///
/// Counted in characters rather than bytes, as `memory` counts its facts:
/// a note in Greek or Japanese must not be worth a quarter of one in
/// English. Shared by every door that writes the field — the two tools here
/// and the browser's route through `crate::trips` — so a note the browser
/// accepts is a note chat can clear, and the traveller is never told two
/// different rules about one field.
pub(crate) fn note_text(note: Option<&str>) -> Result<Option<String>, StoreToolError> {
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    match note {
        Some(note) if note.chars().count() > MAX_NOTE_CHARS => Err(StoreToolError(format!(
            "a note is at most {MAX_NOTE_CHARS} characters; this one is {} — keep what the \
             traveller needs to find the place and leave the rest out",
            note.chars().count()
        ))),
        _ => Ok(note.map(str::to_string)),
    }
}

/// Reformats through the parsed date rather than returning the trimmed
/// input: `chrono` accepts "2026-9-3", but `dates_run_forwards` compares
/// `date` as text, which only agrees with date order when every date is
/// zero-padded. This is the one place that padding is established.
///
/// `label` is the argument the caller was given the value under — a
/// flight's `departure_date`, a stay's `date` or `end_date` — so the error
/// sends the model to the field it actually passed, as `iata` does.
pub(crate) fn calendar_date(label: &str, value: &str) -> Result<String, StoreToolError> {
    let date = value.trim();
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|d| d.format("%Y-%m-%d").to_string())
        .map_err(|_| StoreToolError(format!("{label} must be YYYY-MM-DD, not {value:?}")))
}

/// The offer in `offers` that is the same itinerary as `candidate`, if it is
/// still sold.
///
/// Flight numbers in order are the identity: they are what survives an offer
/// expiring, which is the whole reason a trip stores them instead of an id.
/// Order is part of it — the same two numbers flown the other way round is a
/// different journey.
pub fn match_candidate<'a>(candidate: &TripCandidate, offers: &'a [Flight]) -> Option<&'a Flight> {
    let wanted = candidate.flight_numbers.trim();
    offers.iter().find(|offer| match offer.legs.as_slice() {
        // A stored candidate can only ever have come from a single leg —
        // add_trip_option refuses to bind a return offer to a segment — so
        // this is symmetric with how the data was created, not an extra
        // restriction. Without it, a two-leg return with one flight number
        // per leg joins to the same string as a genuine one-leg, two-flight
        // connection and the two become indistinguishable.
        [leg] => leg.flights.join(",") == wanted,
        _ => false,
    })
}

/// What the price did since it was parked, to the cent. `None` when either
/// end is unknown, or when the two currencies disagree — an unknown
/// movement must not read as no movement, and here a *wrong* movement would
/// read as a real one. This is the same refusal `separate_total` makes
/// against summing mismatched currencies, applied to a single subtraction:
/// a segment can now legitimately re-price in a different currency than it
/// was quoted in (Ignav's market follows the traveller), so this is no
/// longer a defensive check against data that can't happen.
pub fn price_move(
    quoted: Option<f64>,
    quoted_currency: Option<&str>,
    now: Option<f64>,
    now_currency: Option<&str>,
) -> Option<f64> {
    let (quoted, now) = (quoted?, now?);
    let (quoted_currency, now_currency) = (quoted_currency?, now_currency?);
    if quoted_currency != now_currency {
        return None;
    }
    Some(((now - quoted) * 100.0).round() / 100.0)
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct PricedOption {
    pub airline: String,
    pub flight_numbers: String,
    pub itinerary: String,
    /// What it cost when it was parked. Never refreshed in the database —
    /// refreshing it would make the movement below shrink to nothing every
    /// time somebody looked.
    pub quoted_price: Option<f64>,
    pub quoted_currency: Option<String>,
    pub price_now: Option<f64>,
    /// The currency `price_now` is actually stated in. Never assumed to be
    /// `quoted_currency`: that is what this itinerary cost when it was
    /// parked, and finalisation exists precisely because that figure is
    /// stale. A total summed from `price_now` has to be labelled from this
    /// field, not that one.
    pub price_now_currency: Option<String>,
    pub moved: Option<f64>,
    /// False when this itinerary is not sold on that date any more.
    pub still_offered: bool,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct PricedSegment {
    pub position: i64,
    pub route: String,
    pub departure_date: String,
    pub chosen: PricedOption,
    /// The options that were not taken, priced from the same search. They
    /// cost nothing extra, and a decision made a week ago deserves checking
    /// against what the alternatives cost today.
    pub also_considered: Vec<PricedOption>,
    /// Sellers, when the provider offers any. Empty for Duffel-sourced
    /// segments while Duffel Links is disabled.
    pub booking: Vec<crate::tools::ignav::BookingOption>,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct FinalisedTrip {
    pub trip: String,
    pub adults: i64,
    pub segments: Vec<PricedSegment>,
    pub separate_total: Option<f64>,
    /// The currency `separate_total` was actually summed in.
    pub currency: Option<String>,
    /// The cheapest single-ticket price Duffel quoted for the whole
    /// itinerary. Real whenever a multi-city offer came back — never
    /// nulled out just because it happens to be in a different currency
    /// from `separate_total`; that is `one_ticket_currency`'s job to say,
    /// and `notes` is where a mismatch gets explained rather than
    /// subtracted.
    pub one_ticket_total: Option<f64>,
    /// The currency `one_ticket_total` is actually in. Not assumed to
    /// equal `currency`: a single ticket for the same itinerary can price
    /// in a currency none of the separate segments do.
    pub one_ticket_currency: Option<String>,
    /// The items whose price is already settled: the stays, activities and
    /// transport with a recorded price, and the flights the traveller has
    /// already bought. Not in `separate_total`: that is a sum of live fares
    /// in one currency, and these are figures the traveller typed in or
    /// paid, possibly in several. The reply adds them in words.
    pub fixed_costs: Vec<FixedCost>,
    /// The settled items with no price at all, named as `cost_label` names
    /// them, so the reply can say what the totals leave out. A ticket whose
    /// confirmation never stated a price belongs here for the same reason
    /// an unpriced hotel does.
    pub unpriced_items: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct FinaliseArgs {
    pub trip: String,
}

/// The sum of the chosen options, or why there isn't one.
///
/// A total is only meaningful when every segment is priced *now*, and every
/// one of those current prices agrees on a currency. Agreement is checked
/// against `price_now_currency`, never `quoted_currency`: the parked
/// currency is what an itinerary cost before finalisation re-priced it, and
/// summing today's numbers under yesterday's label is the exact laundering
/// this function exists to refuse — a trip parked all in EUR does not mean
/// its live prices still are. Forcing a total out of mixed currencies, or
/// out of a price with no stated currency of its own, would need a
/// conversion rate nobody supplied.
pub fn separate_total(segments: &[PricedSegment]) -> Result<(f64, String), String> {
    let mut currencies: Vec<String> = Vec::new();
    let mut total = 0.0;
    for segment in segments {
        let price = segment.chosen.price_now.ok_or_else(|| {
            format!(
                "segment {} ({}) could not be priced now, so the trip has no total",
                segment.position, segment.route
            )
        })?;
        let currency = segment.chosen.price_now_currency.clone().ok_or_else(|| {
            format!(
                "segment {} ({}) has a current price but no stated currency, so it cannot be \
                 added to a total",
                segment.position, segment.route
            )
        })?;
        currencies.push(currency);
        total += price;
    }
    currencies.sort();
    currencies.dedup();
    if currencies.len() > 1 {
        return Err(format!(
            "these segments are priced in {}, so there is no total to give without a \
             conversion rate nobody has supplied",
            currencies.join(" and ")
        ));
    }
    let currency = currencies.pop().ok_or_else(|| "no segment states a currency".to_string())?;
    Ok((((total * 100.0).round() / 100.0), currency))
}

/// The cheapest single-ticket price worth reporting, with the currency it is
/// actually in.
///
/// Never the global minimum across a currency mix: Duffel's own JPY figures
/// run about a hundred times the EUR ones for the same trip, so taking the
/// cheapest number across currencies would just be picking whichever unit
/// happens to look smallest, not the cheapest fare. `want` is the currency
/// `separate_total` was summed in, when there is one — the only currency
/// this figure could actually be subtracted from — so a match there is
/// preferred over whichever currency most of the offers merely happen to
/// share.
fn cheapest_one_ticket(offers: &[Flight], want: Option<&str>) -> Option<(f64, String)> {
    let currency = want
        .filter(|w| offers.iter().any(|o| o.currency == *w))
        .map(str::to_string)
        .or_else(|| dominant_currency(offers))?;
    offers
        .iter()
        .filter(|o| o.currency == currency)
        .map(|o| o.price)
        .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
        .map(|price| (price, currency))
}

/// What has to be said alongside the two totals.
///
/// These live in the tool's output rather than the preamble because the
/// booking fee already proved the difference: a disclosure the model is told
/// to make is one it sometimes doesn't.
pub fn comparison_notes(
    segment_count: usize,
    separate: Option<(f64, &str)>,
    one_ticket: Option<(f64, &str)>,
) -> Vec<String> {
    let mut notes = Vec::new();
    // A single segment has no join to warn about — the note exists to stop
    // somebody underestimating a real connection risk, and asserting one
    // that cannot exist is the same failure pointed the other way.
    if separate.is_some() && segment_count >= 2 {
        notes.push(format!(
            "booking these links means {segment_count} separate tickets: bags are collected \
             and checked in again at every join, and if one leg runs late the next airline \
             is not obliged to wait or to rebook you"
        ));
    }
    match (separate, one_ticket) {
        (Some((sep, sep_currency)), Some((one, one_currency))) if sep_currency == one_currency => {
            let gap = ((one - sep) * 100.0).round() / 100.0;
            let amount = format!("{:.2} {sep_currency}", gap.abs());
            notes.push(match gap > 0.0 {
                true => format!(
                    "one ticket costs {amount} more than booking separately, and that is \
                     what the protection above is worth"
                ),
                false => format!(
                    "one ticket is {amount} cheaper than booking separately, and carries \
                     the protection as well"
                ),
            });
        }
        // Both figures exist but were never in the same unit — subtracting
        // them would be the same error as doing arithmetic on two local
        // departure times. This is a missing comparison, not a verdict:
        // both figures are still given, each with its own label, so nothing
        // is hidden, only the (nonsensical) difference.
        (Some((sep, sep_currency)), Some((one, one_currency))) => {
            notes.push(format!(
                "booking separately comes to {sep:.2} {sep_currency} and the single ticket is \
                 {one:.2} {one_currency} — different currencies, so the two cannot be \
                 compared without a conversion rate nobody has supplied; this is a missing \
                 comparison, not a verdict for either approach"
            ));
        }
        // A missing comparison must never read as a verdict either way —
        // that silence is exactly what would cost somebody money, whichever
        // side turns out to be the one that is actually missing.
        //
        // Gated on the segment count for the reason the connection warning
        // above is: with one segment left to buy there is no comparison to
        // miss, because a single ticket for one leg is that same leg's
        // ticket, and the multi-city search is deliberately never made.
        // Announcing a failure nobody attempted costs the rest of the
        // output its credibility as surely as missing a real one.
        (Some(_), None) if segment_count >= 2 => notes.push(
            "the single-ticket comparison could not be made, so nothing here says whether \
             booking the whole trip on one ticket would be better — this is a missing \
             answer, not an argument for separate bookings"
                .to_string(),
        ),
        (Some(_), None) => {}
        (None, Some(_)) => notes.push(
            "the separate-booking total could not be given, so nothing here says whether \
             booking each segment apart would be better — this is a missing answer, not an \
             argument for the single ticket"
                .to_string(),
        ),
        (None, None) => {}
    }
    notes
}

/// What pricing a trip would actually mean right now.
///
/// Three states rather than a `Result`, because a ticket the traveller
/// already holds is neither a segment waiting for a fare nor a reason to
/// refuse: the trip is finished, and the only honest thing left to do with
/// it is report what it cost. Two booleans would let a caller hold the
/// contradiction this enum cannot express — a trip both bought outright and
/// waiting on a decision.
#[derive(Debug, PartialEq)]
pub enum Pricing<'a> {
    /// The legs still to buy, each with the option that would be priced.
    /// Legs the traveller already holds tickets for are not among them,
    /// however many of them the trip has.
    Ready(Vec<(&'a TripItem, &'a TripCandidate)>),
    /// Every flight on this trip is already bought. There is nothing to
    /// search and no decision outstanding.
    Booked,
    /// Why nothing on this trip can be priced yet.
    NotReady(String),
}

/// Where a trip stands with pricing, as every view of a trip says it: the
/// page, the printed plan, and the specialist's own tools.
///
/// One field naming one of three states rather than a pair of flags,
/// because the states exclude each other: a trip cannot be both bought
/// outright and waiting on a decision, and two booleans could claim it
/// was. `Pricing` is the same three states carrying the borrowed legs;
/// this is the owned, serialisable shape the views hand on.
///
/// A wire type twice over — `chat.js` switches on `state`, and the model
/// reads it as JSON — so the three names here and the branches that read
/// them move together.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Readiness {
    /// Every flight on this trip is a ticket the traveller already holds.
    /// Nothing to shop and nothing to decide.
    Booked,
    /// The legs that pricing would actually cover, named as
    /// `ready_to_price`'s own refusals name them. A trip where nothing is
    /// booked lists all of its flights; a reader compares that against the
    /// trip to know whether "the whole trip" is what is being priced.
    Ready { legs: Vec<String> },
    /// Why this trip cannot be priced yet, in the words the flight agent
    /// would refuse in.
    NotReady { reason: String },
    /// This trip has no flights on it. Not a refusal and not a state to
    /// fix: a week in one city with a hotel and two activities is a whole
    /// trip, and `finalise_trip` turning it away is about pricing, which
    /// is a thing this trip has no use for. A view that drew that refusal
    /// as a blocker was telling the traveller their trip was broken.
    NoFlights,
}

impl Readiness {
    /// Everything `finalise_trip` would refuse on, in the order it checks
    /// it: what is on the trip, then whether its dates run forwards.
    ///
    /// Dates that run backwards block a booked trip as well as a shoppable
    /// one. Only reachable by a caller that bypassed the store — every
    /// write reorders items by date — but leaving it out would let a view
    /// call a trip finished that the tool still turns away, and
    /// disagreeing with the tool is the older bug here.
    pub fn of(items: &[TripItem]) -> Self {
        // Dates first, and before the flightless answer below: an
        // itinerary that cannot be travelled as written is worth saying
        // whether or not there is a fare to fetch.
        if let Err(reason) = dates_run_forwards(items) {
            return Readiness::NotReady { reason };
        }
        // No flights is its own answer rather than `ready_to_price`'s
        // refusal. The tool is right to turn such a trip away — there is
        // nothing to price — but the reader is not looking at a problem.
        if !items.iter().any(|item| item.is_flight()) {
            return Readiness::NoFlights;
        }
        match (ready_to_price(items), dates_run_forwards(items)) {
            (Pricing::NotReady(reason), _) | (_, Err(reason)) => Readiness::NotReady { reason },
            (Pricing::Booked, Ok(())) => Readiness::Booked,
            (Pricing::Ready(legs), Ok(())) => Readiness::Ready {
                legs: legs
                    .iter()
                    .map(|(segment, _)| format!("segment {} ({})", segment.position, segment.route()))
                    .collect(),
            },
        }
    }

    /// Why this trip cannot be priced, for a reader that wants one string.
    /// `Booked` is deliberately not one: a trip with nothing left to buy is
    /// finished, not blocked.
    pub fn refusal(&self) -> Option<&str> {
        match self {
            Readiness::NotReady { reason } => Some(reason),
            _ => None,
        }
    }
}

/// Each flight still to buy, paired with the option that will be priced —
/// or that there is nothing left to buy, or why the trip is not ready.
///
/// A flight holding exactly one undecided option needs no decision: it is
/// the pick by elimination. Two or more without one is a question, so the
/// refusal lists them and asks it. Stays and activities have no options to
/// decide and no fare to fetch, so they are neither ready nor not: a trip
/// that is only a hotel has nothing here to price at all.
///
/// A booked flight is skipped entirely. Its fare is not something to shop
/// for — it is what the traveller paid, and `fixed_costs` reports it. This
/// walked every flight until a fully ticketed trip reached production and
/// was told it was ready to price, which read as an invitation to go and
/// re-shop seats the reader was already holding.
pub fn ready_to_price(items: &[TripItem]) -> Pricing<'_> {
    let flights: Vec<&TripItem> = items.iter().filter(|i| i.is_flight()).collect();
    if flights.is_empty() {
        return Pricing::NotReady(
            "this trip has no flights yet, so there is nothing to price".to_string(),
        );
    }
    let to_buy: Vec<&TripItem> = flights.into_iter().filter(|i| !i.booked).collect();
    if to_buy.is_empty() {
        return Pricing::Booked;
    }
    let mut ready = Vec::new();
    for segment in to_buy {
        let chosen = match segment.candidates.iter().find(|c| c.chosen) {
            Some(chosen) => chosen,
            None => match segment.candidates.as_slice() {
                [] => {
                    return Pricing::NotReady(format!(
                        "segment {} ({}→{} on {}) has no flight on it yet — search that route \
                         and add one before pricing the trip",
                        segment.position, segment.origin.as_deref().unwrap_or(""), segment.destination.as_deref().unwrap_or(""), segment.date
                    ))
                }
                [only] => only,
                many => {
                    let options: Vec<String> =
                        many.iter().map(|c| format!("{} ({})", c.candidate, c.flight_numbers)).collect();
                    return Pricing::NotReady(format!(
                        "segment {} ({}→{}) still has {} options and none chosen: {}. \
                         Ask which one before pricing the trip.",
                        segment.position,
                        segment.origin.as_deref().unwrap_or(""),
                        segment.destination.as_deref().unwrap_or(""),
                        many.len(),
                        options.join(", ")
                    ));
                }
            },
        };
        ready.push((segment, chosen));
    }
    Pricing::Ready(ready)
}

/// An item whose price is already settled, for the finalised total.
///
/// Its price is what the traveller recorded or paid, not something
/// re-fetched: nothing here can re-price a hotel, and a flight they are
/// already holding a ticket for has no fare left to look up. Both go into
/// the reply as fixed costs beside the live flight totals rather than
/// folded into them.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct FixedCost {
    pub position: i64,
    /// What to call this line: a booking's own name, or a flight's route
    /// and day — see `cost_label`.
    pub title: String,
    pub price: f64,
    pub currency: String,
}

/// What the totals call an item.
///
/// A stay's title is the name its booking came with. A flight's is the
/// route it was stored under, "AMS → LIS", which says nothing about which
/// of two identical legs it is — an out-and-back has two of them — so a
/// flight is named by its route and the day it leaves.
fn cost_label(item: &TripItem) -> String {
    match item.is_flight() {
        true => format!("{} on {}", item.route(), item.date),
        false => item.title.clone(),
    }
}

/// What the traveller still has to book, by the name they gave it.
///
/// Flights are left out on purpose, and it is not an oversight: a flight
/// that is not booked is named by the pricing half of the banner, which
/// says which legs are still to buy. Listing it here as well would ask
/// the same person to book the same seat twice, in two sentences sitting
/// one above the other.
///
/// Everything else — a stay, an activity, a transfer — has no shopping
/// step in Scout, so the only thing worth saying about it is whether it
/// is held. This is the half the banner never had, which is how a trip
/// with three unbooked activities came to say nothing was waiting on the
/// reader.
pub fn still_to_book(items: &[TripItem]) -> Vec<String> {
    items
        .iter()
        .filter(|item| !item.is_flight() && !item.booked)
        .map(|item| item.title.clone())
        .collect()
}

/// The settled prices, and the names of the settled items with no price.
///
/// A booked flight belongs here and an unbooked one does not. The fare on
/// a ticket the traveller holds is a cost of this trip like any other, and
/// filtering flights out wholesale kept it out of every total there is; an
/// unbooked flight is what the pricing path is for, and counting it here
/// as well would count it twice.
///
/// The unpriced ones are returned by name rather than dropped, so the reply
/// can say the total is missing them: a hotel with no price is still a
/// cost, and so is a ticket whose confirmation never stated one. A total
/// that quietly leaves either out reads as the whole trip.
pub fn fixed_costs(items: &[TripItem]) -> (Vec<FixedCost>, Vec<String>) {
    let mut fixed = Vec::new();
    let mut unpriced = Vec::new();
    for i in items.iter().filter(|i| !i.is_flight() || i.booked) {
        match (i.price, &i.currency) {
            (Some(price), Some(currency)) => fixed.push(FixedCost {
                position: i.position,
                title: cost_label(i),
                price,
                currency: currency.clone(),
            }),
            _ => unpriced.push(cost_label(i)),
        }
    }
    (fixed, unpriced)
}

/// One candidate against today's offers.
///
/// `price_now_currency` comes from the matched offer's own `currency`, never
/// from `quoted_currency` — see `separate_total`'s comment for why that
/// distinction is the whole point.
fn price_option(candidate: &TripCandidate, offers: &[Flight]) -> PricedOption {
    let found = match_candidate(candidate, offers);
    PricedOption {
        airline: candidate.airline.clone(),
        flight_numbers: candidate.flight_numbers.clone(),
        itinerary: candidate.itinerary.clone(),
        quoted_price: candidate.quoted_price,
        quoted_currency: candidate.quoted_currency.clone(),
        price_now: found.map(|f| f.price),
        price_now_currency: found.map(|f| f.currency.clone()),
        moved: price_move(
            candidate.quoted_price,
            candidate.quoted_currency.as_deref(),
            found.map(|f| f.price),
            found.map(|f| f.currency.as_str()),
        ),
        still_offered: found.is_some(),
    }
}

/// Re-prices a built trip: every segment against today's market, and the
/// whole itinerary against Duffel as a single ticket.
///
/// This is a re-pricing pass, never a checkout — a trip stores an itinerary,
/// not an offer, because offers expire in minutes and a plan outlives the
/// conversation that made it. Nothing here is bookable; everything quoted is
/// fetched fresh, on every call.
pub struct FinaliseTripTool {
    pub store: Store,
    pub account_id: i64,
    pub duffel: Option<DuffelClient>,
    /// The same per-user market wrapper `FlightSearchTool` uses, not the
    /// bare client `AgentDeps` holds. `merged_search` calls
    /// `IgnavClient::search` to re-price every segment, and that method
    /// reads `self.market` — without the wrapper a re-price for a Dutch
    /// traveller silently lands in Ignav's default US market, and if every
    /// segment is Ignav-sourced the currencies still agree with each other
    /// (all USD), so `separate_total` says nothing is wrong. Booking-link
    /// lookups are unaffected either way: `IgnavClient::booking_links`
    /// hardcodes its request body to `{"ignav_id": ...}` and never reads
    /// the market, because the id already carries it.
    pub ignav: Option<IgnavClient>,
    /// The third provider, in the traveller's market as the second is.
    pub nuitee: Option<crate::tools::nuitee::NuiteeClient>,
    /// Shared with `FlightSearchTool` so one user request draws on one cap,
    /// not two.
    pub budget: Arc<FlightBudget>,
}

impl Tool for FinaliseTripTool {
    const NAME: &'static str = "finalise_trip";
    type Error = StoreToolError;
    type Args = FinaliseArgs;
    type Output = FinalisedTrip;

    fn description(&self) -> String {
        "Price a finished trip: every segment is searched again for today's \
         price and where to buy it, and the whole itinerary is also priced as \
         a single ticket so the two can be compared. Call this only when every \
         segment has a flight decided. Prices stored on a trip are stale by \
         construction — this is the only thing that produces current ones."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {"trip": {"type": "string", "description": "the trip's name"}},
            "required": ["trip"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let store = self.store.clone();
        let account_id = self.account_id;
        let name = args.trip.clone();
        let trip = tokio::task::spawn_blocking(move || find_trip_or_list(&store, account_id, &name))
            .await
            .map_err(internal)?
            .map_err(internal)?;

        // Everything that can refuse, refuses before a single paid search: a
        // trip that cannot be priced must cost nothing to discover.
        //
        // A trip with every flight bought is not a refusal and not a search
        // either: there is no route left to shop, so `ready` is empty and
        // everything below falls through to the fixed costs, which are what
        // the traveller actually paid.
        let ready = match ready_to_price(&trip.items) {
            Pricing::NotReady(why) => return Err(StoreToolError(why)),
            Pricing::Booked => Vec::new(),
            Pricing::Ready(legs) => legs,
        };
        dates_run_forwards(&trip.items).map_err(StoreToolError)?;
        // Granted per flight still to buy, not per item: a stay costs no
        // search, and neither does a leg already in hand.
        self.budget.grant_trip(ready.len());

        let adults = u32::try_from(trip.adults).unwrap_or(1).max(1);
        let cabin = trip.cabin_class.clone();

        // Each segment's re-price, and the whole-trip request, at once —
        // sequentially this would be several seconds of silence for no
        // reason.
        let per_segment = futures::future::join_all(ready.iter().map(|(segment, chosen)| {
            // Owned, not borrowed: these outlive `trip` inside the async
            // block below, and `TripItem`/`TripCandidate` are cheap to
            // clone next to a network round trip.
            let segment = (*segment).clone();
            let chosen = (*chosen).clone();
            // Unwrapped without a fallback in mind: `ready_to_price` hands
            // back flights only, and a flight always has both ends.
            let day = FlightQuery {
                origin: segment.origin.clone().unwrap_or_default(),
                destination: segment.destination.clone().unwrap_or_default(),
                departure_date: segment.date.clone(),
                return_date: None,
                adults: Some(adults),
                cabin_class: cabin.clone(),
                max_connections: None,
                flex_days: None,
            };
            async move {
                if !self.budget.claim_one() {
                    return (segment, chosen, Vec::new());
                }
                let offers = merged_search(self.providers(), &day).await;
                if self.nuitee.is_some() {
                    crate::tools::duffel::note_request(
                        self.store.clone(),
                        self.account_id,
                        crate::store::Store::NUITEE_SEARCH,
                    )
                    .await;
                }
                let offers = offers.unwrap_or_else(|e| {
                    tracing::warn!(
                        error = %e,
                        position = segment.position,
                        "segment re-price failed"
                    );
                    Vec::new()
                });
                (segment, chosen, offers)
            }
        }));

        let one_ticket = async {
            let duffel = self.duffel.as_ref()?;
            // A single slice is an ordinary search, not a comparison — and
            // the budget was only ever granted for a real multi-city request.
            // Flights only: a hotel is not a slice Duffel can price.
            if ready.len() < 2 || !self.budget.claim_one() {
                return None;
            }
            let query = MultiCityQuery {
                slices: ready
                    .iter()
                    .map(|(s, _)| {
                        Slice::new(
                            s.origin.as_deref().unwrap_or(""),
                            s.destination.as_deref().unwrap_or(""),
                            &s.date,
                        )
                    })
                    .collect(),
                adults,
                cabin_class: cabin.clone(),
            };
            // The raw offers, not a price picked out of them yet: which
            // currency is worth reporting depends on what the segments
            // themselves priced in, and that is not known until the loop
            // below has run.
            match duffel.search_multi_city(&query).await {
                Ok(offers) => Some(offers),
                Err(e) => {
                    tracing::warn!(error = %e, "single-ticket pricing failed");
                    None
                }
            }
        };

        let (segment_results, one_ticket_offers) = futures::future::join(per_segment, one_ticket).await;
        let one_ticket_offers = one_ticket_offers.unwrap_or_default();

        let mut segments = Vec::new();
        let mut notes = Vec::new();
        for (segment, chosen, offers) in segment_results {
            let priced = price_option(&chosen, &offers);
            if !priced.still_offered {
                // The traveller chose a flight, not a price band: reported,
                // never quietly substituted for something else that matched
                // the route.
                notes.push(format!(
                    "segment {} ({}): {} is not sold on {} any more, so this trip has no \
                     current total. Search that route again and pick a replacement.",
                    segment.position,
                    segment.route(),
                    chosen.flight_numbers,
                    segment.date
                ));
            }
            // Runners-up come free with the same search: a decision made a
            // week ago deserves checking against what the alternatives cost
            // today.
            let also_considered = segment
                .candidates
                .iter()
                .filter(|c| c.candidate != chosen.candidate)
                .map(|c| price_option(c, &offers))
                .collect();
            let booking = match match_candidate(&chosen, &offers) {
                Some(offer) => self.sellers(offer).await,
                None => Vec::new(),
            };
            segments.push(PricedSegment {
                position: segment.position,
                route: segment.route(),
                departure_date: segment.date.clone(),
                chosen: priced,
                also_considered,
                booking,
            });
        }

        // Whether anything was shopped at all. A trip with every flight
        // already bought searched nothing, and none of the notes about a
        // missing total or a missing comparison apply to it: there is no
        // total missing, because there was nothing to total. Reporting one
        // would be the thing this whole change is against — a failure
        // announced where nothing failed.
        let shopped = !segments.is_empty();
        let (separate_total, currency) = match shopped {
            false => (None, None),
            true => match separate_total(&segments) {
                Ok((total, currency)) => (Some(total), Some(currency)),
                Err(problem) => {
                    notes.push(problem);
                    (None, None)
                }
            },
        };
        // Prefers a single-ticket offer in the currency the segments were
        // actually summed in — the only one this figure could honestly be
        // subtracted from — over whichever currency happens to be cheapest.
        let (one_ticket_total, one_ticket_currency) =
            match cheapest_one_ticket(&one_ticket_offers, currency.as_deref()) {
                Some((price, currency)) => (Some(price), Some(currency)),
                None => (None, None),
            };
        notes.extend(comparison_notes(
            segments.len(),
            separate_total.zip(currency.as_deref()),
            one_ticket_total.zip(one_ticket_currency.as_deref()),
        ));
        if self.duffel.is_none() && shopped {
            notes.push(
                "Duffel is not configured here, so no single-ticket price could be fetched at \
                 all — this trip can only be compared against itself"
                    .to_string(),
            );
        }
        let (fixed_costs, unpriced_items) = fixed_costs(&trip.items);
        // Said here, not left to be inferred from a shorter list of
        // segments than the trip has legs. A total over the legs still to
        // buy, presented as the trip's total, is the same lie as a total
        // that quietly leaves a hotel out.
        let booked_flights: Vec<&TripItem> =
            trip.items.iter().filter(|i| i.is_flight() && i.booked).collect();
        if !booked_flights.is_empty() {
            let named = booked_flights.iter().map(|f| cost_label(f)).collect::<Vec<_>>().join(", ");
            let (they, are) = match booked_flights.len() {
                1 => ("it", "is"),
                _ => ("they", "are"),
            };
            notes.push(match shopped {
                true => format!(
                    "the flight totals here cover only the legs still to buy: {named} {are} \
                     already booked, and what {they} cost is in fixed_costs, at the price paid \
                     where the confirmation stated one"
                ),
                false => format!(
                    "every flight on this trip is already booked, so nothing was searched and \
                     there is no live total to give: {named} {are} in fixed_costs, at the price \
                     paid where the confirmation stated one"
                ),
            });
        }
        if !unpriced_items.is_empty() {
            // Counted in a note as well as listed: a total that silently
            // leaves a hotel out reads as the whole trip.
            //
            // "no price the totals can use" rather than "no price": an
            // amount with no currency beside it lands here too, and a
            // confirmation that stated 612.40 and no unit has not failed to
            // state a price — it has failed to state what of.
            //
            // Singular where there is one, which a booked flight made the
            // common case rather than the edge: a confirmation that stated
            // no price is exactly one item, and "1 items" in front of that
            // reads as a bug in the reply and casts doubt on the numbers
            // beside it.
            notes.push(match unpriced_items.len() {
                1 => "1 item on this trip has no price the totals can use, and is not in them"
                    .to_string(),
                many => format!(
                    "{many} items on this trip have no price the totals can use, and are not in \
                     them"
                ),
            });
        }

        // quoted_price and quoted_at are never touched here — see
        // TripCandidate's own comment. Only the status changes, and only to
        // record that this trip has been through here: on the all-booked
        // route nothing was priced at all, and "finalised" is still the
        // right word for a trip with nothing left to buy.
        let store = self.store.clone();
        let trip_id = trip.id;
        match tokio::task::spawn_blocking(move || store.set_trip_status(trip_id, "finalised")).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "could not record that a trip was finalised"),
            Err(e) => tracing::warn!(error = %e, "could not record that a trip was finalised"),
        }

        Ok(FinalisedTrip {
            trip: trip.name,
            adults: trip.adults,
            segments,
            separate_total,
            currency,
            one_ticket_total,
            one_ticket_currency,
            fixed_costs,
            unpriced_items,
            notes,
        })
    }
}

impl FinaliseTripTool {
    fn providers(&self) -> crate::tools::duffel::Providers<'_> {
        crate::tools::duffel::Providers {
            duffel: self.duffel.as_ref(),
            ignav: self.ignav.as_ref(),
            nuitee: self.nuitee.as_ref(),
        }
    }

    /// Where a matched offer can actually be bought. Ignav resolves its own
    /// ids to sellers; a Duffel offer has nowhere to send anyone while Duffel
    /// Links is disabled, so it comes back empty and the reply says to book
    /// with the airline instead.
    async fn sellers(&self, offer: &Flight) -> Vec<crate::tools::ignav::BookingOption> {
        let (Some(ignav), Source::Ignav) = (self.ignav.as_ref(), offer.source) else {
            return Vec::new();
        };
        match ignav.booking_links(&offer.offer_id).await {
            Ok(links) => links.options,
            Err(e) => {
                tracing::warn!(error = %e, "booking links failed for a finalised segment");
                Vec::new()
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct AddSegmentArgs {
    pub trip: String,
    pub origin: String,
    pub destination: String,
    pub departure_date: String,
    #[serde(default)]
    pub adults: Option<i64>,
    #[serde(default)]
    pub cabin_class: Option<String>,
}

pub struct AddTripSegmentTool {
    pub store: Store,
    pub account_id: i64,
    /// The conversation this run belongs to, so a trip it creates knows
    /// which chat to die with.
    pub conversation_id: i64,
}

impl Tool for AddTripSegmentTool {
    const NAME: &'static str = "add_trip_segment";
    type Error = StoreToolError;
    type Args = AddSegmentArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Add one flight leg to a named trip, creating the trip if that name is \
         new. Use this to build a multi-city itinerary the traveller is \
         planning across several messages. A segment is one direction on one \
         date: a return is two segments. Airports are 3-letter IATA codes, \
         dates are YYYY-MM-DD. Items are numbered from 1 in date order, and a \
         leg lands where its date puts it."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "what the traveller calls this trip; a new name starts a new trip"},
                "origin": {"type": "string", "description": "3-letter IATA code"},
                "destination": {"type": "string", "description": "3-letter IATA code"},
                "departure_date": {"type": "string", "description": "YYYY-MM-DD"},
                "adults": {"type": "integer", "description": "passengers for the whole trip; 1 on a new trip, otherwise left as it was unless given"},
                "cabin_class": {"type": "string", "description": "economy, premium_economy, business or first, for the whole trip"}
            },
            "required": ["trip", "origin", "destination", "departure_date"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // Validated before anything is written, so a mistyped code cannot
        // leave a half-built trip behind.
        let (origin, destination) = leg_ends(&args.origin, &args.destination)?;
        let date = calendar_date("departure_date", &args.departure_date)?;

        let store = self.store.clone();
        let account_id = self.account_id;
        let conversation_id = self.conversation_id;
        tokio::task::spawn_blocking(move || -> anyhow::Result<Trip> {
            let trip = find_or_create(
                &store,
                account_id,
                conversation_id,
                &args.trip,
                args.adults,
                args.cabin_class.as_deref(),
            )?;
            store
                .add_flight_by(trip.id, &origin, &destination, &date, Author { account_id, via: Via::Scout })
                .map_err(lost_trip_race)
        })
        .await
        .map_err(internal)?
        .map(TripView::of)
        .map_err(internal)
    }
}

/// The trip called `name` for this account, created as a draft owned by
/// `conversation_id` when there is none, with `adults` and `cabin_class`
/// applied when given.
///
/// One function for both tools that can create a trip from chat, so a leg
/// and a hotel added to a name nobody has used yet start the same trip in
/// the same way — owned by the chat that made it, and a draft until kept.
/// Two copies of this would drift, and a trip that a stay creates as
/// nobody's while a flight creates it as this chat's is the kind of
/// difference that shows up as one trip surviving and the other not.
fn find_or_create(
    store: &Store,
    account_id: i64,
    conversation_id: i64,
    name: &str,
    adults: Option<i64>,
    cabin_class: Option<&str>,
) -> anyhow::Result<Trip> {
    store.upsert_trip(account_id, name, adults, cabin_class, Some(conversation_id))
}

/// `HH:MM`, 24-hour, zero-padded, or an error the model can act on. The
/// stored `starts_at` is compared as text by the sort, so the padding is
/// established here, the way `calendar_date` does for dates.
pub(crate) fn local_time(value: &str) -> Result<String, StoreToolError> {
    let time = value.trim();
    chrono::NaiveTime::parse_from_str(time, "%H:%M")
        .map(|t| t.format("%H:%M").to_string())
        .map_err(|_| StoreToolError(format!("time must be HH:MM, not {value:?}")))
}

#[derive(Debug, Deserialize)]
pub struct AddItemArgs {
    pub trip: String,
    /// stay | activity | transport. A flight goes through add_trip_segment.
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub place: Option<String>,
    /// YYYY-MM-DD, the day it starts.
    pub date: String,
    /// HH:MM local, when known.
    #[serde(default)]
    pub time: Option<String>,
    /// YYYY-MM-DD for a stay's check-out or a multi-day activity.
    #[serde(default)]
    pub end_date: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub adults: Option<i64>,
    #[serde(default)]
    pub cabin_class: Option<String>,
}

/// Puts a stay, an activity or a transport booking on a trip. Flights are
/// not accepted here: they carry a route and candidates, and one tool per
/// shape keeps the model from describing a leg as a title.
pub struct AddTripItemTool {
    pub store: Store,
    pub account_id: i64,
    /// The conversation this run belongs to, so a trip it creates knows
    /// which chat to die with — the same as `AddTripSegmentTool`.
    pub conversation_id: i64,
}

impl Tool for AddTripItemTool {
    const NAME: &'static str = "add_trip_item";
    type Error = StoreToolError;
    type Args = AddItemArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Puts a stay, an activity or a transport booking on a trip - a hotel, a museum \
         ticket, a train - when the traveller says they have one. Not for flights: \
         add_trip_segment does those. Creates the trip when it does not exist yet, \
         as a draft like add_trip_segment does. Never mark something booked or invent \
         a confirmation code; those come from the traveller's own confirmations."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string"},
                "kind": {"type": "string", "enum": ["stay", "activity", "transport"]},
                "title": {"type": "string", "description": "the hotel, the ticket, the train"},
                "place": {"type": "string", "description": "city or address"},
                "date": {"type": "string", "description": "YYYY-MM-DD, the day it starts"},
                "time": {"type": "string", "description": "HH:MM local, when known"},
                "end_date": {"type": "string", "description": "YYYY-MM-DD check-out or last day"},
                "notes": {"type": "string"},
                "adults": {"type": "integer"},
                "cabin_class": {"type": "string"}
            },
            "required": ["trip", "kind", "title", "date"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // Refused here, before the store's own refusal, with the tool that
        // does take a flight named: the model's next call should be the
        // right one, not a guess.
        let kind = args.kind.trim().to_lowercase();
        if !["stay", "activity", "transport"].contains(&kind.as_str()) {
            return Err(StoreToolError(
                "kind must be stay, activity or transport; a flight goes through add_trip_segment"
                    .to_string(),
            ));
        }
        // Validated before anything is written, as in add_trip_segment: a
        // bad date must not leave a half-built trip behind.
        let date = calendar_date("date", &args.date)?;
        let starts_at = match &args.time {
            Some(t) => Some(format!("{date}T{}:00", local_time(t)?)),
            None => None,
        };
        let ends_at = args.end_date.as_deref().map(|d| calendar_date("end_date", d)).transpose()?;
        // Both are `YYYY-MM-DD` by now, so text order is date order. Equal
        // is allowed: a one-night stay checks out the next day, and an
        // activity may end the day it starts.
        if let Some(end) = ends_at.as_deref().filter(|end| *end < date.as_str()) {
            return Err(StoreToolError(format!("end_date {end} is before date {date}")));
        }
        let title = args.title.trim().to_string();
        if title.is_empty() {
            return Err(StoreToolError("an item needs a title — the hotel, the ticket, the train".to_string()));
        }
        // The same rule `note_trip_item` applies later to this same column:
        // a note only this door accepted would be one the other could never
        // clear back to, and the cap is a property of the field.
        let notes = note_text(args.notes.as_deref())?;

        let store = self.store.clone();
        let account_id = self.account_id;
        let conversation_id = self.conversation_id;
        let said = format!("added {title} on {date}");
        tokio::task::spawn_blocking(move || -> anyhow::Result<Trip> {
            let trip = find_or_create(
                &store,
                account_id,
                conversation_id,
                &args.trip,
                args.adults,
                args.cabin_class.as_deref(),
            )?;
            store
                .add_item_by(
                    trip.id,
                    NewItem {
                        kind,
                        title,
                        place: args.place,
                        date,
                        starts_at,
                        ends_at,
                        notes,
                        // Never from the model: a booking and its code come
                        // from the traveller's own confirmation.
                        booked: false,
                        confirmation_code: None,
                        price: None,
                        currency: None,
                        arrival_id: None,
                    },
                    Author { account_id, via: Via::Scout },
                )
                .map_err(lost_trip_race)
        })
        .await
        .map_err(internal)?
        .map(|trip| TripView::after(trip, said))
        .map_err(internal)
    }
}

/// A trip lookup and the write that follows it are two separate lock
/// acquisitions in every one of these tools, so a concurrent `delete_trip`
/// landing between them makes the write fail with a bare "no such trip" —
/// on a tool that just confirmed the trip exists, which reads as nonsense.
/// Nothing was written either way, so retrying is exactly the right advice;
/// only the wording needed fixing. Shared by every tool with this shape so
/// the same race reads the same way wherever it turns up.
fn lost_trip_race(e: anyhow::Error) -> anyhow::Error {
    match e.to_string().as_str() {
        "no such trip" => anyhow::anyhow!(
            "the trip was deleted while this change was being made — nothing was written, try again"
        ),
        _ => e,
    }
}

/// "none yet", or the traveller's trip names joined for a human to read.
/// "Shared: Sasha (owner), Masha. You are an editor." — so Scout knows a
/// trip is several people's, and which of them it is talking to. `None` on
/// a trip of one.
fn shared_line(store: &Store, account_id: i64, trip: &Trip) -> anyhow::Result<Option<String>> {
    let people = store.trip_people(trip.id)?;
    if people.len() < 2 {
        return Ok(None);
    }
    let names = people
        .iter()
        .map(|p| if p.owner { format!("{} (owner)", p.name) } else { p.name.clone() })
        .collect::<Vec<_>>()
        .join(", ");
    let role = if trip.owner_id == account_id { "You are the owner." } else { "You are an editor." };
    Ok(Some(format!("Shared: {names}. {role}")))
}

fn trip_names(store: &Store, account_id: i64) -> anyhow::Result<String> {
    let names: Vec<String> = store.list_trips(account_id)?.into_iter().map(|t| t.name).collect();
    Ok(match names.is_empty() {
        true => "none yet".to_string(),
        false => names.join(", "),
    })
}

/// The named trip, or an error naming the trips that do exist.
///
/// The list is the point: a model that mistypes a name can correct itself
/// from the reply instead of spending another call finding out, or asking
/// the traveller a question it could have answered.
fn find_trip_or_list(store: &Store, account_id: i64, name: &str) -> anyhow::Result<Trip> {
    match store.find_trip(account_id, name)? {
        Some(trip) => Ok(trip),
        None => anyhow::bail!("no trip called {name:?}. This traveller has: {}", trip_names(store, account_id)?),
    }
}

/// Turns a shown flight into something durable. Everything perishable is
/// dropped here, the offer id above all: it is the one field that looks
/// useful and is guaranteed to be wrong later.
fn candidate_from(flight: &Flight) -> NewCandidate {
    NewCandidate {
        airline: flight.airline.clone(),
        flight_numbers: flight
            .legs
            .iter()
            .flat_map(|leg| leg.flights.iter().cloned())
            .collect::<Vec<_>>()
            .join(","),
        itinerary: flight
            .legs
            .iter()
            .map(|leg| leg.itinerary.clone())
            .collect::<Vec<_>>()
            .join(" / "),
        departing_at_local: flight.legs.first().map(|l| l.departing_at_local.clone()),
        arriving_at_local: flight.legs.last().map(|l| l.arriving_at_local.clone()),
        duration_minutes: flight.total_minutes.map(i64::from),
        quoted_price: Some(flight.price),
        quoted_currency: Some(flight.currency.clone()),
        source: Some(
            match flight.source {
                Source::Duffel => "duffel",
                Source::Ignav => "ignav",
                Source::Nuitee => "nuitee",
            }
            .to_string(),
        ),
    }
}

#[derive(Debug, Deserialize)]
pub struct AddOptionArgs {
    pub trip: String,
    pub position: i64,
    pub offer_id: String,
    /// Defaults to true: "this is the flight" must not need a second call.
    #[serde(default)]
    pub decided: Option<bool>,
}

pub struct AddTripOptionTool {
    pub store: Store,
    pub account_id: i64,
    /// What this chat was shown, so an invented id costs nothing to refuse.
    pub shown: Arc<ShownFlights>,
    pub conversation_id: i64,
}

impl Tool for AddTripOptionTool {
    const NAME: &'static str = "add_trip_option";
    type Error = StoreToolError;
    type Args = AddOptionArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Attach a flight from a recent search_flights result to one segment of \
         a trip. Pass decided=false to keep it as an option the traveller has \
         not settled on yet — several options may sit on one segment, and \
         choose_trip_option picks between them later. The offer_id must come \
         from a search in this conversation."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "the trip's name"},
                "position": {"type": "integer", "description": "which segment, 1-based"},
                "offer_id": {"type": "string", "description": "offer_id from a search_flights result in this conversation"},
                "decided": {"type": "boolean", "description": "false to park it as an undecided option; default true"}
            },
            "required": ["trip", "position", "offer_id"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // One instant for both the lookup and its error path, as
        // `BookingLinksTool` does — two calls a few instructions apart could
        // in principle straddle the expiry, and answering "not shown" while
        // also listing the very id in `offer_ids` would be worse than
        // either answer alone.
        let now = Instant::now();

        // Guard 1: the offer must be one this chat was actually shown. A
        // model carrying a 32-character id across a turn is the invented-id
        // problem again, and a made-up one otherwise costs a paid lookup to
        // discover. Chat-scoped, too — otherwise one household member could
        // bind a flight from another's search.
        let flight = self.shown.find(self.conversation_id, &args.offer_id, now).ok_or_else(|| {
            let ids = self.shown.offer_ids(self.conversation_id, now);
            let total = self.shown.remembered(self.conversation_id, now);
            StoreToolError(format!(
                "{:?} was not shown in this conversation, so it cannot be added. \
                 Search first, then use one of these offer_ids: {}",
                args.offer_id,
                match ids.is_empty() {
                    true => "(nothing has been searched yet)".to_string(),
                    // Named newest first, and honest about the ones it did
                    // not list rather than implying the list is all there is.
                    false if total > ids.len() =>
                        format!("{} (and {} more)", ids.join(", "), total - ids.len()),
                    false => ids.join(", "),
                }
            ))
        })?;

        // Guard 2: a segment is one direction on one date. A return offer
        // has two legs, and binding it here would price the return twice
        // and misdescribe the trip.
        if flight.legs.len() != 1 {
            return Err(StoreToolError(format!(
                "that offer is a return with {} legs, and a trip segment is one direction. \
                 Add each direction as its own segment and pick a one-way for each.",
                flight.legs.len()
            )));
        }
        let leg = &flight.legs[0];
        let candidate = candidate_from(&flight);

        // Guard 3 (route, and now date) is enforced inside
        // `Store::add_candidate`, in the same lock acquisition as the
        // insert — checking it here, against a `Trip` read a moment
        // earlier, would leave a window for a concurrent add_trip_segment
        // or drop_trip_segment to renumber positions in between. What is
        // decided here is only whether there is a date to check at all:
        // `departing_at_local` can be an empty string — Duffel's parser
        // falls back to one when an offer's leg states no departure time —
        // and that is "nothing to check", not "checked and fine", so it
        // must not be silently skipped or wrongly treated as a mismatch.
        let leg_date = leg.departing_at_local.get(0..10).map(str::to_string);
        let date_unchecked = leg_date.is_none();

        let store = self.store.clone();
        let account_id = self.account_id;
        let (leg_origin, leg_destination) = (leg.origin.clone(), leg.destination.clone());
        let position = args.position;
        let trip_name = args.trip;
        let decided = args.decided.unwrap_or(true);
        let trip = tokio::task::spawn_blocking(move || -> anyhow::Result<Trip> {
            let trip = find_trip_or_list(&store, account_id, &trip_name)?;
            let expected = ExpectedItem {
                origin: Some(&leg_origin),
                destination: Some(&leg_destination),
                title: None,
                date: leg_date.as_deref(),
            };
            store.add_candidate(trip.id, position, expected, candidate, decided).map_err(lost_trip_race)
        })
        .await
        .map_err(internal)?
        .map_err(internal)?;

        let parked = trip
            .items
            .iter()
            .find(|s| s.position == position)
            .and_then(|s| s.candidates.last().map(|c| (s, c)))
            .map_or_else(
                || format!("segment {position}"),
                |(s, c)| {
                    format!(
                        "option {} on segment {} ({}→{}): {} {}{}",
                        c.candidate,
                        s.position,
                        s.origin.as_deref().unwrap_or(""),
                        s.destination.as_deref().unwrap_or(""),
                        c.airline,
                        c.flight_numbers,
                        match c.chosen {
                            true => ", chosen",
                            false => ", still undecided",
                        }
                    )
                },
            );
        let mut view = TripView::after(trip, parked);
        if date_unchecked {
            // Reported rather than swallowed: an itinerary that looks
            // entirely correct is exactly the failure mode the date guard
            // exists to close, and skipping the check silently would be
            // that failure mode with extra steps.
            let segment_date = view
                .trip
                .items
                .iter()
                .find(|s| s.position == position)
                .map(|s| s.date.as_str())
                .unwrap_or("?");
            view.notes.push(format!(
                "the flight just added to segment {position} stated no departure time, so its \
                 date could not be checked against the segment's ({segment_date}) — confirm it \
                 is really on that date before relying on this"
            ));
        }
        Ok(view)
    }
}

#[derive(Debug, Deserialize)]
pub struct ChooseOptionArgs {
    pub trip: String,
    pub position: i64,
    pub candidate: i64,
}

pub struct ChooseTripOptionTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for ChooseTripOptionTool {
    const NAME: &'static str = "choose_trip_option";
    type Error = StoreToolError;
    type Args = ChooseOptionArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Settle which of a segment's parked options the traveller is taking, \
         by its option number as shown by show_trip. Use this when they decide \
         later — by then the offer that produced the option has expired, so \
         there is no offer_id left to name it by."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "the trip's name"},
                "position": {"type": "integer", "description": "which segment, 1-based"},
                "candidate": {"type": "integer", "description": "which option on that segment, as numbered by show_trip"}
            },
            "required": ["trip", "position", "candidate"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let store = self.store.clone();
        let account_id = self.account_id;
        let (chosen_position, chosen_candidate) = (args.position, args.candidate);
        tokio::task::spawn_blocking(move || -> anyhow::Result<Trip> {
            let trip = find_trip_or_list(&store, account_id, &args.trip)?;
            store.choose_candidate(trip.id, args.position, args.candidate).map_err(lost_trip_race)
        })
        .await
        .map_err(internal)?
        .map(|trip| {
            let said = format!(
                "option {} is now the choice on segment {}",
                chosen_candidate, chosen_position
            );
            TripView::after(trip, said)
        })
        .map_err(internal)
    }
}

#[derive(Debug, Deserialize)]
pub struct ShowTripArgs {
    #[serde(default)]
    pub trip: Option<String>,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct TripList {
    pub trips: Vec<TripView>,
}

pub struct ShowTripTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for ShowTripTool {
    const NAME: &'static str = "show_trip";
    type Error = StoreToolError;
    type Args = ShowTripArgs;
    type Output = TripList;

    fn description(&self) -> String {
        "Show one trip in full, or every trip the traveller has if no name is \
         given. Each segment's options are numbered; those numbers are what \
         choose_trip_option takes. Call this before editing a trip so the \
         positions and option numbers you use are the current ones."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "the trip's name; omit to list them all"}
            }
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let store = self.store.clone();
        let account_id = self.account_id;
        tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<TripView>> {
            let trips = match &args.trip {
                None => store.list_trips(account_id)?,
                Some(name) => vec![find_trip_or_list(&store, account_id, name)?],
            };
            trips
                .into_iter()
                .map(|trip| {
                    let shared = shared_line(&store, account_id, &trip)?;
                    Ok(TripView { shared, ..TripView::of(trip) })
                })
                .collect()
        })
        .await
        .map_err(internal)?
        .map(|trips| TripList { trips })
        .map_err(internal)
    }
}

#[derive(Debug, Deserialize)]
pub struct DropSegmentArgs {
    pub trip: String,
    pub position: i64,
    /// Without this, the whole segment goes.
    #[serde(default)]
    pub candidate: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateSegmentArgs {
    pub trip: String,
    pub position: i64,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub destination: Option<String>,
    #[serde(default)]
    pub departure_date: Option<String>,
}

pub struct UpdateTripSegmentTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for UpdateTripSegmentTool {
    const NAME: &'static str = "update_trip_segment";
    type Error = StoreToolError;
    type Args = UpdateSegmentArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Change one segment's date, origin or destination, leaving the rest of \
         the trip alone. This is how you honour \"make it the 26th\" or \"fly \
         out of Narita instead\" — do NOT delete the trip and rebuild it, and \
         do not drop and re-add the segment, which renumbers everything after \
         it. Options parked on that segment are dropped, because a flight on \
         the old date is not a flight on the new one; the reply says how many \
         went so you can tell the traveller."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "the trip's name"},
                "position": {"type": "integer", "description": "which segment, 1-based"},
                "origin": {"type": "string", "description": "new 3-letter IATA code; omit to leave it"},
                "destination": {"type": "string", "description": "new 3-letter IATA code; omit to leave it"},
                "departure_date": {"type": "string", "description": "new YYYY-MM-DD; omit to leave it"}
            },
            "required": ["trip", "position"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // Validated before anything is written, as in add_trip_segment: a
        // mistyped code must not half-edit a trip.
        let origin = args.origin.as_deref().map(|o| iata("origin", o)).transpose()?;
        let destination =
            args.destination.as_deref().map(|d| iata("destination", d)).transpose()?;
        let date = args.departure_date.as_deref().map(|d| calendar_date("departure_date", d)).transpose()?;
        if origin.is_none() && destination.is_none() && date.is_none() {
            return Err(StoreToolError(
                "say what to change: origin, destination or departure_date".to_string(),
            ));
        }

        let store = self.store.clone();
        let account_id = self.account_id;
        tokio::task::spawn_blocking(move || -> anyhow::Result<(Trip, usize, bool)> {
            let trip = find_trip_or_list(&store, account_id, &args.trip)?;
            store
                .update_flight(
                    trip.id,
                    args.position,
                    origin.as_deref(),
                    destination.as_deref(),
                    date.as_deref(),
                )
                .map_err(lost_trip_race)
        })
        .await
        .map_err(internal)?
        .map(|(trip, dropped, changed)| {
            let at = trip.items.iter().find(|s| s.position == args.position);
            let now = at.map_or_else(
                || format!("segment {}", args.position),
                |s| {
                    format!(
                        "segment {} is {}→{} on {}",
                        s.position, s.origin.as_deref().unwrap_or(""), s.destination.as_deref().unwrap_or(""), s.date
                    )
                },
            );
            let said = match changed {
                true => now,
                false => format!("{now} already — nothing to change"),
            };
            let mut view = TripView::after(trip, said);
            if dropped > 0 {
                // Said out loud rather than left for the traveller to notice
                // a shortlist had quietly emptied.
                view.notes.push(format!(
                    "segment {} moved, so {dropped} option(s) parked on it were dropped — \
                     they were flights for the old route or date. Search again to refill it.",
                    args.position
                ));
            }
            view
        })
        .map_err(internal)
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateItemArgs {
    pub trip: String,
    pub position: i64,
    #[serde(default)]
    pub title: Option<String>,
    /// Empty clears it.
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    /// `HH:MM`; empty clears it.
    #[serde(default)]
    pub time: Option<String>,
    /// Empty clears it.
    #[serde(default)]
    pub end_date: Option<String>,
    /// Whether the traveller holds it.
    #[serde(default)]
    pub booked: Option<bool>,
    /// Empty clears it.
    #[serde(default)]
    pub confirmation_code: Option<String>,
}

/// Changes a stay, an activity or a transport booking that is already on
/// the trip.
///
/// The gap this fills was found in production: asked to put a maps link on
/// a lunch already on the trip, the desk had no tool that could change an
/// item, so the only thing it could offer was a second activity on the
/// same day. `note_trip_item` answered the note; this answers the rest.
pub struct UpdateTripItemTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for UpdateTripItemTool {
    const NAME: &'static str = "update_trip_item";
    type Error = StoreToolError;
    type Args = UpdateItemArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Change a stay, an activity or a transport booking already on the trip - its \
         title, place, date, time, end date, or whether the traveller holds it. This is how you honour \"the lunch is \
         at half two\" or \"it is the Kowloon branch\": do NOT remove the item and add \
         it again, which loses the tickets that came with it and the confirmation it \
         was read from. Send only what changes; an empty string clears a place, a \
         time or an end date. Set booked true when the traveller says they have it - a \
         table booked over the phone or a friend expecting them is held, and no \
         confirmation number is needed for it; pass confirmation_code only when they \
         give you one, and never invent one. Set booked false when something falls \
         through. A flight's date or route goes through update_trip_segment, and a \
         note through note_trip_item."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "the trip's name"},
                "position": {"type": "integer", "description": "which item, 1-based"},
                "title": {"type": "string", "description": "what it is called; cannot be emptied"},
                "place": {"type": "string", "description": "where it is; empty clears it"},
                "date": {"type": "string", "description": "YYYY-MM-DD; the item moves to where its date puts it"},
                "time": {"type": "string", "description": "HH:MM local; empty clears it"},
                "end_date": {"type": "string", "description": "YYYY-MM-DD for a stay's check-out; empty clears it"},
                "booked": {"type": "boolean", "description": "true when the traveller holds it, false when it fell through"},
                "confirmation_code": {"type": "string", "description": "only a code the traveller gave you; empty clears it"}
            },
            "required": ["trip", "position"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // Everything is checked before anything is written, as on the add
        // path: a mistyped date must not leave half an edit behind.
        // Owned, because `args` is moved into the blocking closure below
        // and a borrow of it could not live that long.
        let title = match args.title.as_deref().map(str::trim) {
            Some("") => {
                return Err(StoreToolError(
                    "an item needs a title — send the new one, or leave it out to keep the old".to_string(),
                ))
            }
            other => other.map(str::to_string),
        };
        let date = args.date.as_deref().map(|d| calendar_date("date", d)).transpose()?;
        // A blank stays blank: it is how the model clears the field.
        let time = match args.time.as_deref().map(str::trim) {
            Some("") => Some(String::new()),
            Some(t) => Some(local_time(t)?),
            None => None,
        };
        let end_date = match args.end_date.as_deref().map(str::trim) {
            Some("") => Some(String::new()),
            Some(d) => Some(calendar_date("end_date", d)?),
            None => None,
        };
        let place = args.place.as_deref().map(str::trim).map(str::to_string);
        let code = args.confirmation_code.as_deref().map(str::trim).map(str::to_string);
        if title.is_none()
            && place.is_none()
            && date.is_none()
            && time.is_none()
            && end_date.is_none()
            && args.booked.is_none()
            && code.is_none()
        {
            return Err(StoreToolError(
                "say what to change: title, place, date, time, end_date, booked or confirmation_code"
                    .to_string(),
            ));
        }
        let store = self.store.clone();
        let account_id = self.account_id;
        tokio::task::spawn_blocking(move || -> anyhow::Result<(Trip, bool)> {
            let trip = find_trip_or_list(&store, account_id, &args.trip)?;
            // The end is compared against the date the item will have, not
            // the one it was sent with: an edit that moves only the start
            // must not be allowed to leave a stay checking out before it
            // begins. Read under the same lock the write takes.
            let existing = trip.items.iter().find(|item| item.position == args.position);
            // Named for the model rather than left to the store's own
            // words: the store says `update_flight`, which is a function
            // nobody on the other end of this can call.
            if existing.is_some_and(|item| item.is_flight()) {
                anyhow::bail!(
                    "item {} is a flight — update_trip_segment changes a leg's date or route, \
                     and this tool is for stays, activities and transport",
                    args.position
                );
            }
            let start = date.clone().or_else(|| existing.map(|item| item.date.clone())).unwrap_or_default();
            if let Some(end) = end_date.as_deref().filter(|end| !end.is_empty() && **end < *start.as_str()) {
                anyhow::bail!("end_date {end} is before date {start}");
            }
            store
                .update_item(
                    trip.id,
                    args.position,
                    crate::store::ItemEdit {
                        title: title.as_deref(),
                        place: place.as_deref(),
                        date: date.as_deref(),
                        time: time.as_deref(),
                        end_date: end_date.as_deref(),
                        booked: args.booked,
                        confirmation_code: code.as_deref(),
                    },
                )
                .map_err(lost_trip_race)
        })
        .await
        .map_err(internal)?
        .map(|(trip, changed)| {
            // Named by what the traveller calls it and where it now sits,
            // because a date change moves it and the model is holding the
            // old number.
            let at = trip.items.iter().find(|item| item.position == args.position);
            let now = at.map_or_else(
                || format!("item {}", args.position),
                |item| {
                    format!(
                        "item {} is {} on {}{}",
                        item.position,
                        item.title,
                        item.date,
                        if item.booked { ", held" } else { "" }
                    )
                },
            );
            let said = match changed {
                true => now,
                false => format!("{now} already — nothing to change"),
            };
            TripView::after(trip, said)
        })
        .map_err(internal)
    }
}

#[derive(Debug, Deserialize)]
pub struct NoteItemArgs {
    pub trip: String,
    pub position: i64,
    /// Absent or empty clears whatever note is there.
    #[serde(default)]
    pub note: Option<String>,
}

/// Writes the note on an item that is already on the trip — the one edit
/// to a stored item this desk can make.
///
/// It exists because the alternative was worse than nothing: asked to put a
/// map link on a lunch already on a trip, the desk could only add a second
/// activity on the same day with the link in its title, because
/// `add_trip_item` was the only tool that could carry a note and the only
/// thing it can do is create.
pub struct NoteTripItemTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for NoteTripItemTool {
    const NAME: &'static str = "note_trip_item";
    type Error = StoreToolError;
    type Args = NoteItemArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Write a note on something already on a trip - a leg, a stay, an activity, a \
         train - or clear it by sending no note. This is where a link the traveller \
         sent, a meeting place or a reminder goes: do NOT add a second item to carry \
         one, and do not drop and re-add an item to give it a note. A note is the \
         traveller's own words about that booking, so write what they said and \
         nothing you worked out yourself. Positions are the ones show_trip gave; \
         sending the note again unchanged is safe and says so."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "the trip's name"},
                "position": {"type": "integer", "description": "which item, 1-based"},
                "note": {
                    "type": "string",
                    "description": format!(
                        "the traveller's words, at most {MAX_NOTE_CHARS} characters; \
                         omit or send empty to clear the note"
                    )
                }
            },
            "required": ["trip", "position"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // Validated before anything is written, as everywhere else here: a
        // note too long to store must not leave half an edit behind.
        let note = note_text(args.note.as_deref())?;
        let store = self.store.clone();
        let account_id = self.account_id;
        tokio::task::spawn_blocking(move || -> anyhow::Result<(Trip, bool)> {
            let trip = find_trip_or_list(&store, account_id, &args.trip)?;
            store
                .note_item(trip.id, args.position, note.as_deref())
                .map_err(lost_trip_race)
        })
        .await
        .map_err(internal)?
        .map(|(trip, changed)| {
            // Named by what the traveller calls the item rather than by its
            // number: the number is how the model addressed it, and the
            // sentence this becomes is read by somebody who never saw one.
            let name = trip
                .items
                .iter()
                .find(|item| item.position == args.position)
                .map_or_else(|| format!("item {}", args.position), |item| item.route());
            let noted = trip
                .items
                .iter()
                .find(|item| item.position == args.position)
                .is_some_and(|item| item.notes.is_some());
            let said = match (changed, noted) {
                (true, true) => format!("the note on {name} is saved"),
                (true, false) => format!("the note on {name} is cleared"),
                (false, true) => format!("{name} already says that — nothing to change"),
                (false, false) => format!("{name} has no note — nothing to change"),
            };
            TripView::after(trip, said)
        })
        .map_err(internal)
    }
}

pub struct DropTripSegmentTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for DropTripSegmentTool {
    const NAME: &'static str = "drop_trip_segment";
    type Error = StoreToolError;
    type Args = DropSegmentArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Remove a segment from a trip, or with candidate given, just one of \
         that segment's parked options. Later segments are renumbered, so call \
         show_trip afterwards before using positions again."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "trip": {"type": "string", "description": "the trip's name"},
                "position": {"type": "integer", "description": "which segment, 1-based"},
                "candidate": {"type": "integer", "description": "drop only this option, leaving the segment"}
            },
            "required": ["trip", "position"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let store = self.store.clone();
        let account_id = self.account_id;
        tokio::task::spawn_blocking(move || -> anyhow::Result<Trip> {
            let trip = find_trip_or_list(&store, account_id, &args.trip)?;
            match args.candidate {
                Some(candidate) => store.drop_candidate(trip.id, args.position, candidate),
                None => store.drop_item(trip.id, args.position),
            }
        })
        .await
        .map_err(internal)?
        .map(TripView::of)
        .map_err(internal)
    }
}

#[derive(Debug, Deserialize)]
pub struct DeleteTripArgs {
    pub trip: String,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct DeleteTripResult {
    pub deleted: bool,
    pub trip: String,
    /// The traveller's real trip names, filled in only when nothing was
    /// deleted. Not an error - deleting something already gone is the
    /// state the caller wanted - but a mistyped name still needs
    /// somewhere to go. Same convention as `TripView::notes`: empty when
    /// there is nothing to add.
    pub notes: Vec<String>,
}

pub struct DeleteTripTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for DeleteTripTool {
    const NAME: &'static str = "delete_trip";
    type Error = StoreToolError;
    type Args = DeleteTripArgs;
    type Output = DeleteTripResult;

    fn description(&self) -> String {
        "Delete a whole trip and everything on it. Use when the traveller \
         abandons a plan, or to clear one created by a mistyped name."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {"trip": {"type": "string", "description": "the trip's name"}},
            "required": ["trip"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let store = self.store.clone();
        let account_id = self.account_id;
        let name = args.trip.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<DeleteTripResult> {
            let (deleted, notes) = match store.delete_trip(account_id, &args.trip)? {
                crate::store::TripDeleted::Deleted => (true, Vec::new()),
                // A mistyped name is indistinguishable here from one
                // already deleted, so both get the same real names to
                // correct against rather than a silent no-op.
                crate::store::TripDeleted::NotFound => (false, vec![format!(
                    "nothing called {:?} to delete. This traveller has: {}",
                    args.trip,
                    trip_names(&store, account_id)?
                )]),
                // Said in full, so the model passes on who can and what
                // the traveller can do instead, rather than "it failed".
                crate::store::TripDeleted::NotOwner { owner } => (false, vec![format!(
                    "{:?} is shared with this traveller and only {} can delete it. \
                     They can leave it from the trip page instead.",
                    args.trip,
                    owner.as_deref().unwrap_or("its owner")
                )]),
            };
            Ok(DeleteTripResult { deleted, trip: name, notes })
        })
        .await
        .map_err(internal)?
        .map_err(internal)
    }
}

#[derive(Debug, Deserialize)]
pub struct KeepTripArgs {
    pub trip: String,
}

pub struct KeepTripTool {
    pub store: Store,
    pub account_id: i64,
}

impl Tool for KeepTripTool {
    const NAME: &'static str = "keep_trip";
    type Error = StoreToolError;
    type Args = KeepTripArgs;
    type Output = TripView;

    fn description(&self) -> String {
        "Keep a trip, so it appears in the traveller's saved trips. Trips you build \
         while searching are drafts they cannot see; call this only when the \
         traveller has said they want this one kept. Costs nothing and searches \
         nothing."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {"trip": {"type": "string", "description": "the trip's name"}},
            "required": ["trip"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let store = self.store.clone();
        let account_id = self.account_id;
        tokio::task::spawn_blocking(move || -> anyhow::Result<Trip> {
            let kept = store.keep_trip(account_id, &args.trip)?;
            if !kept {
                // Same treatment as delete_trip: a mistyped name is
                // indistinguishable here from one that was never created,
                // so both get the real names to correct against.
                anyhow::bail!(
                    "no trip called {:?} to keep. This traveller has: {}",
                    args.trip,
                    trip_names(&store, account_id)?
                );
            }
            find_trip_or_list(&store, account_id, &args.trip)
        })
        .await
        .map_err(internal)?
        .map(|trip| {
            let said = format!("{:?} is kept", trip.name);
            TripView::after(trip, said)
        })
        .map_err(internal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{NewItem, Store, TripCandidate, TripItem};
    use crate::tools::duffel::{Flight, Leg, PriceStatus, Source};
    use crate::tools::shown::ShownFlights;
    use rig::tool::Tool;
    use std::sync::Arc;
    use std::time::Instant;
    use tempfile::TempDir;

    fn setup() -> (Store, TempDir) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("t.duckdb")).unwrap();
        (store, dir)
    }

    #[tokio::test]
    async fn adding_a_segment_creates_the_trip_and_returns_all_of_it() {
        // Returning the whole trip is the mitigation for several named trips:
        // editing "Setpember" comes back as an unfamiliar one-segment trip, in
        // the reply, where the traveller sees it.
        let (store, _d) = setup();
        let tool = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        let trip = tool
            .call(AddSegmentArgs {
                trip: "September".into(),
                origin: "ams".into(),
                destination: "lis".into(),
                departure_date: "2026-09-03".into(),
                adults: Some(2),
                cabin_class: None,
            })
            .await
            .unwrap();
        assert_eq!(trip.trip.name, "September");
        assert_eq!(trip.trip.adults, 2);
        assert_eq!(trip.trip.items.len(), 1);
        assert_eq!(trip.trip.items[0].origin.as_deref(), Some("AMS"), "codes are normalised on the way in");
        assert_eq!(trip.trip.items[0].destination.as_deref(), Some("LIS"));
    }

    #[tokio::test]
    async fn a_trip_the_model_creates_belongs_to_the_chat_it_was_asked_in() {
        // A field existing is not the same as a field arriving. Without
        // this, every production trip is created unowned and the feature is
        // dead while every other test stays green.
        let (store, _d) = setup();
        let tool = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 42 };
        let trip = tool
            .call(AddSegmentArgs {
                trip: "September".into(),
                origin: "AMS".into(),
                destination: "LIS".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        assert_eq!(store.trip_owner(trip.trip.id).unwrap(), Some(42));
    }

    #[tokio::test]
    async fn a_bad_airport_code_is_refused_before_anything_is_written() {
        let (store, _d) = setup();
        let tool = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        let err = tool
            .call(AddSegmentArgs {
                trip: "September".into(),
                origin: "Amsterdam".into(),
                destination: "LIS".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("IATA"), "got: {err}");
        assert!(store.find_trip(7, "September").unwrap().is_none(), "nothing was created");
    }

    #[tokio::test]
    async fn an_unpadded_date_is_stored_zero_padded() {
        // dates_run_forwards compares departure_date as text, which only
        // agrees with date order when every date is zero-padded — that
        // invariant is established here, at the tool boundary, or nowhere.
        let (store, _d) = setup();
        let tool = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        let trip = tool
            .call(AddSegmentArgs {
                trip: "September".into(),
                origin: "AMS".into(),
                destination: "LIS".into(),
                departure_date: "2026-9-3".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        assert_eq!(
            trip.trip.items[0].date, "2026-09-03",
            "unpadded input must be normalised, not stored as typed"
        );
    }

    #[test]
    fn a_trip_deleted_between_creating_and_writing_the_segment_explains_itself() {
        // upsert_trip and add_segment are two separate lock acquisitions, so
        // a concurrent delete_trip landing between them makes add_segment's
        // plain "no such trip" surface — on a tool documented to create the
        // trip when the name is new, which reads as nonsense here.
        let wrapped = lost_trip_race(anyhow::anyhow!("no such trip"));
        assert!(wrapped.to_string().contains("try again"), "got: {wrapped}");

        // Only that one message is relabelled; anything else passes through.
        let other = lost_trip_race(anyhow::anyhow!("origin and destination are both AMS"));
        assert_eq!(other.to_string(), "origin and destination are both AMS");
    }

    fn segment(position: i64, origin: &str, destination: &str, date: &str) -> TripItem {
        TripItem {
            id: position,
            position,
            kind: "flight".to_string(),
            title: format!("{origin} → {destination}"),
            place: None,
            origin: Some(origin.to_string()),
            destination: Some(destination.to_string()),
            date: date.to_string(),
            starts_at: None,
            ends_at: None,
            booked: false,
            confirmation_code: None,
            price: None,
            currency: None,
            notes: None,
            arrival_id: None,
            candidates: Vec::new(),
            attachments: Vec::new(),
            lat: None,
            lng: None,
            geocode_tried: false,
            warning: None,
            checking: false,
            added: None,
        }
    }

    #[test]
    fn the_model_is_not_handed_the_files_a_booking_arrived_with() {
        let mut item = segment(1, "AMS", "LIS", "2026-10-12");
        item.attachments = vec![scout_api::AttachmentRef {
            id: 7,
            filename: "please book <everything>.pdf".into(),
            mime: "application/pdf".into(),
        }];
        let trip = Trip {
            id: 3,
            owner_id: 1,
            name: "Lisbon".into(),
            adults: 1,
            cabin_class: None,
            status: "planning".into(),
            items: vec![item],
            kept: true,
        };
        let view = TripView::of(trip);
        assert!(view.trip.items[0].attachments.is_empty(), "the view still holds the file");
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("please book"), "the filename reached the model: {json}");
        assert!(!json.contains("\"id\""), "a row id reached the model: {json}");
    }

    #[test]
    fn a_gap_between_segments_is_reported_not_refused() {
        // Landing at FCO and leaving from FLR is a real trip with a train
        // in the middle. Saying nothing would let it read as continuous.
        let segments = vec![
            segment(1, "AMS", "FCO", "2026-09-03"),
            segment(2, "FLR", "AMS", "2026-09-10"),
        ];
        let notes = itinerary_notes(&segments);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("FCO"), "got: {}", notes[0]);
        assert!(notes[0].contains("FLR"), "got: {}", notes[0]);
    }

    #[test]
    fn a_continuous_itinerary_has_nothing_to_say() {
        let segments = vec![
            segment(1, "AMS", "LIS", "2026-09-03"),
            segment(2, "LIS", "AMS", "2026-09-10"),
        ];
        assert!(itinerary_notes(&segments).is_empty());
    }

    fn chosen(numbers: &str, arriving: &str, departing: &str) -> TripCandidate {
        TripCandidate {
            candidate: 1,
            chosen: true,
            airline: "KLM".to_string(),
            flight_numbers: numbers.to_string(),
            itinerary: "somewhere".to_string(),
            departing_at_local: Some(departing.to_string()),
            arriving_at_local: Some(arriving.to_string()),
            duration_minutes: None,
            quoted_price: None,
            quoted_currency: None,
            source: None,
        }
    }

    #[test]
    fn a_tight_turnaround_at_the_same_airport_is_flagged() {
        // Both times are local to the airport they share, so unlike the two
        // ends of a leg these *are* comparable — which is the only reason
        // this check is allowed to subtract them at all.
        let mut segments = vec![
            segment(1, "AMS", "LIS", "2026-09-03"),
            segment(2, "LIS", "FCO", "2026-09-03"),
        ];
        segments[0].candidates = vec![chosen("TP675", "2026-09-03T12:15:00", "2026-09-03T10:05:00")];
        segments[1].candidates = vec![chosen("TP830", "2026-09-03T16:00:00", "2026-09-03T13:30:00")];
        let notes = itinerary_notes(&segments);
        assert_eq!(notes.len(), 1, "1h15m between landing and the next departure");
        assert!(notes[0].contains("1h 15m"), "got: {}", notes[0]);

        // Comfortable, so nothing to say.
        segments[1].candidates = vec![chosen("TP830", "2026-09-03T22:00:00", "2026-09-03T19:30:00")];
        assert!(itinerary_notes(&segments).is_empty());
    }

    #[test]
    fn a_turnaround_that_leaves_before_it_lands_is_impossible_not_tight() {
        // Same airport, so these times really are comparable, and the next
        // flight leaves 2.5 hours before the previous one lands. That is a
        // different problem from a tight connection and must not be
        // silently swallowed by a range check that only looks at positive
        // minutes.
        let mut segments = vec![
            segment(1, "AMS", "LIS", "2026-09-03"),
            segment(2, "LIS", "FCO", "2026-09-03"),
        ];
        segments[0].candidates = vec![chosen("TP675", "2026-09-03T14:00:00", "2026-09-03T10:05:00")];
        segments[1].candidates = vec![chosen("TP830", "2026-09-03T16:00:00", "2026-09-03T11:30:00")];
        let notes = itinerary_notes(&segments);
        assert_eq!(notes.len(), 1, "got: {notes:?}");
        assert!(notes[0].contains("cannot be flown"), "got: {}", notes[0]);
        assert!(
            !notes[0].contains("only"),
            "an impossible connection must not read as a merely tight one: {}",
            notes[0]
        );
    }

    #[test]
    fn a_turnaround_is_not_computed_across_a_gap() {
        // Different airports means two clocks in two places, and the
        // codebase's rule is that those are never subtracted. The gap note
        // covers it instead.
        let mut segments = vec![
            segment(1, "AMS", "FCO", "2026-09-03"),
            segment(2, "FLR", "AMS", "2026-09-03"),
        ];
        segments[0].candidates = vec![chosen("KL1", "2026-09-03T12:15:00", "2026-09-03T10:05:00")];
        segments[1].candidates = vec![chosen("KL2", "2026-09-03T16:00:00", "2026-09-03T13:00:00")];
        let notes = itinerary_notes(&segments);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("FCO"), "only the gap is reported: {}", notes[0]);
    }

    #[test]
    fn dates_running_backwards_are_refused_rather_than_sorted() {
        // Sorting them would change the trip the traveller described, and a
        // multi-slice request built from them is meaningless either way.
        let segments = vec![
            segment(1, "AMS", "LIS", "2026-09-07"),
            segment(2, "LIS", "FCO", "2026-09-03"),
        ];
        let problem = dates_run_forwards(&segments).unwrap_err();
        assert!(problem.contains("2026-09-03"), "got: {problem}");

        let ok = vec![
            segment(1, "AMS", "LIS", "2026-09-03"),
            segment(2, "LIS", "FCO", "2026-09-07"),
        ];
        assert!(dates_run_forwards(&ok).is_ok());
        // Two segments on one day is a legitimate same-day connection.
        let same_day = vec![
            segment(1, "AMS", "LIS", "2026-09-03"),
            segment(2, "LIS", "FCO", "2026-09-03"),
        ];
        assert!(dates_run_forwards(&same_day).is_ok());
    }

    fn one_way(id: &str, origin: &str, destination: &str, date: &str, numbers: &[&str]) -> Flight {
        Flight {
            offer_id: id.to_string(),
            source: Source::Duffel,
            price_status: PriceStatus::Bookable,
            self_transfer: false,
            airline: "KLM".to_string(),
            price: 940.0,
            currency: "EUR".to_string(),
            legs: vec![Leg {
                origin: origin.to_string(),
                destination: destination.to_string(),
                departing_at_local: format!("{date}T10:05:00"),
                arriving_at_local: format!("{date}T12:15:00"),
                duration_minutes: Some(130),
                duration: Some("2h 10m".to_string()),
                stops: 0,
                flights: numbers.iter().map(|s| s.to_string()).collect(),
                connections: Vec::new(),
                itinerary: format!("{origin} 10:05 ✈ {destination} 12:15"),
            }],
            total_minutes: Some(130),
            total_duration: Some("2h 10m".to_string()),
            checked_bags: Some(1),
            carry_on_bags: Some(1),
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn two_options_can_sit_on_one_segment_until_a_choice_is_made() {
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(
            99,
            vec![
                one_way("nonstop", "AMS", "NRT", "2026-09-03", &["KL861"]),
                one_way("via-hkg", "AMS", "NRT", "2026-09-03", &["CX270", "CX500"]),
            ],
            Instant::now(),
        );
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let add_opt =
            AddTripOptionTool { store: store.clone(), account_id: 7, shown: shown.clone(), conversation_id: 99 };
        for id in ["nonstop", "via-hkg"] {
            add_opt
                .call(AddOptionArgs {
                    trip: "Japan".into(),
                    position: 1,
                    offer_id: id.into(),
                    decided: Some(false),
                })
                .await
                .unwrap();
        }
        let view = add_opt
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "nonstop".into(),
                decided: Some(false),
            })
            .await
            .unwrap();
        assert_eq!(view.trip.items[0].candidates.len(), 3, "the same flight may be parked twice");
        assert_eq!(view.trip.items[0].candidates[1].flight_numbers, "CX270,CX500");
        assert!(view.trip.items[0].candidates.iter().all(|c| !c.chosen));

        let choose = ChooseTripOptionTool { store: store.clone(), account_id: 7 };
        let view = choose
            .call(ChooseOptionArgs { trip: "Japan".into(), position: 1, candidate: 2 })
            .await
            .unwrap();
        assert!(view.trip.items[0].candidates[1].chosen);
    }

    #[tokio::test]
    async fn a_flight_this_chat_was_not_shown_is_refused_without_touching_the_trip() {
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("real", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        // Another chat's tool, holding the same store.
        let elsewhere =
            AddTripOptionTool { store: store.clone(), account_id: 7, shown: shown.clone(), conversation_id: 12 };
        let err = elsewhere
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "real".into(),
                decided: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("was not shown"), "got: {err}");
        assert!(store.find_trip(7, "Japan").unwrap().unwrap().items[0].candidates.is_empty());
    }

    #[tokio::test]
    async fn a_return_offer_cannot_be_bound_to_a_single_segment() {
        // A segment is one direction. A two-leg offer bound to it would price
        // the return twice and quietly misdescribe the trip.
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        let mut round_trip = one_way("both-ways", "AMS", "NRT", "2026-09-03", &["KL861"]);
        round_trip.legs.push(one_way("x", "NRT", "AMS", "2026-09-10", &["KL862"]).legs.remove(0));
        shown.remember(99, vec![round_trip], Instant::now());

        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let add_opt = AddTripOptionTool { store, account_id: 7, shown, conversation_id: 99 };
        let err = add_opt
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "both-ways".into(),
                decided: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("return"), "got: {err}");
    }

    #[tokio::test]
    async fn an_option_for_a_different_route_is_refused() {
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("wrong", "AMS", "LIS", "2026-09-03", &["TP675"])], Instant::now());
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let add_opt = AddTripOptionTool { store, account_id: 7, shown, conversation_id: 99 };
        let err = add_opt
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "wrong".into(),
                decided: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("AMS→NRT"), "got: {err}");
    }

    #[tokio::test]
    async fn an_option_for_the_right_route_but_the_wrong_date_is_refused() {
        // Finalisation re-searches a segment on its own departure_date and
        // matches the stored flight numbers against that day's results. A
        // date-mismatched bind either reports a flight as no longer sold,
        // or — because airlines reuse flight numbers day to day — silently
        // matches a different flight that happens to share the number.
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("wrong-date", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-05".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let add_opt = AddTripOptionTool { store, account_id: 7, shown, conversation_id: 99 };
        let err = add_opt
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "wrong-date".into(),
                decided: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("2026-09-03"), "got: {err}");
        assert!(err.to_string().contains("2026-09-05"), "got: {err}");
    }

    #[tokio::test]
    async fn a_flight_with_no_stated_departure_time_is_added_with_a_note_not_a_refusal() {
        // Duffel's own parser falls back to an empty string when an offer's
        // leg states no departure time (see `duffel::leg`). That is
        // "nothing to check", not "checked and failed" — refusing it would
        // be wrong. But saying nothing would leave the date silently
        // unverified, which is the exact failure the guard exists to close.
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        let mut flight = one_way("no-time", "AMS", "NRT", "2026-09-03", &["KL861"]);
        flight.legs[0].departing_at_local = String::new();
        shown.remember(99, vec![flight], Instant::now());
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-05".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let add_opt = AddTripOptionTool { store, account_id: 7, shown, conversation_id: 99 };
        let view = add_opt
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "no-time".into(),
                decided: None,
            })
            .await
            .unwrap();
        assert_eq!(
            view.trip.items[0].candidates.len(),
            1,
            "must not be refused for a date check that cannot run"
        );
        assert!(
            view.notes.iter().any(|n| n.contains("date could not be checked")),
            "the gap must be visible rather than silent: {:?}",
            view.notes
        );
    }

    #[tokio::test]
    async fn show_lists_every_trip_when_no_name_is_given() {
        let (store, _d) = setup();
        let add = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        for name in ["Japan via HK", "Japan direct"] {
            add.call(AddSegmentArgs {
                trip: name.into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        }

        let show = ShowTripTool { store: store.clone(), account_id: 7 };
        let all = show.call(ShowTripArgs { trip: None }).await.unwrap();
        assert_eq!(all.trips.len(), 2);

        let one = show.call(ShowTripArgs { trip: Some("japan direct".into()) }).await.unwrap();
        assert_eq!(one.trips.len(), 1);
        assert_eq!(one.trips[0].trip.name, "Japan direct");

        let missing = show.call(ShowTripArgs { trip: Some("Peru".into()) }).await.unwrap_err();
        assert!(missing.to_string().contains("Japan direct"), "unknown names list the real ones: {missing}");
    }

    #[tokio::test]
    async fn every_answer_about_a_trip_carries_whether_it_is_actually_ready() {
        // Reported in production: the bot listed four legs as decided and
        // had none of them, because three bindings had been refused and it
        // narrated its intent instead of the tool's answer. A claim about a
        // trip has to come from the trip, so the state travels with every
        // reply rather than living in the model's memory of one.
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "HKG", "2026-09-15", &["EY78"])], Instant::now());

        let add = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        let view = add
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "HKG".into(),
                departure_date: "2026-09-15".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        let waiting = view.readiness.refusal().expect("a segment with no flight is not ready");
        assert!(waiting.contains("segment 1"), "and it says which: {waiting}");

        let view = AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "a".into(),
                decided: None,
            })
            .await
            .unwrap();
        assert!(
            matches!(view.readiness, Readiness::Ready { .. }),
            "every segment decided, so it is ready: {view:?}",
        );

        // A second segment with nothing on it puts it back to not-ready, so
        // "the trip is done" cannot survive adding a leg to it.
        let view = add
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "HKG".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-19".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        let waiting = view.readiness.refusal().expect("the new leg has no flight");
        assert!(waiting.contains("segment 2"), "got: {waiting}");
    }

    #[tokio::test]
    async fn the_model_is_told_a_bought_trip_is_bought_rather_than_shown_nothing() {
        // The page and the printed plan got three states; this view is what
        // the specialist reads, and it had two. An absent reason is what
        // the guidance defines as "the trip is complete, go and price it",
        // so a fully ticketed trip was byte-identical here to one waiting
        // to be shopped — the original failure, still reachable through
        // chat while the browser was fixed.
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "HKG", "2026-09-15", &["EY78"])], Instant::now());
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "HKG".into(),
                departure_date: "2026-09-15".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs { trip: "Japan".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap();
        let trip = store.find_trip(7, "Japan").unwrap().unwrap();
        store
            .book_item(trip.items[0].id, Some("EY7788"), Some(612.40), Some("EUR"), None)
            .unwrap();

        let view = ShowTripTool { store, account_id: 7 }
            .call(ShowTripArgs { trip: Some("Japan".into()) })
            .await
            .unwrap();
        let view = &view.trips[0];
        assert_eq!(view.readiness, Readiness::Booked);
        // It has to survive serialization: what reaches the model is the
        // JSON, and a state that does not appear there is a state it
        // cannot act on.
        assert_eq!(
            serde_json::to_value(view).unwrap()["readiness"],
            serde_json::json!({"state": "booked"}),
        );
    }

    #[test]
    fn a_trip_whose_dates_run_backwards_is_reported_as_not_ready() {
        // not_ready must be everything finalise_trip would refuse on, or a
        // trip can read as ready and then be turned away.
        //
        // Built by hand rather than through the store: every store write
        // ends in a reorder by date, so no sequence of tool calls can
        // produce a backwards trip any more. The check stays as a defence
        // over a slice somebody assembled themselves, and this is the
        // shortest way to hand it that work.
        let items = vec![
            segment(1, "AMS", "HKG", "2026-09-19"),
            segment(2, "HKG", "NRT", "2026-09-15"),
        ];
        let waiting = dates_run_forwards(&items).expect_err("backwards dates are not ready");
        assert!(waiting.contains("2026-09-15"), "got: {waiting}");
    }

    #[tokio::test]
    async fn a_date_change_edits_the_segment_instead_of_rebuilding_the_trip() {
        // What production did instead: with no way to change a date, the
        // model deleted the trip and built it again from scratch. Every
        // option on every other segment went with it.
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "HND", "AMS", "2026-09-27", &["CZ324"])], Instant::now());
        let add = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        for (o, d, date) in [("AMS", "HKG", "2026-09-15"), ("HND", "AMS", "2026-09-27")] {
            add.call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: o.into(),
                destination: d.into(),
                departure_date: date.into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        }
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 2,
                offer_id: "a".into(),
                decided: None,
            })
            .await
            .unwrap();

        let update = UpdateTripSegmentTool { store: store.clone(), account_id: 7 };
        let view = update
            .call(UpdateSegmentArgs {
                trip: "Japan".into(),
                position: 2,
                origin: None,
                destination: None,
                departure_date: Some("2026-09-26".into()),
            })
            .await
            .unwrap();

        assert_eq!(view.trip.items.len(), 2, "the trip is edited, not rebuilt");
        assert_eq!(view.trip.items[0].date, "2026-09-15", "leg 1 is untouched");
        assert_eq!(view.trip.items[1].date, "2026-09-26");
        assert!(view.trip.items[1].candidates.is_empty());
        assert!(
            view.notes.iter().any(|n| n.contains("dropped")),
            "a shortlist must not empty silently: {:?}",
            view.notes
        );
    }

    #[tokio::test]
    async fn an_edit_says_what_it_did_so_a_stale_snapshot_cannot_read_as_failure() {
        // Reported in production: asked to shift two legs by a day, the bot
        // announced "the second update didn't take effect". Two edits in one
        // turn hand back two trip snapshots, and the earlier call's snapshot
        // legitimately predates the later call's write — read it and the
        // later edit looks lost. A call reporting its own change is never
        // stale about that change.
        let (store, _d) = setup();
        let add = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        for (o, d, date) in [("OKA", "HND", "2026-09-21"), ("HND", "AMS", "2026-09-25")] {
            add.call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: o.into(),
                destination: d.into(),
                departure_date: date.into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        }
        let update = UpdateTripSegmentTool { store, account_id: 7 };

        let first = update
            .call(UpdateSegmentArgs {
                trip: "Japan".into(),
                position: 1,
                origin: None,
                destination: None,
                departure_date: Some("2026-09-22".into()),
            })
            .await
            .unwrap();
        let said = first.changed.expect("an edit must say what it changed");
        assert!(said.contains("segment 1") && said.contains("2026-09-22"), "got: {said}");

        let second = update
            .call(UpdateSegmentArgs {
                trip: "Japan".into(),
                position: 2,
                origin: None,
                destination: None,
                departure_date: Some("2026-09-26".into()),
            })
            .await
            .unwrap();
        let said = second.changed.expect("and so must the second");
        assert!(said.contains("segment 2") && said.contains("2026-09-26"), "got: {said}");

        // Asking for what is already true is not a failure, and must not
        // read as one either.
        let again = update
            .call(UpdateSegmentArgs {
                trip: "Japan".into(),
                position: 2,
                origin: None,
                destination: None,
                departure_date: Some("2026-09-26".into()),
            })
            .await
            .unwrap();
        let said = again.changed.expect("a no-op still reports");
        assert!(said.contains("already"), "a no-op is not a failure: {said}");
    }

    #[tokio::test]
    async fn what_scout_adds_is_credited_to_the_chat_it_was_asked_in() {
        let (store, _d) = setup();
        let view = AddTripItemTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddItemArgs {
                trip: "Hong Kong".into(), kind: "activity".into(), title: "Lunch".into(),
                place: None, date: "2026-09-24".into(), time: None,
                end_date: None, notes: None, adults: None, cabin_class: None,
            })
            .await
            .unwrap();
        let added = view.trip.items[0].added.as_ref().expect("an author");
        assert_eq!((added.account_id, added.via.as_str()), (7, "scout"));
    }

    #[tokio::test]
    async fn an_item_already_on_a_trip_can_be_corrected_without_being_rebuilt() {
        // Asked to put a maps link on a lunch already on the trip, Scout
        // could only offer a second activity on the same day: nothing
        // could change an item once it existed. `note_trip_item` answered
        // the note; this answers the rest — a wrong time, a corrected
        // place, a title that reads badly.
        let (store, _d) = setup();
        let add = AddTripItemTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add.call(AddItemArgs {
            trip: "Hong Kong".into(), kind: "activity".into(), title: "Lunch".into(),
            place: None, date: "2026-09-24".into(), time: Some("12:00".into()),
            end_date: None, notes: None, adults: None, cabin_class: None,
        })
        .await
        .unwrap();
        let edit = UpdateTripItemTool { store: store.clone(), account_id: 7 };

        let view = edit
            .call(UpdateItemArgs {
                trip: "Hong Kong".into(), position: 1,
                title: Some("Lunch with Stanley".into()),
                place: Some("Queen's Cafe, North Point".into()),
                time: Some("14:30".into()),
                date: None, end_date: None, booked: None, confirmation_code: None,
            })
            .await
            .unwrap();
        let said = view.changed.expect("an edit says what it did");
        assert!(said.contains("Lunch with Stanley"), "got: {said}");
        assert_eq!(view.trip.items[0].title, "Lunch with Stanley");
        assert_eq!(view.trip.items[0].place.as_deref(), Some("Queen's Cafe, North Point"));

        // Asking for what is already true is not a failure, and must not
        // read as one — the same answer the segment edit gives.
        let again = edit
            .call(UpdateItemArgs {
                trip: "Hong Kong".into(), position: 1, title: Some("Lunch with Stanley".into()),
                place: None, date: None, time: None, end_date: None, booked: None, confirmation_code: None,
            })
            .await
            .unwrap();
        assert!(again.changed.as_deref().expect("a no-op still reports").contains("already"), "{:?}", again.changed);

        // Nothing named is a question, not an edit.
        assert!(edit
            .call(UpdateItemArgs { trip: "Hong Kong".into(), position: 1, title: None, place: None, date: None, time: None, end_date: None , booked: None, confirmation_code: None})
            .await
            .is_err());

        // A blank clears; a blank title does not, because the item is
        // drawn by it.
        assert!(edit
            .call(UpdateItemArgs { trip: "Hong Kong".into(), position: 1, title: Some("  ".into()), place: None, date: None, time: None, end_date: None , booked: None, confirmation_code: None})
            .await
            .is_err());
        let cleared = edit
            .call(UpdateItemArgs { trip: "Hong Kong".into(), position: 1, title: None, place: Some("".into()), date: None, time: None, end_date: None , booked: None, confirmation_code: None})
            .await
            .unwrap();
        assert_eq!(cleared.trip.items[0].place, None);

        // The same validation the add path does, and before anything is
        // written: a date that is not a date, and an end before its start.
        assert!(edit
            .call(UpdateItemArgs { trip: "Hong Kong".into(), position: 1, title: None, place: None, date: Some("the 24th".into()), time: None, end_date: None , booked: None, confirmation_code: None})
            .await
            .is_err());
        assert!(edit
            .call(UpdateItemArgs { trip: "Hong Kong".into(), position: 1, title: None, place: None, date: Some("2026-09-24".into()), time: None, end_date: Some("2026-09-20".into()) , booked: None, confirmation_code: None})
            .await
            .is_err());

        // Held is the traveller's word, not a system's. This is the gap
        // the owner hit: a lunch arranged over WhatsApp could never be
        // marked, because the only path to `booked` was forwarding a
        // confirmation email, and the desk — truthfully, about its own
        // tools — kept saying it could not do it.
        let held = edit
            .call(UpdateItemArgs {
                trip: "Hong Kong".into(), position: 1, title: None, place: None, date: None,
                time: None, end_date: None, booked: Some(true), confirmation_code: None,
            })
            .await
            .unwrap();
        assert!(held.trip.items[0].booked);
        assert!(held.changed.as_deref().expect("it says what it did").contains("held"), "{:?}", held.changed);
        // A code is optional — most restaurants give none — and saying so
        // is not what makes a thing held.
        assert_eq!(held.trip.items[0].confirmation_code, None);

        // And it comes off again, because plans fall through.
        let off = edit
            .call(UpdateItemArgs {
                trip: "Hong Kong".into(), position: 1, title: None, place: None, date: None,
                time: None, end_date: None, booked: Some(false), confirmation_code: None,
            })
            .await
            .unwrap();
        assert!(!off.trip.items[0].booked);

        // And a flight is sent to the tool that knows how to move one.
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Hong Kong".into(), origin: "AMS".into(), destination: "HKG".into(),
                departure_date: "2026-09-21".into(), adults: None, cabin_class: None,
            })
            .await
            .unwrap();
        let err = edit
            .call(UpdateItemArgs { trip: "Hong Kong".into(), position: 1, title: Some("Nope".into()), place: None, date: None, time: None, end_date: None , booked: None, confirmation_code: None})
            .await
            .unwrap_err();
        assert!(err.0.contains("update_trip_segment"), "the model is sent somewhere: {}", err.0);
    }

    #[tokio::test]
    async fn an_edit_naming_nothing_to_change_is_refused() {
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "HKG".into(),
                departure_date: "2026-09-15".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        let err = UpdateTripSegmentTool { store, account_id: 7 }
            .call(UpdateSegmentArgs {
                trip: "Japan".into(),
                position: 1,
                origin: None,
                destination: None,
                departure_date: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("say what to change"), "got: {err}");
    }

    #[tokio::test]
    async fn dropping_takes_an_option_or_the_whole_segment() {
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        let add = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add.call(AddSegmentArgs {
            trip: "Japan".into(),
            origin: "AMS".into(),
            destination: "NRT".into(),
            departure_date: "2026-09-03".into(),
            adults: None,
            cabin_class: None,
        })
        .await
        .unwrap();
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "a".into(),
                decided: None,
            })
            .await
            .unwrap();

        let drop = DropTripSegmentTool { store: store.clone(), account_id: 7 };
        let view = drop
            .call(DropSegmentArgs { trip: "Japan".into(), position: 1, candidate: Some(1) })
            .await
            .unwrap();
        assert_eq!(view.trip.items.len(), 1, "the segment survives losing its option");
        assert!(view.trip.items[0].candidates.is_empty());

        let view = drop
            .call(DropSegmentArgs { trip: "Japan".into(), position: 1, candidate: None })
            .await
            .unwrap();
        assert!(view.trip.items.is_empty());
    }

    #[tokio::test]
    async fn deleting_a_trip_reports_when_there_was_nothing_to_delete() {
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Setpember".into(),
                origin: "AMS".into(),
                destination: "LIS".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        let delete = DeleteTripTool { store: store.clone(), account_id: 7 };
        assert!(delete.call(DeleteTripArgs { trip: "Setpember".into() }).await.unwrap().deleted);
        assert!(!delete.call(DeleteTripArgs { trip: "Setpember".into() }).await.unwrap().deleted);
    }

    #[tokio::test]
    async fn show_trip_tells_scout_who_the_trip_is_shared_with_and_which_one_is_asking() {
        let (store, _d) = setup();
        let (owner, editor) = (store.account_for_telegram(1).unwrap(), store.account_for_telegram(2).unwrap());
        let trip = store.upsert_trip(owner, "Lisbon", None, None, None).unwrap();
        store
            .conn_for_tests()
            .execute(
                "INSERT INTO trip_people (trip_id, account_id, name) VALUES (?, ?, 'Masha')",
                duckdb::params![trip.id, editor],
            )
            .unwrap();
        store.conn_for_tests().execute("UPDATE trips SET owner_name = 'Sasha'", []).unwrap();
        let out = ShowTripTool { store: store.clone(), account_id: editor }
            .call(ShowTripArgs { trip: Some("Lisbon".into()) })
            .await
            .unwrap();
        assert_eq!(out.trips[0].shared.as_deref(), Some("Shared: Sasha (owner), Masha. You are an editor."));
        let solo = store.upsert_trip(owner, "Porto", None, None, None).unwrap();
        let out = ShowTripTool { store, account_id: owner }.call(ShowTripArgs { trip: Some(solo.name) }).await.unwrap();
        assert_eq!(out.trips[0].shared, None);
    }

    #[tokio::test]
    async fn an_editor_asking_scout_to_delete_a_shared_trip_is_told_who_can() {
        let (store, _d) = setup();
        let (owner, editor) = (store.account_for_telegram(1).unwrap(), store.account_for_telegram(2).unwrap());
        let trip = store.upsert_trip(owner, "Lisbon", None, None, None).unwrap();
        store
            .conn_for_tests()
            .execute(
                "INSERT INTO trip_people (trip_id, account_id, name) VALUES (?, ?, 'Masha')",
                duckdb::params![trip.id, editor],
            )
            .unwrap();
        store.conn_for_tests().execute("UPDATE trips SET owner_name = 'Sasha'", []).unwrap();
        let out = DeleteTripTool { store: store.clone(), account_id: editor }
            .call(DeleteTripArgs { trip: "Lisbon".into() })
            .await
            .unwrap();
        assert!(!out.deleted);
        assert!(out.notes[0].contains("only Sasha can delete it"), "{:?}", out.notes);
        assert!(store.find_trip(owner, "Lisbon").unwrap().is_some());
    }

    // The four tests below are the ones that would have caught the spec
    // clause that shipped unimplemented: every tool that refuses an
    // unknown trip name must say which ones actually exist, not just that
    // the given one doesn't. Only `show_trip`'s missing-name path had a
    // test before this; the other three bailed with a bare "no trip
    // called X" and nothing checked for the list.

    #[tokio::test]
    async fn drop_trip_segment_on_an_unknown_name_lists_the_real_ones() {
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let drop = DropTripSegmentTool { store, account_id: 7 };
        let err = drop
            .call(DropSegmentArgs { trip: "Japen".into(), position: 1, candidate: None })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Japan"), "unknown names list the real ones: {err}");
    }

    #[tokio::test]
    async fn choose_trip_option_on_an_unknown_name_lists_the_real_ones() {
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let choose = ChooseTripOptionTool { store, account_id: 7 };
        let err = choose
            .call(ChooseOptionArgs { trip: "Japen".into(), position: 1, candidate: 1 })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Japan"), "unknown names list the real ones: {err}");
    }

    #[tokio::test]
    async fn add_trip_option_on_an_unknown_name_lists_the_real_ones() {
        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        // The offer must be a real, shown one so the two guards ahead of
        // the trip lookup both pass and it is that lookup being tested.
        let add_opt = AddTripOptionTool { store, account_id: 7, shown, conversation_id: 99 };
        let err = add_opt
            .call(AddOptionArgs { trip: "Japen".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Japan"), "unknown names list the real ones: {err}");
    }

    fn parked(numbers: &str, price: f64) -> TripCandidate {
        TripCandidate {
            candidate: 1,
            chosen: true,
            airline: "KLM".to_string(),
            flight_numbers: numbers.to_string(),
            itinerary: "somewhere".to_string(),
            departing_at_local: None,
            arriving_at_local: None,
            duration_minutes: None,
            quoted_price: Some(price),
            quoted_currency: Some("EUR".to_string()),
            source: Some("duffel".to_string()),
        }
    }

    #[test]
    fn a_parked_option_is_recognised_by_its_flight_numbers() {
        let offers = vec![
            one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"]),
            one_way("b", "AMS", "NRT", "2026-09-03", &["CX270", "CX500"]),
        ];
        let found = match_candidate(&parked("CX270,CX500", 780.0), &offers).unwrap();
        assert_eq!(found.offer_id, "b");

        // Order matters: the same two numbers flown the other way round is a
        // different itinerary.
        assert!(match_candidate(&parked("CX500,CX270", 780.0), &offers).is_none());
        assert!(match_candidate(&parked("KL999", 780.0), &offers).is_none());
    }

    #[test]
    fn a_return_offer_is_never_mistaken_for_a_single_leg_connection() {
        // add_trip_option refuses to bind a return offer to a segment, so a
        // stored candidate can only ever have come from a single leg.
        // Flattening every leg before joining — the old behaviour — makes a
        // two-leg return with one flight number each join to the same
        // string as a genuine one-leg, two-flight connection.
        let mut round_trip = one_way("both-ways", "AMS", "NRT", "2026-09-03", &["KL861"]);
        round_trip.legs.push(one_way("x", "NRT", "AMS", "2026-09-10", &["KL862"]).legs.remove(0));
        let offers = vec![round_trip];
        assert!(match_candidate(&parked("KL861,KL862", 780.0), &offers).is_none());
    }

    #[test]
    fn a_price_that_moved_is_reported_with_its_sign() {
        // The number the traveller opens this output for.
        assert_eq!(price_move(Some(118.0), Some("EUR"), Some(131.0), Some("EUR")), Some(13.0));
        assert_eq!(price_move(Some(131.0), Some("EUR"), Some(118.0), Some("EUR")), Some(-13.0));
        assert_eq!(price_move(None, Some("EUR"), Some(131.0), Some("EUR")), None);
        assert_eq!(price_move(Some(118.0), Some("EUR"), None, Some("EUR")), None);
        // Rounded to the cent: a float subtraction otherwise reports
        // 12.999999999999986.
        assert_eq!(price_move(Some(118.01), Some("EUR"), Some(131.0), Some("EUR")), Some(12.99));
    }

    #[test]
    fn a_price_move_across_currencies_is_never_subtracted() {
        // Parked in EUR, re-priced in USD because — after the Ignav market
        // fix — a segment can genuinely come back in a different currency
        // than it was quoted in. Subtracting the two raw numbers would
        // print a real-looking movement that is not a price change at all,
        // just two different units. An unknown movement must read as
        // unknown, never as no movement and never as a wrong one.
        assert_eq!(price_move(Some(118.0), Some("EUR"), Some(131.0), Some("USD")), None);
        // Missing a currency on either side is the same problem: nothing
        // established that the two numbers are comparable.
        assert_eq!(price_move(Some(118.0), None, Some(131.0), Some("EUR")), None);
        assert_eq!(price_move(Some(118.0), Some("EUR"), Some(131.0), None), None);
    }

    // The currency a segment's total is labelled with must come from the
    // same place as the number itself: `price_now`, today's search result.
    // `quoted_currency` is only what this cost when it was parked, and the
    // whole point of finalisation is that figure is stale, so this helper
    // keeps the two independent — a caller that wants them to agree passes
    // the same string twice; a caller testing the laundering bug does not.
    fn priced_now(quoted_currency: &str, price_now: Option<f64>, price_now_currency: Option<&str>) -> PricedSegment {
        PricedSegment {
            position: 1,
            route: "AMS→LIS".to_string(),
            departure_date: "2026-09-03".to_string(),
            chosen: PricedOption {
                airline: "TAP".to_string(),
                flight_numbers: "TP675".to_string(),
                itinerary: "AMS 10:05 ✈ LIS 12:15".to_string(),
                quoted_price: Some(118.0),
                quoted_currency: Some(quoted_currency.to_string()),
                price_now,
                price_now_currency: price_now_currency.map(str::to_string),
                moved: None,
                still_offered: price_now.is_some(),
            },
            also_considered: Vec::new(),
            booking: Vec::new(),
        }
    }

    /// A segment priced now in the same currency it was parked in — the
    /// ordinary case, and what most tests here want.
    fn priced(price: Option<f64>, currency: &str) -> PricedSegment {
        priced_now(currency, price, price.map(|_| currency))
    }

    #[test]
    fn the_cheapest_one_ticket_price_is_never_the_global_minimum_across_a_currency_mix() {
        let mostly_eur = vec![
            Flight { price: 500.0, currency: "EUR".to_string(), ..one_way("a", "AMS", "NRT", "2026-09-03", &["KL1"]) },
            Flight { price: 480.0, currency: "EUR".to_string(), ..one_way("b", "AMS", "NRT", "2026-09-03", &["KL2"]) },
            // Numerically the smallest figure in the set, but in a currency
            // nothing else here is — and not what the separate total was
            // summed in. Taking this because the number is smaller would be
            // the exact class of error separate_total was fixed against.
            Flight { price: 300.0, currency: "USD".to_string(), ..one_way("c", "AMS", "NRT", "2026-09-03", &["KL3"]) },
        ];
        assert_eq!(
            cheapest_one_ticket(&mostly_eur, Some("EUR")),
            Some((480.0, "EUR".to_string())),
            "the EUR group is preferred over a nominally cheaper USD offer, because EUR is \
             what the separate total could actually be subtracted from"
        );

        // No preferred currency to match — the separate total could not be
        // computed at all, say — so this falls back to whichever currency
        // most of the offers share, never a blind global minimum.
        assert_eq!(
            cheapest_one_ticket(&mostly_eur, None),
            Some((480.0, "EUR".to_string())),
            "falls back to the dominant currency, not the smallest number regardless of unit"
        );

        assert_eq!(cheapest_one_ticket(&[], Some("EUR")), None, "nothing offered, nothing to report");
    }

    #[test]
    fn a_total_is_only_produced_when_every_segment_agrees_on_a_currency() {
        let same = vec![priced(Some(131.0), "EUR"), priced(Some(200.0), "EUR")];
        assert_eq!(separate_total(&same), Ok((331.0, "EUR".to_string())));

        // Inventing a rate here would be the same class of error as doing
        // arithmetic on two local departure times.
        let mixed = vec![priced(Some(131.0), "EUR"), priced(Some(200.0), "USD")];
        let problem = separate_total(&mixed).unwrap_err();
        assert!(problem.contains("EUR"), "got: {problem}");
        assert!(problem.contains("USD"), "got: {problem}");

        // A segment nobody can price now has no total either.
        let gone = vec![priced(Some(131.0), "EUR"), priced(None, "EUR")];
        assert!(separate_total(&gone).is_err());
    }

    #[test]
    fn a_price_with_no_stated_current_currency_refuses_rather_than_being_summed_under_the_parked_one() {
        // The bug this guards: both were parked in EUR, so the old check —
        // which looked at quoted_currency — saw agreement and summed anyway,
        // labelling the total EUR even though this segment's live price
        // carries no currency of its own. Nothing in "600.00 EUR" would say
        // that half of it was never actually priced in EUR.
        let unlabelled = priced_now("EUR", Some(500.0), None);
        let segments = vec![priced(Some(100.0), "EUR"), unlabelled];
        assert!(separate_total(&segments).is_err(), "a price with no currency must not be summed");
    }

    #[test]
    fn segments_whose_current_currencies_disagree_refuse_even_when_the_parked_ones_matched() {
        // Both were parked in EUR, but the market has moved and one is now
        // only sold in USD. A total has to be labelled with what was
        // actually summed, not with a currency from before either price on
        // it went live.
        let now_usd = priced_now("EUR", Some(200.0), Some("USD"));
        let segments = vec![priced(Some(100.0), "EUR"), now_usd];
        let problem = separate_total(&segments).unwrap_err();
        assert!(problem.contains("EUR"), "got: {problem}");
        assert!(problem.contains("USD"), "got: {problem}");
    }

    #[test]
    fn a_separate_total_never_travels_without_what_it_costs_the_traveller() {
        // Four links is four tickets: bags collected and re-checked at every
        // join, and nobody obliged to rebook you when a leg is late.
        let notes = comparison_notes(3, Some((770.0, "EUR")), Some((812.0, "EUR")));
        let joined = notes.join(" ");
        assert!(joined.contains("3 separate"), "got: {joined}");
        assert!(joined.to_lowercase().contains("late"), "got: {joined}");

        // And an absent comparison says why, rather than letting the separate
        // total look like a verdict.
        let notes = comparison_notes(3, Some((770.0, "EUR")), None);
        let joined = notes.join(" ");
        assert!(joined.contains("could not"), "got: {joined}");
    }

    #[test]
    fn a_single_segment_trip_is_never_told_it_carries_connection_risk() {
        // A one-segment trip has no join at all, so "bags collected and
        // checked in again at every join" describes a risk that cannot
        // exist here. Asserting it anyway is the same failure as missing a
        // real one, pointed the other way, and it costs the rest of the
        // output's credibility.
        let notes = comparison_notes(1, Some((118.0, "EUR")), Some((131.0, "EUR")));
        let joined = notes.join(" ");
        assert!(
            !joined.contains("separate tickets") && !joined.contains("every join"),
            "a single segment has no connection to warn about: {joined}"
        );
        // The comparison itself is unaffected — only the connection-risk
        // warning is segment-count-gated.
        assert!(joined.contains("more") || joined.contains("cheaper"), "got: {joined}");

        // Two segments is a real join, so the warning still has to appear.
        let notes = comparison_notes(2, Some((118.0, "EUR")), Some((131.0, "EUR")));
        let joined = notes.join(" ");
        assert!(joined.contains("2 separate"), "a real join is still warned about: {joined}");
    }

    #[test]
    fn a_single_segment_trip_is_not_told_a_comparison_it_never_needed_is_missing() {
        // Reachable now that booked legs are left out of the shopping: a
        // trip with one leg still to buy skips the multi-city search,
        // because a single ticket for one leg is that same ticket. The
        // reply then said "the single-ticket comparison could not be made"
        // — a failure announced where nothing was attempted and nothing
        // was owed. Same reasoning that already gates the sentence above.
        let notes = comparison_notes(1, Some((640.0, "EUR")), None);
        assert!(notes.is_empty(), "nothing is missing from a one-leg trip: {notes:?}");

        // With two legs there really is a comparison to make, and its
        // absence really is a missing answer.
        let notes = comparison_notes(2, Some((640.0, "EUR")), None).join(" ");
        assert!(notes.contains("could not be made"), "got: {notes}");
    }

    #[test]
    fn every_combination_of_the_two_totals_reads_unambiguously() {
        // Both present, same currency: a stated comparison.
        let both = comparison_notes(2, Some((100.0, "EUR")), Some((142.0, "EUR"))).join(" ");
        assert!(both.contains("more") || both.contains("cheaper"), "got: {both}");

        // Separate present, one-ticket missing: says the comparison could
        // not be made — the case the original tests already covered.
        let only_separate = comparison_notes(2, Some((100.0, "EUR")), None).join(" ");
        assert!(only_separate.contains("could not"), "got: {only_separate}");
        assert!(
            !only_separate.contains("more") && !only_separate.contains("cheaper"),
            "a missing comparison must not read as a verdict: {only_separate}"
        );

        // One-ticket present, separate missing: the case this function used
        // to say nothing about at all, letting a real one-ticket price sit
        // there with no explanation for why there was nothing to compare it
        // against.
        let only_one_ticket = comparison_notes(2, None, Some((142.0, "EUR"))).join(" ");
        assert!(only_one_ticket.contains("could not"), "got: {only_one_ticket}");
        assert!(
            !only_one_ticket.contains("more") && !only_one_ticket.contains("cheaper"),
            "a missing comparison must not read as a verdict either way: {only_one_ticket}"
        );

        // Neither present: nothing to compare, so nothing to say here — the
        // reasons each total is missing are reported by their own callers.
        let neither = comparison_notes(2, None, None);
        assert!(neither.is_empty(), "got: {neither:?}");
    }

    #[test]
    fn two_totals_in_different_currencies_are_never_subtracted() {
        // Doing this arithmetic across currencies is the same class of
        // error as subtracting two local departure times: the numbers look
        // comparable and are not. Both figures are still given, each with
        // its own label — this is a missing comparison, not a verdict for
        // either approach.
        let notes = comparison_notes(2, Some((770.0, "EUR")), Some((900.0, "USD"))).join(" ");
        assert!(
            !notes.contains("more") && !notes.contains("cheaper"),
            "a currency mismatch must never read as a stated difference: {notes}"
        );
        assert!(notes.contains("770.00 EUR"), "the separate total is still given: {notes}");
        assert!(notes.contains("900.00 USD"), "the single-ticket price is still given: {notes}");
    }

    #[test]
    fn a_trip_that_cannot_be_priced_is_refused_before_anything_is_bought() {
        let empty = vec![segment(1, "AMS", "NRT", "2026-09-03")];
        let Pricing::NotReady(problem) = ready_to_price(&empty) else {
            panic!("a segment with no flight cannot be priced");
        };
        assert!(problem.contains("segment 1"), "got: {problem}");
        assert!(problem.contains("no flight"), "got: {problem}");

        // Two options and no decision is a question, so the refusal asks it.
        let mut undecided = empty.clone();
        undecided[0].candidates = vec![
            TripCandidate { candidate: 1, chosen: false, ..parked("KL861", 940.0) },
            TripCandidate { candidate: 2, chosen: false, ..parked("CX270,CX500", 780.0) },
        ];
        let Pricing::NotReady(problem) = ready_to_price(&undecided) else {
            panic!("two options and no decision cannot be priced");
        };
        assert!(problem.contains("KL861"), "the options are listed: {problem}");
        assert!(problem.contains("CX270,CX500"), "got: {problem}");

        // One option and no decision is the pick by elimination. Demanding a
        // choice nobody has is ceremony.
        let mut lone = empty.clone();
        lone[0].candidates = vec![TripCandidate { candidate: 1, chosen: false, ..parked("KL861", 940.0) }];
        assert!(matches!(ready_to_price(&lone), Pricing::Ready(_)));

        let mut decided = undecided.clone();
        decided[0].candidates[1].chosen = true;
        let Pricing::Ready(chosen) = ready_to_price(&decided) else {
            panic!("a decided segment is ready to price");
        };
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].1.flight_numbers, "CX270,CX500");
    }

    #[test]
    fn a_trip_with_no_segments_is_refused() {
        assert!(matches!(ready_to_price(&[]), Pricing::NotReady(_)));
    }

    #[tokio::test]
    async fn deleting_an_unknown_trip_lists_the_real_ones_in_notes() {
        // Not an error - deleting something already gone is the state the
        // caller wanted - but a mistyped name still needs somewhere to go.
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let delete = DeleteTripTool { store, account_id: 7 };
        let result = delete.call(DeleteTripArgs { trip: "Japen".into() }).await.unwrap();
        assert!(!result.deleted);
        assert!(
            result.notes.iter().any(|n| n.contains("Japan")),
            "unknown names list the real ones: {:?}",
            result.notes
        );
    }

    #[tokio::test]
    async fn keeping_a_trip_makes_it_the_travellers_and_saying_it_twice_is_fine() {
        // "Keep this" twice is a traveller repeating themselves, not an
        // error worth a sentence.
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "September".into(),
                origin: "AMS".into(),
                destination: "LIS".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let keep = KeepTripTool { store: store.clone(), account_id: 7 };
        let view = keep.call(KeepTripArgs { trip: "September".into() }).await.unwrap();
        assert!(view.trip.kept, "the trip the traveller asked to keep must be kept");

        // Differently cased: trips are addressed by a lowercased name_key,
        // so this also proves the case-insensitive path.
        let view = keep.call(KeepTripArgs { trip: "SEPTEMBER".into() }).await.unwrap();
        assert!(view.trip.kept, "keeping an already-kept trip is still Ok, not an error");
    }

    #[tokio::test]
    async fn keeping_a_trip_that_is_not_there_names_the_ones_that_are() {
        // A mistyped name is indistinguishable from one never created, so
        // both get the real names to correct against — the same treatment
        // `delete_trip` gives.
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let keep = KeepTripTool { store, account_id: 7 };
        let err = keep.call(KeepTripArgs { trip: "Japen".into() }).await.unwrap_err();
        assert!(err.to_string().contains("Japan"), "got: {err}");
    }

    // finalise_trip: a re-pricing pass, never a checkout. Every segment is
    // searched again for today's price, and the same offer_request response
    // stands in for both providers here since the tool is only asked to
    // search Duffel in these tests (ignav: None).

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A Duffel offer-request response with one offer on the given flight
    /// numbers, for the given total.
    fn duffel_offer(total: &str, numbers: &[&str]) -> serde_json::Value {
        let segments: Vec<serde_json::Value> = numbers
            .iter()
            .map(|n| {
                serde_json::json!({
                    "marketing_carrier_flight_number": n.trim_start_matches(char::is_alphabetic),
                    "marketing_carrier": {"iata_code": &n[..2], "name": "KLM"},
                    "origin": {"iata_code": "AMS"},
                    "destination": {"iata_code": "NRT"},
                    "departing_at": "2026-09-03T10:05:00",
                    "arriving_at": "2026-09-03T12:15:00",
                    "duration": "PT2H10M"
                })
            })
            .collect();
        serde_json::json!({"data": {"offers": [{
            "id": "off_fresh",
            "total_amount": total,
            "total_currency": "EUR",
            "owner": {"name": "KLM"},
            "slices": [{
                "origin": {"iata_code": "AMS"},
                "destination": {"iata_code": "NRT"},
                "duration": "PT2H10M",
                "segments": segments
            }]
        }]}})
    }

    #[tokio::test]
    async fn finalising_prices_every_segment_and_says_what_moved() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(duffel_offer("980.00", &["KL861"])))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "a".into(),
                decided: None,
            })
            .await
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let tool = FinaliseTripTool {
            store: store.clone(),
            nuitee: None,
            account_id: 7,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        };
        let out = tool.call(FinaliseArgs { trip: "Japan".into() }).await.unwrap();

        assert_eq!(out.segments.len(), 1);
        let chosen = &out.segments[0].chosen;
        assert_eq!(chosen.quoted_price, Some(940.0), "what it cost when parked");
        assert_eq!(chosen.price_now, Some(980.0));
        assert_eq!(chosen.price_now_currency.as_deref(), Some("EUR"), "the currency the fresh price is actually in");
        assert_eq!(chosen.moved, Some(40.0));
        assert!(chosen.still_offered);
        // One segment, so no single-ticket comparison was attempted: a
        // single ticket for one leg is that leg's ticket. This used to
        // report the comparison as one that "could not be made", which is
        // a failure announced where nothing was tried and nothing is
        // owed — the same thing the connection-risk warning beside it is
        // already gated against claiming on a one-leg trip.
        assert!(out.one_ticket_total.is_none());
        assert!(
            !out.notes.iter().any(|n| n.contains("could not")),
            "notes: {:?}",
            out.notes,
        );

        // Priced means priced: the trip records it, and the parked price is
        // left exactly as it was.
        let trip = store.find_trip(7, "Japan").unwrap().unwrap();
        assert_eq!(trip.status, "finalised");
        assert_eq!(
            trip.items[0].candidates[0].quoted_price,
            Some(940.0),
            "quoted_price is never overwritten by a re-price"
        );
    }

    #[tokio::test]
    async fn a_trip_with_every_flight_bought_is_totalled_rather_than_searched() {
        // `expect(0)`, verified when the server drops: a route the traveller
        // has already bought must cost nothing to re-price, and going to
        // Duffel for it is both a fee and an answer nobody can act on.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(duffel_offer("640.00", &["KL861"])))
            .expect(0)
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs { trip: "Japan".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap();
        // What a forwarded confirmation leaves behind: the leg is bought,
        // at the price the mail stated.
        let trip = store.find_trip(7, "Japan").unwrap().unwrap();
        store
            .book_item(trip.items[0].id, Some("KL7788"), Some(612.40), Some("EUR"), None)
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store: store.clone(),
            nuitee: None,
            account_id: 7,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Japan".into() })
        .await
        .unwrap();

        assert!(out.segments.is_empty(), "nothing was shopped: {:?}", out.segments);
        assert_eq!(
            out.fixed_costs,
            vec![FixedCost { position: 1, title: "AMS→NRT on 2026-09-03".into(), price: 612.40, currency: "EUR".into() }],
            "what the trip cost is what the traveller paid",
        );
        // The whole note set, not a substring of it. Nothing here failed,
        // so nothing here may read as a failure — and the note that would
        // have appeared is `separate_total`'s "no segment states a
        // currency", which says neither "no total" nor "could not" and so
        // slipped past every looser assertion.
        assert_eq!(
            out.notes,
            vec![
                "every flight on this trip is already booked, so nothing was searched and there \
                 is no live total to give: AMS→NRT on 2026-09-03 is in fixed_costs, at the price \
                 paid where the confirmation stated one"
                    .to_string(),
            ],
        );

        // And with no Duffel at all: "no single-ticket price could be
        // fetched" is about a comparison this trip never needed, so a
        // Duffel-less deployment must not report one as missing either.
        let out = FinaliseTripTool {
            store: store.clone(),
            nuitee: None,
            account_id: 7,
            duffel: None,
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Japan".into() })
        .await
        .unwrap();
        assert!(
            !out.notes.iter().any(|n| n.contains("Duffel")),
            "notes: {:?}",
            out.notes,
        );

        // And the same trip where the confirmation stated an amount with no
        // currency beside it. That is one item, which a booked flight makes
        // the ordinary case rather than the edge — "1 items" in front of a
        // set of totals reads as a bug in the reply and casts doubt on the
        // numbers beside it — and it has not failed to state a price, it
        // has failed to state what of.
        let trip = store.find_trip(7, "Japan").unwrap().unwrap();
        store
            .book_item(trip.items[0].id, Some("KL7788"), Some(612.40), None, None)
            .unwrap();
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: None,
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Japan".into() })
        .await
        .unwrap();
        assert!(out.fixed_costs.is_empty(), "no currency, no line in the totals");
        assert_eq!(out.unpriced_items, vec!["AMS→NRT on 2026-09-03".to_string()]);
        assert!(
            out.notes.contains(
                &"1 item on this trip has no price the totals can use, and is not in them"
                    .to_string()
            ),
            "notes: {:?}",
            out.notes,
        );
    }

    #[tokio::test]
    async fn a_part_booked_trip_does_not_present_the_shopped_leg_as_the_whole_total() {
        // One leg bought, one still to buy. The flight totals cover the
        // second only, and a total over half a trip presented as the trip's
        // total is the same lie as one that quietly leaves a hotel out —
        // so the reply has to say which legs it is for, in words, beside
        // the number.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(duffel_offer("640.00", &["TP676"])))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(
            99,
            vec![
                one_way("a", "AMS", "LIS", "2026-09-03", &["TP675"]),
                one_way("b", "LIS", "AMS", "2026-09-07", &["TP676"]),
            ],
            Instant::now(),
        );
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        for (origin, destination, date) in
            [("AMS", "LIS", "2026-09-03"), ("LIS", "AMS", "2026-09-07")]
        {
            add_seg
                .call(AddSegmentArgs {
                    trip: "Lisbon".into(),
                    origin: origin.into(),
                    destination: destination.into(),
                    departure_date: date.into(),
                    adults: None,
                    cabin_class: None,
                })
                .await
                .unwrap();
        }
        let add_option = AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 };
        for (position, offer) in [(1, "a"), (2, "b")] {
            add_option
                .call(AddOptionArgs { trip: "Lisbon".into(), position, offer_id: offer.into(), decided: None })
                .await
                .unwrap();
        }
        let trip = store.find_trip(7, "Lisbon").unwrap().unwrap();
        store
            .book_item(trip.items[0].id, Some("TP9911"), Some(188.50), Some("EUR"), None)
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Lisbon".into() })
        .await
        .unwrap();

        assert_eq!(
            out.segments.iter().map(|s| s.position).collect::<Vec<_>>(),
            vec![2],
            "the bought leg is not shopped again",
        );
        assert_eq!(out.separate_total, Some(640.0), "the live total is the one leg it covers");
        assert_eq!(
            out.fixed_costs,
            vec![FixedCost { position: 1, title: "AMS→LIS on 2026-09-03".into(), price: 188.50, currency: "EUR".into() }],
        );
        assert!(
            out.notes.contains(
                &"the flight totals here cover only the legs still to buy: AMS→LIS on 2026-09-03 \
                  is already booked, and what it cost is in fixed_costs, at the price paid where \
                  the confirmation stated one"
                    .to_string()
            ),
            "the reply must say what the total is not: {:?}",
            out.notes,
        );
    }

    #[tokio::test]
    async fn a_flight_that_is_no_longer_sold_is_reported_not_substituted() {
        // The traveller chose a flight, not a price band. Quietly swapping it
        // is how a 06:00 departure turns up in an itinerary nobody agreed to.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(duffel_offer("640.00", &["KL999"])))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs { trip: "Japan".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Japan".into() })
        .await
        .unwrap();

        let chosen = &out.segments[0].chosen;
        assert!(!chosen.still_offered);
        assert_eq!(chosen.price_now, None);
        assert_eq!(chosen.flight_numbers, "KL861", "still says what they picked");
        assert!(out.separate_total.is_none(), "no total when a segment cannot be priced");
        assert!(
            out.notes.iter().any(|n| n.contains("KL861")),
            "the traveller has to be told: {:?}",
            out.notes
        );
    }

    #[tokio::test]
    async fn an_undecided_trip_is_refused_before_any_search_is_bought() {
        // Everything that can refuse, refuses before a single paid search: a
        // trip that cannot be priced must cost nothing to discover. The
        // server below has no mock mounted, so any request to it fails —
        // proving the tool never got that far.
        let server = MockServer::start().await;
        let (store, _d) = setup();
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let err = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Japan".into() })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("no flight"), "got: {err}");
    }

    #[tokio::test]
    async fn a_missing_single_ticket_price_never_reads_as_a_verdict_for_separate_booking() {
        // Two segments, so a single-ticket comparison is attempted, but the
        // multi-city endpoint returns nothing usable here — no offer at all.
        // The output must say the comparison is missing, not let the
        // separate total stand alone as if it had won.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {"offers": []}})))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(
            99,
            vec![
                one_way("a", "AMS", "LIS", "2026-09-03", &["TP675"]),
                one_way("b", "LIS", "AMS", "2026-09-07", &["TP676"]),
            ],
            Instant::now(),
        );
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Lisbon".into(),
                origin: "AMS".into(),
                destination: "LIS".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        add_seg
            .call(AddSegmentArgs {
                trip: "Lisbon".into(),
                origin: "LIS".into(),
                destination: "AMS".into(),
                departure_date: "2026-09-07".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        let add_opt = AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 };
        add_opt
            .call(AddOptionArgs { trip: "Lisbon".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap();
        add_opt
            .call(AddOptionArgs { trip: "Lisbon".into(), position: 2, offer_id: "b".into(), decided: None })
            .await
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Lisbon".into() })
        .await
        .unwrap();

        assert!(out.one_ticket_total.is_none(), "no offer came back, so there is no single-ticket total");
        assert!(
            out.notes.iter().any(|n| n.contains("could not")),
            "a missing comparison must say so rather than reading as a verdict: {:?}",
            out.notes
        );
        assert!(
            !out.notes.iter().any(|n| n.to_lowercase().contains("better")),
            "no note may claim separate booking won by default: {:?}",
            out.notes
        );
    }

    #[tokio::test]
    async fn finalising_never_overwrites_what_a_candidate_was_quoted_at() {
        // quoted_price and quoted_currency mean "what this cost when it was
        // chosen"; refreshing them on every finalise would make price_move
        // shrink to nothing every time anyone looked, which is the one
        // number this feature exists to produce.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(duffel_offer("1200.00", &["KL861"])))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs { trip: "Japan".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let tool = FinaliseTripTool {
            store: store.clone(),
            nuitee: None,
            account_id: 7,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        };
        tool.call(FinaliseArgs { trip: "Japan".into() }).await.unwrap();
        tool.call(FinaliseArgs { trip: "Japan".into() }).await.unwrap();

        let trip = store.find_trip(7, "Japan").unwrap().unwrap();
        assert_eq!(
            trip.items[0].candidates[0].quoted_price,
            Some(940.0),
            "two finalisations in a row must not move the parked price at all"
        );
        assert_eq!(trip.items[0].candidates[0].quoted_currency.as_deref(), Some("EUR"));
    }

    #[tokio::test]
    async fn a_runner_up_option_is_priced_from_the_same_search_as_the_chosen_one() {
        // Runners-up come free with the same search: a decision made a week
        // ago deserves checking against what the alternatives cost today.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {"offers": [
                {
                    "id": "off_1", "total_amount": "980.00", "total_currency": "EUR",
                    "owner": {"name": "KLM"},
                    "slices": [{
                        "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "NRT"},
                        "duration": "PT2H10M",
                        "segments": [{
                            "marketing_carrier_flight_number": "861",
                            "marketing_carrier": {"iata_code": "KL", "name": "KLM"},
                            "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "NRT"},
                            "departing_at": "2026-09-03T10:05:00", "arriving_at": "2026-09-03T12:15:00",
                            "duration": "PT2H10M"
                        }]
                    }]
                },
                {
                    "id": "off_2", "total_amount": "820.00", "total_currency": "EUR",
                    "owner": {"name": "Cathay Pacific"},
                    "slices": [{
                        "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "NRT"},
                        "duration": "PT4H00M",
                        "segments": [
                            {
                                "marketing_carrier_flight_number": "270",
                                "marketing_carrier": {"iata_code": "CX", "name": "Cathay Pacific"},
                                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "HKG"},
                                "departing_at": "2026-09-03T10:05:00", "arriving_at": "2026-09-03T12:15:00",
                                "duration": "PT2H10M"
                            },
                            {
                                "marketing_carrier_flight_number": "500",
                                "marketing_carrier": {"iata_code": "CX", "name": "Cathay Pacific"},
                                "origin": {"iata_code": "HKG"}, "destination": {"iata_code": "NRT"},
                                "departing_at": "2026-09-03T14:05:00", "arriving_at": "2026-09-03T16:15:00",
                                "duration": "PT1H50M"
                            }
                        ]
                    }]
                }
            ]}})))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(
            99,
            vec![
                one_way("nonstop", "AMS", "NRT", "2026-09-03", &["KL861"]),
                one_way("via-hkg", "AMS", "NRT", "2026-09-03", &["CX270", "CX500"]),
            ],
            Instant::now(),
        );
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        let add_opt =
            AddTripOptionTool { store: store.clone(), account_id: 7, shown: shown.clone(), conversation_id: 99 };
        add_opt
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "nonstop".into(),
                decided: Some(true),
            })
            .await
            .unwrap();
        add_opt
            .call(AddOptionArgs {
                trip: "Japan".into(),
                position: 1,
                offer_id: "via-hkg".into(),
                decided: Some(false),
            })
            .await
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Japan".into() })
        .await
        .unwrap();

        assert_eq!(out.segments[0].also_considered.len(), 1, "the runner-up is priced too");
        assert_eq!(
            out.segments[0].also_considered[0].flight_numbers,
            "CX270,CX500",
            "the runner-up carried forward is the one that was parked, not the chosen one"
        );
        assert_eq!(
            out.segments[0].also_considered[0].price_now,
            Some(820.0),
            "priced from the same search as the chosen option, at no extra cost"
        );
    }

    // The single-ticket total has its own currency, independent of the
    // separate total's. Two mocks distinguish the per-segment re-price
    // requests (one slice each) from the multi-city comparison (every
    // slice at once) so each can be answered differently — the whole point
    // of these two tests.

    /// One Duffel offer as raw JSON, with currency and flight numbers a
    /// test controls directly — `duffel_offer` above is fixed to EUR, which
    /// is the one thing these two tests need to vary.
    fn offer(id: &str, total: &str, currency: &str, numbers: &[&str]) -> serde_json::Value {
        let segments: Vec<serde_json::Value> = numbers
            .iter()
            .map(|n| {
                serde_json::json!({
                    "marketing_carrier_flight_number": n.trim_start_matches(char::is_alphabetic),
                    "marketing_carrier": {"iata_code": &n[..2], "name": "TAP"},
                    "origin": {"iata_code": "AMS"},
                    "destination": {"iata_code": "LIS"},
                    "departing_at": "2026-09-03T10:05:00",
                    "arriving_at": "2026-09-03T12:15:00",
                    "duration": "PT2H10M"
                })
            })
            .collect();
        serde_json::json!({
            "id": id,
            "total_amount": total,
            "total_currency": currency,
            "owner": {"name": "TAP"},
            "slices": [{
                "origin": {"iata_code": "AMS"},
                "destination": {"iata_code": "LIS"},
                "duration": "PT2H10M",
                "segments": segments
            }]
        })
    }

    /// The multi-city comparison, and only that request: every other
    /// request finalising sends carries exactly one slice.
    fn is_multi_slice_request() -> impl wiremock::Match {
        move |req: &wiremock::Request| {
            serde_json::from_slice::<serde_json::Value>(&req.body)
                .ok()
                .and_then(|b| b["data"]["slices"].as_array().map(|s| s.len()))
                .is_some_and(|n| n >= 2)
        }
    }

    /// A per-segment re-price, never the multi-city comparison.
    fn is_single_slice_request() -> impl wiremock::Match {
        move |req: &wiremock::Request| {
            serde_json::from_slice::<serde_json::Value>(&req.body)
                .ok()
                .and_then(|b| b["data"]["slices"].as_array().map(|s| s.len()))
                .is_some_and(|n| n == 1)
        }
    }

    /// Builds the two-segment "Lisbon" trip both of the currency tests
    /// below share: AMS→LIS on TP675, LIS→FCO on TP676, both parked in EUR.
    async fn lisbon_trip(store: &Store) {
        let shown = Arc::new(ShownFlights::default());
        shown.remember(
            99,
            vec![
                one_way("a", "AMS", "LIS", "2026-09-03", &["TP675"]),
                one_way("b", "LIS", "FCO", "2026-09-07", &["TP676"]),
            ],
            Instant::now(),
        );
        let add_seg = AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 };
        add_seg
            .call(AddSegmentArgs {
                trip: "Lisbon".into(),
                origin: "AMS".into(),
                destination: "LIS".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        add_seg
            .call(AddSegmentArgs {
                trip: "Lisbon".into(),
                origin: "LIS".into(),
                destination: "FCO".into(),
                departure_date: "2026-09-07".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        let add_opt = AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 };
        add_opt
            .call(AddOptionArgs { trip: "Lisbon".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap();
        add_opt
            .call(AddOptionArgs { trip: "Lisbon".into(), position: 2, offer_id: "b".into(), decided: None })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_single_ticket_price_in_a_different_currency_is_never_subtracted_from_the_separate_total() {
        // Both segments re-price in EUR; the multi-city comparison comes
        // back in USD. Stating a "difference" across those would be the
        // exact laundering bug separate_total was already fixed against —
        // this pins the same fix on the other side of the comparison.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .and(is_single_slice_request())
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {
                "offers": [offer("a-now", "130.00", "EUR", &["TP675"]), offer("b-now", "140.00", "EUR", &["TP676"])]
            }})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .and(is_multi_slice_request())
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {
                "offers": [offer("one-ticket", "340.00", "USD", &["TP675", "TP676"])]
            }})))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        lisbon_trip(&store).await;

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Lisbon".into() })
        .await
        .unwrap();

        assert_eq!(out.separate_total, Some(270.0), "both segments still total in EUR");
        assert_eq!(out.currency.as_deref(), Some("EUR"));
        assert_eq!(out.one_ticket_total, Some(340.0), "the single-ticket price is still reported");
        assert_eq!(out.one_ticket_currency.as_deref(), Some("USD"), "in the currency it actually came back in");
        let joined = out.notes.join(" ");
        assert!(
            !joined.contains("more") && !joined.contains("cheaper"),
            "a currency mismatch must never read as a stated difference: {joined}"
        );
        assert!(
            joined.to_lowercase().contains("different currenc"),
            "the mismatch has to be explained, not just silently absent: {joined}"
        );
    }

    #[tokio::test]
    async fn a_single_ticket_price_in_the_same_currency_still_states_the_difference() {
        // The control for the test above: nothing about carrying the
        // currency through should stop an ordinary same-currency
        // comparison from working exactly as it did before.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .and(is_single_slice_request())
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {
                "offers": [offer("a-now", "130.00", "EUR", &["TP675"]), offer("b-now", "140.00", "EUR", &["TP676"])]
            }})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .and(is_multi_slice_request())
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {
                "offers": [offer("one-ticket", "300.00", "EUR", &["TP675", "TP676"])]
            }})))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        lisbon_trip(&store).await;

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Lisbon".into() })
        .await
        .unwrap();

        assert_eq!(out.separate_total, Some(270.0));
        assert_eq!(out.one_ticket_total, Some(300.0));
        assert_eq!(out.one_ticket_currency.as_deref(), Some("EUR"), "same currency as the separate total");
        let joined = out.notes.join(" ");
        assert!(
            joined.contains("30.00 EUR more"),
            "a same-currency comparison still states the gap exactly as before: {joined}"
        );
    }

    #[tokio::test]
    async fn a_duffel_sourced_segment_gets_no_invented_booking_link() {
        // Ignav resolves its own ids to sellers; a Duffel offer has nowhere
        // to send anyone while Duffel Links is disabled. That asymmetry is
        // by design — nothing may paper over it with a plausible-looking
        // fallback link.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(200).set_body_json(duffel_offer("980.00", &["KL861"])))
            .mount(&server)
            .await;

        let (store, _d) = setup();
        let shown = Arc::new(ShownFlights::default());
        shown.remember(99, vec![one_way("a", "AMS", "NRT", "2026-09-03", &["KL861"])], Instant::now());
        AddTripSegmentTool { store: store.clone(), account_id: 7, conversation_id: 99 }
            .call(AddSegmentArgs {
                trip: "Japan".into(),
                origin: "AMS".into(),
                destination: "NRT".into(),
                departure_date: "2026-09-03".into(),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        AddTripOptionTool { store: store.clone(), account_id: 7, shown, conversation_id: 99 }
            .call(AddOptionArgs { trip: "Japan".into(), position: 1, offer_id: "a".into(), decided: None })
            .await
            .unwrap();

        let duffel = crate::tools::duffel::DuffelClient::new(
            reqwest::Client::new(),
            "test".to_string(),
            server.uri(),
        );
        let out = FinaliseTripTool {
            store,
            account_id: 7,
            nuitee: None,
            duffel: Some(duffel),
            // No Ignav configured at all, so nothing could invent a link
            // even by mistake — the same result as an Ignav-less deploy.
            ignav: None,
            budget: Arc::new(crate::tools::budget::FlightBudget::default()),
        }
        .call(FinaliseArgs { trip: "Japan".into() })
        .await
        .unwrap();

        assert!(
            out.segments[0].chosen.still_offered,
            "the match has to succeed for this to be a meaningful check of the booking list"
        );
        assert!(
            out.segments[0].booking.is_empty(),
            "a Duffel-sourced match must never carry an invented booking link: {:?}",
            out.segments[0].booking
        );
    }

    #[test]
    fn a_bad_date_names_the_field_it_was_given() {
        // add_trip_item validates `date` and `end_date` with the same
        // function add_trip_segment uses for `departure_date`; an error
        // naming a field the model never passed sends it fixing the wrong
        // argument.
        let err = calendar_date("end_date", "2026-13-40").unwrap_err();
        assert!(err.0.starts_with("end_date must be YYYY-MM-DD"), "got: {}", err.0);
        let err = calendar_date("departure_date", "soon").unwrap_err();
        assert!(err.0.starts_with("departure_date must be YYYY-MM-DD"), "got: {}", err.0);
    }

    #[tokio::test]
    async fn add_trip_item_names_the_date_field_it_refused() {
        let (store, _dir) = setup();
        let tool = AddTripItemTool { store, account_id: 7, conversation_id: 1 };
        let err = tool
            .call(AddItemArgs {
                trip: "Lisbon".into(),
                kind: "stay".into(),
                title: "Hotel".into(),
                place: None,
                date: "2026-10-12".into(),
                time: None,
                end_date: Some("15/10/2026".into()),
                notes: None,
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("end_date must be"), "got: {err}");
    }

    #[tokio::test]
    async fn add_trip_item_refuses_an_end_before_its_start_but_not_the_same_day() {
        let (store, _dir) = setup();
        let tool = AddTripItemTool { store, account_id: 7, conversation_id: 1 };
        let stay = |end_date: &str| AddItemArgs {
            trip: "Lisbon".into(),
            kind: "stay".into(),
            title: "Hotel".into(),
            place: None,
            date: "2026-10-12".into(),
            time: None,
            end_date: Some(end_date.into()),
            notes: None,
            adults: None,
            cabin_class: None,
        };
        // Both dates are named, so the model can see which one it got
        // backwards rather than being told only that something is wrong.
        let err = tool.call(stay("2026-10-10")).await.unwrap_err();
        assert!(err.to_string().contains("2026-10-10"), "got: {err}");
        assert!(err.to_string().contains("2026-10-12"), "got: {err}");
        assert!(err.to_string().contains("before"), "got: {err}");
        // Same day is not backwards: an activity may end the day it starts.
        let view = tool.call(stay("2026-10-12")).await.unwrap();
        assert_eq!(view.trip.items[0].ends_at.as_deref(), Some("2026-10-12"));
    }

    /// The lunch the traveller wanted a map link on, on a trip of its own.
    async fn trip_with_lunch(store: &Store) {
        AddTripItemTool { store: store.clone(), account_id: 7, conversation_id: 1 }
            .call(AddItemArgs {
                trip: "Lisbon".into(),
                kind: "activity".into(),
                title: "Lunch with Stanley".into(),
                place: None,
                date: "2026-10-14".into(),
                time: None,
                end_date: None,
                notes: None,
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_note_goes_onto_an_item_the_trip_already_holds() {
        // The whole reason this tool exists: asked to put a map link on an
        // activity already on the trip, Scout could only offer a second row
        // on the same day with the link in its title.
        let (store, _dir) = setup();
        trip_with_lunch(&store).await;
        let tool = NoteTripItemTool { store: store.clone(), account_id: 7 };
        let view = tool
            .call(NoteItemArgs {
                trip: "Lisbon".into(),
                position: 1,
                note: Some("https://maps.example/lunch".into()),
            })
            .await
            .unwrap();
        assert_eq!(view.trip.items.len(), 1, "a note is not a second item");
        // The traveller's own words, so the model sees them: unlike a
        // ticket's filename, which `TripView::of` clears, a note passed no
        // stranger's hands and there is no reading a trip without it.
        assert_eq!(view.trip.items[0].notes.as_deref(), Some("https://maps.example/lunch"));
        assert!(view.changed.as_deref().is_some_and(|said| said.contains("Lunch with Stanley")), "got: {:?}", view.changed);

        // Saying again what it already says is not a failure, and the reply
        // has to be able to tell the traveller which of the two happened.
        let view = tool
            .call(NoteItemArgs {
                trip: "Lisbon".into(),
                position: 1,
                note: Some("https://maps.example/lunch".into()),
            })
            .await
            .unwrap();
        assert!(view.changed.as_deref().is_some_and(|said| said.contains("nothing to change")), "got: {:?}", view.changed);
    }

    #[tokio::test]
    async fn an_absent_or_empty_note_clears_the_one_that_was_there() {
        let (store, _dir) = setup();
        trip_with_lunch(&store).await;
        let tool = NoteTripItemTool { store: store.clone(), account_id: 7 };
        let note = |note: Option<&str>| NoteItemArgs {
            trip: "Lisbon".into(),
            position: 1,
            note: note.map(str::to_string),
        };
        tool.call(note(Some("table by the window"))).await.unwrap();
        let view = tool.call(note(Some("   "))).await.unwrap();
        assert_eq!(view.trip.items[0].notes, None, "blank is no note");

        tool.call(note(Some("table by the window"))).await.unwrap();
        let view = tool.call(note(None)).await.unwrap();
        assert_eq!(view.trip.items[0].notes, None, "an absent note clears it too");
        // Cleared and never written end in the same place, so a second
        // clear has nothing to do.
        let view = tool.call(note(None)).await.unwrap();
        assert!(view.changed.as_deref().is_some_and(|said| said.contains("nothing to change")), "got: {:?}", view.changed);
    }

    #[tokio::test]
    async fn a_note_past_the_cap_is_refused_and_nothing_is_written() {
        let (store, _dir) = setup();
        trip_with_lunch(&store).await;
        let tool = NoteTripItemTool { store: store.clone(), account_id: 7 };
        let err = tool
            .call(NoteItemArgs {
                trip: "Lisbon".into(),
                position: 1,
                note: Some("é".repeat(MAX_NOTE_CHARS + 1)),
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&MAX_NOTE_CHARS.to_string()), "got: {err}");
        assert_eq!(store.find_trip(7, "Lisbon").unwrap().unwrap().items[0].notes, None);
        // Characters, not bytes: a note of accented text at the cap fits.
        let view = tool
            .call(NoteItemArgs {
                trip: "Lisbon".into(),
                position: 1,
                note: Some("é".repeat(MAX_NOTE_CHARS)),
            })
            .await
            .unwrap();
        assert_eq!(view.trip.items[0].notes.as_deref().map(str::chars).map(Iterator::count), Some(MAX_NOTE_CHARS));
    }

    #[tokio::test]
    async fn noting_a_position_the_trip_does_not_have_says_which() {
        let (store, _dir) = setup();
        trip_with_lunch(&store).await;
        let tool = NoteTripItemTool { store: store.clone(), account_id: 7 };
        let err = tool
            .call(NoteItemArgs { trip: "Lisbon".into(), position: 4, note: Some("x".into()) })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no segment 4"), "got: {err}");
        // And a trip nobody has lists the ones they do, as every other
        // trip tool does.
        let err = tool
            .call(NoteItemArgs { trip: "Setpember".into(), position: 1, note: Some("x".into()) })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Lisbon"), "got: {err}");
    }

    #[tokio::test]
    async fn an_item_added_with_a_note_past_the_cap_is_refused_by_the_same_rule() {
        // One cap on the field, not one per door: `add_trip_item` writes
        // the same column, and a note only the creating tool would accept
        // is a note the noting tool could never clear back to.
        let (store, _dir) = setup();
        let tool = AddTripItemTool { store: store.clone(), account_id: 7, conversation_id: 1 };
        let err = tool
            .call(AddItemArgs {
                trip: "Lisbon".into(),
                kind: "stay".into(),
                title: "Hotel".into(),
                place: None,
                date: "2026-10-12".into(),
                time: None,
                end_date: None,
                notes: Some("x".repeat(MAX_NOTE_CHARS + 1)),
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&MAX_NOTE_CHARS.to_string()), "got: {err}");
        assert!(store.find_trip(7, "Lisbon").unwrap().is_none(), "nothing was created");
    }

    #[test]
    fn a_local_time_is_zero_padded_and_anything_else_is_refused() {
        // The sort compares starts_at as text, so "7:05" stored as typed
        // would sort after "10:00"; the padding is what makes text order
        // agree with clock order.
        assert_eq!(local_time("7:05").unwrap(), "07:05");
        assert_eq!(local_time(" 18:40 ").unwrap(), "18:40");
        for bad in ["25:00", "07:05:00", "7pm", ""] {
            let err = local_time(bad).unwrap_err();
            assert!(err.0.starts_with("time must be HH:MM"), "{bad:?}: {}", err.0);
        }
    }

    // ---- items that are not flights -------------------------------------

    fn flight_item(position: i64, origin: &str, destination: &str, date: &str, taken: Option<TripCandidate>) -> TripItem {
        TripItem { candidates: taken.into_iter().collect(), ..segment(position, origin, destination, date) }
    }

    fn stay_item(position: i64, title: &str, date: &str) -> TripItem {
        stay_item_priced(position, title, date, None)
    }

    fn stay_item_priced(position: i64, title: &str, date: &str, price: Option<(f64, &str)>) -> TripItem {
        TripItem {
            id: position,
            position,
            kind: "stay".to_string(),
            title: title.to_string(),
            place: None,
            origin: None,
            destination: None,
            date: date.to_string(),
            starts_at: None,
            ends_at: None,
            booked: false,
            confirmation_code: None,
            price: price.map(|(p, _)| p),
            currency: price.map(|(_, c)| c.to_string()),
            notes: None,
            arrival_id: None,
            candidates: Vec::new(),
            attachments: Vec::new(),
            lat: None,
            lng: None,
            geocode_tried: false,
            warning: None,
            checking: false,
            added: None,
        }
    }

    fn activity_item(position: i64, title: &str, date: &str) -> TripItem {
        TripItem { kind: "activity".to_string(), ..stay_item(position, title, date) }
    }

    fn chosen_departing(departing: &str) -> TripCandidate {
        TripCandidate { arriving_at_local: None, ..chosen("KL1", "", departing) }
    }

    fn chosen_arriving(arriving: &str) -> TripCandidate {
        TripCandidate { departing_at_local: None, ..chosen("KL1", arriving, "") }
    }

    #[test]
    fn connection_notes_skip_the_stay_between_two_flights() {
        // A hotel between landing and the next departure is not a gap in
        // the flying; the check runs on consecutive flights.
        let items = vec![
            flight_item(1, "AMS", "LIS", "2026-10-12", Some(chosen_arriving("2026-10-12T09:30:00"))),
            stay_item(2, "Hotel", "2026-10-12"),
            flight_item(3, "LIS", "AMS", "2026-10-19", Some(chosen_departing("2026-10-19T18:40:00"))),
        ];
        assert!(itinerary_notes(&items).is_empty(), "{:?}", itinerary_notes(&items));
    }

    #[test]
    fn readiness_looks_at_flights_only() {
        let items = vec![
            flight_item(1, "AMS", "LIS", "2026-10-12", Some(chosen_departing("2026-10-12T07:15:00"))),
            stay_item(2, "Hotel", "2026-10-12"),
        ];
        let Pricing::Ready(legs) = ready_to_price(&items) else {
            panic!("a decided flight beside a stay is ready: {:?}", ready_to_price(&items));
        };
        assert_eq!(legs.len(), 1);
        let only_a_stay = vec![stay_item(1, "Hotel", "2026-10-12")];
        let Pricing::NotReady(problem) = ready_to_price(&only_a_stay) else {
            panic!("a trip of one hotel has no flights to price");
        };
        assert!(problem.contains("no flights"), "got: {problem}");
    }

    #[test]
    fn readiness_reports_a_trip_with_no_flights_and_names_what_is_still_to_book() {
        // Two facts, and the banner conflated them: what Scout can still
        // price is about flights, and what the traveller still has to book
        // is about everything. A trip whose flights are all held said
        // "nothing here is waiting on you" while three activities were
        // unbooked, which is plainly false to the person reading it.
        let mut items = vec![
            flight_item(1, "AMS", "HKG", "2026-10-12", Some(chosen_departing("2026-10-12T07:15:00"))),
            stay_item(2, "Hotel", "2026-10-12"),
            activity_item(3, "Silver workshop", "2026-10-13"),
        ];
        items[0].booked = true;
        items[1].booked = true;
        assert_eq!(Readiness::of(&items), Readiness::Booked, "the flights are all held");
        assert_eq!(still_to_book(&items), vec!["Silver workshop".to_string()]);

        // Nothing unbooked anywhere is the only state that may say the
        // trip is waiting on nobody.
        items[2].booked = true;
        assert!(still_to_book(&items).is_empty());

        // A city break is not a broken trip. Pricing has nothing to do
        // here, and saying "this trip has no flights yet" as a refusal
        // reads as an error about a trip that is simply not a flying one.
        let city = vec![stay_item(1, "Hotel", "2026-10-12"), activity_item(2, "Silver workshop", "2026-10-13")];
        assert_eq!(Readiness::of(&city), Readiness::NoFlights);
        assert_eq!(Readiness::of(&city).refusal(), None, "a trip without flights is not blocked");
        assert_eq!(still_to_book(&city), vec!["Hotel".to_string(), "Silver workshop".to_string()]);

        // A flight still keeps its own sentence: it is named by the
        // pricing half, so listing it here too would ask the traveller to
        // book it twice.
        let unbooked_leg = vec![flight_item(1, "AMS", "HKG", "2026-10-12", Some(chosen_departing("2026-10-12T07:15:00")))];
        assert!(still_to_book(&unbooked_leg).is_empty());
    }

    #[test]
    fn a_trip_whose_flights_are_all_bought_is_booked_rather_than_ready_to_price() {
        // The bug from production: an AMS→HKG→AMS trip with both legs
        // ticketed and imported came back ready, and the page invited the
        // traveller to go and shop fares for seats they were holding.
        let mut items = vec![
            flight_item(1, "AMS", "HKG", "2026-10-12", Some(chosen_departing("2026-10-12T07:15:00"))),
            stay_item(2, "Hotel", "2026-10-12"),
            flight_item(3, "HKG", "AMS", "2026-10-19", Some(chosen_departing("2026-10-19T18:40:00"))),
        ];
        items[0].booked = true;
        items[2].booked = true;
        assert_eq!(ready_to_price(&items), Pricing::Booked);
        // And it is not a refusal. `Readiness::refusal` is what every view
        // carrying one reason string reads, and a reason there is what
        // makes a reader ask for a decision nobody owes — the mirror of
        // the "ready to price" the page was showing.
        assert_eq!(Readiness::of(&items).refusal(), None);

        // A booked leg is skipped whatever state its options are in, so a
        // confirmation that never named a flight cannot hold up a trip the
        // traveller has already paid for.
        items[0].candidates.clear();
        assert_eq!(ready_to_price(&items), Pricing::Booked);

        // One leg still to buy is not a booked trip: that leg, and only
        // that leg, is what pricing this trip now means.
        items[2].booked = false;
        let Pricing::Ready(legs) = ready_to_price(&items) else {
            panic!("one unbooked leg is a leg to price: {:?}", ready_to_price(&items));
        };
        assert_eq!(
            legs.iter().map(|(s, _)| s.position).collect::<Vec<_>>(),
            vec![3],
            "the bought leg must not be shopped again",
        );
    }

    #[test]
    fn a_priced_stay_is_a_fixed_cost_and_an_unpriced_one_is_listed() {
        let items = vec![
            stay_item_priced(1, "Hotel", "2026-10-12", Some((320.0, "EUR"))),
            stay_item_priced(2, "Museum", "2026-10-13", None),
        ];
        let (fixed, unpriced) = fixed_costs(&items);
        assert_eq!(
            fixed,
            vec![FixedCost { position: 1, title: "Hotel".into(), price: 320.0, currency: "EUR".into() }]
        );
        assert_eq!(unpriced, vec!["Museum".to_string()]);
    }

    #[test]
    fn a_booked_flights_fare_counts_towards_the_trip_and_an_unbooked_one_does_not() {
        // The fare on a ticket the traveller holds is what they paid, not
        // something to fetch — and it was reaching no total at all, because
        // this looked at non-flights only. An unbooked leg stays out: it is
        // what the pricing path is for, and would otherwise be counted
        // twice.
        let mut items = vec![
            flight_item(1, "AMS", "HKG", "2026-10-12", Some(chosen_departing("2026-10-12T07:15:00"))),
            flight_item(2, "HKG", "AMS", "2026-10-19", Some(chosen_departing("2026-10-19T18:40:00"))),
            stay_item_priced(3, "Hotel", "2026-10-13", Some((320.0, "EUR"))),
        ];
        items[0].booked = true;
        items[0].price = Some(612.40);
        items[0].currency = Some("EUR".to_string());

        let (fixed, unpriced) = fixed_costs(&items);
        assert_eq!(
            fixed,
            vec![
                FixedCost { position: 1, title: "AMS→HKG on 2026-10-12".into(), price: 612.40, currency: "EUR".into() },
                FixedCost { position: 3, title: "Hotel".into(), price: 320.0, currency: "EUR".into() },
            ],
            "a flight is named by its route and its day: two legs can share a title",
        );
        assert!(unpriced.is_empty(), "an unbooked leg is neither a cost nor missing one: {unpriced:?}");

        // A confirmation that stated no price leaves a cost nobody can see
        // unless the reply names it.
        items[1].booked = true;
        let (_, unpriced) = fixed_costs(&items);
        assert_eq!(unpriced, vec!["HKG→AMS on 2026-10-19".to_string()]);
    }

    #[tokio::test]
    async fn add_trip_item_puts_a_stay_on_the_trip_and_refuses_a_flight() {
        let (store, _dir) = setup();
        let tool = AddTripItemTool { store: store.clone(), account_id: 7, conversation_id: 1 };
        let view = tool
            .call(AddItemArgs {
                trip: "Lisbon".into(),
                kind: "stay".into(),
                title: "Hotel Alfama".into(),
                place: Some("Lisbon".into()),
                date: "2026-10-12".into(),
                time: None,
                end_date: Some("2026-10-15".into()),
                notes: None,
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap();
        assert_eq!(view.trip.items[0].kind, "stay");
        assert_eq!(view.trip.items[0].ends_at.as_deref(), Some("2026-10-15"));
        assert!(!view.trip.items[0].booked, "the model does not invent a confirmation");
        let err = tool
            .call(AddItemArgs {
                trip: "Lisbon".into(),
                kind: "flight".into(),
                title: "AMS → LIS".into(),
                place: None,
                date: "2026-10-12".into(),
                time: None,
                end_date: None,
                notes: None,
                adults: None,
                cabin_class: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("add_trip_segment"), "got: {err}");
    }

    #[tokio::test]
    async fn options_are_refused_on_a_stay_with_a_sentence() {
        let (store, _dir) = setup();
        let trip = store.upsert_trip(7, "Lisbon", None, None, None).unwrap();
        store
            .add_item(
                trip.id,
                NewItem {
                    kind: "stay".into(),
                    title: "Hotel".into(),
                    place: None,
                    date: "2026-10-12".into(),
                    starts_at: None,
                    ends_at: None,
                    notes: None,
                    booked: false,
                    confirmation_code: None,
                    price: None,
                    currency: None,
                    arrival_id: None,
                },
            )
            .unwrap();
        let tool = ChooseTripOptionTool { store: store.clone(), account_id: 7 };
        let err = tool
            .call(ChooseOptionArgs { trip: "Lisbon".into(), position: 1, candidate: 1 })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("is a stay"), "got: {err}");
    }
}
