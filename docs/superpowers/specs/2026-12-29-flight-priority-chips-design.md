# Flight priority chips

Status: built on branch `feat/priority-chips`, 29 December 2026, from the plan
`docs/superpowers/plans/2026-12-29-flight-priority-chips.md`. See "Changed
while it was built" at the end. The priority weight was measured on two live
searches on 30 December 2026 and changed; see "Measured" below.

## Purpose

A flight answer today names up to six flights under three headings: Cheapest,
Fastest and Best balance. "Best balance" weighs price against total time and
nothing else, so it cannot serve a traveller who cares most about stops, or
about not leaving at 05:15.

This adds four buttons ("chips") under a flight answer, in Telegram and in the
web chat:

    Cheaper · Faster · Fewer stops · Better hours

One tap re-ranks the offers already found, with no new search and no model
call, and answers in under a second. The choice is remembered for the account
and applied to later searches.

The question is asked after the first answer, not before it. A settings screen
nobody opens is the UX limit the article on ranking named; a button under the
answer the traveller is already reading does not have it.

## What exists today

Checked in the code on `main` at `7a50ad5`.

- **Ranking is pure Rust.** `rank(flights)` in `tools/duffel.rs` filters to
  the dominant currency, deduplicates journeys, drops dominated rows and fills
  `Picks { cheapest, fastest, balanced }`, at most two each (`PER_GROUP`).
- **The answer is prose from the model.** The flight desk (`ask_flights`) is a
  sub-agent started fresh for each question. It calls `search_flights`, reads
  the picks and notes, and writes the reply. The main agent's history holds
  only that text.
- **Only the picks are remembered.** `ShownFlights` keeps
  `out.picks.all()` per conversation for 45 minutes, in memory, so a later
  turn can bind or look up one of them. The other offers are gone when the
  search tool returns. A measured Amsterdam–Hong Kong search had 363 journeys
  after deduplication and remembered 5.
- **Telegram already handles buttons.** `handle_callback` in
  `scout-telegram/src/bot.rs` serves Add and Ignore under booking nudges,
  with the data built and parsed in `arrivals.rs`.
- **The web chat ties an answer to its run.** Each answer bubble carries a
  `run_id`, used today by the Trace button and `GET /chat/runs/{id}/trace`.
- **A run returns text only.** `RunOutcome::Answered(String)`.
- **The account row has no preferences.** `accounts` holds `id`,
  `created_at`, `debug` and the booking handle.

## Decisions

### 1. One priority, not an ordering

A chip sets one priority. A fifth chip, **Balanced**, appears once a priority
is active and clears it.

A strict ordering of five dimensions with weights 16, 8, 4, 2, 1 inside the
square gives terms scaled 256, 64, 16, 4, 1: the first rank decides nearly
everything and the last two never change an outcome. One priority asks for
what the arithmetic can use. A full ordering is out of scope here.

### 2. Four dimensions, each on a scale that does not depend on the worst offer

Today's balance scales price and time to the range of the search, so one
expensive outlier compresses every other fare towards zero. The new scales
are anchored on the best offer only.

| Dimension | Value `x` for one flight | Range |
|---|---|---|
| Price | `(price − cheapest) / cheapest` | 0 and up, uncapped |
| Time | `(minutes − quickest) / quickest`; 1.0 when no duration is stated | 0 and up, uncapped |
| Stops | stops summed over the legs, divided by `2 × legs` | 0 to 1 |
| Hours | the worst departure or arrival of any leg, see below | 0 to 1 |

Price and time are uncapped on purpose: with a cap, a nonstop at five times
the cheapest fare would cost the same as one at double.

**Hours.** Local times, read from `departing_at_local` and
`arriving_at_local`, which are already local to their own airports. A
departure between 07:00 and 22:00 costs nothing; an arrival between 06:00 and
22:00 costs nothing. Outside the window the cost rises linearly with the
distance to the nearest edge and reaches 1.0 at four hours out. A flight's
value is the worst of its legs' departures and arrivals. A time that does not
parse costs nothing and is not guessed.

Layover length and a change of airport between flights are not part of this
dimension. They need data the `Connection` type would have to be checked for,
and belong to a later design.

### 3. The score

    score = sqrt( Σ (w_i × x_i)² )      lower is better

`w` is 3 for a chosen price, time or stops, 2 for chosen hours, and 1 for the
other three. Ties go to the
lower price, then the offer id, so the same input always ranks the same way.

