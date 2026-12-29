//! Fare search through the Ignav API.
//!
//! A different kind of answer from Duffel's, and the difference is the
//! whole reason this module keeps its own labels. Duffel sells a live offer
//! payable at the price it states. Ignav sells fare *data* with links out
//! to whoever is selling it, and its own production checklist says so:
//!
//! > Display prices as approximate with phrasing like "from $299" and
//! > always link to a booking page where users see the live price.
//!
//! So every flight from here is marked approximate (or unconfirmed, for
//! `status: "unverified"`), and the ranking in `duffel::rank` says loudly
//! when one of them is undercutting a price somebody could actually pay.
//!
//! What it is better at: it costs $0.002 a search against Duffel's $0.005,
//! has no rate limits, states times in UTC as well as local, and surfaces
//! self-transfer itineraries that Duffel never shows.

use crate::retry::SendWithRetry;
use crate::tools::duffel::{Flight, Leg, PriceStatus, Source};

pub const IGNAV_API_BASE: &str = "https://ignav.com/api";

/// The most dates one cheapest-dates request prices. Ignav's own limit.
pub const CALENDAR_MAX_DAYS: i64 = 31;

/// One date of a cheapest-dates answer: the lowest fare Ignav has seen
/// for leaving that day, for the whole trip and the whole party.
///
/// It names no flight and has no `ignav_id`. There is nothing here to
/// book or to look up later, so it can order days and can never be shown
/// as an option.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarDay {
    pub date: String,
    /// On a round trip, the day this departure comes back.
    pub return_date: Option<String>,
    /// `None` is a date that was checked and has no fare, not a gap.
    pub cheapest: Option<f64>,
    pub currency: Option<String>,
    /// `Approximate` where Ignav says `verified`, else `Unconfirmed`: the
    /// rule an exact search's fares are labelled by.
    pub price_status: Option<PriceStatus>,
}

#[derive(Debug, thiserror::Error)]
pub enum IgnavError {
    #[error("ignav request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("ignav api error (status {status}): {body}")]
    Api { status: u16, body: String },
    #[error("ignav returned an unexpected response: {detail}")]
    Decode { detail: String },
    /// Something the booking-links tool says for a row that is not
    /// Ignav's, so the model is not told Ignav answered.
    #[error("{0}")]
    Said(String),
}

/// Ignav fare search. Search only — the booking-links endpoint is a
/// separate call and is not made here.
#[derive(Clone)]
pub struct IgnavClient {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    /// Two-letter country whose currency and locale the fares come back
    /// in. Ignav defaults to US, which answers in dollars — merged against
    /// Duffel's euros, the currency guard then drops every row here and
    /// the provider silently contributes nothing.
    market: String,
}

impl IgnavClient {
    pub fn new(http: reqwest::Client, api_key: String, base_url: String) -> Self {
        Self { http, api_key, base_url, market: "US".to_string() }
    }

    /// Sets the market, e.g. `NL`. Uppercased because Ignav wants a
    /// two-letter country code and the caller may have it from a profile
    /// fact typed in any case.
    pub fn with_market(mut self, market: &str) -> Self {
        let market = market.trim().to_ascii_uppercase();
        if market.len() == 2 {
            self.market = market;
        }
        self
    }

