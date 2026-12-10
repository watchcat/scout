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

Changed after a review of this text on the same day: the calendar runs
beside the per-day search for a week before it replaces it ("Shadow
first"); what a traveller loses at ±3 is written down; the cost is
given for a run and not only for a call; a failed calendar hands its
claim back; a range refused for its first day is asked once more
without it; and the desk's prompt in `flights.rs` is among the things
that change.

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
| The flight desk's prompt tells the model `flex_days (max 3)`, and the guidance that follows a window search calls `by_date` "the cheapest fare per day", with no word for a figure that is an estimate | `flights.rs`, the desk's preamble and `WINDOW_GUIDANCE` |
| A run spends the allowance, not the window: every measured flexible run bought `4 + 2 × flex_days` day-searches where one pass over the window needs `1 + 2 × flex_days`, three more every time. What the three were has not been read from the traces | board, "The flight desk spends its whole search allowance"; `docs/how-flight-search-works.md`, 7.9 |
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
| How the calendar earns the right to choose | In shadow first: at ±3 the per-day search answers as today and the calendar is bought beside it, for one more request, so its choice of days is held against all seven. It chooses for real only after that reading ("Shadow first") |
| When the calendar cannot answer | Silent fallback to today's per-day search over the nearest days; the reply says which days were actually searched, as it already does for days the allowance could not afford. The failed calendar's claim is handed back, and a range refused for its first day is asked once more without that day before falling back |
| New configuration | None. The calendar is used whenever Ignav is configured, exactly as Ignav's exact search is today; the fallback is what makes that safe |
| What the model is told | The tool's output and notes say which days are estimates and which were searched, and the desk's own guidance for `by_date` says the same. The parameter description's max and the desk's prompt follow the path: ±15 with Ignav, ±3 without |

The numbers in this design — 3 confirmed days, ±15, 31 dates — are
starting values held in named constants, not measurements. The reading
after a week (below) is what moves them.

## What is not yet verified

Step 0 of the build order asked the live API what it could, with
Scout's own key; what it answered is the next section. These two are
left, and the shadow week settles them.

- How far a calendar price sits from the exact price for the same
  day, and, which matters more, whether the days the calendar calls
  cheapest are the cheapest days. Neither can be read from the days
  the live path confirms: those are the days the calendar chose, so a
  day it called dear that was the cheapest is never searched and never
  seen. The shadow step measures both on all seven days of a ±3
  window, and decides whether 3 confirmed days is the right number.
- What a run buys beyond its first pass over the window. The cost of
  this design for a run depends on it ("The allowance, and what it
  costs"), and the traces of the measured runs have not been read.

## What the probe found (2026-12-10)

`scripts/ignav-calendar-probe.py`, run once at 20:30 UTC with market
`NL`: seven calendar requests and three exact ones.

1. **The shape is as documented.** AMS→LIS one-way, 31 days: 200 in
   1.5 s, top-level `dates`, `destination`, `observed_at`, `origin`;
   31 entries, each with `departure_date`, `price`, `status`. The probe
   did not check that the entries come in date order, and nothing in
   the design depends on it.
2. **Every date was `priced`, so an unpriced entry has not been seen.**
   All 31 had `price.amount`, `price.currency`, `price.status`. What a
   `no_price` entry carries as its `price` is still the documentation's
   word; the client takes a missing or null price as no price.
3. **A round trip's entries carry `return_date`.** Seven days with
   `stay_days: 7`: 200 in 3.3 s, the same keys and `return_date`.
4. **`cabin_class: "economy"` and `max_stops: 0` are accepted**, spelled
   as the exact search sends them: 200 in 1.0 s.
5. **One currency across every range: EUR.**
6. **Every price was `unverified`.** `verified` was not among the
   statuses in any of the four answers.
7. **A range too early or too long is a 400, not `unsupported_search`.**
   A range starting yesterday (UTC):
   `{"error":{"type":"invalid_request","code":"departure_date_in_past","message":"departure_date cannot be earlier than today at the origin airport.","field":"departure_date_range.start"}}`.
   Thirty-two days:
   `{"error":{"type":"invalid_request","code":"invalid_date_range","message":"departure_date_range must include 1 to 31 dates.","field":"departure_date_range"}}`.
   Each came back in 0.4 s.
8. **"Today" is the origin's.** NRT→SIN starting 2026-12-10, asked at
   20:30 UTC when it was already the 11th in Tokyo, was refused with
   the same `departure_date_in_past` body. A range from AMS starting
   the same day was answered. So the retry without the first day
   ("Clamping") is needed, and the refusal to key it on is status 400
   with code `departure_date_in_past`.
9. **The estimate was the exact price on all three days tried.**
   Cheapest, middle and dearest of the 31, each against
   `/fares/one-way` for the same day: 86.0 and 86.0, 107.0 and 107.0,
   159.0 and 159.0. Three days on one route say the calendar is not
   wild; whether its cheapest days are the cheapest days is the shadow
   week's question.

Not seen: a 424 `unable_to_complete_request`, which the probe had no
way to provoke.

## The pieces

All inside `scout-core`, beside what exists. Nothing outside the
flight tools learns that a calendar exists.

| piece | what it does |
|---|---|
| `IgnavClient::cheapest_dates` (new, `tools/ignav.rs`) | One calendar request. Builds the body from a `FlightQuery` and a date range, parses `dates` into `CalendarDay`s, maps `price.status` through the same `verified` → `Approximate`, else `Unconfirmed` rule `flight()` uses. Errors are `IgnavError`, as the exact search's are |
| `CalendarDay` (new, `tools/ignav.rs`) | One date: `date`, `return_date` when the trip returns, `cheapest: Option<f64>`, `currency: Option<String>`, `price_status: Option<PriceStatus>`. `None` price is a checked day with no fare (`no_price`), not a gap |
| `FlightSearchTool::call` (changed, `tools/duffel.rs`) | Chooses the path: calendar when the window is flexible and Ignav is configured, per-day otherwise or on fallback. Owns the confirm selection and the notes that say which days are which |
| `FlightBudget::grant_calendar` (new, `tools/budget.rs`) | The allowance for a calendar window: `1 + CONFIRM_DAYS` in place of `2 × flex_days`, widest-grant-wins as `grant_window` does today. Also holds the calendar memo, beside the day memo |
| `FlightBudget::hand_back` (new, `tools/budget.rs`) | Returns one claimed unit. There is none today: a claim, once made, is spent. Used for a calendar that failed, which Ignav does not bill, so the fallback's days are not paid for with a request nobody was charged for |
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
   ├─ refused for its first day ──► once more, without that day
   ├─ calendar failed ──► its claim handed back; per-day path over
   │                      the nearest ±3 days, remaining days named
   │                      as unchecked in a note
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

**Neighbouring days.** The two cheapest other days will often be next
to each other at nearly one price, so three confirmed days can be one
cheap patch of the window and nothing from the rest of it. Left as it
is: the traveller asked for the cheapest. The shadow reading says how
often it happens, and whether one of the three should be kept for the
cheapest day on the other side of the named one.

**Clamping.** The range sent is the window as asked, cut to what can
be priced: the start is not before today (UTC — the origin's own
timezone is not Scout's to know from a code), and the whole range
spans at most 31 days, which `CALENDAR_MAX_FLEX_DAYS = 15` already
guarantees. UTC's today is yesterday at an origin east of Greenwich
for some hours of every day, up to fourteen at the far end, and a
range that starts on it is refused whole: a 400 with the code
`departure_date_in_past` (the probe, point 8).
Falling back there would buy seven day-searches for a calendar that
was one day too wide, so a range refused that way is asked once more
with its first day cut, and only a second refusal falls back. The
refused request is unbilled and its claim is handed back. Days cut by the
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

## Shadow first

Jev's choice of tier was written down for a week before any run went
where it said, and its reading of pages is being written down now.
The calendar is given the same week, for the same reason: what it
would get wrong cannot be seen once it is the one choosing.

In shadow a flexible search is today's, to the letter: every day of
the window is bought, `by_date` and the picks come from those
searches, the cap stays ±3 and the traveller is told nothing new. One
calendar request for the same window is bought beside it, one a
request and counted apart from the allowance (which a refusal quotes,
so it must stay what it was), and its failure changes nothing but a
log line. With every day known both ways, one
line a search says, in the style of the memo line:

- the three days the calendar would have confirmed, and how much
  dearer the cheapest flight on them is than the cheapest flight of
  the window: nothing, when its days held it;
- the same among **bookable** prices, which are Duffel's: the calendar
  is Ignav's alone and may never rank the day that has the best one;
- each day's estimate against Ignav's exact cheapest and against the
  cheapest of both providers, as a signed difference;
- the days it priced, the days it said `no_price` where a flight was
  found, and how long it took.

The numbers go to one row of `flight_calendar_shadow` as well: a tool
has no way into the `/debug` trace but its output, which must not
change, and a pod's log does not outlive a deploy. The row has the days
the calendar would confirm, how much dearer the best flight on them is
than the best of the window (`cheapest_miss`, and `bookable_miss` among
prices that can be paid; zero when its days held it), and every day both
ways as JSON. The calendar is asked for after the day-searches have
answered, in a task nobody waits for, and only where every day of the
window was searched. A shadow search costs $0.051 where today's costs
$0.049.

The calendar goes live when the reading says its three days hold the
cheapest day, and the cheapest bookable day, often enough to answer
for; what "often enough" is, is decided with the numbers in hand and
written here. If they do not, `CONFIRM_DAYS` rises, or the calendar
only orders the per-day searches, as "Reading it after a week" says.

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

That table is one call. A run is what is billed, and a run has so far
spent its whole allowance:

| a ±3 run | allowance | if all of it is spent |
|---|---|---|
| today, as measured | 4 + 6 = 10 day-searches | $0.070 |
| with this design | 4 + 1 + 3 = 8: one calendar, seven day-searches | $0.051 |

So the saving this design can promise for a ±3 run is $0.019, not the
$0.026 the first table suggests, until it is known what the desk does
with the four units the first call leaves it. Two things follow.
The traces of the measured runs are read during the shadow week for
what the three extra searches were: if they were a second pass over
days the calendar now prices, they go by themselves; if they were
other airports or other filters, they stay, and the base of 4 is the
thing to look at, on its own card. And the reading after a week
counts day-searches bought per run on the calendar path, not per
call. At ±7 and ±15 there is no today to compare with: the run costs
what a ±3 run does, for a window that could not be asked for at all.

**What ±3 gives up.** Today each of the seven days is searched at both
providers, so each day's figure can be a price that can be paid, and
the cheapest bookable fare of the week is found wherever it is. With
the calendar, four of the seven days carry an Ignav estimate and are
never put to Duffel. A fare Duffel sells cheapest on a day Ignav ranks
fourth is not found. That is the trade for the wider window and the
smaller bill, and the shadow reading is what says how often it would
have cost a traveller the better price.

- `grant_calendar` replaces `grant_window` when the calendar path is
  planned: extra allowance `1 + CONFIRM_DAYS` (one for the calendar,
  one per confirmed day), widest grant wins, as today. A calendar
  that failed hands its unit back (`hand_back`), so on a first search
  the fallback has all of 4 + 4 for its seven days. Without that the
  count is seven exactly and one earlier search in the request leaves
  a day unsearched; where the allowance still does not reach, the
  existing unaffordable-days note already says what was not searched. A loop asking route after route still meets the same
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
| `tools/budget.rs` | `grant_calendar`, `hand_back`, the calendar memo, and their tests beside `grant_window`'s |
| `flights.rs` | The desk's preamble says `flex_days (max 3)`: it takes the cap of the path, as the parameter description does. `WINDOW_GUIDANCE` calls `by_date` "the cheapest fare per day": with the calendar live it says that a day marked `confirmed` was searched for flights, that any other figure is an estimate to be given as "about", and that the cheapest day is named from the confirmed ones, with a cheaper estimate mentioned as worth a search. The tool's notes say it too, but this is the text the desk follows when it writes `by_date` out |
| `agent.rs` | Nothing: the main prompt gives no cap for a window; the desk's does |
| `docs/how-flight-search-works.md` | 7.4 (the allowance), 7.8 (the cost table), and section 8's window and `by_date` entries, brought to what the code does |
| `docs/BOARD.md` | The cheapest-dates card moves to In progress pointing here; "Fastest is picked from the seven cheapest" leaves with step 1 |
| `tools/calendar.rs` (new) | The range to ask about, the days a calendar would confirm, and the comparison with a searched window: pure, and shared by the shadow and the live path |
| `store.rs`, `store/calendar_shadow.rs` | The `flight_calendar_shadow` table, its row and step 33 |

One new table, `flight_calendar_shadow` (step 33), for the shadow's rows; no new configuration, no new provider. Duffel-only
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
  the fallback's days claim against it, and a unit handed back can be
  claimed again and is not handed back below nothing.
- **The shadow**, against both providers mocked: the answer is
  today's to the letter with the calendar bought beside it; a
  calendar that fails or is slow changes no byte of it; the line
  says which three days it would have confirmed and whether the
  cheapest and the cheapest bookable day were among them.
- **A range refused for its first day** is asked once more without
  it, the cut day is in the unchecked-days note, and a second refusal
  falls back having spent nothing on the calendar.
- **The desk's words** (`flights.rs`): the preamble's cap is the
  path's; the window guidance that follows a calendar search says
  "about" for a figure that is not `confirmed` and names the cheapest
  day from the confirmed ones, and the one that follows a per-day
  search is today's.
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
3. **The calendar in shadow at ±3.** Bought beside the per-day
   search, which answers as today; the selection is computed and
   written down, and nothing is done with it ("Shadow first"). A week
   of it is read, with the traces of what a run buys past its first
   pass, before the next step is begun.
4. **The calendar path at ±3.** Confirm selection in use, `DayPrice`'s
   new fields, `grant_calendar`, `hand_back`, the notes, the fallback,
   the desk's guidance — inside the window that exists today. A
   traveller sees truer `by_date` figures on the confirmed days,
   estimates on the other four where there were searched prices, and
   Scout a smaller bill ("What ±3 gives up"). Then widen:
5. **±15.** `validate`, the parameter description, the desk's
   preamble and the clamping take `CALENDAR_MAX_FLEX_DAYS`;
   `docs/how-flight-search-works.md` and the board are brought up to
   date in the same change.

## Reading it after a week

Twice. After the shadow week, from its log line and the traces: how
often the calendar's three days held the cheapest day and the
cheapest bookable one, how far an estimate sat from the exact price
on all seven days and not only the chosen ones, how often two of the
three were neighbours, how often it failed or said `no_price` where
flights were found, and what the measured runs bought past their
first pass. That reading decides whether step 4 is built as written.

After a week live, on `/metrics` and in the log, as the board reads
its other cards: calendar requests against exact day-searches bought
for a **run** and not for a call (`flight_search` rows and the
calendar log line), the share of flexible searches that fell back or
were asked twice and why, and estimate against confirmed price on
the confirmed days, which by then is a check on drift and no longer
the evidence. If the estimates are routinely far from the exact
prices, `CONFIRM_DAYS` rises or the calendar is demoted to ordering
the per-day searches it already orders well.
If they hold, the natural next question is a month view, which the
same 31 days already nearly is.

Left out, deliberately: Ignav's flexible multi-leg search, caching
calendar answers across requests (fares move hourly; the per-request
memo is the honest lifetime), and confirming a day the traveller
picks from the estimates in a later message — a second `search_flights`
call for that date does it today, from the same tool, at one
day-search.