The weights are named constants. Worked on the measured
Amsterdam–Hong Kong search, with **Fewer stops** chosen and the hours term
left out because the fixture has no times:

| Flight | Price | Time | Stops | Score |
|---|---|---|---|---|
| Air France out, KLM direct back | €870.00 | 29h 05m | 1 + 0 | 0.86 |
| Cathay Pacific nonstop | €1,272.96 | 26h 05m | 0 + 0 | 1.06 |
| Lufthansa Group (Swiss) | €814.30 | 31h 05m | 1 + 1 | 1.55 |
| China Southern | €616.67 | 36h 50m | 1 + 1 | 1.56 |

The half-direct itinerary at €870 comes first, the nonstop at double the
cheapest fare second. That is a defensible reading of "fewer stops first".
The tests pin behaviour, not the number.

### 4. What a re-ranked answer shows

Three headings, no flight twice:

- **Best for you** — up to three flights by score.
- **Cheapest** — one, as an anchor.
- **Fastest** — one, as an anchor.

The anchors stay so the traveller can see what the priority costs. With no
priority set, an answer keeps today's three headings and today's arithmetic:
this design does not change the default ranking.

### 5. Dominance over four dimensions

A flight is dropped only when another is no worse on all four dimensions and
better on at least one. Far more rows survive than under price and time
alone. That is acceptable: the score orders the survivors, and only six are
shown.

The surviving set is also what is kept for re-ranking (decision 6), because
the best flight under any of the four priorities is always inside it.

### 6. Keep the candidates of a run, in memory, for 45 minutes

A new store beside `ShownFlights`, keyed by `run_id`:

    RankableRuns: run_id → { account_id, conversation_id, journey, currency,
                             flights, at }

- `flights` is the deduplicated, dominant-currency set after four-dimension
  dominance, capped at 200 rows by score under no priority.
- Expiry is 45 minutes, the same as `ShownFlights`, for the same reason:
  fares go stale and a lookup re-checks them anyway.
- It lives in memory. A pod restart empties it, and a tap then says so
  (decision 9). Persisting offers that expire in minutes is not worth a
  table.

**One journey per run.** Chips are offered only when every search in the run
asked for the same journey: same dates, party and cabin, with origins and
destinations that are the same place by `metro::covers` (a search for `MIL`
and one for `MXP` are one journey). Their offers are pooled and deduplicated.
A run that searched several legs of a trip, or a flexible date window, gets
no chips.

### 7. The tap is answered by Rust, not by the model

A tap makes no provider request and no model call. Rust re-ranks the kept set
and renders the message itself.

The alternative, sending "re-rank for fewer stops" through the agent, needs
no new renderer but takes most of a minute, spends tokens, and counts against
a member's 20 requests a day. An instant, free, testable answer is the whole
point of the feature.

Consequences:

- **A renderer in Rust.** One function produces the message from the ranked
  flights. Each flight is one line of facts and its itinerary strips, which
  `Leg::itinerary` already supplies:

      Ranked for fewer stops

      Best for you
      Air France, from EUR 870.00 (approximate) · 1 stop out, direct back · 29h 05m
      AMS 10:25 26.02 ✈ CDG 1h 30m ✈ HKG 07:05 27.02
      HKG 12:40 12.03 ✈ AMS 18:55 12.03

      Cheapest
      …

- **Wording by price status stays in code.** Bookable prices are stated
  plainly; live and approximate ones are "from", with the status named. The
  notes `rank` writes today are instructions to the model and are not shown;
  the renderer has its own short labels for no checked bag, separate tickets
  and a price that cannot be paid here.
- **The flights shown are remembered.** The re-ranked picks go into
  `ShownFlights`, so "save the second one" in the next message can bind them
  exactly as it can after a search.
- **The exchange is written to the conversation.** Two turns are appended
  under a run row of their own: the traveller's ("Fewer stops first") and
  Scout's rendered text. The next model turn then knows what is on screen.
- **Not counted as a request.** A tap does not count against the daily cap
  and writes no provider usage. It is rate-limited per account.

### 8. The priority is remembered and applied to the next search

- A new nullable column `accounts.flight_priority` holds `cheaper`, `faster`,
  `fewer_stops` or `better_hours`. A tap writes it; **Balanced** clears it.
  This is a schema migration.
- `search_flights` reads it. With a priority set, the tool's output carries a
  `best_for_you` group in place of `balanced`, and one note telling the model
  the ranking follows the traveller's saved priority and to say so in the
  reply ("ranked for fewer stops first").
- The account page shows the saved priority and a way to clear it.