    /// Fares for one journey. Round trips go to a different endpoint than
    /// one-ways, which is Ignav's shape rather than ours.
    pub async fn search(
        &self,
        query: &crate::tools::duffel::FlightQuery,
    ) -> Result<Vec<Flight>, IgnavError> {
        // Rejected before the request for the same reason as Duffel: a
        // search costs money whether or not the codes were real.
        query.validate().map_err(|e| IgnavError::Decode { detail: e.to_string() })?;

        let origin = query.origin.trim().to_ascii_uppercase();
        let destination = query.destination.trim().to_ascii_uppercase();
        let mut body = serde_json::json!({
            "origin": origin,
            "destination": destination,
            "departure_date": query.departure_date.trim(),
            "market": self.market,
        });
        // One-way and round-trip are different endpoints here, not a
        // second slice as Duffel has it.
        let endpoint = match &query.return_date {
            Some(back) => {
                body["return_date"] = serde_json::json!(back.trim());
                "fares/round-trip"
            }
            None => "fares/one-way",
        };
        if let Some(cabin) = &query.cabin_class {
            body["cabin_class"] = serde_json::json!(cabin.trim().to_ascii_lowercase());
        }
        if let Some(max) = query.max_connections {
            body["max_stops"] = serde_json::json!(max);
        }
        if let Some(adults) = query.adults {
            body["adults"] = serde_json::json!(adults);
        }

        let resp = self
            .http
            .post(format!("{}/{endpoint}", self.base_url))
            .header("X-Api-Key", &self.api_key)
            .header("Accept", "application/json")
            .json(&body)
            .send_with_retry("ignav")
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(IgnavError::Api {
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        let parsed: Response = serde_json::from_str(&text).map_err(|e| IgnavError::Decode {
            detail: format!("{e}; body: {}", text.chars().take(200).collect::<String>()),
        })?;
        Ok(parsed.itineraries.into_iter().filter_map(flight).collect())
    }

    /// The lowest fare for each departure date from `start` to `end`,
    /// both included, in one request.
    ///
    /// `query` gives the route, the party and the filters; its own
    /// departure date is not sent. Where it has a return date, every
    /// date is priced with a return as many days later as the query's.
    pub async fn cheapest_dates(
        &self,
        query: &crate::tools::duffel::FlightQuery,
        start: chrono::NaiveDate,
        end: chrono::NaiveDate,
    ) -> Result<Vec<CalendarDay>, IgnavError> {
        query.validate().map_err(|e| IgnavError::Decode { detail: e.to_string() })?;
        let days = (end - start).num_days() + 1;
        if !(1..=CALENDAR_MAX_DAYS).contains(&days) {
            return Err(IgnavError::Decode {
                detail: format!("a calendar prices 1 to {CALENDAR_MAX_DAYS} days, not {days}"),
            });
        }

        let written = |d: chrono::NaiveDate| d.format("%Y-%m-%d").to_string();
        let mut body = serde_json::json!({
            "origin": query.origin.trim().to_ascii_uppercase(),
            "destination": query.destination.trim().to_ascii_uppercase(),
            "departure_date_range": {"start": written(start), "end": written(end)},
            "market": self.market,
        });
        if let Some(back) = &query.return_date {
            let read = |s: &str| chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d");
            // `validate` has read both dates and seen the return is not
            // before the departure.
            if let (Ok(out), Ok(back)) = (read(&query.departure_date), read(back)) {
                body["stay_days"] = serde_json::json!((back - out).num_days());
            }
        }
        if let Some(cabin) = &query.cabin_class {
            body["cabin_class"] = serde_json::json!(cabin.trim().to_ascii_lowercase());
        }
        if let Some(max) = query.max_connections {
            body["max_stops"] = serde_json::json!(max);
        }
        if let Some(adults) = query.adults {
            body["adults"] = serde_json::json!(adults);
        }

        let resp = self
            .http
            .post(format!("{}/fares/cheapest-dates", self.base_url))
            .header("X-Api-Key", &self.api_key)
            .header("Accept", "application/json")
            .json(&body)
            .send_with_retry("ignav")
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(IgnavError::Api { status: status.as_u16(), body: text.chars().take(300).collect() });
        }
        let parsed: CalendarResponse = serde_json::from_str(&text).map_err(|e| IgnavError::Decode {
            detail: format!("{e}; body: {}", text.chars().take(200).collect::<String>()),
        })?;
        Ok(parsed.dates.into_iter().map(calendar_day).collect())
    }

    /// Where a flight found earlier can be bought.
    ///
    /// The lookup returns a *refreshed* itinerary, so the price here is
    /// today's rather than the one the search quoted — the caller compares
    /// the two and says so when it has moved.
    pub async fn booking_links(&self, ignav_id: &str) -> Result<BookingLinks, IgnavError> {
        let resp = self
            .http
            .post(format!("{}/fares/booking-links", self.base_url))
            .header("X-Api-Key", &self.api_key)
            .header("Accept", "application/json")
            // Deliberately just the id. Measured live: sending `market`
            // alongside it is a 400 — "ignav_id lookups do not accept
            // passenger or market fields" — because the id already carries
            // the market and passengers of the search that produced it.
            .json(&serde_json::json!({"ignav_id": ignav_id}))
            .send_with_retry("ignav")
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(IgnavError::Api {
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        let parsed: RawBookingResponse =
            serde_json::from_str(&text).map_err(|e| IgnavError::Decode {
                detail: format!("{e}; body: {}", text.chars().take(200).collect::<String>()),
            })?;

        let itinerary = parsed.itinerary;
        let self_transfer = itinerary
            .as_ref()
            .and_then(|i| i.requires_self_transfer)
            .unwrap_or(false);

        let mut options: Vec<BookingOption> = parsed
            .booking_options
            .into_iter()
            .flat_map(|o| o.links)
            .filter(|l| !l.url.trim().is_empty())
            .map(|l| BookingOption {
                provider: l.provider_name.unwrap_or_default(),
                provider_type: l.provider_type.unwrap_or_default(),
                fare_name: l.fare_name,
                price: l.price.as_ref().and_then(|p| p.amount),
                currency: l.price.as_ref().and_then(|p| p.currency.clone()),
                url: l.url,
            })
            .collect();
        // Airlines first, then by price. Booking direct means one party to
        // deal with when the flight changes, which is worth more than a
        // few euro to most travellers — but see the note below.
        options.sort_by(|a, b| {
            let rank = |o: &BookingOption| u8::from(o.provider_type != "airline");
            rank(a)
                .cmp(&rank(b))
                .then(a.price.unwrap_or(f64::MAX).total_cmp(&b.price.unwrap_or(f64::MAX)))
        });

        let mut notes = Vec::new();
        if self_transfer {
            notes.push(
                "this itinerary is booked as separate tickets — the traveller collects their \
                 bags, checks in again, and has no protection if the first flight is late"
                    .to_string(),
            );
        }
        // Airline-first is a default, not a verdict: say when it costs more.
        let cheapest_airline = options
            .iter()
            .filter(|o| o.provider_type == "airline")
            .filter_map(|o| o.price)
            .fold(f64::MAX, f64::min);
        if let Some(cheaper) = options
            .iter()
            .filter(|o| o.provider_type != "airline")
            .filter(|o| o.price.is_some_and(|p| p < cheapest_airline))
            .min_by(|a, b| a.price.unwrap().total_cmp(&b.price.unwrap()))
        {
            notes.push(format!(
                "{} sells it for {:.2} {}, below the airline's own {:.2} — say both and let the \
                 user choose; booking direct means one party to deal with if the flight changes",
                cheaper.provider,
                cheaper.price.unwrap_or_default(),
                cheaper.currency.clone().unwrap_or_default(),
                cheapest_airline
            ));
        }

        Ok(BookingLinks {
            price_now: itinerary.as_ref().and_then(|i| i.price.amount),
            currency: itinerary.as_ref().and_then(|i| i.price.currency.clone()),
            self_transfer,
            options,
            notes,
        })
    }
}

#[derive(serde::Deserialize)]
struct RawBookingResponse {
    #[serde(default)]
    itinerary: Option<RawItinerary>,
    #[serde(default)]
    booking_options: Vec<RawBookingOption>,
}

#[derive(serde::Deserialize)]
struct RawBookingOption {
    #[serde(default)]
    links: Vec<RawBookingLink>,
}

#[derive(serde::Deserialize)]
struct RawBookingLink {
    #[serde(default)]
    provider_name: Option<String>,
    #[serde(default)]
    provider_type: Option<String>,
    #[serde(default)]
    fare_name: Option<String>,
    #[serde(default)]
    price: Option<RawPrice>,
    #[serde(default)]
    url: String,
}

/// Where one flight can actually be bought, and for how much.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct BookingLinks {
    /// The price Ignav states now. The lookup refreshes the itinerary, so
    /// this can differ from what the search returned.
    pub price_now: Option<f64>,
    pub currency: Option<String>,
    pub self_transfer: bool,
    /// Sellers, airlines first.
    pub options: Vec<BookingOption>,
    pub notes: Vec<String>,
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct BookingOption {
    pub provider: String,
    /// `airline` or `third_party`.
    pub provider_type: String,
    pub fare_name: Option<String>,
    pub price: Option<f64>,
    pub currency: Option<String>,
    pub url: String,
}

/// One date as Scout speaks of it. A price with no usable amount or no
/// currency is no price: a zero would sort to the top as a free flight.
fn calendar_day(raw: RawCalendarDay) -> CalendarDay {
    let priced = raw.price.and_then(|p| {
        let amount = p.amount.filter(|a| a.is_finite() && *a > 0.0)?;
        let currency = p.currency.filter(|c| !c.trim().is_empty())?;
        let status = match p.status.as_deref() {
            Some("verified") => PriceStatus::Approximate,
            _ => PriceStatus::Unconfirmed,
        };
        Some((amount, currency, status))
    });
    CalendarDay {
        date: raw.departure_date,
        return_date: raw.return_date,
        cheapest: priced.as_ref().map(|p| p.0),
        currency: priced.as_ref().map(|p| p.1.clone()),
        price_status: priced.map(|p| p.2),
    }
}

/// Turns one Ignav itinerary into the shape the ranking already speaks.
///
/// `None` when it lacks a usable price — a fare with no number, or one at
/// zero, is a missing price rather than a free flight, and either would
/// sort straight to the top of a merged list.
fn flight(raw: RawItinerary) -> Option<Flight> {
    let price = raw.price.amount.filter(|p| p.is_finite() && *p > 0.0)?;
    let currency = raw.price.currency.filter(|c| !c.trim().is_empty())?;
    let legs: Vec<Leg> = [raw.outbound.as_ref(), raw.inbound.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(leg)
        .collect();
    let total_minutes = match legs.is_empty() {
        true => None,
        false => legs.iter().map(|l| l.duration_minutes).sum(),
    };

    Some(Flight {
        offer_id: raw.ignav_id.unwrap_or_default(),
        source: Source::Ignav,
        // "verified" means Ignav checked it with the seller; it still is
        // not a price held for this traveller, which is what bookable
        // means everywhere else in this codebase.
        price_status: match raw.price.status.as_deref() {
            Some("verified") => PriceStatus::Approximate,
            _ => PriceStatus::Unconfirmed,
        },
        self_transfer: raw.requires_self_transfer.unwrap_or(false),
        airline: raw
            .outbound
            .as_ref()
            .and_then(|l| l.carrier.clone())
            .unwrap_or_default(),
        price,
        currency,
        total_minutes,
        total_duration: total_minutes.map(crate::tools::duffel::human_duration),
        checked_bags: raw.bags.as_ref().and_then(|b| b.checked),
        carry_on_bags: raw.bags.as_ref().and_then(|b| b.carry_on),
        // Ignav quotes fare data rather than holding an offer, so nothing
        // expires the way a Duffel price does.
        expires_at: None,
        legs,
    })
}

/// One direction. Ignav gives each segment its own duration and the leg its
/// total, so no arithmetic is needed on the timestamps — which is just as
/// well, since they are local to their own airports here too.
fn leg(raw: &RawLeg) -> Option<Leg> {
    let first = raw.segments.first()?;
    let last = raw.segments.last()?;
    let duration_minutes = raw
        .duration_minutes
        .or_else(|| raw.segments.iter().map(|s| s.duration_minutes).sum());

    let connections: Vec<crate::tools::duffel::Connection> = raw
        .segments
        .windows(2)
        .map(|pair| crate::tools::duffel::Connection {
            airport: pair[0].arrival_airport.clone(),
            departs_from: (pair[1].departure_airport != pair[0].arrival_airport)
                .then(|| pair[1].departure_airport.clone()),
            arriving_at_local: pair[0].arrival_time_local.clone(),
            departing_at_local: pair[1].departure_time_local.clone(),
            layover_minutes: None,
            layover: None,
            changes_airport: pair[1].departure_airport != pair[0].arrival_airport,
        })
        .map(with_layover)
        .collect();

    let flights: Vec<String> = raw
        .segments
        .iter()
        .map(|s| {
            format!(
                "{}{}",
                s.marketing_carrier_code.clone().unwrap_or_default(),
                s.flight_number.clone().unwrap_or_default()
            )
        })
        .collect();

    let origin = first.departure_airport.clone();
    let destination = last.arrival_airport.clone();
    Some(Leg {
        itinerary: strip(&origin, &destination, first, last, &connections),
        origin,
        destination,
        departing_at_local: first.departure_time_local.clone(),
        arriving_at_local: last.arrival_time_local.clone(),
        duration_minutes,
        duration: duration_minutes.map(crate::tools::duffel::human_duration),
        stops: (raw.segments.len() - 1) as u32,
        flights,
        connections,
    })
}

/// Fills in the wait, which is sound here for the same reason it is on the
/// Duffel side: both stamps belong to the one airport.
fn with_layover(mut stop: crate::tools::duffel::Connection) -> crate::tools::duffel::Connection {
    let minutes = crate::tools::duffel::minutes_between(&stop.arriving_at_local, &stop.departing_at_local);
    stop.layover_minutes = minutes;
    stop.layover = minutes.map(crate::tools::duffel::human_duration);
    stop
}

/// The same one-line strip Duffel legs draw, from Ignav's field names.
fn strip(
    origin: &str,
    destination: &str,
    first: &RawSegment,
    last: &RawSegment,
    connections: &[crate::tools::duffel::Connection],
) -> String {
    let mut parts = vec![crate::tools::duffel::stamped(origin, Some(&first.departure_time_local))];
    for stop in connections {
        let place = match &stop.departs_from {
            Some(onward) => format!("{}/{onward}", stop.airport),
            None => stop.airport.clone(),
        };
        parts.push(match &stop.layover {
            Some(wait) => format!("{place} {wait}"),
            None => place,
        });
    }
    parts.push(crate::tools::duffel::stamped(destination, Some(&last.arrival_time_local)));
    parts.join(crate::tools::duffel::HOP)
}

#[derive(serde::Deserialize)]
struct Response {
    #[serde(default)]
    itineraries: Vec<RawItinerary>,
}

/// `dates` has no default: a body without it is not a calendar, and
/// reading it as an empty range would say that no day has a fare.
#[derive(serde::Deserialize)]
struct CalendarResponse {
    dates: Vec<RawCalendarDay>,
}

#[derive(serde::Deserialize)]
struct RawCalendarDay {
    departure_date: String,
    #[serde(default)]
    return_date: Option<String>,
    #[serde(default)]
    price: Option<RawPrice>,
}

#[derive(serde::Deserialize)]
struct RawItinerary {
    price: RawPrice,
    #[serde(default)]
    outbound: Option<RawLeg>,
    #[serde(default)]
    inbound: Option<RawLeg>,
    #[serde(default)]
    bags: Option<RawBags>,
    #[serde(default)]
    requires_self_transfer: Option<bool>,
    #[serde(default)]
    ignav_id: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawPrice {
    #[serde(default)]
    amount: Option<f64>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawLeg {
    #[serde(default)]
    carrier: Option<String>,
    #[serde(default)]
    duration_minutes: Option<u32>,
    #[serde(default)]
    segments: Vec<RawSegment>,
}

#[derive(serde::Deserialize)]
struct RawSegment {
    #[serde(default)]
    marketing_carrier_code: Option<String>,
    #[serde(default)]
    flight_number: Option<String>,
    departure_airport: String,
    departure_time_local: String,
    arrival_airport: String,
    arrival_time_local: String,
    #[serde(default)]
    duration_minutes: Option<u32>,
}

#[derive(serde::Deserialize)]
struct RawBags {
    #[serde(default)]
    carry_on: Option<u32>,
    #[serde(default)]
    checked: Option<u32>,
}

/// Hands over where a flight already shown can actually be bought.
///
/// Registered alongside `search_flights` whenever Ignav is configured.
/// Unlike Duffel's hosted checkout, these links open the seller's own page
/// with the flight already selected.
pub struct BookingLinksTool {
    /// Ignav, for a row it found. `None` on an install with only Nuitee.
    pub client: Option<IgnavClient>,
    /// Nuitee, for a row it found: the airline's own page, asked for by
    /// the flights and times, with the price that page states.
    pub nuitee: Option<crate::tools::nuitee::NuiteeClient>,
    /// A Nuitee link draws on an allowance, so each request is recorded
    /// against whoever asked.
    pub store: crate::store::Store,
    pub account_id: i64,
    /// What this conversation was actually shown, which is the only record
    /// of the quoted price by the time a booking is asked for — that
    /// happens a turn later, when the per-request memo is already gone.
    pub shown: std::sync::Arc<crate::tools::shown::ShownFlights>,
    pub conversation_id: i64,
}

#[derive(Debug, serde::Deserialize)]
pub struct BookingLinksArgs {
    /// The `offer_id` of an Ignav or a Nuitee row already shown to the
    /// user. The name is Ignav's from when it was the only one; it stays
    /// because renaming an argument is a change to what the model is told.
    pub ignav_id: String,
}

impl rig::tool::Tool for BookingLinksTool {
    const NAME: &'static str = "flight_booking_links";
    type Error = IgnavError;
    type Args = BookingLinksArgs;
    type Output = BookingLinks;

    fn description(&self) -> String {
        "Where a flight you already showed can be bought. Pass the offer_id \
         of a row from search_flights whose source is 'ignav' or 'nuitee'. \
         A nuitee row has a link only when each leg is one direct flight, \
         and the link's price is the airline's own, which can be more than \
         the row said. Returns the \
         airline's own booking page and any resellers, each with their \
         price. An ignav link opens with the flight already selected; a \
         nuitee link opens the airline's search for those flights and dates. Call it only when the user says which flight \
         they want. The price is re-checked at this point, so read the notes: \
         a fare that has moved since you quoted it must be reported, not \
         glossed over. Does not work for Duffel rows — those use \
         create_booking_link."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "ignav_id": {"type": "string", "description": "offer_id of an ignav or nuitee row from search_flights"}
            },
            "required": ["ignav_id"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let at = std::time::Instant::now();
        // Refused before it costs anything. A 32-character hex id carried
        // across a turn by a model is the invented-ASIN problem again, and
        // a made-up one answers 404 only after the request is paid for.
        let Some(quoted) = self.shown.find(self.conversation_id, &args.ignav_id, at) else {
            let known = self.shown.offer_ids(self.conversation_id, at);
            tracing::warn!(
                ignav_id = %args.ignav_id,
                conversation_id = self.conversation_id,
                "booking link asked for an offer id this chat was never shown"
            );
            return Err(IgnavError::Decode {
                detail: match known.is_empty() {
                    true => "no flights have been shown in this chat recently, so there is \
                             nothing to book — search first, then offer a link for one of the \
                             rows that comes back"
                        .to_string(),
                    false => format!(
                        "{:?} is not an offer_id from this conversation's search results. Copy \
                         one exactly from the rows you were given — never retype or reconstruct \
                         it. Available: {}",
                        args.ignav_id,
                        known.join(", ")
                    ),
                },
            });
        };
        if quoted.source == Source::Nuitee {
            return self.nuitee_links(&quoted).await;
        }
        let Some(client) = self.client.as_ref().filter(|_| quoted.source == Source::Ignav) else {
            return Err(IgnavError::Decode {
                detail: format!(
                    "that row came from {:?}, which has no booking links here — tell the user \
                     to buy from the airline, or offer a Duffel booking link if one is available",
                    quoted.source
                ),
            });
        };

        let mut found = client.booking_links(&args.ignav_id).await.inspect_err(|e| {
            // Otherwise a failed lookup is visible only to the model, and
            // the only way anyone learns of it is a user pasting the reply.
            tracing::warn!(error = %e, ignav_id = %args.ignav_id, "booking link lookup failed");
        })?;

        // The price this chat was actually shown, kept by Rust rather than
        // recalled by the model.
        if let (quoted, Some(now)) = ((quoted.price, quoted.currency.clone()), found.price_now) {
            let (quoted, currency) = quoted;
            if (now - quoted).abs() >= 0.01 {
                let direction = if now > quoted { "risen" } else { "fallen" };
                found.notes.push(format!(
                    "the fare has {direction} since it was quoted: {quoted:.2} {currency} then, \
                     {now:.2} {} now — tell the user the new price plainly before they open the \
                     link, do not repeat the old one",
                    found.currency.clone().unwrap_or(currency.clone())
                ));
            }
        }
        Ok(found)
    }
}

impl BookingLinksTool {
    /// The airline's own page for a Nuitee row, and what that page asks.
    ///
    /// The row's price was Nuitee's, payable only through a checkout Scout
    /// does not have; the link's is the airline's. They are two prices for
    /// one flight, so the difference is worked out here and said, never
    /// left for the model to notice.
    async fn nuitee_links(&self, quoted: &Flight) -> Result<BookingLinks, IgnavError> {
        let named = format!(
            "{} {}",
            quoted.airline,
            quoted.legs.iter().flat_map(|leg| leg.flights.iter().cloned()).collect::<Vec<_>>().join(", ")
        );
        let Some(nuitee) = self.nuitee.as_ref() else {
            return Err(IgnavError::Said(format!(
                "there is no link for {named} here — tell the user to buy it from the airline"
            )));
        };
        let adults = crate::tools::nuitee::NuiteeClient::party_of(&quoted.offer_id);
        let asked = nuitee.booking_links(quoted, adults).await;
        // A refusal is made before any request; everything else was one.
        if !matches!(asked, Err(crate::tools::nuitee::NuiteeError::Refused(_))) {
            crate::tools::duffel::note_request(self.store.clone(), self.account_id, crate::store::Store::NUITEE_LINKS)
                .await;
        }
        let links = asked.map_err(|e| {
            tracing::warn!(error = %e, offer_id = %quoted.offer_id, "nuitee booking link lookup failed");
            IgnavError::Said(format!(
                "no link could be had for {named}: {e}. Tell the user to buy it from the airline, \
                 and give the airline and flight numbers"
            ))
        })?;
        if links.is_empty() {
            return Err(IgnavError::Said(format!(
                "the airline gave no link for {named} — tell the user to buy it from the airline, and \
                 give the airline and flight numbers"
            )));
        }

        let mut options: Vec<BookingOption> = links
            .into_iter()
            .map(|link| BookingOption {
                provider: link.seller,
                provider_type: "airline".to_string(),
                fare_name: link.fare_name,
                price: Some(link.price),
                currency: Some(link.currency),
                url: link.url,
            })
            .collect();
        options.sort_by(|a, b| a.price.unwrap_or(f64::MAX).total_cmp(&b.price.unwrap_or(f64::MAX)));
        let (now, currency) = (options[0].price, options[0].currency.clone());

        let mut notes = Vec::new();
        if let (Some(now), Some(currency)) = (now, currency.as_deref()) {
            if !currency.eq_ignore_ascii_case(&quoted.currency) {
                notes.push(format!(
                    "the airline's page states {now:.2} {currency}, and the row said {:.2} {} — two \
                     currencies, so give the airline's price as it is and do not compare them",
                    quoted.price, quoted.currency
                ));
            } else if (now - quoted.price).abs() >= 0.01 {
                let (direction, gap) =
                    if now > quoted.price { ("more", now - quoted.price) } else { ("less", quoted.price - now) };
                notes.push(format!(
                    "the airline's own page asks {now:.2} {currency}, which is {gap:.2} {direction} than \
                     the {:.2} the row said — the row's price was Nuitee's and cannot be paid here, so \
                     tell the user the airline's price plainly before they open the link, and do not \
                     repeat the old one",
                    quoted.price
                ));
            }
        }
        notes.push(
            "the link opens the airline's search for these flights and dates; the user picks the flight there"
                .to_string(),
        );
        Ok(BookingLinks { price_now: now, currency, self_transfer: quoted.self_transfer, options, notes })
    }
}

#[cfg(test)]
mod booking_tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> IgnavClient {
        IgnavClient::new(reqwest::Client::new(), "key".to_string(), server.uri())
            .with_market("nl")
    }

    /// Two sellers for one flight, at different prices — which is the
    /// normal case and the reason this endpoint is worth calling.
    fn options(searched: f64, airline: f64, ota: f64) -> serde_json::Value {
        json!({
            "itinerary": {
                "price": {"amount": searched, "currency": "EUR", "status": "verified"},
                "outbound": {"carrier": "Transavia", "duration_minutes": 185, "segments": [{
                    "marketing_carrier_code": "HV", "flight_number": "5955",
                    "departure_airport": "AMS", "departure_time_local": "2026-09-14T17:40:00",
                    "arrival_airport": "LIS", "arrival_time_local": "2026-09-14T19:45:00",
                    "duration_minutes": 185
                }]},
                "requires_self_transfer": false
            },
            "booking_options": [{
                "legs": [0],
                "links": [
                    {"provider_name": "Gotogate", "provider_type": "third_party",
                     "fare_name": "Basic", "price": {"amount": ota, "currency": "EUR", "status": "verified"},
                     "url": "https://www.gotogate.com/x"},
                    {"provider_name": "Transavia", "provider_type": "airline",
                     "fare_name": "Basic", "price": {"amount": airline, "currency": "EUR", "status": "verified"},
                     "url": "https://www.transavia.com/y"}
                ]
            }]
        })
    }

    /// The direct Transavia return from Nuitee's sandbox, as a search for
    /// one adult would have shown it, and a tool that knows only Nuitee.
    fn a_nuitee_row(server: &MockServer) -> (BookingLinksTool, Flight) {
        let mut flight = crate::tools::nuitee::parse_rates(
            include_str!("nuitee_fixtures/return_direct.json"),
            "EUR",
        )
        .unwrap()
        .remove(0);
        flight.offer_id.push_str(".1");
        let shown = std::sync::Arc::new(crate::tools::shown::ShownFlights::default());
        shown.remember(7, vec![flight.clone()], std::time::Instant::now());
        let tool = BookingLinksTool {
            client: Some(client(server)),
            nuitee: Some(crate::tools::nuitee::NuiteeClient::new(
                reqwest::Client::new(),
                "sand_k".to_string(),
                server.uri(),
            )),
            store: crate::store::Store::open(tempfile::tempdir().unwrap().keep().join("t.duckdb")).unwrap(),
            account_id: 1,
            shown,
            conversation_id: 7,
        };
        (tool, flight)
    }

    fn links_logged(tool: &BookingLinksTool) -> i64 {
        tool.store
            .requests_of_kind("2000-01-01 00:00:00", crate::store::Store::NUITEE_LINKS, None)
            .unwrap()
            .values()
            .sum()
    }

    #[tokio::test]
    async fn a_nuitee_row_asks_nuitee_for_the_airlines_page_and_says_what_it_asks() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/flights/booking-links"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(include_str!("nuitee_fixtures/booking_links.json"), "application/json"),
            )
            .expect(1)
            .mount(&server)
            .await;
        // Ignav is configured and must not be asked about a row it never found.
        Mock::given(method("POST"))
            .and(path("/fares/booking-links"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let (tool, flight) = a_nuitee_row(&server);

        let found = rig::tool::Tool::call(&tool, BookingLinksArgs { ignav_id: flight.offer_id.clone() }).await.unwrap();

        assert_eq!(found.price_now, Some(133.0));
        assert_eq!(found.options.len(), 1);
        assert_eq!(found.options[0].provider, "Transavia");
        assert!(found.options[0].url.starts_with("https://www.transavia.com/"));
        // The row said 111.67; the page asks 133. Both, and the gap, in Rust.
        assert!(
            found.notes.iter().any(|n| n.contains("133.00") && n.contains("111.67") && n.contains("21.33 more")),
            "{:?}",
            found.notes
        );
        assert_eq!(links_logged(&tool), 1);
    }

    #[tokio::test]
    async fn a_nuitee_row_with_a_connection_is_refused_unasked_and_named() {
        let server = MockServer::start().await;
        let (tool, _) = a_nuitee_row(&server);
        let mut flight = crate::tools::nuitee::parse_rates(
            include_str!("nuitee_fixtures/one_way_connection.json"),
            "EUR",
        )
        .unwrap()
        .remove(0);
        flight.offer_id.push_str(".2");
        tool.shown.remember(7, vec![flight.clone()], std::time::Instant::now());

        let refused = rig::tool::Tool::call(&tool, BookingLinksArgs { ignav_id: flight.offer_id.clone() })
            .await
            .unwrap_err()
            .to_string();

        assert!(refused.contains("ND5698") && refused.contains("direct flights only"), "{refused}");
        assert!(server.received_requests().await.unwrap().is_empty(), "nothing was asked");
        assert_eq!(links_logged(&tool), 0, "and nothing was drawn from the allowance");
    }

    #[tokio::test]
    async fn a_spent_allowance_of_links_is_said_as_that() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/flights/booking-links"))
            .respond_with(ResponseTemplate::new(402).set_body_json(json!({"error": {"code": 402}})))
            .mount(&server)
            .await;
        let (tool, flight) = a_nuitee_row(&server);

        let refused = rig::tool::Tool::call(&tool, BookingLinksArgs { ignav_id: flight.offer_id.clone() })
            .await
            .unwrap_err()
            .to_string();

        assert!(refused.contains("allowance") && refused.contains("HV5955"), "{refused}");
        assert!(!refused.contains("ignav"), "Ignav was not asked and did not answer: {refused}");
        assert_eq!(links_logged(&tool), 1, "it was a request, and Nuitee answered it");
    }

    #[tokio::test]
    async fn a_booking_lookup_asks_by_id_and_puts_the_airline_first() {
        // Booking direct is the safer default: one party to deal with when
        // the flight changes, and no OTA between the traveller and the
        // airline. Cheaper elsewhere is worth saying, not worth silently
        // preferring.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/booking-links"))
            // Just the id: adding `market` here is a 400 from the real API,
            // since the id already carries the search's market. The first
            // version of this test asserted the opposite and passed.
            .and(body_json(json!({"ignav_id": "abc123"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(options(118.0, 121.0, 118.0)))
            .expect(1)
            .mount(&server)
            .await;

        let found = client(&server).booking_links("abc123").await.unwrap();
        assert_eq!(found.options[0].provider, "Transavia");
        assert_eq!(found.options[0].provider_type, "airline");
        assert_eq!(found.options[1].provider, "Gotogate");
        assert_eq!(found.price_now, Some(118.0));
        assert_eq!(found.currency.as_deref(), Some("EUR"));
    }

    #[tokio::test]
    async fn a_cheaper_third_party_is_pointed_out_rather_than_buried() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(options(118.0, 140.0, 118.0)))
            .mount(&server)
            .await;

        let found = client(&server).booking_links("abc123").await.unwrap();
        assert!(
            found.notes.iter().any(|n| n.contains("Gotogate") && n.contains("118")),
            "the cheaper seller must be named with its price, got: {:?}",
            found.notes
        );
        // Still airline-first in the list; the note carries the trade-off.
        assert_eq!(found.options[0].provider_type, "airline");
    }

    #[tokio::test]
    async fn a_self_transfer_itinerary_still_says_so_at_booking_time() {
        let server = MockServer::start().await;
        let mut body = options(90.0, 90.0, 95.0);
        body["itinerary"]["requires_self_transfer"] = json!(true);
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;

        let found = client(&server).booking_links("abc123").await.unwrap();
        assert!(found.self_transfer);
        assert!(
            found.notes.iter().any(|n| n.contains("separate tickets")),
            "got: {:?}",
            found.notes
        );
    }

    #[tokio::test]
    async fn a_fare_that_moved_since_it_was_quoted_is_reported_not_glossed_over() {
        // The lookup refreshes the itinerary, so the number the user was
        // shown a minute ago can be wrong by the time they tap the link.
        // The old price comes from Rust's own memo, never from the model.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(options(139.0, 139.0, 145.0)))
            .mount(&server)
            .await;

        let shown = std::sync::Arc::new(crate::tools::shown::ShownFlights::default());
        let quoted = crate::tools::duffel::Flight {
            offer_id: "abc123".to_string(),
            source: Source::Ignav,
            price_status: PriceStatus::Approximate,
            self_transfer: false,
            airline: "Transavia".to_string(),
            price: 118.0,
            currency: "EUR".to_string(),
            legs: Vec::new(),
            total_minutes: None,
            total_duration: None,
            checked_bags: None,
            carry_on_bags: None,
            expires_at: None,
        };
        shown.remember(7, vec![quoted], std::time::Instant::now());

        let tool = BookingLinksTool {
            client: Some(client(&server)),
            nuitee: None,
            store: crate::store::Store::open(tempfile::tempdir().unwrap().keep().join("t.duckdb")).unwrap(),
            account_id: 1,
            shown,
            conversation_id: 7,
        };
        let found = rig::tool::Tool::call(
            &tool,
            BookingLinksArgs { ignav_id: "abc123".to_string() },
        )
        .await
        .unwrap();

        assert!(
            found.notes.iter().any(|n| n.contains("118") && n.contains("139") && n.contains("risen")),
            "both prices and the direction must be stated, got: {:?}",
            found.notes
        );
    }

    #[tokio::test]
    async fn an_unchanged_fare_needs_no_warning() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(options(118.0, 118.0, 125.0)))
            .mount(&server)
            .await;

        let shown = std::sync::Arc::new(crate::tools::shown::ShownFlights::default());
        shown.remember(
            7,
            vec![crate::tools::duffel::Flight {
                offer_id: "abc123".to_string(),
                source: Source::Ignav,
                price_status: PriceStatus::Approximate,
                self_transfer: false,
                airline: "Transavia".to_string(),
                price: 118.0,
                currency: "EUR".to_string(),
                legs: Vec::new(),
                total_minutes: None,
                total_duration: None,
                checked_bags: None,
                carry_on_bags: None,
                expires_at: None,
            }],
            std::time::Instant::now(),
        );

        let tool = BookingLinksTool {
            client: Some(client(&server)),
            nuitee: None,
            store: crate::store::Store::open(tempfile::tempdir().unwrap().keep().join("t.duckdb")).unwrap(),
            account_id: 1,
            shown,
            conversation_id: 7,
        };
        let found =
            rig::tool::Tool::call(&tool, BookingLinksArgs { ignav_id: "abc123".to_string() })
                .await
                .unwrap();
        assert!(
            !found.notes.iter().any(|n| n.contains("risen") || n.contains("fallen")),
            "got: {:?}",
            found.notes
        );
    }

    #[tokio::test]
    async fn a_lookup_that_fails_says_so_rather_than_returning_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(404).set_body_string("unknown id"))
            .mount(&server)
            .await;
        let err = client(&server).booking_links("gone").await.unwrap_err();
        assert!(matches!(err, IgnavError::Api { status: 404, .. }), "got: {err}");
    }
}

#[cfg(test)]
mod live {
    //! Ignored by default: needs `IGNAV_API_KEY` and network.
    use super::*;
    use crate::tools::duffel::FlightQuery;

