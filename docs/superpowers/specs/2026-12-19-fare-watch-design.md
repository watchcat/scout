# Fare Watch: Told When a Flight Is Cheap — Design

## Purpose

"Tell me when Amsterdam–Lisbon in May is under €120." Scout can watch a
shop's price today and cannot watch a fare. This adds a second kind of
watch: Scout asks Ignav once a day what the route costs, in Rust, and
sends one message when the fare is cheap enough, naming a flight that a
confirming search actually found. Watching exact dates, it also reads
the month round them, and says once when moving the trip a few days
would bring it under the price asked for.

It is the price watch of 2026-11-17 with a different reader. The daily
tick, the endings, the one message, and the rule that no model reads or
states a price all stay as they are.

## What is there today

Read from the code on 2026-12-19.

| fact | where |
|---|---|
| A watch is a row of `price_watches`, read every 20 h by the hourly maintenance tick, ended once with one message: `hit`, `unreadable`, `unreached`, `expired`, `stopped` | `watch.rs`, `store.rs` |
| The pass is written against a `Reader` trait that takes a URL and returns `Reading::{Price, Unreadable, Refused, Failed}`; `decide` is pure | `watch.rs` |
| A watch needs a target the user said; an account holds at most 10 live watches (`MAX_LIVE`), each for 60 days (`DAYS`) | `watch.rs`, `tools/watch.rs` |
| Ignav prices one journey (`search`, $0.002) and up to 31 departure dates in one request (`cheapest_dates`, $0.002, `CALENDAR_MAX_DAYS`); a calendar day names no flight | `tools/ignav.rs` |
| Ignav fares are `Approximate` or `Unconfirmed`, never `Bookable`; Duffel's are `Bookable` at $0.005 a search | `tools/ignav.rs`, `tools/duffel.rs` |
| `merged_search` asks Duffel and Ignav together for one day; `rank` orders the result in Rust | `tools/duffel.rs` |
| Every billed search is recorded against the account that caused it (`flight_search`) and shown in `/stat` | `store.rs`, `tools/duffel.rs` |
| The trip desk holds the flight tools; the main agent holds `watch_price`, `list_watches`, `stop_watch`. Both lists are closed and tested | `flights.rs`, `agent.rs`, `injection.rs` |

## Decisions taken

With the person who asked for this spec, 2026-12-19:

1. **Both shapes are watched.** Exact dates, or a window of up to 31
   departure dates with an optional fixed stay.
2. **Two triggers.** An amount the user named, or, when they named none,
   a drop of 15% from the fare read on the day the watch started.
3. **A hit ends the watch.** One message. To go on, the user asks again.
4. **A hit is confirmed first** by one merged Duffel + Ignav search. No
   message goes out on a calendar estimate alone.
5. **Exact dates are read with their neighbours.** The daily request for
   an exact-date watch is the 31-day calendar around those dates, at the
   same price as a single search, and a message offers other dates when
   they are cheaper.
6. **A cheap neighbour is a reason to write, once.** When the user's own
   dates are still too dear and a date near them is under the threshold,
   Scout says so in one message and goes on watching the user's dates.

7. **Two providers, by role.** A watch is read by a *range* provider,
   one that prices a span of dates in a request, and confirmed by an
   *exact* provider, one that prices a journey and names its flights.
   Today there is one of each. More providers are coming, and the pair
   will then be chosen from a list; the code is written against the two
   roles and not against Ignav and Duffel.

Mine, to be overruled if wrong:

8. A fare watch counts toward the same 10 live watches, and at most 5 of
   the 10 may be fares, because each check is billed.
9. A range provider is required: today that is Ignav. Without `IGNAV_API_KEY` the tool is not registered.
   Duffel is optional: without it a hit is confirmed by Ignav's exact
   search alone and the message says "from".

## Two roles

| role | what it must do | today |
|---|---|---|
| range | price every departure date of a span, up to 31, in one request, with an optional fixed stay | Ignav `cheapest-dates` |
| exact | price one journey on given dates and name the flights, saying for each whether the price can be paid as stated | the merged search: Duffel and Ignav together, or Ignav alone |

