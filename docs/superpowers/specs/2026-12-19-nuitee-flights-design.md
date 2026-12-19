# Nuitee as a third flight provider

2026-12-19

## Purpose

Scout searches flights at Duffel and Ignav. This adds Nuitee (LiteAPI,
`https://api.liteapi.travel/v3.0`) as a third source of the merged search and
as one more provider that can confirm a fare watch. It is the first step of
"more price providers, a pair picked from a longer list".

## What was measured

Read from the docs and then asked of the sandbox on 2026-12-19 (seven
requests, key `sand_…`).

- `POST /flights/rates`, header `X-API-Key`. Body: `legs[]` (`origin`,
  `destination`, `date`, `direction` OUTBOUND|INBOUND), `adults`, `currency`,
  optional `country`, `cabinClass` (ECONOMY|PREMIUM_ECONOMY|BUSINESS|FIRST),
  `filters.maxStops` (0–2), `filters.showCheapestOfferOnly`.
- AMS–LIS return answered in 3.3 s with 127 journeys and **1.8 MB**; AMS–HKG
  one way, at most one stop, in 2.3 s with 24 journeys.
- A journey holds `segments[]` (both directions in one list, each marked),
  `offers[]` (one to five fare families, cheapest first), `cheapestOffer`,
  `totalDuration.minutes`, `legDurations[]`. The `connections[]` list appears
  only on a journey that has one.
- A segment: `originCode`, `destinationCode`, `departureTime` and
  `arrivalTime` as local time with no offset, `carrier.marketingCode/Name`,
  `flight.marketingNumber`, `duration.minutes`, `stopCount`.
- An offer: `offerId`, `expiration` (ten minutes after the search),
  `pricing.display.total` and `.currency`, `baggage.hasCarryOnBag`,
  `baggage.hasCheckedBag`, `baggage.included[]` (absent on a quarter of
  offers), `fare.family`, `terms.refundable`.
- `total` is the whole party: two adults gave 1257.88 with 628.94 per adult.
  The journey's own `parameters` came back as zeros and is not to be read.
- Every price came in the currency asked (EUR), 42% of them marked
  `converted`.
- **A failure looks like nothing found.** A date gone by, and an airport
  that does not exist, both answered HTTP 200 with `journeys: []`. The docs
  say an upstream failure or timeout does the same.
- Real errors: 400 `{"error":{"code":41002,"message":…,"description":…,"key":…}}`,
  401 `{"error":{"code":401,"message":"unauthorized"}}`, 429 with
  `Retry-After`.
- **The sandbox invents flights.** Its answers mix real carriers with
  "Nuitée Air" (ND), as Duffel's test key has its own fake airline.
- `POST /flights/booking-links` takes one OUTBOUND segment and, for a
  return, one INBOUND (airports, local departure time, marketing carrier,
  flight number), `parameters.adults` and `market`. **No connections.** It
  answered in 11.4 s with a transavia.com search address and its own price:
  **€133, where the search had said €111.67** for the same flights. Errors
  documented: 402 when the account's link allowance is spent, 500 when links
  are not set up, 502.
- Cost, from the pricing page: a search is free inside 1,500 searches a
  booking and €0.005 beyond it. Scout books nothing, so every search is
  taken as billed. What a booking-links request costs is not stated.
- Limits: 5 requests a second in the sandbox, 250 in production.

## Decisions

1. **A third source, in the one merge.** `merged_search` asks every
   configured provider at once. One failing loses nothing of the others'.
2. **A Nuitee price is live and is not one Scout can sell.** It is payable
   only through Nuitee's own prebook and payment, which Scout does not have.
   The airline's site asked for the same flights said a fifth more. So the
   price gets a status of its own, `Live`: said as "from", never called
   bookable, and counted with the approximate fares wherever a rule asks
   whether a price can be paid now.
3. **The airline's link is asked for when the traveller wants it**, by the
   same `flight_booking_links` tool that serves Ignav rows, and the reply
   states the link's own price and how it differs from the one shown, as it
   does for Ignav. A journey with a connection has no link: the reply gives
   the airline and flight numbers.
4. **One offer a journey**: the cheapest, asked for with
   `showCheapestOfferOnly`. Fare families are not shown.
5. **Asked in one currency an install, and in the traveller's country.**
   Scout keeps no currency for a traveller, and rows in different
   currencies are never compared. Duffel answers in its account's currency,
   euros here, so Nuitee is asked in euros too unless `NUITEE_CURRENCY`
   names another. The country is the market already derived for Ignav; none
   is sent where there is none. A fare watch asks in the watch's own
   currency.
6. **An empty answer is no flights.** It cannot raise the "one provider
   failed" note, and this is written down as a limit.
7. **A fare watch may be confirmed by Nuitee**, as one of the merged exact
   providers. Its fare ends a watch as a "from" price with no link. Ignav
   stays the only range provider, so a watch still needs an Ignav key.
8. **A sandbox key is said aloud.** Scout starts with it and logs a warning
   that Nuitee's flights are invented; `/stat` says the same.

## The client