    #[tokio::test]
    #[ignore]
    async fn searches_a_real_route() {
        let key = std::env::var("IGNAV_API_KEY").expect("IGNAV_API_KEY");
        let client = IgnavClient::new(reqwest::Client::new(), key, IGNAV_API_BASE.to_string())
            .with_market(&std::env::var("SCOUT_PROBE_MARKET").unwrap_or_else(|_| "US".into()));
        let query = FlightQuery {
            origin: std::env::var("SCOUT_PROBE_ORIGIN").unwrap_or_else(|_| "AMS".into()),
            destination: std::env::var("SCOUT_PROBE_DESTINATION").unwrap_or_else(|_| "LIS".into()),
            departure_date: std::env::var("SCOUT_PROBE_DATE")
                .unwrap_or_else(|_| "2026-09-14".into()),
            return_date: std::env::var("SCOUT_PROBE_RETURN").ok(),
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        };

        let flights = client.search(&query).await.unwrap();
        println!("LIVE ignav fares={}", flights.len());
        for f in flights.iter().take(5) {
            println!(
                "  {:>8.2} {} {:?} {:<24} {:?} bags(c={:?} h={:?}) self={}",
                f.price, f.currency, f.price_status, f.airline, f.total_duration,
                f.carry_on_bags, f.checked_bags, f.self_transfer
            );
            for leg in &f.legs {
                println!("    {}", leg.itinerary);
            }
        }

        assert!(!flights.is_empty(), "a busy route should return fares");
        let f = &flights[0];
        assert!(f.price > 0.0);
        assert_eq!(f.source, Source::Ignav);
        assert!(!f.price_status.is_bookable(), "ignav never sells a bookable price");
        assert!(!f.airline.is_empty(), "carrier did not parse");
        assert!(!f.legs.is_empty(), "outbound leg did not parse");
        assert_eq!(f.legs[0].origin, query.origin, "segment airports did not parse");
        assert!(f.legs[0].duration_minutes.is_some(), "duration did not parse");
        assert!(f.legs[0].itinerary.contains('✈'), "strip did not draw: {}", f.legs[0].itinerary);

        // Where the cheapest one can actually be bought.
        let found = client.booking_links(&f.offer_id).await.unwrap();
        println!(
            "LIVE booking links for {} — now {:?} {:?}, self_transfer={}",
            f.offer_id, found.price_now, found.currency, found.self_transfer
        );
        for o in &found.options {
            println!(
                "  {:<14} {:<12} {:?} {:?}\n      {}",
                o.provider, o.provider_type, o.fare_name, o.price, o.url
            );
        }
        for n in &found.notes {
            println!("  note: {n}");
        }
        assert!(!found.options.is_empty(), "a bookable fare should have somewhere to buy it");
        assert!(found.options.iter().all(|o| o.url.starts_with("http")), "links must be real URLs");

        // The production path with only this provider configured, so the
        // grouping can be seen on real fares.
        let dir = tempfile::tempdir().unwrap();
        let tool = crate::tools::duffel::FlightSearchTool {
            duffel: None,
            store: crate::store::Store::open(dir.path().join("probe.duckdb")).unwrap(),
            nuitee: None,
            account_id: 1,
            budget: std::sync::Arc::new(crate::tools::budget::FlightBudget::default()),
            shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
            rankable: Default::default(),
            run_id: 1,
            conversation_id: 1,
            ignav: Some(client.clone()),
        };
        let out = rig::tool::Tool::call(&tool, query).await.unwrap();
        println!("\nLIVE picks for {} (of {} compared)", out.route, out.found);
        for (label, group) in [
            ("Cheapest", &out.picks.cheapest),
            ("Fastest", &out.picks.fastest),
            ("Best balance", &out.picks.balanced),
        ] {
            for f in group {
                println!(
                    "  {label:<13} {:>7.2} {} {:>8}  {:<22} {:?}",
                    f.price, f.currency, f.total_duration.clone().unwrap_or_default(),
                    f.airline, f.price_status
                );
            }
        }
        for n in &out.notes {
            println!("  note: {n}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::FlightQuery;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> IgnavClient {
        IgnavClient::new(reqwest::Client::new(), "key".to_string(), server.uri())
    }

    fn query() -> FlightQuery {
        FlightQuery {
            origin: "SFO".to_string(),
            destination: "JFK".to_string(),
            departure_date: "2026-09-05".to_string(),
            return_date: None,
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    /// The response shape from Ignav's own documentation.
    fn one_itinerary(amount: f64, status: &str) -> serde_json::Value {
        json!({
            "origin": "SFO", "destination": "JFK", "departure_date": "2026-09-05",
            "itineraries": [{
                "price": {"amount": amount, "currency": "USD", "status": status},
                "outbound": {
                    "carrier": "American Airlines",
                    "duration_minutes": 330,
                    "segments": [{
                        "marketing_carrier_code": "AA",
                        "flight_number": "100",
                        "operating_carrier_name": "American Airlines",
                        "departure_airport": "SFO",
                        "departure_time_local": "2026-09-05T08:00:00",
                        "departure_timezone": "America/Los_Angeles",
                        "departure_time_utc": "2026-09-05T15:00:00Z",
                        "arrival_airport": "JFK",
                        "arrival_time_local": "2026-09-05T16:30:00",
                        "arrival_timezone": "America/New_York",
                        "arrival_time_utc": "2026-09-05T20:30:00Z",
                        "duration_minutes": 330,
                        "aircraft": "Boeing 777"
                    }]
                },
                "cabin_class": "economy",
                "bags": {"carry_on": 1, "checked": 0},
                "requires_self_transfer": false,
                "ignav_id": "5e4fcd2f1dc340649eb19f6ee2afb57a"
            }]
        })
    }

    #[tokio::test]
    async fn a_one_way_search_maps_onto_the_shape_the_ranking_speaks() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/one-way"))
            .and(header("X-Api-Key", "key"))
            .and(body_json(json!({
                "origin": "SFO", "destination": "JFK", "departure_date": "2026-09-05",
                // Always sent; US is Ignav's own default and ours.
                "market": "US"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(one_itinerary(299.0, "verified")))
            .expect(1)
            .mount(&server)
            .await;

        let flights = client(&server).search(&query()).await.unwrap();
        assert_eq!(flights.len(), 1);
        let f = &flights[0];
        assert_eq!(f.source, Source::Ignav);
        // Verified is still not bookable: it is a price somewhere else.
        assert_eq!(f.price_status, PriceStatus::Approximate);
        assert_eq!(f.price, 299.0);
        assert_eq!(f.currency, "USD");
        assert_eq!(f.airline, "American Airlines");
        assert_eq!(f.offer_id, "5e4fcd2f1dc340649eb19f6ee2afb57a");
        assert_eq!(f.total_minutes, Some(330));
        assert_eq!(f.carry_on_bags, Some(1));
        assert_eq!(f.checked_bags, Some(0));
        assert_eq!(f.legs.len(), 1);
        assert_eq!(f.legs[0].origin, "SFO");
        assert_eq!(f.legs[0].destination, "JFK");
        assert_eq!(f.legs[0].flights, vec!["AA100"]);
        assert_eq!(f.legs[0].itinerary, "SFO 08:00 05.09 ✈ JFK 16:30 05.09");
    }

    #[tokio::test]
    async fn the_market_is_sent_so_fares_come_back_in_the_travellers_currency() {
        // Measured live: without a market, Ignav answers in USD while
        // Duffel answers in EUR — and the currency guard in rank() then
        // drops every Ignav row, so the whole provider silently does
        // nothing. The market is what makes the two comparable at all.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_json(json!({
                "origin": "SFO", "destination": "JFK",
                "departure_date": "2026-09-05", "market": "NL"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(one_itinerary(299.0, "verified")))
            .expect(1)
            .mount(&server)
            .await;

        client(&server).with_market("nl").search(&query()).await.unwrap();
    }

    #[tokio::test]
    async fn an_unverified_price_is_marked_weaker_than_a_verified_one() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(one_itinerary(199.0, "unverified")),
            )
            .mount(&server)
            .await;
        let flights = client(&server).search(&query()).await.unwrap();
        assert_eq!(flights[0].price_status, PriceStatus::Unconfirmed);
    }

    #[tokio::test]
    async fn a_round_trip_goes_to_the_round_trip_endpoint_and_keeps_both_legs() {
        let server = MockServer::start().await;
        let mut body = one_itinerary(542.0, "verified");
        body["itineraries"][0]["inbound"] = json!({
            "carrier": "American Airlines",
            "duration_minutes": 380,
            "segments": [{
                "marketing_carrier_code": "AA", "flight_number": "101",
                "departure_airport": "JFK", "departure_time_local": "2026-09-12T18:00:00",
                "arrival_airport": "SFO", "arrival_time_local": "2026-09-12T21:20:00",
                "duration_minutes": 380
            }]
        });
        Mock::given(method("POST"))
            .and(path("/fares/round-trip"))
            .and(body_json(json!({
                "origin": "SFO", "destination": "JFK", "market": "US",
                "departure_date": "2026-09-05", "return_date": "2026-09-12"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;

        let mut q = query();
        q.return_date = Some("2026-09-12".to_string());
        let flights = client(&server).search(&q).await.unwrap();
        assert_eq!(flights[0].legs.len(), 2);
        assert_eq!(flights[0].legs[1].origin, "JFK");
        assert_eq!(flights[0].total_minutes, Some(330 + 380));
    }

    #[tokio::test]
    async fn a_self_transfer_itinerary_is_flagged_because_the_risk_is_the_travellers() {
        // Two tickets: collect the bags, check in again, and no protection
        // when the first leg runs late. Duffel never returns these, so the
        // flag only ever comes from here.
        let server = MockServer::start().await;
        let mut body = one_itinerary(180.0, "verified");
        body["itineraries"][0]["requires_self_transfer"] = json!(true);
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;

        let flights = client(&server).search(&query()).await.unwrap();
        assert!(flights[0].self_transfer);
    }

    #[tokio::test]
    async fn a_fare_with_no_usable_price_is_dropped_rather_than_priced_at_zero() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": [
                {"price": {"currency": "USD", "status": "verified"}, "ignav_id": "a"},
                {"price": {"amount": 0, "currency": "USD", "status": "verified"}, "ignav_id": "b"},
                {"price": {"amount": 250, "currency": "USD", "status": "verified"},
                 "outbound": {"carrier": "X", "duration_minutes": 100, "segments": []},
                 "ignav_id": "c"}
            ]})))
            .mount(&server)
            .await;

        let ids: Vec<String> =
            client(&server).search(&query()).await.unwrap().into_iter().map(|f| f.offer_id).collect();
        assert_eq!(ids, vec!["c"], "a free flight is a missing price, not a bargain");
    }

    #[tokio::test]
    async fn no_fares_is_an_empty_list_and_an_error_is_an_error() {
        // Ignav's own checklist: "An empty itineraries array is a valid
        // successful response, not an error."
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": []})))
            .mount(&server)
            .await;
        assert!(client(&server).search(&query()).await.unwrap().is_empty());

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
            .mount(&server)
            .await;
        let err = client(&server).search(&query()).await.unwrap_err();
        assert!(matches!(err, IgnavError::Api { status: 401, .. }), "got: {err}");
    }

    fn date(text: &str) -> chrono::NaiveDate {
        chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    /// Three dates as Ignav's documentation writes them: one priced and
    /// unverified, one with no price, one verified.
    fn three_dates() -> serde_json::Value {
        json!({"observed_at": "2026-09-01T10:00:00Z", "dates": [
            {"departure_date": "2026-09-04", "status": "priced",
             "price": {"amount": 120.5, "currency": "EUR", "status": "unverified"}},
            {"departure_date": "2026-09-05", "status": "no_price", "price": null},
            {"departure_date": "2026-09-06", "status": "priced",
             "price": {"amount": 99.0, "currency": "EUR", "status": "verified"}}
        ]})
    }

    #[tokio::test]
    async fn a_calendar_is_one_request_for_a_range_and_each_date_says_what_its_price_is() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .and(header("X-Api-Key", "key"))
            .and(body_json(json!({
                "origin": "SFO", "destination": "JFK", "market": "NL",
                "departure_date_range": {"start": "2026-09-04", "end": "2026-09-06"}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(three_dates()))
            .expect(1)
            .mount(&server)
            .await;

        let days = client(&server).with_market("nl").cheapest_dates(&query(), date("2026-09-04"), date("2026-09-06")).await.unwrap();

        assert_eq!(days.len(), 3);
        assert_eq!(
            days[0],
            CalendarDay {
                date: "2026-09-04".into(),
                return_date: None,
                cheapest: Some(120.5),
                currency: Some("EUR".into()),
                // The weakest claim either provider makes.
                price_status: Some(PriceStatus::Unconfirmed),
            }
        );
        // A date that was checked and has no fare: an answer, with no price.
        assert_eq!((days[1].date.as_str(), days[1].cheapest, days[1].price_status), ("2026-09-05", None, None));
        // Verified is still a price elsewhere, as it is on an exact search.
        assert_eq!(days[2].price_status, Some(PriceStatus::Approximate));
    }

    #[tokio::test]
    async fn a_round_trip_is_asked_as_a_stay_and_the_filters_go_as_the_exact_search_sends_them() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .and(body_json(json!({
                "origin": "SFO", "destination": "JFK", "market": "US",
                "departure_date_range": {"start": "2026-09-02", "end": "2026-09-08"},
                "stay_days": 7, "cabin_class": "business", "max_stops": 0, "adults": 2
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": [
                {"departure_date": "2026-09-02", "return_date": "2026-09-09", "status": "priced",
                 "price": {"amount": 800.0, "currency": "USD", "status": "unverified"}}
            ]})))
            .expect(1)
            .mount(&server)
            .await;

        let mut there_and_back = query();
        there_and_back.return_date = Some("2026-09-12".to_string());
        there_and_back.cabin_class = Some(" Business ".to_string());
        there_and_back.max_connections = Some(0);
        there_and_back.adults = Some(2);
        let days = client(&server).cheapest_dates(&there_and_back, date("2026-09-02"), date("2026-09-08")).await.unwrap();

        assert_eq!(days[0].return_date.as_deref(), Some("2026-09-09"), "each date's own return");
    }

    #[tokio::test]
    async fn a_price_that_is_no_amount_or_has_no_currency_is_no_price() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": [
                {"departure_date": "2026-09-04", "price": {"amount": 0.0, "currency": "EUR"}},
                {"departure_date": "2026-09-05", "price": {"amount": 90.0, "currency": " "}},
                {"departure_date": "2026-09-06"}
            ]})))
            .mount(&server)
            .await;
        let days = client(&server).cheapest_dates(&query(), date("2026-09-04"), date("2026-09-06")).await.unwrap();
        assert!(days.iter().all(|d| d.cheapest.is_none() && d.currency.is_none() && d.price_status.is_none()), "{days:?}");
    }

    #[tokio::test]
    async fn a_calendar_that_could_not_be_completed_or_read_is_an_error_and_never_an_empty_range() {
        // 424 is Ignav's "unable_to_complete_request": the whole range, unbilled.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(424).set_body_string(r#"{"error":"unable_to_complete_request"}"#))
            .mount(&server)
            .await;
        let err = client(&server).cheapest_dates(&query(), date("2026-09-04"), date("2026-09-06")).await.unwrap_err();
        assert!(matches!(&err, IgnavError::Api { status: 424, body } if body.contains("unable_to_complete_request")), "got: {err}");

        // A 200 that is not a calendar: no `dates` at all.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": []})))
            .mount(&server)
            .await;
        let err = client(&server).cheapest_dates(&query(), date("2026-09-04"), date("2026-09-06")).await.unwrap_err();
        assert!(matches!(err, IgnavError::Decode { .. }), "got: {err}");
    }

    #[tokio::test]
    async fn a_range_ignav_would_refuse_never_reaches_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200)).expect(0).mount(&server).await;
        let ignav = client(&server);
        // 32 days, and a range that ends before it starts.
        for (start, end) in [("2026-09-01", "2026-10-02"), ("2026-09-06", "2026-09-04")] {
            let err = ignav.cheapest_dates(&query(), date(start), date(end)).await.unwrap_err();
            assert!(matches!(err, IgnavError::Decode { .. }), "{start}..{end}: {err}");
        }
    }
}
