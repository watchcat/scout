//! Fare search through the Nuitee (LiteAPI) flights API.
//!
//! The third source beside Duffel and Ignav. Its price is live inside its own
//! system, but payable only through its own prebook and payment, which Scout
//! does not have — so every flight from here is marked `Live`, never
//! bookable, and the ranking says "from" wherever one appears. Measured in
//! the sandbox, the airline's own page asked a fifth more for the same
//! flights.
//!
//! An empty answer needs no trust: Nuitee answers its own upstream failures
//! and timeouts with HTTP 200 and no journeys, the same shape as a day on
//! which nothing flies. The two cannot be told apart, so an empty answer is
//! read as no flights and the silence is written down, not raised.

use crate::retry::SendWithRetry;
use crate::tools::duffel::{Flight, Leg, PriceStatus, Source};

pub const NUITEE_API_BASE: &str = "https://api.liteapi.travel/v3.0";

/// The largest answer read whole. The biggest measured in the sandbox was
/// 1.8 MB, so at 8 MB the provider is not answering but flooding.
const MAX_BODY_BYTES: u64 = 8 * 1024 * 1024;

/// The most links kept from one answer. One fare brand each is what the
/// docs describe; a reply has no use for more than a handful.
const MAX_LINKS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum NuiteeError {
    #[error("nuitee request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("nuitee api error (status {status}): {body}")]
    Api { status: u16, body: String },
    #[error("nuitee returned an unexpected response: {detail}")]
    Decode { detail: String },
    /// Refused here, before any request was made.
    #[error("{0}")]
    Refused(String),
    /// HTTP 402 to a request for links: the account's allowance is spent.
    /// Apart from `Refused` because this one did reach Nuitee.
    #[error("Nuitee's allowance of booking links is used up")]
    OutOfLinks,
}

/// Nuitee flight search: live prices, and the airline's own link on request.
#[derive(Clone)]
pub struct NuiteeClient {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    /// Two-letter market whose fares come back, e.g. `NL`. Sent only when
    /// set; without it Nuitee prices in its own default market.
    country: Option<String>,
    /// The currency every search is asked in. Euros until told otherwise, so
    /// its rows compare against Duffel's.
    currency: String,
}

impl NuiteeClient {
    /// Euros and no country until told otherwise.
    pub fn new(http: reqwest::Client, api_key: String, base_url: String) -> Self {
        Self { http, api_key, base_url, country: None, currency: "EUR".to_string() }
    }

    /// Sets the market, e.g. `NL`. Two letters, uppercased; anything else is
    /// not a market and leaves the client as it was.
    pub fn with_market(mut self, country: &str) -> Self {
        let country = country.trim().to_ascii_uppercase();
        if country.len() == 2 && country.chars().all(|c| c.is_ascii_alphabetic()) {
            self.country = Some(country);
        }
        self
    }

    /// Sets the currency searches are asked in. Three ASCII letters,
    /// uppercased; anything else leaves the client as it was.
    pub fn with_currency(mut self, currency: &str) -> Self {
        let currency = currency.trim().to_ascii_uppercase();
        if currency.len() == 3 && currency.chars().all(|c| c.is_ascii_alphabetic()) {
            self.currency = currency;
        }
        self
    }

    pub fn currency(&self) -> &str {
        &self.currency
    }

    /// A key that starts `sand_`: its flights are invented.
    pub fn is_sandbox(&self) -> bool {
        self.api_key.starts_with("sand_")
    }