`crates/scout-core/src/tools/nuitee.rs`, switched on by `NUITEE_API_KEY`,
with `NUITEE_CURRENCY` (default `EUR`) and `NUITEE_BASE_URL` for tests.

```rust
pub struct NuiteeClient { http, api_key, base_url, country: Option<String>, currency: String }

impl NuiteeClient {
    pub fn new(http, api_key, base_url) -> Self;
    pub fn with_market(self, country: &str) -> Self;      // two letters, as Ignav's
    pub fn with_currency(self, currency: &str) -> Self;   // three letters; EUR until set
    pub fn is_sandbox(&self) -> bool;                     // key starts "sand_"
    pub async fn search(&self, query: &FlightQuery) -> Result<Vec<Flight>, NuiteeError>;
    pub async fn booking_links(&self, flight: &Flight, adults: u32) -> Result<Vec<AirlineLink>, NuiteeError>;
}
```

`search` validates with `FlightQuery::validate` before any request, sends one
or two legs, and maps:

| Scout `Flight` | Nuitee |
|---|---|
| `offer_id` | `cheapestOffer.offerId` |
| `source`, `price_status` | `Nuitee`, `Live` |
| `price`, `currency` | `pricing.display.total`, `.currency` |
| `airline` | first segment's `carrier.marketingName` |
| `legs` | segments grouped by `direction`; a leg's connections from consecutive segments |
| `total_minutes` | `totalDuration.minutes` |
| `checked_bags`, `carry_on_bags` | pieces of `checked` and `cabin` in `baggage.included`; `Some(0)` when the `has…` flag is false; `None` when neither says |
| `expires_at` | `expiration` |
| `self_transfer` | true when a connection has `changeAirport`, else false |

`max_connections` goes as `filters.maxStops`, capped at 2. `flex_days` is
served as it is for Duffel, one search a day, by the caller.

A journey that cannot be read (no segments, no price, a currency other than
the one asked) is dropped and counted; an answer in which every journey was
dropped is an error, not an empty result. The body is read with a size limit
of 8 MB.

`booking_links` refuses, without a request, a flight with more than one
segment in a direction. A returned address is kept only if it parses as
`https` with no userinfo, and is re-serialised from the parsed form, as the
fare watch already does.

## Where it is wired

- `Source::Nuitee`, `PriceStatus::Live` in `tools/duffel.rs`; every `match`
  on either is visited. `is_bookable()` stays Duffel-only. The duplicate
  rule gains an order: bookable, then live, then approximate, then
  unconfirmed; inside one rank the cheaper copy stays.
- `merged_search` takes `&Providers { duffel, ignav, nuitee }` in place of
  two arguments. Its callers are the search tool, trip finalisation and the
  fare watch's `MergedExact`.
- `Deps` and `Config` gain the client and the key; the flight desk is
  offered when any of the three is configured.
- `flight_booking_links` is offered when Ignav or Nuitee is configured, and
  picks the provider by the shown row's source.
- `fare_pair` builds `MergedExact` from all three; its name lists them.
  A watch's `confirmed_by` may now be `nuitee`.
- The preamble's rule for approximate fares covers `live`: say "from", name
  the source, never promise the price.
- Requests are recorded per account under a kind of their own,
  `nuitee_search` and `nuitee_links`, and `/stat` prices a search at €0.005
  and lists link requests without a price.
- A new counter, `scout_flight_provider_answers_total{provider,outcome}`
  with outcomes `flights`, `empty` and `failed`, for all three providers.
  Nuitee's share of `empty` is the only view of its silent failures.
- `.env.example`, the README's provider paragraph, configuration table and
  "cannot do" list.

## Limits written into the README

- A Nuitee price is not payable anywhere Scout can send you; the airline's
  link carries its own.
- An empty Nuitee answer may be a failure Scout cannot see.
- No link for a journey with a connection.
- With the sandbox key the flights are invented.

## Testing

- Parser tests on fixtures cut from the sandbox answers: a direct return, a
  one way with an overnight connection, an offer with no `included`, the
  party total, a journey that cannot be read, an empty answer, each error
  body.
- Client tests against wiremock: the body sent for one way and return, the
  currency and country, `maxStops`, no request for an invalid query, 401,
  429, a body over the size limit.
- Merge tests: three providers, each failing alone, all failing, the
  duplicate order.
- Booking links: the reduced segments sent, a connection refused unasked, an
  address that is not https dropped, 402 said as "no link".
- Fare watch: a hit confirmed by Nuitee is said as "from" and stored as
  `nuitee`.
- A live check with the sandbox key behind the user's word, as for Ignav.

## Out of scope

Booking through Nuitee; the ±3-day matrix (it needs enabling by support and
its cost is unstated); multi-city; streaming; fare families, seats, loyalty
numbers; `verify`; Nuitee as a range provider.

## Open questions

- What a booking-links request costs, and how large the allowance behind
  its 402 is.
- How far a production price sits from the airline's own. The one sandbox
  comparison said 19%, on invented data.
- Whether production answers are as large as the sandbox's.
