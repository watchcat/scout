# Cheapest Dates: a Calendar First, Flights Second — Design

## Purpose

A flexible flight search is Scout's most expensive ordinary act. Asked
for AMS→LIS "some time that week, whenever is cheapest", Scout today
buys one day-search per day of the window at each provider: ±3 days is
seven Duffel requests and seven Ignav requests, $0.049 at list prices
before the model has spent a token, and ±3 is the widest window it may
ask for at all.

Ignav sells the question itself. Its cheapest-dates search prices up to
31 departure dates in **one** request and says plainly what the answer
is: a date-level estimate, unverified, with no flight attached. That is
exactly the shape Scout already trusts Ignav for everywhere else — a
lead to check, never a price to quote as bookable — except that today
Scout pays for seven exact searches to learn what one calendar request
would have told it.

This design makes a flexible search two passes:

1. **Scout the window with the calendar** (one Ignav request, up to 31
   days), filling `by_date` with estimates labelled as estimates.
2. **Confirm the cheapest few days with exact searches** (the merged
   Duffel + Ignav search that exists), and build the picks only from
   flights actually found.

It also widens the window the traveller may ask for from ±3 to ±15
days when the calendar is doing the scouting, and fixes the ranking bug
the board carries beside this card: the Fastest picks are chosen from
the seven cheapest rows, so the quickest flight on the route is usually
never a pick.

Decisions taken with the person who asked for this spec, 2026-12-10:
wider windows are in; the cheapest few days are confirmed (not only the
single cheapest, not every day); and a calendar that cannot answer
falls back silently to today's per-day search, with no new failure
mode shown to the traveller.

## What is there today

Read from the code on 2026-12-10.

| fact | where |
|---|---|
| `search_flights` expands `flex_days` into one `FlightQuery` per day (`window()`: offsets 0, −1, +1, …; the return moves with the departure), then buys each day through `merged_search` — Duffel and Ignav together, in parallel | `tools/duffel.rs`, `FlightSearchTool::call`, `FlightQuery::window`, `merged_search` |
| Neither provider is assumed to price a calendar; `MAX_FLEX_DAYS = 3`, so ±3 is seven day-searches. The cap and the reason are stated in the tool's own parameter description the model reads | `tools/duffel.rs`, `MAX_FLEX_DAYS`, `FlightQuery::validate`, `parameters` |
| A day-search is one Duffel request ($0.005) plus one Ignav request ($0.002) when both are configured: $0.007. A ±3 window is $0.049 of provider spend; a measured flexible run costs 8–9 ¢ in all, about two-thirds of it the providers | `docs/how-flight-search-works.md`, 7.1, 7.8, 7.9 |
| The allowance is `4 + 2 × flex_days + trip grant`, widest window wins, a refused claim is not counted, and a day already bought in this request is served from the memo at no cost | `tools/budget.rs`, `FlightBudget` |
| Ignav prices are labelled, never bookable: `verified` → `PriceStatus::Approximate`, anything else → `Unconfirmed`; Duffel is `Bookable`. `rank` warns when the cheapest row is a price nobody can pay | `tools/ignav.rs`, `flight`; `tools/duffel.rs`, `PriceStatus`, `rank` |
| `by_date` is each day's raw minimum before the currency filter and before duplicates are removed, with no `price_status`: a day's figure can be an approximate fare in another currency than the picks | `tools/duffel.rs`, `DayPrice::new`; board, "Four things a flight search says wrongly" (3) |
| `rank` computes the top-level `fastest` from every comparable row, then truncates `rows` to `ROW_CAP = 7` cheapest **before** `group` chooses the picks — so Fastest picks come from the seven cheapest, and a quickest flight outside them is quotable (top-level field, the "takes longer" note) but cannot be parked on a trip or looked up for booking links, because only picks are remembered | `tools/duffel.rs`, `rank`, `group`, `ROW_CAP`; `FlightSearchTool::call` (`shown.remember(…, out.picks.all(), …)`) |
| Ignav is optional: `search_flights` is registered when at least one provider is configured, and either alone can answer | `tools/duffel.rs`, `FlightSearchTool`; `config.rs`, `IGNAV_API_KEY` |
| Ignav requests go through `send_with_retry("ignav")`, are recorded per day-search in `/stat` (`note_search`), and the client already takes a configurable `base_url`, which its `wiremock` tests use | `tools/ignav.rs`, `IgnavClient`; `tools/duffel.rs`, `note_search` |