Each is a trait with one method, and a provider that can do both
implements both. `fare_pair(deps)` is the one place that says which two
a watch gets; today it has nothing to choose between, and returns none
when no range provider is configured, which is when `watch_fare` is not
offered.

Two things follow from the pair being a choice:

- **A watch keeps its range provider.** Two providers price one route
  differently, and a drop watch compares today's fare with the first,
  so both must come from one source. The row names the provider
  (`range_provider`), and every daily read goes to it. A provider that
  is no longer configured answers nothing, which the seven-day rule
  already ends with a message.
- **The exact provider is chosen at each check.** A confirmation stands
  by itself, so the best exact provider of the day is used; the row
  keeps which one confirmed (`confirmed_by`).

How a pair is chosen when there are several of each, by route, market
or price, is not designed here. The seam is; the rule waits for the
second provider.

## The watch

### What a person can ask for

| asked | watched | daily request |
|---|---|---|
| "AMS–LIS, 12 to 16 May, under €120" | that outbound and return; the 30 other departures round it are read and not watched | one `fares/cheapest-dates` |
| "AMS–LIS one way on 12 May" | that day; its neighbours read the same way | one `fares/cheapest-dates` |
| "any day in May, 4 nights" | each departure 1–31 May, back 4 days later | one `fares/cheapest-dates` |
| "any day in May, one way" | each departure 1–31 May | one `fares/cheapest-dates` |

Every daily request is a calendar, so every watch costs the same $0.002
a day. Ignav's exact search is used only to confirm.

A window is 2 to 31 departure dates. A longer one is refused with a
sentence saying so; it is not split into several watches.

The price watched is the lowest fare the request returns in the watch's
currency, for the whole party. Adults, cabin and maximum stops are kept
on the watch and sent every day, so the daily fare is for the same
question as the first.

### Other dates, for a watch on exact dates

The calendar for an exact-date watch is 31 departure dates with the
user's own date in the middle: 15 days before to 15 after, moved later
where that would start before tomorrow, so the user's date is always
inside it. A round trip is priced with the user's own length of stay on
every date; Ignav's calendar has no other way to price a return.

Only the user's own dates can end the watch. Their fare is what is set
against the target or the drop to make a hit.

The neighbours are said in three places:

- the answer when the watch starts: "Leaving 9 May instead is from €84,
  €38 less";
- the hit message, when a neighbour is cheaper still;
- a message of their own, the **other-dates message**, below.

A date is offered when it is cheaper than the user's by `WORTH_MOVING`,
10% and at least €15 (both constants, both guesses), and at most the
two cheapest are named. In the start answer they are calendar estimates
and are said as "from". In a hit message the cheapest of them is put
through the same confirming search as the hit, inside the same limit of
two searches a check, and is named only when it confirms. The offer is
dates and a price; Scout does not change the watch or a trip.

### The other-dates message

Three kinds of message can now come from a watch on exact dates: the
hit, the endings without a hit, and this one.

It is sent when, at a daily check, all of these hold:

- the user's own dates are not a hit candidate;
- a neighbour is: at or under the target, or for a drop watch at or
  under 85% of the fare the user's own dates started from;
- that neighbour is worth moving to by `WORTH_MOVING`, measured against
  today's fare for the user's dates;
- it confirms in a merged search, as a hit must;
- this watch has not sent one before.

It says what the user's dates cost today, the date that is cheaper, the
flight found on it and its price and kind, and that the watch is still
running on the dates asked for: "12–16 May is still from €158. Leaving
9 May and back 13 May is €112.40, bookable now. I am still watching
12–16 May."

It does not end the watch, and it is sent once in a watch's life. A
watch that wrote "9 May is cheap" on Monday does not write "8 May is
cheap" on Tuesday; a person who took no interest the first time is not
asked daily. The row keeps when it was sent and what it offered
(`offered_at`, `offered_on`, `offered_price`). A neighbour that does not
confirm sends nothing, uses nothing up, and may be offered on a later
day.