The priority belongs to the account that tapped, never to the conversation:
in a shared thread, one person's taste must not re-rank another's searches.

### 9. Who may tap, and what a dead button says

- Only the account whose run produced the set may re-rank it. Anyone else
  pressing the button in a shared chat is told to ask Scout themselves.
- An expired or lost set answers: "Those fares have expired. Ask me again and
  I'll search afresh." Nothing is re-ranked from stale data.
- A button this build does not recognise closes the spinner and does nothing,
  as `handle_callback` already does.

## Surfaces

### Core

- `tools/priority.rs` (new): `Priority`, the four scales, the score,
  four-dimension dominance, `rank_for(flights, Option<Priority>)`, and the
  renderer.
- `tools/rankable.rs` (new): `RankableRuns`.
- `tools/duffel.rs`: `search_flights` adds its deduplicated offers to the
  run's set and reads the account's priority. `rank` itself is unchanged.
- `run.rs`: `RunOutcome::Answered` grows from a string to the text, the
  `run_id`, and the chips to offer, if any.
- `rerank(core, account_id, run_id, priority)`: the one entry point both
  channels call. It checks ownership and expiry, saves the preference,
  re-ranks, renders, remembers the picks, appends the two turns and returns
  the text with the chips to show next.
- `store.rs`: the column, its migration, a getter and a setter.
- `metrics.rs`: `scout_flight_rerank_total{priority, outcome}` with outcomes
  `ok`, `expired` and `refused`.

### Telegram

- The chips are an inline keyboard on the last message of a flight answer,
  two per row. The active one is marked with a tick.
- Callback data is `pr:<run_id>:<code>`, well inside Telegram's 64 bytes.
  `handle_callback` learns this second family beside Add and Ignore.
- A tap on the original answer sends the re-ranked list as a new message and
  leaves the model's answer in place. A tap on a re-ranked message edits that
  message, so repeated taps do not flood the chat.

### Web

- The stream's end frame names the chips for the run. `chat.js` draws them
  under the bubble, beside where the Trace button goes.
- `POST /chat/runs/{id}/rerank` with the priority returns the text and the
  next chips. It sits behind the same session and form-token checks as
  `/chat/messages`.
- The first tap adds a bubble under the answer; later taps replace that
  bubble.
- `GET /chat/history` marks the runs whose set is still alive, so chips are
  drawn after a reload and not under answers that can no longer be re-ranked.
- The Telegram Mini App is the same page and needs nothing of its own.

## Testing

- **Scales and score.** Unit tests for each dimension, including a missing
  duration, a time that does not parse, a return with different stops each
  way, and an overnight arrival.
- **Behaviour, not constants.** For example: under Fewer stops a nonstop
  beats a one-stop at the same price; under Cheaper it does not when it costs
  twice as much; Balanced reproduces today's picks exactly.
- **Dominance.** A flight worse on price and time but with fewer stops
  survives; one worse on all four does not.
- **The renderer.** Golden text for a one-way, a return, a live price, an
  approximate price, a self-transfer and a fare with no checked bag.
- **The kept set.** Expiry, the 200-row cap, pooling of `MIL` with `MXP`, and
  no chips for a multi-leg run or a flexible window.
- **Ownership and expiry** through `rerank`, against a temporary store.
- **Telegram.** Callback data round-trips and stays under 64 bytes; an
  unknown family is ignored.
- **Web.** `chat.test.mjs` covers the chip model; a route test covers the
  form token and another account's run.
- **Recorded searches.** The live funnel test prints, for one real search,
  how many rows survive four-dimension dominance and the picks under each
  priority. The weight is settled from that output before release.

## Out of scope

- A full ordering of priorities, or weights the traveller sets.
- Layover length, change of airport, bags or airline preference as
  dimensions.
- Any model in the ranking.
- Changing the default ranking when no priority is set.
- Chips on flexible-date answers, multi-city trips and fare-watch messages.
- Persisting offers across a restart.

## Settled with the owner

1. **Language.** The re-ranked message is English only in this version. The
   model's own answers stay in the traveller's language.
2. **The hours window.** Departures 07:00–22:00, arrivals 06:00–22:00.
3. **Nuitee rows.** A bookable fare gets no preference over a cheaper live
   one. Ties go to the lower price; the wording carries the difference.

## Checked before planning

`RunOutcome::Answered` is bound in four places: the two Telegram handlers in
`bot.rs` (a test there counts them), `end_frame` in the web chat, and the
tests in `run.rs`. Nothing else reads it.