## Ignav's cheapest-dates search, as documented

Read from [Ignav's cheapest-dates documentation](https://ignav.com/docs/cheapest-dates)
on 2026-12-10. Step 0 below re-verifies each of these against the live
API before any code depends on it.

- `POST /fares/cheapest-dates` under the existing base
  (`https://ignav.com/api`), same `X-Api-Key` header as the searches
  Scout already makes.
- The body takes the one-way parameters Scout already sends
  (`origin`, `destination`, `market`, `adults`, `cabin_class`,
  `max_stops`) except `departure_date`, plus
  `departure_date_range: {start, end}` — inclusive, 1 to 31 days, and
  the start may not be before today at the origin.
- A round trip is `stay_days` (0–365): each departure date is priced
  with its return that many days later. This is precisely Scout's
  existing window semantics — `window()` moves the return with the
  departure so a week away stays a week away.
- The response has one entry per requested date, in date order:
  `departure_date`, `return_date` on round trips, a `price`
  (`amount`, `currency`, `status`) or `null`, and a per-date `status`
  of `priced` or `no_price`. It identifies **no flight** and carries
  **no `ignav_id`** — there is nothing to book from it and nothing to
  look up later.
- The price is the lowest qualifying fare for the whole trip and the
  whole party, in the market's currency, taxes and required fees
  included. Ignav's words: prices are unverified and can change; an
  exact search may return a different price.
- A date that cannot be answered after recovery fails the whole
  request, unbilled, as HTTP 424 `unable_to_complete_request`.
  Confirmed out-of-range dates return `unsupported_search`.
- Each successful cheapest-dates response counts as one request
  ($0.002 at the list price Scout already records).

## Decisions

| question | decision |
|---|---|
| Scope | The calendar path, wider windows (±15) on it, and the Fastest-from-all-rows fix, in one spec, built as separable steps |
| How calendar prices are confirmed | The cheapest few days get exact searches; calendar-only days appear in `by_date` as estimates and never become picks |
| How many days are confirmed | `CONFIRM_DAYS = 3`, the named day always among them (below) |
| When the calendar cannot answer | Silent fallback to today's per-day search over the nearest days; the reply says which days were actually searched, as it already does for days the allowance could not afford |
| New configuration | None. The calendar is used whenever Ignav is configured, exactly as Ignav's exact search is today; the fallback is what makes that safe |
| What the model is told | The tool's output and notes say which days are estimates and which were searched. The parameter description's max follows the path: ±15 with Ignav, ±3 without |

The numbers in this design — 3 confirmed days, ±15, 31 dates — are
starting values held in named constants, not measurements. The reading
after a week (below) is what moves them.

## What is not yet verified

Step 0 of the build order settles these against the live API with
Scout's own key. A "no" to any of them changes this design before the
tool's behaviour does.

- The response shape above on a real Scout route (AMS→LIS, one-way and
  round trip with `stay_days`): the `dates` array, per-date `status`,
  the `price.status` values actually returned (is `verified` among
  them?), one currency across the range, and `observed_at`.
- That `cabin_class` is accepted spelled as Scout's exact search sends
  it (lowercase), and `max_stops` likewise — the docs say the calendar
  takes the one-way parameters, but Scout has been bitten by a field a
  sibling endpoint refuses (booking-links rejects `market`).
- The 424 and `unsupported_search` error bodies, and whether a range
  whose start is yesterday (UTC) but today at the origin is refused —
  Scout knows the origin only as an IATA code, so "today" in this
  design is UTC, clamped before sending (below), with the provider's
  refusal as the backstop.
- How far a calendar price sits from the exact Ignav price for the
  same day, on the days step 2 confirms anyway. This is measurable
  from the first week of the new path at no extra spend, and it is
  what decides whether 3 confirmed days is the right number.

## The pieces

All inside `scout-core`, beside what exists. Nothing outside the
flight tools learns that a calendar exists.

| piece | what it does |
|---|---|
| `IgnavClient::cheapest_dates` (new, `tools/ignav.rs`) | One calendar request. Builds the body from a `FlightQuery` and a date range, parses `dates` into `CalendarDay`s, maps `price.status` through the same `verified` → `Approximate`, else `Unconfirmed` rule `flight()` uses. Errors are `IgnavError`, as the exact search's are |
| `CalendarDay` (new, `tools/ignav.rs`) | One date: `date`, `return_date` when the trip returns, `cheapest: Option<f64>`, `currency: Option<String>`, `price_status: Option<PriceStatus>`. `None` price is a checked day with no fare (`no_price`), not a gap |
| `FlightSearchTool::call` (changed, `tools/duffel.rs`) | Chooses the path: calendar when the window is flexible and Ignav is configured, per-day otherwise or on fallback. Owns the confirm selection and the notes that say which days are which |
| `FlightBudget::grant_calendar` (new, `tools/budget.rs`) | The allowance for a calendar window: `1 + CONFIRM_DAYS` in place of `2 × flex_days`, widest-grant-wins as `grant_window` does today. Also holds the calendar memo, beside the day memo |
| `DayPrice` (changed, `tools/duffel.rs`) | Gains `price_status: Option<PriceStatus>` and `confirmed: bool`, so a day's figure carries the same claim its source makes. For a confirmed day the figure is the cheapest flight **after** the currency filter, with that flight's status — the board's `by_date` complaint, fixed for the days that have flights |
| `rank` (changed, `tools/duffel.rs`) | `group` chooses the picks from every comparable row; `rows` is truncated to `ROW_CAP` for display after the picks are chosen |

Constants, beside the ones they extend: `CALENDAR_MAX_FLEX_DAYS = 15`
(a 31-day inclusive range either side of the named day, Ignav's own
limit), `CONFIRM_DAYS = 3`. `MAX_FLEX_DAYS = 3` stays as the per-day
path's cap.

## How a flexible search flows

```
search_flights(origin, destination, departure_date, flex_days = 7, return_date?)
   │
   ├─ flex_days = 0, or no Ignav ──► per-day path, exactly as today
   │
   ▼  Ignav configured and flex_days ≥ 1
Calendar range: departure ± flex_days, clamped (below), one request
   │
   ├─ calendar failed ──► per-day path over the nearest ±3 days,
   │                      remaining days named as unchecked in a note
   ▼
Confirm selection: the named day, always; then the cheapest
CONFIRM_DAYS − 1 other priced days (ties: nearer the named day,
then earlier). Exact merged searches for those days, in parallel,
from the memo where this request already bought them.
   │
   ▼
rank(all confirmed flights) ──► picks, cheapest, fastest
by_date: every calendar day, estimates labelled; confirmed days
         overwritten with the exact cheapest and its status
notes: which days were searched, which are calendar estimates,
       which were not checked at all
```

**The named day is always confirmed.** It is the day the traveller
actually asked about; a calendar that prices it badly, or not at all,
must not leave Scout answering a different day with flights and the
asked day with an estimate. When the calendar says `no_price` for it,
the exact search still runs — the calendar is Ignav-only, and Duffel
may fly that day even when Ignav has no fare for it.

**Confirm selection compares like with like.** Calendar prices are
compared only within the range's dominant currency (the rule `rank`
already applies to flights). A priced day in another currency stays in
`by_date` with its currency written on it and is not ranked against
the rest; if it is the named day it is still confirmed, and `rank`
sorts its flights out as it does today.