A window watch never sends one: every date in a window is the user's
own, and its cheapest is the hit.

### The tool

`watch_fare`, on the trip desk, beside `search_flights`. Arguments:

```
origin, destination        IATA codes
depart_from                first departure date
depart_to                  last departure date; absent = exact date
return_date                exact dates only; absent = one way
stay_days                  window only; absent = one way
adults, cabin_class, max_connections   as search_flights takes them
target, currency           the amount the user named; both or neither
```

There is no field for a current fare and none for a percentage. With no
`target` the watch is a drop watch, and the 15% is a constant in
`fare_watch.rs` (`DROP_PERCENT`). The description tells the model to
pass a target only when the user said an amount, and never to compute
one.

The result is `{watching, id, say}` as `watch_price` answers. `say` is
written in Rust and carries the fare read today and what will end the
watch.

`list_watches` and `stop_watch` stay on the main agent and cover both
kinds. Fare watches draw their ids from `price_watches_id_seq`, so an id
names one watch of either kind and `stop_watch(id)` needs no second
argument.

### Starting

1. Validate: codes, dates in the future, window length, target of one
   cent or more.
2. Refuse, with a sentence, a route and dates this account already
   watches, or an account at its limit (decision 8).
3. Read today's fare with the same reader the daily pass uses. This is
   billed and recorded as the account's flight search.
4. Refuse when nothing was priced, or when the fare's currency is not
   the target's. Scout does not convert currencies.
5. A target watch whose first fare is already at or under the target is
   not started. The answer is the fare and the flight, as a search would
   give them.
6. Otherwise insert the row and answer.

### The daily check

Fare watches are taken up in the same hourly tick, after the shop
watches, with a pass budget of their own. Due means last checked 20 h
ago or more, as today.

For each due watch:

1. Drop departure dates that are today or past. A window shrinks from
   the front; an exact watch whose departure has arrived ends as
   `expired`.
2. Ask Ignav. The result is one of the four `Reading`s:
   - `Price`: for a window, the lowest fare in the watch's currency and
     the date it is on; for exact dates, the fare on the user's own
     date, with the cheaper neighbours beside it.
   - `Unreadable`: Ignav answered and priced nothing, or only in another
     currency.
   - `Failed`: an HTTP error, a timeout, an answer that did not decode.
   - `Refused` is not used; a fare provider has no bot wall.
3. Decide, in a pure function, in cents:
   - target watch: a hit candidate when fare ≤ target;
   - drop watch: a hit candidate when fare ≤ first fare × 0.85.
4. A hit candidate is confirmed (below). Confirmed, the watch ends as
   `hit`. Not confirmed, the check is recorded as read and the watch
   goes on.
5. With no hit candidate, an exact-date watch that has offered nothing
   yet looks for a neighbour to offer (above). Confirmed, the
   other-dates message is sent and the watch stays live.
6. The other endings are the price watch's own: three checks running
   with nothing priced end it as `unreadable`; seven days with no answer
   at all end it as `unreached`; 60 days, or the last watched departure
   passing, end it as `expired`.

`last_price` and `lowest_price` hold Ignav's daily figure. The
confirming search's figure is kept apart, in `confirmed_price`, and only
on the row that hit.

### Confirming a hit

One `merged_search` for the candidate's exact dates, with the watch's
party and filters. For a window that is the cheapest date; when it does
not confirm and a second date is also at or under the threshold, that
date is tried too. For exact dates it is the user's own, and the second
search is the cheapest neighbour worth moving to. Two confirming
searches a check at most.

The search confirms when its cheapest flight in the watch's currency is
at or under the threshold. The message then carries that flight and that
price, and says which kind of price it is:

- `Bookable` (Duffel): "€112.40, bookable now".
- `Approximate` or `Unconfirmed` (Ignav): "from €112, check the live
  price at the link".