The web chat's mirror sends a thread's transcript to Telegram through an
outbox. A mirrored answer carries no chips in this version: the chips belong
to the channel the question was asked in. The two turns a tap appends are
transcript like any other and are mirrored as text.

## Changed while it was built

- **The web page shows every press as two turns.** The design had the first
  press add a bubble and later presses replace it. The server writes a
  You turn and a Scout turn for each press, so the page now appends both
  each time and moves the chips to the newest ranking. What is on screen is
  then exactly what a reload draws. Telegram still edits its ranking message
  in place.
- **A reload asks for its chips separately.** The design put the chips on
  each turn of `GET /chat/history`. They are served by `GET /chat/chips`
  instead, which lists the account's runs that can still be ranked. The
  transcript type is shared with the mirror and the shared-thread pages and
  did not need to change.
- **After a reload the chips sit under the original answer**, not under the
  last ranking: a ranking is saved under a run of its own, and the offers
  hang off the search's run.
- **A run's outcome is read in six places, not four.** `move_check.rs` and
  the trips route also bind it.
- **The daily cap needed no change.** It counts rows in the request log, and
  a press writes none. A test pins it.
- **A press is not rate-limited per account.** One kept set answers 30
  presses and then tells the traveller to ask again, which bounds it without
  a second limiter.
- **`rank_for` is given a one-way's stops as the whole scale.** One stop on a
  one-way costs 0.5, the same as a stop each way on a return. The spec's
  worked table is a return.
- **The schema step is 37.**

## What a review found, and what was done

An independent review of the branch found two faults that would have
shipped wrong answers, and five more worth fixing. All are fixed, each with
a test.

- **"Cheapest" and "Fastest" named flights that were neither.** Each anchor
  was the best of what Best for you had left over, so with the true cheapest
  already in the best three the heading went to the next fare down. An
  anchor is now the true extreme of the whole set or it is not drawn.
  Decision 4 reads "one, as an anchor"; it is at most one.
- **A Telegram press could write over the model's answer.** Which message
  was pressed was read from its first words, and the model is told to open
  with what the answer was ranked for. The button now says it: a chip under
  a ranking carries `:r` after its code.
- **A search with a saved priority and a press on the same chip ranked
  different sets.** The search now drops dominated rows first, as a press
  does.
- **The 200-row cap kept the cheapest rows**, which loses the quick, direct,
  dear end. It now cuts by distance from good on all four counts and always
  keeps the cheapest and the quickest.
- **The web press mirrored the reader's current thread**, not the one the
  turns were written to.
- **Pressing the chip already in force wrote two more turns each time.** A
  ranking that is already the last thing said is not written again.
- **A press refused as busy spent one of the set's thirty taps.** It is
  given back.

Also from the review: the pooled set filters by currency before choosing
the firmer copy; expired sets are evicted when a run ends as well as when a
search runs; the web page ignores an answer to a press once the reader has
switched thread; a press under an answer redraws that answer's tick and
keeps its open-trip button.

Left as they are, knowingly:

- The thirty-first press says the fares have expired. It is the tap limit.
- The priority is saved a statement before the turns are, outside a
  transaction. A failed write after it leaves the priority changed.
- `RankableRuns::add` reads and then writes. Tool calls in a run are
  sequential today, so nothing races it.

## Measured

Two live return searches, 28 February to 14 March 2027, one Duffel and one
Ignav request each, run twice: Amsterdam–Hong Kong (351 journeys, 12
contenders) and Amsterdam–Barcelona (594 journeys, 11 contenders, all direct).

- **Cheaper was wrong at 2.** Hong Kong listed €616, €869, €762, with a
  bookable €630 fare left out; Barcelona listed €142 before €139. At 3 both
  come out in price order: €616, €630, €616 and €139, €142, €147.
- **Faster and Fewer stops pick the same flights at 2 and 3.** On Barcelona
  they change nothing against no priority, which is right: every flight is
  direct and within 30 minutes of the rest.
- **Better hours stays at 2.** At 3 it put a 42h 35m journey first on Hong
  Kong, because a journey inside the window costs nothing on hours however
  long it is. At 2 it leaves Hong Kong as it is with no priority.

So `PRIORITY_WEIGHT` is 3.0 and `HOURS_WEIGHT` is 2.0. This is two routes on
one pair of dates, not a tuning.

## Not yet done

- **No test drives a press through a real Telegram update or a browser.** The
  handler's decisions are tested as functions; the handler itself is not.