**Clamping.** The range sent is the window as asked, cut to what can
be priced: the start is not before today (UTC — the origin's own
timezone is not Scout's to know from a code, and the provider's
`unsupported_search` refusal is the backstop the fallback then
handles), and the whole range spans at most 31 days, which
`CALENDAR_MAX_FLEX_DAYS = 15` already guarantees. Days cut by the
clamp are named in the same unchecked-days note as fallback days;
silently answering a narrower window than was asked is the failure
this project's notes exist to prevent.

**Round trips.** `stay_days` is `return_date − departure_date` in
days, which `validate` already guarantees is not negative. Each
calendar entry's `return_date` is that date's own return; a confirmed
day's exact query is the original query moved to that departure with
its return moved by the same shift — the `window()` shift, factored
out so both paths build the same query for a day.

**The memo.** A calendar answer is kept in `FlightBudget` under a key
built from route, range, passengers, cabin, connections and market,
as `cache_key` normalises a day. A repeated flexible search in one
request — the model's comparisons are what spend the allowance today
— re-confirms from the day memo and does not buy the calendar twice.
A calendar that failed is not kept, so a fallback day can still be
re-asked, as a failed day-search can today.

## The allowance, and what it costs

The allowance stops being a count of days in the window and becomes a
count of searches actually bought:

| what is asked | today | with this design |
|---|---|---|
| One date | 1 day-search, $0.007 | unchanged |
| ±3 (7 days) | 7 day-searches, $0.049 | 1 calendar + 3 confirms: $0.023 |
| ±7 (15 days) | not offered (cap ±3) | 1 calendar + 3 confirms: $0.023 |
| ±15 (31 days) | not offered | 1 calendar + 3 confirms: $0.023 |
| Calendar fails, ±15 asked | — | per-day over the nearest 7 days, $0.049 at most, the rest named unchecked |

At list prices with both providers configured ($0.005 Duffel,
$0.002 Ignav). The calendar is one Ignav request; each confirm is one
merged day-search as today.

- `grant_calendar` replaces `grant_window` when the calendar path is
  planned: extra allowance `1 + CONFIRM_DAYS` (one for the calendar,
  one per confirmed day), widest grant wins, as today. The fallback
  fits inside it on a first search — base 4 + 4 covers the calendar's
  claim plus the nearest days around the named one — and where it
  does not, the existing unaffordable-days note already says what was
  not searched. A loop asking route after route still meets the same
  base of 4.
- The calendar claims one unit (`claim_one`) and is recorded with
  `note_search`, so `/stat`'s flight-search count stays "searches
  bought" and `scripts/flight-cost.py` keeps meaning what it means.
  One log line distinguishes it: `flight calendar priced {priced} of
  {days} days for {route}, confirming {dates}`, in the style of the
  memo line beside it.
- `DUFFEL_MARKUP_RATE` is untouched: calendar prices are Ignav prices
  and carry no Duffel fee, and confirmed days are ordinary exact
  searches. The note that says every price includes the fee must
  still not be read as covering calendar estimates — it travels with
  the exact results, and the calendar note names its own days as
  Ignav estimates.

## Truthfulness rules

These are the point of the design; the saving is a side effect.

- **A calendar price is never a pick, a cheapest, or a fastest.** It
  has no flight behind it — no times, no `ignav_id`, nothing
  `ShownFlights` could remember — so it can appear only in `by_date`,
  carrying `price_status` (`Unconfirmed` unless Ignav says
  `verified`, then `Approximate`) and `confirmed: false`.
- **`by_date` says what each figure is.** Confirmed days show the
  exact cheapest after the currency filter, `confirmed: true`, and
  that flight's own status (`Bookable` when Duffel supplied it).
  Calendar-only days show the estimate with its status. A `no_price`
  day shows `cheapest: null` — checked, nothing found — which is a
  different statement from a day never checked, and those appear only
  in the notes, named by date.
- **The notes carry the labelling, not just the JSON.** One note on
  every calendar search, in the voice of the existing ones: which
  dates were searched for flights, that the other days' figures are
  Ignav calendar estimates for the whole trip that have not been
  checked against a flight, and to quote them as "about" prices.
  The model's reply is where the traveller reads it; a field only
  the model might ignore is how an estimate becomes a quote.
- **A confirmed day may disagree with its estimate, and that is
  shown, not smoothed over.** The exact cheapest replaces the
  estimate in `by_date`; nothing averages them, and the calendar's
  number survives only in the `/debug` trace, where the week-one
  reading compares the two.

## The Fastest fix

Independent of the calendar, and shippable first: in `rank`, choose
the picks from every comparable row, then truncate `rows` to
`ROW_CAP` for the flat list. `group`'s dominance and balance
arithmetic over a few hundred rows is trivially cheap; the cap
exists to keep a reply readable, not to bound the ranking. The
top-level `fastest`, already computed from all rows, then names a
flight that is also under the Fastest heading, is remembered in
`ShownFlights`, and can be parked on a trip or looked up for booking
links like any other pick. No output shape changes: `rows` is still
the seven cheapest, `found` still counts what the picks were chosen
from — and the existing note says exactly that.

## What changes in the existing code