A candidate that does not confirm sends nothing. It is counted
(`fare_watch_unconfirmed`), because how often Ignav's calendar promises
a fare nobody can find is the number that says whether this design
works.

### The message

Written in Rust, one per watch, through the outbox as a price watch's
is. The other-dates message goes the same way, under an outbox key of its
own, so that it and the watch's ending are each sent exactly once.

A hit says: the route, the dates, the price and its kind, the
carrier and times of the flight found, the fare the watch started from,
and where to book. For a flight Ignav found, that is the first seller's
address from its booking-links lookup, an airline's before an agent's.
For a Duffel offer there is no address in the message: Duffel's checkout
link is single-use, expires a day after it is made, and opens on an
empty search box, so the message ends "Reply here and I will get you a
booking link", and the desk makes one when asked.

Carrier names and anything else a provider wrote pass through the same
tidying as a product's title, so a provider's text cannot put a link or
a command into a message Scout sends unasked.

The other endings each say what was read and when, in the price watch's
words with "fare" for "price".

## Data

A new table, not new columns on `price_watches`: a fare watch has no
URL and a price watch has no route, and half of each row would be NULL.

```
fare_watches
  id                BIGINT PRIMARY KEY DEFAULT nextval('price_watches_id_seq')
  account_id, channel, address            as price_watches
  origin, destination                     TEXT
  depart_from, depart_to                  DATE   (equal for exact dates)
  return_date                             DATE, NULL
  stay_days                               BIGINT, NULL
  adults                                  BIGINT
  cabin_class                             TEXT, NULL
  max_connections                         BIGINT, NULL
  currency                                TEXT
  target                                  DOUBLE, NULL  (NULL = drop watch)
  first_price, last_price, lowest_price   DOUBLE
  lowest_on                               DATE, NULL  (window: the date of last_price)
  range_provider                          TEXT  (who reads it daily; never changes)
  confirmed_price                         DOUBLE, NULL
  confirmed_by                            TEXT, NULL  (the exact provider that confirmed)
  offered_at                              TIMESTAMP, NULL  (the other-dates message)
  offered_on                              DATE, NULL
  offered_price                           DOUBLE, NULL
  last_checked_at, last_read_at, unreadable_streak, unreached_since,
  created_at, expires_at, ended_at, ended_why      as price_watches
```

It is added by a migration step with the backup-first rule the
`price_watches` step follows. Ended rows are kept 90 days, as theirs
are. Account merge and account deletion treat it as they treat
`price_watches`.

## Code

| file | change |
|---|---|
| `fare_watch.rs` (new) | `FareReader` trait, `IgnavFareReader`, `start`, `decide`, `check_due`, the sentences |
| `watch.rs` | `Reading`, `money`, `at_or_under`, `day`, `deliver_to`, `tidy_title` shared, not copied; `listed` and `say_stopped` learn the second kind |
| `tools/fare_watch.rs` (new) | `WatchFareTool` |
| `tools/watch.rs` | `list_watches`, `stop_watch` read both tables |
| `store.rs` | the table, its migration, the queries, merge and deletion |
| `flights.rs` | the tool on the desk; two sentences in `FLIGHT_PREAMBLE` |
| `core.rs` | the second pass in `run_maintenance` |
| `metrics.rs` | `fare_watch_asked`, `_checked`, `_ended`, `_unconfirmed`, `_offered`, `fare_watches_live` |
| `injection.rs` | `WatchFareTool` in `DESK_ACTS`; the probe's `ACTS` in `scripts/injection-probe.py` |

`fare_watch.rs` does not go through the `Reader` trait of `watch.rs`:
that one takes a URL. It reuses the `Reading` type and the shape of
`check_due`, so the two passes are tested the same way, on a clock the
test holds.

## Cost

List prices, 2026-12-19.

| act | cost |
|---|---|
| a daily check | $0.002 |
| a confirmation with Duffel | $0.007, twice at most |
| one watch, 60 days, one hit, both confirmations | about $0.13 |
| an account at 5 fare watches, every day, worst case | $0.60 for 60 days |