    /// Fares for one journey, cheapest offer each.
    pub async fn search(
        &self,
        query: &crate::tools::duffel::FlightQuery,
    ) -> Result<Vec<Flight>, NuiteeError> {
        // Rejected before the request for the same reason as the other two
        // providers: a search costs money whether or not the codes were real.
        query.validate().map_err(|e| NuiteeError::Refused(e.to_string()))?;

        let resp = self
            .http
            .post(format!("{}/flights/rates", self.base_url))
            .header("X-API-Key", &self.api_key)
            .header("Accept", "application/json")
            .json(&self.search_body(query))
            .send_with_retry("nuitee")
            .await?;
        let (status, text) = read_body(resp).await?;
        if !status.is_success() {
            return Err(NuiteeError::Api {
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        let mut flights = parse_rates(&text, &self.currency)?;
        // The party travels in the id, because a link is asked for a turn
        // later, when nothing else remembers how many were flying.
        let adults = query.adults.unwrap_or(1);
        for flight in &mut flights {
            flight.offer_id = format!("{}{PARTY_MARK}{adults}", flight.offer_id);
        }
        Ok(flights)
    }

    /// How many adults a flight from [`search`](Self::search) was priced
    /// for: read back from its id, one where it does not say.
    pub fn party_of(offer_id: &str) -> u32 {
        offer_id
            .rsplit_once(PARTY_MARK)
            .and_then(|(_, n)| n.parse::<u32>().ok())
            .filter(|n| (1..=9).contains(n))
            .unwrap_or(1)
    }

    /// Where a flight found earlier can be bought, on the airline's own site.
    ///
    /// Direct flights only: the endpoint takes one segment per direction and
    /// has no notion of a connection, so a journey with one is refused before
    /// any request is made.
    pub async fn booking_links(&self, flight: &Flight, adults: u32) -> Result<Vec<AirlineLink>, NuiteeError> {
        if flight.legs.len() > 2 {
            return Err(NuiteeError::Refused(format!(
                "{} has {} legs, and Nuitee gives links for an outbound and a return at most",
                describe(flight),
                flight.legs.len()
            )));
        }
        if flight.legs.is_empty() {
            return Err(NuiteeError::Refused(format!(
                "{} names no legs, so no booking link can be asked for",
                describe(flight)
            )));
        }
        if flight.legs.iter().any(|leg| leg.flights.len() > 1) {
            return Err(NuiteeError::Refused(format!(
                "{} has a connection, and Nuitee gives links for direct flights only",
                describe(flight)
            )));
        }
        let mut segments = Vec::new();
        for (index, leg) in flight.legs.iter().enumerate() {
            // The carrier is the first two characters of the marketing flight
            // number, e.g. `HV` of `HV5955`.
            let full = leg.flights.first().ok_or_else(|| unreadable(flight))?;
            // Two letters or digits and then a number, or it is not a flight
            // number this endpoint can be asked about: a longer code would
            // be cut in the wrong place and a wrong flight asked for.
            let (carrier, number) = full
                .get(..2)
                .zip(full.get(2..))
                .filter(|(carrier, number)| {
                    carrier.chars().all(|c| c.is_ascii_alphanumeric())
                        && !number.is_empty()
                        && number.chars().all(|c| c.is_ascii_digit())
                })
                .ok_or_else(|| unreadable(flight))?;
            segments.push(serde_json::json!({
                "direction": if index == 0 { "OUTBOUND" } else { "INBOUND" },
                "originCode": leg.origin,
                "destinationCode": leg.destination,
                "departureTime": leg.departing_at_local,
                "carrier": {"marketingCode": carrier},
                "flight": {"marketingNumber": number},
            }));
        }
        let mut body = serde_json::json!({"segments": segments, "parameters": {"adults": adults}});
        if let Some(country) = &self.country {
            body["market"] = serde_json::json!(country);
        }

        let resp = self
            .http
            .post(format!("{}/flights/booking-links", self.base_url))
            .header("X-API-Key", &self.api_key)
            .header("Accept", "application/json")
            .json(&body)
            .send_with_retry("nuitee")
            .await?;
        let (status, text) = read_body(resp).await?;
        // Not an API error in the usual sense: the account simply has no
        // links left to give, so the traveller is told that instead.
        if status == reqwest::StatusCode::PAYMENT_REQUIRED {
            return Err(NuiteeError::OutOfLinks);
        }
        if !status.is_success() {
            return Err(NuiteeError::Api {
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        let parsed: LinksResponse = serde_json::from_str(&text).map_err(|e| NuiteeError::Decode {
            detail: format!("{e}; body: {}", text.chars().take(200).collect::<String>()),
        })?;
        Ok(parsed.data.unwrap_or_default().into_iter().filter_map(link).take(MAX_LINKS).collect())
    }

    /// The `POST /flights/rates` body. `flex_days` is ignored: the caller
    /// searches one day at a time, as it does for Duffel.
    fn search_body(&self, query: &crate::tools::duffel::FlightQuery) -> serde_json::Value {
        let origin = query.origin.trim().to_ascii_uppercase();
        let destination = query.destination.trim().to_ascii_uppercase();
        let mut legs = vec![serde_json::json!({
            "origin": origin,
            "destination": destination,
            "date": query.departure_date.trim(),
            "direction": "OUTBOUND",
        })];
        if let Some(back) = &query.return_date {
            legs.push(serde_json::json!({
                "origin": destination,
                "destination": origin,
                "date": back.trim(),
                "direction": "INBOUND",
            }));
        }
        let mut body = serde_json::json!({
            "legs": legs,
            "adults": query.adults.unwrap_or(1),
            "currency": self.currency,
        });
        if let Some(country) = &self.country {
            body["country"] = serde_json::json!(country);
        }
        // `premium_economy` uppercases to the provider's own `PREMIUM_ECONOMY`.
        if let Some(cabin) = &query.cabin_class {
            body["cabinClass"] = serde_json::json!(cabin.trim().to_ascii_uppercase());
        }
        // One offer a journey: fare families are not shown.
        let mut filters = serde_json::json!({"showCheapestOfferOnly": true});
        if let Some(max) = query.max_connections {
            filters["maxStops"] = serde_json::json!(max.min(2));
        }
        body["filters"] = filters;
        body
    }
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

/// Reads the journeys out of a rates answer.
///
/// Public for the tests of the callers.
pub fn parse_rates(body: &str, asked_currency: &str) -> Result<Vec<Flight>, NuiteeError> {
    let parsed: RatesResponse = serde_json::from_str(body).map_err(|e| NuiteeError::Decode {
        detail: format!("{e}; body: {}", body.chars().take(200).collect::<String>()),
    })?;
    // One search, one answer: the journeys of the first block.
    let journeys = parsed
        .data
        .unwrap_or_default()
        .into_iter()
        .next()
        .and_then(|block| block.journeys)
        .unwrap_or_default();
    let total = journeys.len();
    // One unreadable journey must never fail the whole answer: each is read
    // on its own and the ones that fail are dropped.
    let flights: Vec<Flight> =
        journeys.into_iter().filter_map(|journey| flight(journey, asked_currency)).collect();
    if flights.is_empty() && total > 0 {
        let noun = if total == 1 { "journey" } else { "journeys" };
        return Err(NuiteeError::Decode {
            detail: format!(
                "{total} {noun} came back but none had segments, a price in {asked_currency} and flight numbers"
            ),
        });
    }
    Ok(flights)
}

/// One journey, or `None` when it lacks the things that make it one: the
/// segments, a usable price in the currency asked, and a flight number on
/// every segment.
fn flight(value: serde_json::Value, asked_currency: &str) -> Option<Flight> {
    let raw: RawJourney = serde_json::from_value(value).ok()?;
    // The cheapest fare family; `offers[0]` is the same one when the shortcut
    // is absent, since offers arrive cheapest first.
    let offer = raw.cheapest_offer.or(raw.offers.unwrap_or_default().into_iter().next())?;
    let display = offer.pricing?.display?;
    // A fare with no number, or one at zero, is a missing price rather than
    // a free flight, and either would sort straight to the top of a merge.
    let price = display.total.filter(|p| p.is_finite() && *p > 0.0)?;
    let currency = display.currency.filter(|c| !c.trim().is_empty())?;
    if !currency.trim().eq_ignore_ascii_case(asked_currency.trim()) {
        return None;
    }
    // Written as it was asked for: every comparison downstream is exact,
    // and "eur" beside Duffel's "EUR" would be two currencies.
    let currency = asked_currency.trim().to_ascii_uppercase();
    let segments = raw.segments.unwrap_or_default();
    if segments.is_empty() {
        return None;
    }
    // Split by direction, OUTBOUND first. A segment that states no direction,
    // or no flight number, leaves the journey unreadable: it cannot be
    // placed, so the whole journey goes rather than a corrupted leg staying.
    let mut outbound: Vec<&RawSegment> = Vec::new();
    let mut inbound: Vec<&RawSegment> = Vec::new();
    for segment in &segments {
        match segment.direction.as_deref().unwrap_or("") {
            d if d.eq_ignore_ascii_case("OUTBOUND") => outbound.push(segment),
            d if d.eq_ignore_ascii_case("INBOUND") => inbound.push(segment),
            _ => return None,
        }
        let code = segment
            .carrier
            .as_ref()
            .and_then(|c| c.marketing_code.as_deref())
            .unwrap_or("")
            .trim();
        let number = segment
            .flight
            .as_ref()
            .and_then(|f| f.marketing_number.as_deref())
            .unwrap_or("")
            .trim();
        if code.is_empty() || number.is_empty() {
            return None;
        }
    }
    let durations = raw.leg_durations.unwrap_or_default();
    let mut legs = Vec::new();
    if !outbound.is_empty() {
        legs.push(leg("OUTBOUND", &outbound, &durations));
    }
    if !inbound.is_empty() {
        legs.push(leg("INBOUND", &inbound, &durations));
    }
    // Rows are told apart by id, in the ranking and in what a conversation
    // was shown: a journey with nothing to call it by would share an id
    // with the next such one, and a link could be asked for the wrong one.
    let offer_id = short_id(raw.journey_key.as_deref(), offer.offer_id.as_deref())?;
    let baggage = offer.baggage.as_ref();
    let included: &[RawIncludedBag] = baggage.and_then(|b| b.included.as_deref()).unwrap_or(&[]);
    let has_carry_on = baggage.and_then(|b| b.has_carry_on_bag);
    let has_checked = baggage.and_then(|b| b.has_checked_bag);
    let total_minutes = raw.total_duration.and_then(|d| d.minutes);
    Some(Flight {
        offer_id,
        source: Source::Nuitee,
        // Live in Nuitee's own system, payable only through its own
        // checkout, which Scout does not have — a constant, not parsed.
        price_status: PriceStatus::Live,
        self_transfer: legs.iter().flat_map(|l| l.connections.iter()).any(|c| c.changes_airport),
        airline: airline(&segments),
        price,
        currency,
        total_minutes,
        total_duration: total_minutes.map(crate::tools::duffel::human_duration),
        checked_bags: bags(included, has_checked, "checked"),
        carry_on_bags: bags(included, has_carry_on, "cabin"),
        expires_at: offer.expiration,
        legs,
    })
}

/// What sets the party apart at the end of an id: `nt_5735fc2ce51b670b.2`.
const PARTY_MARK: char = '.';

/// The id a row is known by. Nuitee's own `offerId` is some four hundred
/// characters, and a model has to carry a row's id across a turn to ask for
/// its link; the link is asked by flights and times and needs no offer id.
/// So the row goes by the journey's short key, and by a cut of the offer id
/// only where there is no key.
fn short_id(journey_key: Option<&str>, offer_id: Option<&str>) -> Option<String> {
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).take(24).collect::<String>();
    let key = journey_key.map(clean).filter(|k| !k.is_empty());
    let cut = offer_id.map(clean).filter(|k| !k.is_empty());
    key.or(cut).map(|id| format!("nt_{id}"))
}

/// The first segment's carrier name, or its code when the name is empty.
fn airline(segments: &[RawSegment]) -> String {
    segments
        .first()
        .and_then(|s| s.carrier.as_ref())
        .and_then(|c| {
            c.marketing_name.clone().filter(|n| !n.trim().is_empty()).or_else(|| c.marketing_code.clone())
        })
        .unwrap_or_default()
}

/// One direction. The duration is the provider's own number for it, never
/// arithmetic on the timestamps, which are local to their own airports.
fn leg(direction: &str, segments: &[&RawSegment], durations: &[RawLegDuration]) -> Leg {
    let first = segments[0];
    let last = segments[segments.len() - 1];
    let origin = first.origin_code.clone().unwrap_or_default();
    let destination = last.destination_code.clone().unwrap_or_default();
    let departing = first.departure_time.clone().unwrap_or_default();
    let arriving = last.arrival_time.clone().unwrap_or_default();
    let duration_minutes = durations
        .iter()
        .find(|entry| entry.direction.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(direction)))
        .and_then(|entry| entry.duration.as_ref().and_then(|d| d.minutes));
    let connections: Vec<crate::tools::duffel::Connection> =
        segments.windows(2).map(|pair| connection(pair[0], pair[1])).collect();
    let flights: Vec<String> = segments
        .iter()
        .map(|s| {
            let code = s.carrier.as_ref().and_then(|c| c.marketing_code.as_deref()).unwrap_or("").trim();
            let number = s.flight.as_ref().and_then(|f| f.marketing_number.as_deref()).unwrap_or("").trim();
            format!("{code}{number}")
        })
        .collect();
    Leg {
        itinerary: strip(&origin, &destination, &departing, &arriving, &connections),
        origin,
        destination,
        departing_at_local: departing,
        arriving_at_local: arriving,
        duration_minutes,
        duration: duration_minutes.map(crate::tools::duffel::human_duration),
        stops: (segments.len() - 1) as u32,
        flights,
        connections,
    }
}

/// The wait between two consecutive segments. Both stamps belong to the one
/// airport, so the subtraction is sound here even though it is meaningless
/// between the ends of a leg.
fn connection(a: &RawSegment, b: &RawSegment) -> crate::tools::duffel::Connection {
    let airport = a.destination_code.clone().unwrap_or_default();
    let leaves_from = b.origin_code.clone().unwrap_or_default();
    let changes_airport = !leaves_from.is_empty() && leaves_from != airport;
    let arriving_at_local = a.arrival_time.clone().unwrap_or_default();
    let departing_at_local = b.departure_time.clone().unwrap_or_default();
    let layover_minutes = crate::tools::duffel::minutes_between(&arriving_at_local, &departing_at_local);
    crate::tools::duffel::Connection {
        airport,
        departs_from: changes_airport.then_some(leaves_from),
        arriving_at_local,
        departing_at_local,
        layover_minutes,
        layover: layover_minutes.map(crate::tools::duffel::human_duration),
        changes_airport,
    }
}

/// The same one-line strip the other providers draw, from Nuitee's field names.
fn strip(
    origin: &str,
    destination: &str,
    departing: &str,
    arriving: &str,
    connections: &[crate::tools::duffel::Connection],
) -> String {
    let mut parts = vec![crate::tools::duffel::stamped(origin, Some(departing))];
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
    parts.push(crate::tools::duffel::stamped(destination, Some(arriving)));
    parts.join(crate::tools::duffel::HOP)
}

/// Bags of one kind included per passenger: the pieces stated for adults, or
/// what the flag denies, or nothing said at all.
fn bags(included: &[RawIncludedBag], has_bag: Option<bool>, bag_type: &str) -> Option<u32> {
    let mut pieces: u32 = 0;
    let mut stated = false;
    for entry in included {
        let kind = entry.bag_type.as_deref().unwrap_or("");
        let who = entry.passenger_type.as_deref().unwrap_or("");
        if !kind.eq_ignore_ascii_case(bag_type) {
            continue;
        }
        if !(who.eq_ignore_ascii_case("ADT") || who.eq_ignore_ascii_case("ALL")) {
            continue;
        }
        stated = true;
        // A null pieces is still a bag granted, so it counts as one.
        pieces = pieces.saturating_add(entry.pieces.unwrap_or(1));
    }
    if stated {
        Some(pieces)
    } else if has_bag == Some(false) {
        // The offer denies the bag outright.
        Some(0)
    } else {
        None
    }
}

/// A flight as a refusal may name it: the airline and its flight numbers.
fn describe(flight: &Flight) -> String {
    let numbers =
        flight.legs.iter().flat_map(|l| l.flights.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
    let text = format!("{} {numbers}", flight.airline).trim().to_string();
    if text.is_empty() { "this flight".to_string() } else { text }
}

/// A flight number that cannot be split back into carrier and number.
fn unreadable(flight: &Flight) -> NuiteeError {
    NuiteeError::Refused(format!(
        "{} has an unreadable flight number, so no booking link can be asked for",
        describe(flight)
    ))
}

/// One seller's address, or `None` when it lacks a price or its address is
/// not an https page with no userinfo.
fn link(raw: RawLink) -> Option<AirlineLink> {
    let price = raw.price?;
    let amount = price.amount.filter(|a| a.is_finite() && *a > 0.0)?;
    let currency = price.currency.filter(|c| !c.trim().is_empty())?.trim().to_ascii_uppercase();
    let url = raw.url.filter(|u| !u.trim().is_empty())?;
    let parsed = url::Url::parse(url.trim()).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    Some(AirlineLink {
        // The parsed form written back out, so equivalent spellings of one
        // address compare equal downstream.
        url: parsed.to_string(),
        seller: raw.provider_name.unwrap_or_default(),
        fare_name: raw.fare_name.filter(|f| !f.trim().is_empty()),
        price: amount,
        currency,
    })
}

/// The status and the body, refusing a body over the limit. The
/// `content-length` header is checked first so a giant is refused before it
/// is read, and the bytes afterwards in case the header lied or is absent.
async fn read_body(resp: reqwest::Response) -> Result<(reqwest::StatusCode, String), NuiteeError> {
    let status = resp.status();
    if let Some(len) = resp
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
    {
        check_body_size(len)?;
    }
    // Counted as it arrives: an answer with no length stated would
    // otherwise be held whole before anything looked at its size.
    let mut resp = resp;
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        check_body_size((bytes.len() + chunk.len()) as u64)?;
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes).map_err(|_| NuiteeError::Decode {
        detail: "the response body is not valid UTF-8".to_string(),
    })?;
    Ok((status, text))
}

/// Pure so the boundary is testable without serving megabytes.
fn check_body_size(len: u64) -> Result<(), NuiteeError> {
    match len <= MAX_BODY_BYTES {
        true => Ok(()),
        false => Err(NuiteeError::Decode {
            detail: format!("the response body is {len} bytes, over the limit of {MAX_BODY_BYTES}"),
        }),
    }
}

/// A rates answer. Every field below is optional and unknown fields are
/// ignored, so a journey the provider extends or truncates still reads.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RatesResponse {
    #[serde(default)]
    data: Option<Vec<RatesData>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RatesData {
    #[serde(default)]
    journeys: Option<Vec<serde_json::Value>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawJourney {
    #[serde(default)]
    journey_key: Option<String>,
    #[serde(default)]
    cheapest_offer: Option<RawOffer>,
    #[serde(default)]
    offers: Option<Vec<RawOffer>>,
    #[serde(default)]
    segments: Option<Vec<RawSegment>>,
    #[serde(default)]
    leg_durations: Option<Vec<RawLegDuration>>,
    #[serde(default)]
    total_duration: Option<RawDuration>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOffer {
    #[serde(default)]
    offer_id: Option<String>,
    #[serde(default)]
    expiration: Option<String>,
    #[serde(default)]
    pricing: Option<RawPricing>,
    #[serde(default)]
    baggage: Option<RawBaggage>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPricing {
    #[serde(default)]
    display: Option<RawDisplay>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDisplay {
    #[serde(default)]
    total: Option<f64>,
    #[serde(default)]
    currency: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawBaggage {
    #[serde(default)]
    has_carry_on_bag: Option<bool>,
    #[serde(default)]
    has_checked_bag: Option<bool>,
    #[serde(default)]
    included: Option<Vec<RawIncludedBag>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIncludedBag {
    #[serde(default)]
    bag_type: Option<String>,
    #[serde(default)]
    passenger_type: Option<String>,
    #[serde(default)]
    pieces: Option<u32>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSegment {
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    origin_code: Option<String>,
    #[serde(default)]
    destination_code: Option<String>,
    #[serde(default)]
    departure_time: Option<String>,
    #[serde(default)]
    arrival_time: Option<String>,
    #[serde(default)]
    carrier: Option<RawCarrier>,
    #[serde(default)]
    flight: Option<RawFlightNumber>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCarrier {
    #[serde(default)]
    marketing_code: Option<String>,
    #[serde(default)]
    marketing_name: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFlightNumber {
    #[serde(default)]
    marketing_number: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLegDuration {
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    duration: Option<RawDuration>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDuration {
    #[serde(default)]
    minutes: Option<u32>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinksResponse {
    #[serde(default)]
    data: Option<Vec<RawLink>>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLink {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    provider_name: Option<String>,
    #[serde(default)]
    fare_name: Option<String>,
    #[serde(default)]
    price: Option<RawLinkPrice>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLinkPrice {
    #[serde(default)]
    amount: Option<f64>,
    #[serde(default)]
    currency: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::FlightQuery;
    use serde_json::json;
    use wiremock::matchers::{body_json, body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> NuiteeClient {
        NuiteeClient::new(reqwest::Client::new(), "test-key".to_string(), server.uri())
    }

    fn one_way() -> FlightQuery {
        FlightQuery {
            origin: "AMS".to_string(),
            destination: "HKG".to_string(),
            departure_date: "2027-03-10".to_string(),
            return_date: None,
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    fn there_and_back() -> FlightQuery {
        FlightQuery {
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            departure_date: "2027-03-10".to_string(),
            return_date: Some("2027-03-17".to_string()),
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    /// The smallest journey that still reads: one segment, one offer.
    fn journey(id: &str, total: serde_json::Value, currency: &str) -> serde_json::Value {
        json!({
            "segments": [{
                "direction": "OUTBOUND",
                "originCode": "AMS", "destinationCode": "LIS",
                "departureTime": "2027-03-10T16:50:00", "arrivalTime": "2027-03-10T18:50:00",
                "carrier": {"marketingCode": "HV", "marketingName": "Transavia"},
                "flight": {"marketingNumber": "5955"}
            }],
            "legDurations": [{"direction": "OUTBOUND", "duration": {"minutes": 180}}],
            "totalDuration": {"minutes": 180},
            "cheapestOffer": {
                "offerId": id,
                "pricing": {"display": {"total": total, "currency": currency}},
                "baggage": {"hasCarryOnBag": false, "hasCheckedBag": false}
            }
        })
    }

    fn rates(journeys: serde_json::Value) -> String {
        json!({"data": [{"journeys": journeys}]}).to_string()
    }

    /// A direct return as the parser hands it on, for the links endpoint.
    fn direct_return() -> Flight {
        Flight {
            offer_id: "off1".to_string(),
            source: Source::Nuitee,
            price_status: PriceStatus::Live,
            self_transfer: false,
            airline: "Transavia".to_string(),
            price: 111.67,
            currency: "EUR".to_string(),
            legs: vec![
                Leg {
                    origin: "AMS".to_string(),
                    destination: "LIS".to_string(),
                    departing_at_local: "2027-03-10T16:50:00".to_string(),
                    arriving_at_local: "2027-03-10T18:50:00".to_string(),
                    duration_minutes: Some(180),
                    duration: Some("3h".to_string()),
                    stops: 0,
                    flights: vec!["HV5955".to_string()],
                    connections: Vec::new(),
                    itinerary: "AMS 16:50 10.03 ✈ LIS 18:50 10.03".to_string(),
                },
                Leg {
                    origin: "LIS".to_string(),
                    destination: "AMS".to_string(),
                    departing_at_local: "2027-03-17T19:40:00".to_string(),
                    arriving_at_local: "2027-03-17T23:45:00".to_string(),
                    duration_minutes: Some(185),
                    duration: Some("3h 5m".to_string()),
                    stops: 0,
                    flights: vec!["HV5956".to_string()],
                    connections: Vec::new(),
                    itinerary: "LIS 19:40 17.03 ✈ AMS 23:45 17.03".to_string(),
                },
            ],
            total_minutes: Some(365),
            total_duration: Some("6h 5m".to_string()),
            checked_bags: Some(0),
            carry_on_bags: Some(0),
            expires_at: None,
        }
    }

    #[tokio::test]
    async fn a_one_way_search_sends_one_leg_with_the_defaults() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/flights/rates"))
            .and(header("X-API-Key", "test-key"))
            .and(body_json(json!({
                "legs": [{"origin": "AMS", "destination": "HKG", "date": "2027-03-10", "direction": "OUTBOUND"}],
                "adults": 1,
                "currency": "EUR",
                "filters": {"showCheapestOfferOnly": true}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/empty.json")))
            .expect(1)
            .mount(&server)
            .await;

        let flights = client(&server).search(&one_way()).await.unwrap();
        assert!(flights.is_empty());
    }

    #[tokio::test]
    async fn a_return_search_sends_both_legs_and_leaves_unset_filters_out() {
        // The exact body is matched, so a `country`, `cabinClass` or
        // `maxStops` the query never set would fail the match.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/flights/rates"))
            .and(body_json(json!({
                "legs": [
                    {"origin": "AMS", "destination": "LIS", "date": "2027-03-10", "direction": "OUTBOUND"},
                    {"origin": "LIS", "destination": "AMS", "date": "2027-03-17", "direction": "INBOUND"}
                ],
                "adults": 1,
                "currency": "EUR",
                "filters": {"showCheapestOfferOnly": true}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/empty.json")))
            .expect(1)
            .mount(&server)
            .await;

        let flights = client(&server).search(&there_and_back()).await.unwrap();
        assert!(flights.is_empty());
    }

    #[tokio::test]
    async fn country_cabin_stops_and_party_are_sent_when_set() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/flights/rates"))
            .and(body_json(json!({
                "legs": [
                    {"origin": "AMS", "destination": "LIS", "date": "2027-03-10", "direction": "OUTBOUND"},
                    {"origin": "LIS", "destination": "AMS", "date": "2027-03-17", "direction": "INBOUND"}
                ],
                "adults": 2,
                "currency": "USD",
                "country": "NL",
                "cabinClass": "PREMIUM_ECONOMY",
                "filters": {"showCheapestOfferOnly": true, "maxStops": 1}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/empty.json")))
            .expect(1)
            .mount(&server)
            .await;

        let mut query = there_and_back();
        query.adults = Some(2);
        query.cabin_class = Some("premium_economy".to_string());
        query.max_connections = Some(1);
        // Served one day at a time by the caller, so never part of the body —
        // the exact match above proves it is left out.
        query.flex_days = Some(2);
        let flights =
            client(&server).with_market("nl").with_currency("usd").search(&query).await.unwrap();
        assert!(flights.is_empty());
    }

    #[test]
    fn cabins_go_uppercase_and_stops_are_capped_at_two() {
        let client =
            NuiteeClient::new(reqwest::Client::new(), "key".to_string(), "http://127.0.0.1".to_string());
        for (asked, sent) in [
            ("economy", "ECONOMY"),
            ("premium_economy", "PREMIUM_ECONOMY"),
            ("business", "BUSINESS"),
            ("first", "FIRST"),
        ] {
            let mut query = one_way();
            query.cabin_class = Some(asked.to_string());
            query.max_connections = Some(9);
            let body = client.search_body(&query);
            assert_eq!(body["cabinClass"], json!(sent));
            assert_eq!(body["filters"]["maxStops"], json!(2));
        }
    }

    #[tokio::test]
    async fn an_invalid_query_is_refused_before_any_request() {
        let server = MockServer::start().await;
        let mut query = one_way();
        query.destination = "AMS".to_string();
        let err = client(&server).search(&query).await.unwrap_err();
        assert!(matches!(err, NuiteeError::Refused(_)), "got: {err:?}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_direct_return_maps_onto_two_legs_with_the_live_price() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/return_direct.json")))
            .mount(&server)
            .await;

        let flights = client(&server).search(&there_and_back()).await.unwrap();
        assert_eq!(flights.len(), 1);
        let f = &flights[0];
        assert_eq!(f.source, Source::Nuitee);
        assert_eq!(f.price_status, PriceStatus::Live);
        assert!(!f.price_status.is_bookable());
        assert_eq!(f.price, 111.67);
        assert_eq!(f.currency, "EUR");
        assert_eq!(f.airline, "Transavia");
        assert!(!f.offer_id.is_empty());
        assert_eq!(f.expires_at.as_deref(), Some("2026-12-19T21:40:01.083Z"));
        assert_eq!(f.total_minutes, Some(365));
        assert_eq!(f.total_duration.as_deref(), Some("6h 5m"));
        // A `personal` bag only, and both flags false: nothing carried on
        // and nothing checked.
        assert_eq!(f.checked_bags, Some(0));
        assert_eq!(f.carry_on_bags, Some(0));
        assert!(!f.self_transfer);
        assert_eq!(f.legs.len(), 2);
        assert_eq!(f.legs[0].flights, vec!["HV5955"]);
        assert_eq!(f.legs[1].flights, vec!["HV5956"]);
        assert_eq!(f.legs[0].origin, "AMS");
        assert_eq!(f.legs[0].destination, "LIS");
        assert_eq!(f.legs[0].departing_at_local, "2027-03-10T16:50:00");
        assert_eq!(f.legs[0].arriving_at_local, "2027-03-10T18:50:00");
        assert_eq!(f.legs[0].duration_minutes, Some(180));
        assert_eq!(f.legs[0].duration.as_deref(), Some("3h"));
        assert_eq!(f.legs[1].duration_minutes, Some(185));
        assert_eq!(f.legs[0].stops, 0);
        assert!(f.legs[0].connections.is_empty());
        assert_eq!(f.legs[0].itinerary, "AMS 16:50 10.03 ✈ LIS 18:50 10.03");
        assert_eq!(f.legs[1].itinerary, "LIS 19:40 17.03 ✈ AMS 23:45 17.03");
    }

    #[tokio::test]
    async fn a_connection_is_built_from_consecutive_segments_with_its_wait() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/one_way_connection.json")))
            .mount(&server)
            .await;

        let flights = client(&server).search(&one_way()).await.unwrap();
        assert_eq!(flights.len(), 1);
        let f = &flights[0];
        // The whole party: 628.94 per adult, two adults.
        assert_eq!(f.price, 1257.88);
        assert_eq!(f.currency, "EUR");
        assert_eq!(f.airline, "Nuitée Air");
        assert_eq!(f.total_minutes, Some(954));
        assert!(!f.self_transfer);
        assert_eq!(f.legs.len(), 1);
        let leg = &f.legs[0];
        assert_eq!(leg.origin, "AMS");
        assert_eq!(leg.destination, "HKG");
        assert_eq!(leg.stops, 1);
        assert_eq!(leg.flights, vec!["ND5698", "ND255"]);
        assert_eq!(leg.duration_minutes, Some(954));
        assert_eq!(leg.connections.len(), 1);
        let stop = &leg.connections[0];
        assert_eq!(stop.airport, "DEL");
        assert_eq!(stop.departs_from, None);
        assert!(!stop.changes_airport);
        assert_eq!(stop.arriving_at_local, "2027-03-10T22:52:00");
        assert_eq!(stop.departing_at_local, "2027-03-11T00:38:00");
        assert_eq!(stop.layover_minutes, Some(106));
        assert_eq!(stop.layover.as_deref(), Some("1h 46m"));
        assert_eq!(leg.itinerary, "AMS 09:40 10.03 ✈ DEL 1h 46m ✈ HKG 08:34 11.03");
    }

    #[tokio::test]
    async fn included_bags_are_counted_and_denied_ones_are_zero() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/bags.json")))
            .mount(&server)
            .await;

        let flights = client(&server).search(&there_and_back()).await.unwrap();
        assert_eq!(flights.len(), 2);
        // No `included` at all, both flags false: denied, not silent.
        assert_eq!(flights[0].price, 427.41);
        assert_eq!(flights[0].legs[0].flights, vec!["SK909"]);
        assert_eq!(flights[0].legs[1].flights, vec!["AF809"]);
        assert_eq!(flights[0].checked_bags, Some(0));
        assert_eq!(flights[0].carry_on_bags, Some(0));
        // One cabin and one checked piece for `ALL`.
        assert_eq!(flights[1].price, 403.21);
        assert_eq!(flights[1].checked_bags, Some(1));
        assert_eq!(flights[1].carry_on_bags, Some(1));
        assert_eq!(flights[1].legs[0].flights, vec!["LX737", "LX2086"]);
        assert_eq!(flights[1].legs[1].flights, vec!["LX2085", "LX736"]);
        assert_eq!(flights[1].legs[0].connections.len(), 1);
        assert_eq!(flights[1].legs[0].connections[0].airport, "ZRH");
        assert_eq!(flights[1].legs[0].connections[0].layover_minutes, Some(70));
        assert_eq!(flights[1].legs[1].connections[0].layover_minutes, Some(80));
    }

    #[test]
    fn included_bags_add_up_and_a_null_pieces_counts_as_one() {
        let mut j = journey("bags", json!(100.0), "EUR");
        j["cheapestOffer"]["baggage"]["included"] = json!([
            {"bagType": "checked", "passengerType": "ADT", "pieces": 2},
            {"bagType": "checked", "passengerType": "ALL", "pieces": null},
            {"bagType": "cabin", "passengerType": "ADT", "pieces": 1},
            {"bagType": "checked", "passengerType": "CHD", "pieces": 9},
            {"bagType": "personal", "passengerType": "ADT", "pieces": 5},
        ]);
        let flights = parse_rates(&rates(json!([j])), "EUR").unwrap();
        assert_eq!(flights.len(), 1);
        assert_eq!(flights[0].checked_bags, Some(3));
        assert_eq!(flights[0].carry_on_bags, Some(1));
    }

    #[test]
    fn a_bag_the_offer_does_not_speak_of_is_none_and_a_denied_one_is_zero() {
        let mut denied = journey("denied", json!(100.0), "EUR");
        denied["cheapestOffer"]["baggage"] = json!({"hasCarryOnBag": false, "hasCheckedBag": false});
        let mut silent = journey("silent", json!(110.0), "EUR");
        silent["cheapestOffer"]["baggage"] = json!({"hasCarryOnBag": true, "hasCheckedBag": true});
        let mut absent = journey("absent", json!(120.0), "EUR");
        absent["cheapestOffer"].as_object_mut().unwrap().remove("baggage");
        let flights = parse_rates(&rates(json!([denied, silent, absent])), "EUR").unwrap();
        assert_eq!(flights.len(), 3);
        assert_eq!((flights[0].checked_bags, flights[0].carry_on_bags), (Some(0), Some(0)));
        assert_eq!((flights[1].checked_bags, flights[1].carry_on_bags), (None, None));
        assert_eq!((flights[2].checked_bags, flights[2].carry_on_bags), (None, None));
    }

    #[test]
    fn journeys_in_another_currency_are_dropped_but_the_rest_stay() {
        let mut no_segments = journey("noseg", json!(50.0), "EUR");
        no_segments["segments"] = json!([]);
        let body = rates(json!([
            journey("good", json!(100.0), "EUR"),
            journey("dollars", json!(90.0), "USD"),
            journey("pounds", json!(80.0), "gbp"),
            journey("noprice", serde_json::Value::Null, "EUR"),
            no_segments,
            "a journey that is not even an object",
        ]));
        let flights = parse_rates(&body, "EUR").unwrap();
        assert_eq!(flights.len(), 1);
        // No journey key in this body, so the row goes by a cut of the
        // offer id.
        assert_eq!(flights[0].offer_id, "nt_good");
        assert_eq!(flights[0].price, 100.0);
        // The comparison itself ignores case.
        let asked_lower = rates(json!([journey("good", json!(100.0), "EUR")]));
        assert_eq!(parse_rates(&asked_lower, "eur").unwrap().len(), 1);
    }

    #[test]
    fn when_every_journey_is_dropped_that_is_an_error_naming_how_many() {
        let body = rates(json!([
            journey("dollars", json!(90.0), "USD"),
            journey("noprice", serde_json::Value::Null, "EUR"),
        ]));
        let err = parse_rates(&body, "EUR").unwrap_err();
        assert!(matches!(err, NuiteeError::Decode { .. }), "got: {err:?}");
        assert!(err.to_string().contains("2 journeys"), "got: {err}");
    }

    #[test]
    fn an_empty_answer_is_no_flights_and_no_error() {
        let flights = parse_rates(include_str!("nuitee_fixtures/empty.json"), "EUR").unwrap();
        assert!(flights.is_empty());
    }

    #[tokio::test]
    async fn a_400_is_an_api_error_and_never_names_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_string(include_str!("nuitee_fixtures/error_400.json")))
            .mount(&server)
            .await;
        let err = client(&server).search(&one_way()).await.unwrap_err();
        assert!(matches!(&err, NuiteeError::Api { status: 400, .. }), "got: {err:?}");
        let message = err.to_string();
        assert!(message.contains("41002"), "the provider's complaint is carried, got: {message}");
        assert!(!message.contains("test-key"), "the key must never appear, got: {message}");
    }

    #[tokio::test]
    async fn a_401_is_an_api_error_and_never_names_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string(include_str!("nuitee_fixtures/error_401.json")))
            .mount(&server)
            .await;
        let err = client(&server).search(&one_way()).await.unwrap_err();
        assert!(matches!(&err, NuiteeError::Api { status: 401, .. }), "got: {err:?}");
        let message = err.to_string();
        assert!(message.contains("unauthorized"), "got: {message}");
        assert!(!message.contains("test-key"), "the key must never appear, got: {message}");
    }

    #[tokio::test]
    async fn an_error_body_is_cut_to_300_characters() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("e".repeat(2000)))
            .mount(&server)
            .await;
        let err = client(&server).search(&one_way()).await.unwrap_err();
        match err {
            NuiteeError::Api { status: 500, body } => assert_eq!(body.chars().count(), 300),
            other => panic!("got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_body_that_is_not_json_is_a_decode_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("this is not json"))
            .mount(&server)
            .await;
        let err = client(&server).search(&one_way()).await.unwrap_err();
        assert!(matches!(err, NuiteeError::Decode { .. }), "got: {err:?}");
    }

    #[test]
    fn a_body_over_eight_megabytes_is_refused() {
        assert!(check_body_size(0).is_ok());
        assert!(check_body_size(MAX_BODY_BYTES).is_ok());
        let err = check_body_size(MAX_BODY_BYTES + 1).unwrap_err();
        assert!(matches!(err, NuiteeError::Decode { .. }), "got: {err:?}");
    }

    #[tokio::test]
    async fn an_answer_over_the_limit_is_a_decode_error() {
        let server = MockServer::start().await;
        let big = "x".repeat(MAX_BODY_BYTES as usize + 1);
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(big))
            .mount(&server)
            .await;
        let err = client(&server).search(&one_way()).await.unwrap_err();
        assert!(matches!(err, NuiteeError::Decode { .. }), "got: {err:?}");
    }

    #[tokio::test]
    async fn the_links_request_carries_one_reduced_segment_per_direction() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/flights/booking-links"))
            .and(header("X-API-Key", "test-key"))
            .and(body_json(json!({
                "segments": [
                    {"direction": "OUTBOUND", "originCode": "AMS", "destinationCode": "LIS",
                     "departureTime": "2027-03-10T16:50:00",
                     "carrier": {"marketingCode": "HV"}, "flight": {"marketingNumber": "5955"}},
                    {"direction": "INBOUND", "originCode": "LIS", "destinationCode": "AMS",
                     "departureTime": "2027-03-17T19:40:00",
                     "carrier": {"marketingCode": "HV"}, "flight": {"marketingNumber": "5956"}}
                ],
                "parameters": {"adults": 2},
                "market": "NL"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/booking_links.json")))
            .expect(1)
            .mount(&server)
            .await;

        let links = client(&server).with_market("nl").booking_links(&direct_return(), 2).await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].seller, "Transavia");
        assert_eq!(links[0].price, 133.0);
        assert_eq!(links[0].currency, "EUR");
        assert_eq!(links[0].fare_name, None);
        assert_eq!(links[0].url, "https://www.transavia.com/boeken/nl-nl/zoek-een-vlucht?ds=AMS&as=LIS&od=10&om=03&oy=2027&id=17&im=03&iy=2027&ap=1&cp=0&ip=0&r=true");
    }

    #[tokio::test]
    async fn without_a_market_no_market_is_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/flights/booking-links"))
            .and(header("X-API-Key", "test-key"))
            .and(body_partial_json(json!({"parameters": {"adults": 1}})))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/booking_links.json")))
            .mount(&server)
            .await;

        let links = client(&server).booking_links(&direct_return(), 1).await.unwrap();
        assert_eq!(links.len(), 1);
        let seen = server.received_requests().await.unwrap();
        assert_eq!(seen.len(), 1);
        let sent: serde_json::Value = serde_json::from_slice(&seen[0].body).unwrap();
        assert!(sent.get("market").is_none(), "no market was set, got: {sent}");
        assert_eq!(sent["segments"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_flight_with_a_connection_is_refused_before_any_request() {
        let server = MockServer::start().await;
        let mut flight = direct_return();
        flight.legs[0].flights = vec!["ND5698".to_string(), "ND255".to_string()];
        let err = client(&server).booking_links(&flight, 1).await.unwrap_err();
        assert!(matches!(err, NuiteeError::Refused(_)), "got: {err:?}");
        let message = err.to_string();
        assert!(message.contains("has a connection"), "got: {message}");
        assert!(message.contains("Nuitee gives links for direct flights only"), "got: {message}");
        assert!(message.contains("Transavia"), "the airline is named, got: {message}");
        assert!(message.contains("ND5698"), "the flight numbers are named, got: {message}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn insecure_or_unpriced_links_are_dropped_and_the_address_is_normalised() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
                {"url": "http://example.com/book", "providerName": "Plain",
                 "price": {"amount": 100.0, "currency": "EUR"}},
                {"url": "https://user:secret@example.com/book", "providerName": "Sneaky",
                 "price": {"amount": 100.0, "currency": "EUR"}},
                {"url": "https://example.com/no-price", "providerName": "Vague"},
                {"url": "https://example.com/no-currency", "providerName": "Vague",
                 "price": {"amount": 100.0}},
                {"url": "HTTPS://Example.COM:443/offer", "providerName": "Airline",
                 "fareName": "Basic", "price": {"amount": 120.5, "currency": "EUR"}}
            ]})))
            .mount(&server)
            .await;

        let links = client(&server).booking_links(&direct_return(), 1).await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url, "https://example.com/offer");
        assert_eq!(links[0].seller, "Airline");
        assert_eq!(links[0].fare_name.as_deref(), Some("Basic"));
        assert_eq!(links[0].price, 120.5);
        assert_eq!(links[0].currency, "EUR");
    }

    #[tokio::test]
    async fn a_body_that_states_no_length_is_cut_off_as_it_arrives() {
        // Served by hand, chunked, so there is no content-length to refuse
        // early: the limit has to hold while the body is still coming.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut asked = [0u8; 4096];
            let _ = socket.read(&mut asked).await;
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n").await;
            let piece = vec![b'x'; 1024 * 1024];
            for _ in 0..12 {
                if socket.write_all(format!("{:x}\r\n", piece.len()).as_bytes()).await.is_err() {
                    return;
                }
                if socket.write_all(&piece).await.is_err() || socket.write_all(b"\r\n").await.is_err() {
                    return;
                }
            }
            let _ = socket.write_all(b"0\r\n\r\n").await;
        });
        let resp = reqwest::Client::new().get(format!("http://{addr}/")).send().await.unwrap();
        assert!(resp.headers().get(reqwest::header::CONTENT_LENGTH).is_none());
        let refused = read_body(resp).await.unwrap_err();
        assert!(matches!(refused, NuiteeError::Decode { .. }), "{refused}");
    }

    #[test]
    fn a_row_goes_by_its_journeys_short_key_and_carries_its_party() {
        let flights = parse_rates(include_str!("nuitee_fixtures/return_direct.json"), "EUR").unwrap();
        assert_eq!(flights[0].offer_id, "nt_5735fc2ce51b670b");
        // `search` adds the party; read back, it is the number asked for.
        assert_eq!(NuiteeClient::party_of("nt_5735fc2ce51b670b.2"), 2);
        // Anything else is one adult: no suffix, nonsense, or a party no
        // search could have been for.
        for odd in ["nt_5735fc2ce51b670b", "nt_x.", "nt_x.0", "nt_x.12", "nt_x.two", ""] {
            assert_eq!(NuiteeClient::party_of(odd), 1, "{odd:?}");
        }
    }

    #[test]
    fn a_journey_with_nothing_to_call_it_by_is_dropped() {
        // Two of them would share an id, and a link could then be asked
        // for the wrong one.
        let mut body: serde_json::Value =
            serde_json::from_str(include_str!("nuitee_fixtures/return_direct.json")).unwrap();
        let mut nameless = body["data"][0]["journeys"][0].clone();
        nameless.as_object_mut().unwrap().remove("journeyKey");
        nameless["cheapestOffer"].as_object_mut().unwrap().remove("offerId");
        nameless["offers"] = json!([]);
        body["data"][0]["journeys"].as_array_mut().unwrap().push(nameless);
        let flights = parse_rates(&body.to_string(), "EUR").unwrap();
        assert_eq!(flights.len(), 1);
    }

    #[test]
    fn a_currency_is_kept_as_it_was_asked_for_however_the_answer_spells_it() {
        let body = include_str!("nuitee_fixtures/return_direct.json").replace("\"EUR\"", "\"eur\"");
        let flights = parse_rates(&body, "eur").unwrap();
        assert_eq!(flights[0].currency, "EUR");
    }

    /// Against Nuitee itself: one search and one request for links.
    /// `NUITEE_API_KEY=… cargo test -p scout-core --lib nuitee_live -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "reaches Nuitee and needs NUITEE_API_KEY"]
    async fn nuitee_live_a_search_and_a_link() {
        let key = std::env::var("NUITEE_API_KEY").expect("NUITEE_API_KEY");
        let client = NuiteeClient::new(reqwest::Client::new(), key, NUITEE_API_BASE.to_string()).with_market("NL");
        let on = |days: i64| (chrono::Utc::now().date_naive() + chrono::Duration::days(days)).format("%Y-%m-%d").to_string();
        let query = crate::tools::duffel::FlightQuery {
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            departure_date: on(80),
            return_date: Some(on(87)),
            adults: Some(1),
            cabin_class: None,
            max_connections: Some(0),
            flex_days: None,
        };
        let began = std::time::Instant::now();
        let flights = client.search(&query).await.unwrap();
        println!("search: {} flights in {:?}, sandbox {}", flights.len(), began.elapsed(), client.is_sandbox());
        assert!(!flights.is_empty());
        let ids: std::collections::HashSet<&str> = flights.iter().map(|f| f.offer_id.as_str()).collect();
        assert_eq!(ids.len(), flights.len(), "every row has an id of its own");
        for f in flights.iter().take(3) {
            println!("  {} {} {:.2} {} bags {:?}/{:?}", f.offer_id, f.airline, f.price, f.currency, f.carry_on_bags, f.checked_bags);
            for leg in &f.legs {
                println!("    {} [{}] {:?}", leg.itinerary, leg.flights.join(","), leg.duration);
            }
        }
        assert!(flights.iter().all(|f| f.currency == "EUR" && f.legs.len() == 2 && f.legs.iter().all(|l| l.stops == 0)));
        let cheapest = flights.iter().min_by(|a, b| a.price.total_cmp(&b.price)).unwrap();
        let began = std::time::Instant::now();
        let links = client.booking_links(cheapest, NuiteeClient::party_of(&cheapest.offer_id)).await;
        println!("links for {} at {:.2}: {:?} in {:?}", cheapest.offer_id, cheapest.price, links, began.elapsed());
    }

    #[tokio::test]
    async fn a_spent_link_allowance_is_said_as_such() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(402).set_body_string(r#"{"error":{"code":402,"message":"quota exceeded"}}"#))
            .mount(&server)
            .await;
        let err = client(&server).booking_links(&direct_return(), 1).await.unwrap_err();
        assert_eq!(err.to_string(), "Nuitee's allowance of booking links is used up");
    }

    #[tokio::test]
    async fn a_failed_links_request_is_an_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("booking links are not set up"))
            .mount(&server)
            .await;
        let err = client(&server).booking_links(&direct_return(), 1).await.unwrap_err();
        assert!(matches!(&err, NuiteeError::Api { status: 500, .. }), "got: {err:?}");
        assert!(err.to_string().contains("not set up"), "got: {err}");
    }

    #[tokio::test]
    async fn with_market_uppercases_a_code_and_ignores_a_malformed_one() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(include_str!("nuitee_fixtures/empty.json")))
            .mount(&server)
            .await;
        let base = client(&server);
        base.clone().with_market("nl").search(&one_way()).await.unwrap();
        base.clone().with_market("NL").with_market("netherlands").search(&one_way()).await.unwrap();
        base.clone().with_market("1!").search(&one_way()).await.unwrap();
        base.clone().with_market(" be ").search(&one_way()).await.unwrap();
        let seen = server.received_requests().await.unwrap();
        assert_eq!(seen.len(), 4);
        let body = |index: usize| serde_json::from_slice::<serde_json::Value>(&seen[index].body).unwrap();
        assert_eq!(body(0)["country"], json!("NL"));
        assert_eq!(body(1)["country"], json!("NL"), "a malformed value leaves the market as it was");
        assert!(body(2).get("country").is_none());
        assert_eq!(body(3)["country"], json!("BE"));
    }

    #[test]
    fn with_currency_uppercases_a_code_and_ignores_a_malformed_one() {
        let new =
            || NuiteeClient::new(reqwest::Client::new(), "key".to_string(), "http://127.0.0.1".to_string());
        assert_eq!(new().currency(), "EUR");
        assert_eq!(new().with_currency("usd").currency(), "USD");
        assert_eq!(new().with_currency(" usd ").currency(), "USD");
        assert_eq!(new().with_currency("USD").with_currency("euro").currency(), "USD");
        for malformed in ["", "U", "US", "EURO", "U1D", "US D"] {
            assert_eq!(new().with_currency(malformed).currency(), "EUR", "{malformed:?} must be ignored");
        }
    }

    #[test]
    fn a_sandbox_key_says_so() {
        let sand =
            NuiteeClient::new(reqwest::Client::new(), "sand_abc123".to_string(), "http://127.0.0.1".to_string());
        assert!(sand.is_sandbox());
        let live =
            NuiteeClient::new(reqwest::Client::new(), "live_abc123".to_string(), "http://127.0.0.1".to_string());
        assert!(!live.is_sandbox());
    }
}