| where | change |
|---|---|
| `tools/ignav.rs` | `cheapest_dates`, `CalendarDay`, their parsing, and `wiremock` tests beside the exact search's |
| `tools/duffel.rs` | The calendar path and confirm selection in `FlightSearchTool::call`; `CALENDAR_MAX_FLEX_DAYS`, `CONFIRM_DAYS`; `validate` and the parameter description take the wider cap and say a day beyond ±3 is scouted by calendar; `DayPrice` gains `price_status` and `confirmed`; `rank` groups before it truncates; the per-day shift factored out of `window()` |
| `tools/budget.rs` | `grant_calendar`, the calendar memo, and their tests beside `grant_window`'s |
| `agent.rs`, `flights.rs` | Nothing, unless the week-one reading says the desk misreads the new notes; the tool's output is the contract |
| `docs/how-flight-search-works.md` | 7.4 (the allowance), 7.8 (the cost table), and section 8's window and `by_date` entries, brought to what the code does |
| `docs/BOARD.md` | The cheapest-dates card moves to In progress pointing here; "Fastest is picked from the seven cheapest" leaves with step 1 |

No schema change, no new configuration, no new provider. Duffel-only
and Ignav-only deployments keep today's behaviour in full: no Ignav,
no calendar, and the advertised window stays ±3.

## Testing

- **The calendar client against `wiremock`**, as `IgnavClient` is
  already tested: the body for a one-way range and for a round trip
  (`stay_days` from the dates; `market`, `adults`, `cabin_class`,
  `max_stops` carried as the exact search carries them); a priced and
  a `no_price` date; a `price.status` of `verified` and of anything
  else; a 424 and a malformed body as errors, never as empty ranges.
- **The range and the selection, as unit tests**: ±15 spans 31 days
  and no more; a start before today is clamped and the cut days are
  the ones the note names; the named day is confirmed even when it is
  the dearest or `no_price`; ties go to the nearer, then the earlier
  day; a priced day in a second currency is shown and not ranked.
- **The tool, against both providers mocked** in the manner of
  `a_flexible_search_covers_the_whole_window_one_day_at_a_time`:
  a ±3 search buys one calendar and three day-searches and answers
  from them; a calendar error buys the nearest days instead and
  names the rest unchecked; a repeated search in one request buys
  the calendar once.
- **The budget**: `grant_calendar` grants `1 + CONFIRM_DAYS`, the
  widest grant wins over a narrower one and is not summed with it,
  and the fallback's days claim against it.
- **The ranking regression**: nine offers with the direct flight
  dearest (the board's own example) puts that flight under Fastest;
  `rows` still holds seven.
- **By hand, as a script** in the manner of `scripts/jev-probe.py`
  and `scripts/flight-cost.py`: step 0's live probe of the endpoint,
  kept as `scripts/ignav-calendar-probe.py` with its own test, so
  the reading after a week runs the same questions again.

## The order to build it in

Each step deploys on its own and leaves Scout working.

0. **Probe.** Everything under "What is not yet verified", against
   the live API, as the script above. No production code.
1. **The Fastest fix.** `rank` groups before it truncates, plus its
   regression test. No provider change, no output change.
2. **The calendar client.** `cheapest_dates` and `CalendarDay`, unused
   by the tool, with their tests.
3. **The calendar path at ±3.** Confirm selection, `DayPrice`'s new
   fields, `grant_calendar`, the notes, the fallback — inside the
   window that exists today, so the only change a traveller can see
   is truer `by_date` figures and a cheaper bill. Then widen:
4. **±15.** `validate`, the parameter description, and the clamping
   take `CALENDAR_MAX_FLEX_DAYS`; `docs/how-flight-search-works.md`
   and the board are brought up to date in the same change.

## Reading it after a week

On `/metrics` and in the log, as the board reads its other cards:
calendar requests against exact day-searches bought
(`flight_search` rows and the calendar log line), the share of
flexible searches that fell back and why, and — the number this
design is a bet on — calendar estimate against confirmed price on
the same day, from the traces. If the estimates are routinely far
from the exact prices, `CONFIRM_DAYS` rises or the calendar is
demoted to ordering the per-day searches it already orders well.
If they hold, the natural next question is a month view, which the
same 31 days already nearly is.

Left out, deliberately: Ignav's flexible multi-leg search, caching
calendar answers across requests (fares move hourly; the per-request
memo is the honest lifetime), and confirming a day the traveller
picks from the estimates in a later message — a second `search_flights`
call for that date does it today, from the same tool, at one
day-search.