Every request is recorded against the watch's account under a kind of
its own (`fare_watch`), so `/stat` shows what watching costs apart from
what searching costs.

## Testing

- `decide`: target and drop, at the threshold to the cent, each ending,
  a window that shrinks to nothing.
- Other dates: the user's date is inside the calendar at every distance
  from today; a cheap neighbour alone never ends a watch; one under
  `WORTH_MOVING` is not named; an unconfirmed one is left out of a hit.
- The other-dates message: sent once and never twice; not sent on a day
  the user's own dates hit; not sent by a window watch; an unconfirmed
  neighbour leaves the one message unspent; the watch is live after it
  and can still hit.
- `start`: every refusal has its sentence; a first fare at the target
  starts nothing; a currency that differs is refused.
- The pass on a held clock: a candidate that confirms ends the watch and
  writes one outbox row; one that does not confirm writes none and stays
  live; a second confirming date is tried once; a panic in a read does
  not take the pass down.
- Ignav and Duffel behind wiremock, as the provider tests are today.
- The migration: a database from before the table keeps its rows and
  takes a fare watch.
- No sentence of a message carries a provider's text untidied.
- The closed tool lists and the injection probe gain `watch_fare`, and
  the desk's prompt test holds that nothing a tool returned is a reason
  to start one.

## Changed while it was built

Recorded on 2026-12-19, after the code was written and reviewed.

- **A watch keeps its market.** The row has a `market` column: the
  two-letter country the fares are asked in, which decides their
  currency. A run knows it from the traveller's profile; the daily pass
  has no run, and asking in the provider's default would read a euro
  watch in dollars and end it as unreadable three days on.
- **A window is never written back shorter.** It shrinks in what is asked
  for, not in the row: a window stored as its last day alone would read
  as exact dates, one way.
- **A window's hit names its date**, and the row keeps the date that
  confirmed (`lowest_on`), which is not always the calendar's cheapest.
- **The pass runs with no provider configured** and asks nobody, so a
  watch whose provider is gone ends after seven days with a message and
  is not left live for good.
- **`watch_fare` may be called three times a request**, counted on calls
  and not on watches started: a call that starts nothing has still bought
  a reading.
- **What a provider would refuse is refused first**: the same airport
  twice, an unknown cabin, more than two stops, a stay over 60 days, a
  date more than 360 days out. None of these is asked or billed.
- **A confirming search is dated by the watch**, not by the return date
  the calendar echoes back.
- **The cap of ten holds from both sides**: starting a price watch counts
  fare watches too.
- **`/stat` has a "Fare-watch requests" section**, apart from flight
  searches.

Not done: the injection probe does not cover `watch_fare`, since it
drives the main agent and the tool is the desk's; a first fare already
under the target is said with the calendar's figure and names no flight;
the booking-link lookup for a fare Ignav found is a request that is not
logged against the account.

## Open questions

1. Whether Ignav's calendar and its exact search agree often enough.
   `fare_watch_unconfirmed` answers it; if most candidates fail to
   confirm, the calendar is the wrong daily reader for windows.
2. Whether a calendar day's estimate for one exact date is as good as
   an exact search for it. If it is worse, an exact-date watch pays for
   its neighbours in missed or false candidates, and should read both.
3. Whether 15% is the right drop. It is a guess; the count of drop
   watches that end `expired` against `hit` will say.
4. Whether the market Ignav is asked in should follow the account's
   delivery country. Today it is one setting for all.

## Out of scope

- Watching without being asked: a trip's route is not watched until its
  owner says so.
- "Anywhere cheap" and windows over 31 days.
- The rule that picks a pair from several providers, and any second
  provider itself.
- A history of daily fares, and a trigger measured against it.
- Converting currencies.
- Re-arming a watch after a hit, and a second other-dates message.
- Moving the dates of a watch or of a trip for the user.
