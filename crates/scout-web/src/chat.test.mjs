import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import {
  applyUpdate, escapeHtml, finalAnswer, linkify, parseFrame, shouldFollow,
  composerHeight, threadLabel, whenLabel, sendBody, resolveCurrent,
  threadVanished, parseItinerary, selectedCandidate, durationLabel,
  connectionCheck, tripTimelinePoints, tripLoadIsCurrent, savedFareQualifier, savedFareLine,
  tripPdfFilename, tripRoute, itemDateLabel, noFlightLine, bookedMark, itemState, tripDayRows,
  composerTarget, removeItemBody, keepBody, deleteTripBody, tripDeleteConsequence,
  noteParts, noteBody, holdBody, itemMenuEntries,
  localToday, todayInTrip, todayPositions, composeLabel,
  moveBody, warningBody, tripDays, dayChipDraggable, shouldPollChecks,
  traceLines, applyTraceFrame, traceDuration, isDebugCommand, keepFailedTurn,
  pendingRowsFor, freeRuns, freeDaysLine, freeDaysParts, stackRows, airportTitle, codeParts, codeTipPlace, fingerReaches, otherMailLines, otherMailDeleteLabel, handleProblem, readinessAlert,
  peopleLine, addedLabel, linkStateLine, tripBody, removePersonBody, handOverQuestion, handOverRefusal, tripAddressProblem, bookingAddress,
  shareQuestion, shareFailure, sharedMark,
  ITINERARY_NOTE,
  CONFIRM_ARM_MS,
} from './chat.js'

test('a Replace clears what was shown rather than extending it', () => {
  // The browser half of the protocol's security property: reasoning the
  // run retracts must leave the screen.
  let answer = ''
  answer = applyUpdate(answer, { Append: 'secret reasoning' })
  answer = applyUpdate(answer, { Replace: '' })
  answer = applyUpdate(answer, { Append: 'The answer' })
  assert.equal(answer, 'The answer')
})

test('an answer is escaped before it reaches the page', () => {
  // The model writes from pages it fetched. This is untrusted text.
  assert.equal(escapeHtml('<img src=x onerror=alert(1)>'), '&lt;img src=x onerror=alert(1)&gt;')
  assert.equal(escapeHtml('5 > 3 & 2 < 4'), '5 &gt; 3 &amp; 2 &lt; 4')
})

test('a url becomes a link and its surroundings stay escaped', () => {
  const out = linkify(escapeHtml('see https://example.com/a?b=1 <b>'))
  assert.match(out, /<a href="https:\/\/example\.com\/a\?b=1"/)
  assert.match(out, /&lt;b&gt;/)
})

test('linkify does what the shared cases say, as the server-side port must', () => {
  // The same file is read by `linkify.rs`' test. A shared conversation is
  // rendered on the server; this is what keeps it reading as the chat does.
  const cases = JSON.parse(readFileSync(new URL('./linkify_cases.json', import.meta.url), 'utf8'))
  assert.ok(cases.length >= 10)
  for (const c of cases) assert.equal(linkify(c.in), c.out, c.name)
})

test('new content is followed only when the reader is already at the bottom', () => {
  // Following on every update drags a reader back down several times a
  // second while they are trying to re-read a long answer — worse than not
  // following at all, and worst exactly when the answer is worth re-reading.
  assert.equal(shouldFollow(800, 400, 1200), true)

  // A wheel nudge of a line or two still means "I am following along".
  assert.equal(shouldFollow(780, 400, 1200), true)

  // Scrolled up to read. Leave them where they put themselves.
  assert.equal(shouldFollow(300, 400, 1200), false)
})

test('the composer grows with its content and then stops', () => {
  // A box that grows without limit eventually eats the conversation it
  // belongs to.
  assert.equal(composerHeight(40), 40)
  assert.equal(composerHeight(199), 199)
  assert.equal(composerHeight(200), 200)
  assert.equal(composerHeight(4000), 200, 'the cap did not hold')
})

test('the finished answer replaces what the tokens built', () => {
  // The streamed bubble is every turn of a multi-turn run concatenated, so
  // it holds the narration the model writes between tool calls. Only the
  // end frame carries what the run actually answered.
  assert.equal(
    finalAnswer({ status: 'ok', answer: 'EUR 10.99 at bol.com' }, 'Let me check Kruidvat, then bol'),
    'EUR 10.99 at bol.com',
  )
  // Empty means the run produced nothing but reasoning. Clearing the bubble
  // is the right answer, not a bug — there was no answer in it.
  assert.equal(finalAnswer({ status: 'ok', answer: '' }, 'my reasoning'), '')
})

test('an ok end with no answer leaves the bubble alone', () => {
  // Absent is not empty. A server part-way through a rollout still sends
  // `{"status":"ok"}` on its own, and blanking a good reply over a deploy
  // would be worse than showing what streamed.
  assert.equal(finalAnswer({ status: 'ok' }, 'the streamed text'), 'the streamed text')
  // Neither is an end this client cannot read.
  assert.equal(finalAnswer({ status: 'something-new' }, 'the streamed text'), 'the streamed text')
  assert.equal(finalAnswer(null, 'partial'), 'partial')
})

test('a run that failed leaves no half-answer above the apology', () => {
  // Observed: "Good — QP620/50 is in stock at MediaMarkt (27.99 + 2.99
  // verzending). Let me grab the live price" sat directly above "Sorry,
  // something went wrong on my side". That is the narration the model
  // writes between tool calls, and above an apology it reads as an answer
  // cut off mid-sentence rather than as nothing.
  assert.equal(finalAnswer({ status: 'error', message: 'boom' }, 'Let me grab the live price'), '')
  // Busy produced nothing either — the run never started.
  assert.equal(finalAnswer({ status: 'busy' }, ''), '')
})

test('a keep-alive comment is not mistaken for a frame', () => {
  // The server sends comment blocks so a silent run does not look idle to
  // whatever sits between us — a stream that sends nothing at all gets
  // dropped, and the reader is told the connection failed on a run that
  // was going fine. A comment carries no `event:` line.
  assert.equal(parseFrame(':'), null)
  assert.equal(parseFrame(': '), null)
  assert.equal(parseFrame(''), null)
  // And a real frame still parses beside them.
  assert.deepEqual(parseFrame('event: end\ndata: {"status":"ok","answer":"hi"}'), {
    event: 'end',
    data: '{"status":"ok","answer":"hi"}',
  })
})

test('a thread is labelled by its title, or as new when it has none', () => {
  assert.deepEqual(threadLabel({ title: 'wasmiddel per kilo' }), { text: 'wasmiddel per kilo', unnamed: false })
  assert.deepEqual(threadLabel({ title: null }), { text: 'New thread', unnamed: true })
})

test('an empty title is no title', () => {
  // A title that was cleared to '' must read the same as one that was
  // never set — not as a thread named "".
  assert.deepEqual(threadLabel({ title: '' }), { text: 'New thread', unnamed: true })
})

test('a thread says when it was last used, and when it is about to go', () => {
  const now = Date.parse('2026-09-05T12:00:00Z')
  assert.deepEqual(whenLabel({ updated_at: '2026-09-05T11:58:00Z', pinned: false }, now), { text: 'now', expiring: false })
  assert.deepEqual(whenLabel({ updated_at: '2026-09-05T09:30:00Z', pinned: false }, now), { text: '2h', expiring: false })
  assert.deepEqual(whenLabel({ updated_at: '2026-09-04T00:00:00Z', pinned: false }, now), { text: 'expires in 12h', expiring: true })
  // Pinned never expires, however old.
  assert.deepEqual(whenLabel({ updated_at: '2026-09-01T00:00:00Z', pinned: true }, now), { text: '4d', expiring: false })
})

test('whenLabel guards: clock skew and the last hour before expiry', () => {
  const now = Date.parse('2026-09-05T12:00:00Z')
  // Clock skew: an `updated_at` in the future must not go negative or throw.
  assert.deepEqual(whenLabel({ updated_at: '2026-09-05T12:05:00Z', pinned: false }, now), { text: 'now', expiring: false })
  // Exactly 48h old: rounds up to "1h", never "0h" — 0 would read as already gone.
  assert.deepEqual(whenLabel({ updated_at: '2026-09-03T12:00:00Z', pinned: false }, now), { text: 'expires in 1h', expiring: true })
})

test('a date the client cannot read says nothing rather than "NaNd"', () => {
  // Every arithmetic path below runs off `Date.parse`, and NaN propagates
  // silently through all of them — so a row whose timestamp the client
  // cannot parse would render "NaNd" beside its title.
  const now = Date.parse('2026-09-05T12:00:00Z')
  assert.deepEqual(whenLabel({ updated_at: 'garbage', pinned: false }, now), { text: '', expiring: false })
})

test('a message names the thread it belongs to', () => {
  assert.deepEqual(JSON.parse(sendBody('hi', 42)), { text: 'hi', thread: 42 })
})

test('a list refresh does not move the composer off the thread on screen', () => {
  // The race `MessageIn.thread` exists to close. The server's `current` is
  // whichever thread was touched last *anywhere* — the phone, another tab,
  // a run in another thread that just finished and wrote its history. The
  // reader is looking at 2; the next message belongs in 2.
  const list = [{ id: 1, current: true }, { id: 2 }]
  assert.equal(resolveCurrent(list, 2), 2)
})

test('a thread that has gone from the list hands the composer to the server', () => {
  // Expired, or deleted on the phone. There is no transcript to protect any
  // more, so the server's answer is the only one left.
  assert.equal(resolveCurrent([{ id: 1, current: true }], 2), 1)
})

test('a page with no thread of its own takes the server\'s', () => {
  assert.equal(resolveCurrent([{ id: 1, current: true }, { id: 2 }], null), 1)
})

test('the openers that redraw the transcript adopt the server\'s answer', () => {
  // `loadHistory` and `vanished` both render `/chat/history` — which *is*
  // the server's current thread — so there the server's answer and what is
  // on screen are the same thing, and adopting it is right.
  assert.equal(resolveCurrent([{ id: 1, current: true }, { id: 2 }], 2, true), 1)
})

test('a thread that went while the tab slept is noticed, not quietly swapped', () => {
  // The 48h sweep runs while the tab is in the background, and the wake-up
  // refresh is the first thing to see the thread gone. Without this the
  // composer would retarget under an unchanged transcript and the next
  // message would land in a conversation the reader never opened.
  assert.equal(threadVanished([{ id: 1, current: true }], 2), true)
  // Still there: nothing happened.
  assert.equal(threadVanished([{ id: 1, current: true }, { id: 2 }], 2), false)
  // Nothing on screen to lose — a first load, before any transcript.
  assert.equal(threadVanished([{ id: 1, current: true }], null), false)
  // The adopting callers have just drawn `/chat/history` themselves, so the
  // thread they are moving to is by construction the server's current one.
  // Reporting it gone there would announce the move that was just made —
  // and, since `vanished` refreshes with `adopt`, would never terminate.
  assert.equal(threadVanished([{ id: 1, current: true }], 2, true), false)
})

test('an account with no threads at all leaves the composer with none', () => {
  // Not `undefined`: the composer tests `currentThread === null` to decide
  // whether to make a thread before sending.
  assert.equal(resolveCurrent([], 7), null)
  assert.equal(resolveCurrent([], null), null)
  // A list where nothing is marked current — `threads` reads the list and
  // the current id in two statements, so a thread can vanish between them.
  assert.equal(resolveCurrent([{ id: 1 }, { id: 2 }], null), null)
})

test('a stored itinerary becomes airports, times, and connection waits', () => {
  assert.deepEqual(
    parseItinerary('AMS 20:15 15.09 ✈ PVG 3h 20m ✈ HKG 20:35 16.09'),
    [
      { airport: 'AMS', departsFrom: null, time: '20:15', date: '15.09', wait: null },
      { airport: 'PVG', departsFrom: null, time: null, date: null, wait: '3h 20m' },
      { airport: 'HKG', departsFrom: null, time: '20:35', date: '16.09', wait: null },
    ],
  )
  assert.deepEqual(parseItinerary('JFK ✈ LGA 4h'), [
    { airport: 'JFK', departsFrom: null, time: null, date: null, wait: null },
    { airport: 'LGA', departsFrom: null, time: null, date: null, wait: null },
  ])
})

test('an airport-changing stop keeps both airports visible', () => {
  assert.deepEqual(parseItinerary('HND 09:00 12.10 ✈ NRT/HND 5h 10m ✈ CTS 18:00 12.10')[1], {
    airport: 'NRT', departsFrom: 'HND', time: null, date: null, wait: '5h 10m',
  })
})

test('one candidate is selected by elimination and several require a choice', () => {
  const only = { candidate: 1, chosen: false }
  assert.equal(selectedCandidate({ candidates: [only] }), only)
  assert.equal(selectedCandidate({ candidates: [{ candidate: 1 }, { candidate: 2 }] }), null)
  assert.equal(selectedCandidate({ candidates: [{ candidate: 1 }, { candidate: 2, chosen: true }] }).candidate, 2)
})

test('durations are formatted without dropping minutes', () => {
  assert.equal(durationLabel(50), '50m')
  assert.equal(durationLabel(180), '3h')
  assert.equal(durationLabel(201), '3h 21m')
  assert.equal(durationLabel(8150), '5d 15h 50m')
  assert.equal(durationLabel(null), 'Duration unavailable')
})

test('the join between selected flights is checked on the shared local clock', () => {
  const candidate = (departure, arrival, chosen = true) => ({
    chosen,
    departing_at_local: departure,
    arriving_at_local: arrival,
  })
  const before = {
    destination: 'LIS',
    candidates: [candidate('2026-10-12T08:00:00', '2026-10-12T10:00:00')],
  }
  const comfortable = {
    origin: 'LIS',
    candidates: [candidate('2026-10-12T14:20:00', '2026-10-12T17:00:00')],
  }
  const tight = {
    origin: 'LIS',
    candidates: [candidate('2026-10-12T11:15:00', '2026-10-12T14:00:00')],
  }
  assert.deepEqual(connectionCheck(before, comfortable), {
    tone: 'ready', text: '4h 20m at LIS between the selected flights.',
  })
  assert.deepEqual(connectionCheck(before, tight), {
    tone: 'danger', text: '1h 15m at LIS — tight connection; allow at least 3 hours between separate tickets.',
  })
})

test('the shared connection cases decide the same way here as on paper', () => {
  // `connection_gaps.json` is read by this test and by the printed plan's
  // tests in trip_pdf.rs. The page and the plan draw this card in the same
  // places from two implementations, and this file is the only thing that
  // makes one of them go red when the other's threshold moves.
  const gaps = JSON.parse(readFileSync(new URL('./connection_gaps.json', import.meta.url), 'utf8'))
  const tones = { ready: 'fine', warning: 'warning', danger: 'danger' }
  const leg = (side) => ({
    destination: side.destination,
    origin: side.origin,
    date: side.date,
    candidates: side.arriving_at_local || side.departing_at_local || side.chosen
      ? [{ chosen: true, arriving_at_local: side.arriving_at_local, departing_at_local: side.departing_at_local }]
      : [],
  })
  assert.ok(gaps.cases.length >= 12, 'the shared cases went missing')
  for (const gap of gaps.cases) {
    const check = connectionCheck(leg(gap.before), leg(gap.after), { itemBetween: gap.item_between ?? false })
    assert.equal(check === null ? 'none' : tones[check.tone], gap.expect, gap.name)
  }
})

test('a week in Hong Kong is not a connection', () => {
  // The renderer pairs a flight with the next flight, whatever sits
  // between, so the outbound and the return of a two-week trip were drawn
  // as a join with "336h at HKG" on it.
  const before = {
    destination: 'HKG', date: '2026-10-12',
    candidates: [{ chosen: true, arriving_at_local: '2026-10-12T16:00:00' }],
  }
  const after = {
    origin: 'HKG', date: '2026-10-19',
    candidates: [{ chosen: true, departing_at_local: '2026-10-19T23:40:00' }],
  }
  assert.equal(connectionCheck(before, after), null)
  // A day is still a connection, however uncomfortable: an overnight at
  // the airport is a join somebody has to make.
  const overnight = { ...after, date: '2026-10-13', candidates: [{ chosen: true, departing_at_local: '2026-10-13T09:00:00' }] }
  assert.equal(connectionCheck(before, overnight).tone, 'ready')
})

test('a stay between two flights is not a connection either', () => {
  // The reader booked the hotel; they know they are staying. Nothing at
  // all is the answer here, not a card saying the same thing differently.
  const before = {
    destination: 'LIS', date: '2026-10-12',
    candidates: [{ chosen: true, arriving_at_local: '2026-10-12T10:00:00' }],
  }
  const after = {
    origin: 'LIS', date: '2026-10-12',
    candidates: [{ chosen: true, departing_at_local: '2026-10-12T22:00:00' }],
  }
  assert.equal(connectionCheck(before, after, { itemBetween: true }), null)
  assert.equal(connectionCheck(before, after).tone, 'ready', 'with nothing between, it is a join')
})

test('an itinerary that cannot be flown is reported however far apart its legs are', () => {
  // No gap and no hotel makes a departure before the previous arrival
  // possible, so this one survives both silences.
  const before = {
    destination: 'LIS', date: '2026-10-12',
    candidates: [{ chosen: true, arriving_at_local: '2026-10-12T22:00:00' }],
  }
  const after = {
    origin: 'LIS', date: '2026-10-12',
    candidates: [{ chosen: true, departing_at_local: '2026-10-12T20:00:00' }],
  }
  const impossible = { tone: 'danger', text: 'Impossible connection at LIS: the next flight leaves before arrival.' }
  assert.deepEqual(connectionCheck(before, after), impossible)
  assert.deepEqual(connectionCheck(before, after, { itemBetween: true }), impossible)
})

test('an undecided pair far apart says nothing rather than asking for a choice', () => {
  // "Choose both flights to check this connection" is about a join. There
  // is no join between a flight in October and one the week after.
  const before = { destination: 'HKG', date: '2026-10-12', candidates: [] }
  const after = { origin: 'HKG', date: '2026-10-19', candidates: [] }
  assert.equal(connectionCheck(before, after), null)
  assert.equal(
    connectionCheck(before, { ...after, date: '2026-10-12' }).text,
    'Choose both flights to check this connection.',
  )
})

test('a change of airport is reported instead of subtracting unrelated clocks', () => {
  const before = {
    destination: 'FCO',
    candidates: [{ chosen: true, arriving_at_local: '2026-10-12T10:00:00' }],
  }
  const after = {
    origin: 'FLR',
    candidates: [{ chosen: true, departing_at_local: '2026-10-12T16:00:00' }],
  }
  assert.deepEqual(connectionCheck(before, after), {
    tone: 'warning',
    text: 'Airport transfer: arrive at FCO, continue from FLR. Travel between them is not included.',
  })
})

test('the trip timeline includes layover airports and makes route gaps visible', () => {
  const points = tripTimelinePoints({ items: [
    {
      kind: 'flight', origin: 'AMS', destination: 'HKG', date: '2026-10-12',
      candidates: [{ chosen: true, itinerary: 'AMS 08:00 12.10 ✈ PVG 3h 20m ✈ HKG 20:00 13.10' }],
    },
    {
      kind: 'flight', origin: 'NRT', destination: 'SFO', date: '2026-10-18',
      candidates: [{ chosen: true, itinerary: 'NRT 09:00 18.10 ✈ SFO 02:00 18.10' }],
    },
  ] })

  assert.deepEqual(points, [
    { code: 'AMS', date: '2026-10-12', gap: false },
    { code: 'PVG', date: '3h 20m', gap: false },
    { code: 'HKG', date: '', gap: true },
    { code: 'NRT', date: '2026-10-18', gap: false },
    { code: 'SFO', date: '', gap: false },
  ])
})

test('the timeline is drawn from flights and skips the stays between them', () => {
  const trip = { items: [
    { position: 1, kind: 'flight', origin: 'AMS', destination: 'LIS', date: '2026-10-12', candidates: [] },
    { position: 2, kind: 'stay', title: 'Hotel', date: '2026-10-12', candidates: [] },
    { position: 3, kind: 'flight', origin: 'LIS', destination: 'AMS', date: '2026-10-19', candidates: [] },
  ] }
  assert.deepEqual(tripTimelinePoints(trip).map(p => p.code), ['AMS', 'LIS', 'AMS'])
  assert.equal(tripRoute(trip), 'AMS → LIS → AMS')
  // A trip of stays alone has flights to draw nothing from.
  assert.deepEqual(tripTimelinePoints({ items: [trip.items[1]] }), [])
  assert.equal(tripRoute({ items: [trip.items[1]] }), 'No route yet')
})

test('a remove body names what the reader saw, by route for a flight and by title otherwise', () => {
  const flight = JSON.parse(removeItemBody('Lisbon', { position: 1, kind: 'flight', origin: 'AMS', destination: 'LIS', date: '2026-10-12' }))
  assert.deepEqual(flight, { trip: 'Lisbon', position: 1, origin: 'AMS', destination: 'LIS', title: null, date: '2026-10-12' })
  const stay = JSON.parse(removeItemBody('Lisbon', { position: 2, kind: 'stay', title: 'Hotel', date: '2026-10-12' }))
  assert.deepEqual(stay, { trip: 'Lisbon', position: 2, origin: null, destination: null, title: 'Hotel', date: '2026-10-12' })
})

test('an item label shows a range for a stay and a time for a timed activity', () => {
  // `en-GB` pins the short date `dateLabel` draws, which otherwise follows
  // the reader's locale; the page passes none and the two agree anyway,
  // because this is the same formatter.
  assert.equal(itemDateLabel({ kind: 'stay', date: '2026-10-12', ends_at: '2026-10-15' }, 'en-GB'), '12 Oct – 15 Oct')
  assert.equal(itemDateLabel({ kind: 'activity', date: '2026-10-13', starts_at: '2026-10-13T10:00:00' }, 'en-GB'), '13 Oct, 10:00')
  assert.equal(itemDateLabel({ kind: 'activity', date: '2026-10-13' }, 'en-GB'), '13 Oct')
  // A stay that ends the day it starts is one day, not a range to itself.
  assert.equal(itemDateLabel({ kind: 'stay', date: '2026-10-12', ends_at: '2026-10-12T11:00:00' }, 'en-GB'), '12 Oct')
})

test('a stale trip read cannot repaint a newer choice', () => {
  assert.equal(tripLoadIsCurrent(4, 4, false), true)
  assert.equal(tripLoadIsCurrent(3, 4, false), false, 'an older GET response was accepted')
  assert.equal(tripLoadIsCurrent(4, 4, true), false, 'a GET raced a pending selection')
})

test('Ignav saved fares stay visibly approximate', () => {
  assert.deepEqual(savedFareQualifier('ignav'), { prefix: 'from ', note: 'estimate when saved' })
  assert.deepEqual(savedFareQualifier('nuitee'), { prefix: 'from ', note: 'estimate when saved' })
  assert.deepEqual(savedFareQualifier('duffel'), { prefix: '', note: 'when saved' })
  // A fare off a forwarded confirmation is the total paid, not a quote
  // that may have moved since it was parked.
  assert.deepEqual(savedFareQualifier('email'), { prefix: '', note: 'paid' })
})

test('a confirmation that stated no price does not read as a lookup that failed', () => {
  // "Price unavailable" beside "paid" says something went wrong fetching a
  // number. Nothing went wrong: the airline's mail did not state one. Same
  // distinction `noFlightLine` draws one field along.
  assert.deepEqual(savedFareLine({ source: 'email', quoted_price: null }), {
    amount: 'Price not stated', note: 'on the confirmation',
  })
  // A fare that really is missing from a search stays as it was: there,
  // something did fail.
  assert.deepEqual(savedFareLine({ source: 'duffel', quoted_price: null }), {
    amount: 'Price unavailable', note: 'when saved',
  })
  // And a stated one is unchanged, qualifier and all.
  const paid = savedFareLine({ source: 'email', quoted_price: 612.4, quoted_currency: 'EUR' })
  assert.match(paid.amount, /612/)
  assert.equal(paid.note, 'paid')
  const estimate = savedFareLine({ source: 'ignav', quoted_price: 184, quoted_currency: 'EUR' })
  assert.match(estimate.amount, /^from /)
  assert.equal(estimate.note, 'estimate when saved')
})

test('a booked item is marked the same way whatever kind it is', () => {
  assert.equal(bookedMark({ confirmation_code: 'KL7788' }), 'KL7788')
  assert.equal(bookedMark({ confirmation_code: null }), '')
})

test('every item says whether it is held or still to book, in words', () => {
  // The live complaint: a ticket you hold and a plan you typed looked
  // almost the same — one 12px green line under the title, in a position
  // that moved with whatever else the card had on it. The state is its
  // own word now, in the column beside the date, and it survives
  // greyscale: colour alone is not a state anybody can rely on.
  assert.deepEqual(itemState({ booked: true, confirmation_code: 'EVN140982' }), { label: 'Held', held: true })
  assert.deepEqual(itemState({ booked: false }), { label: 'To book', held: false })
  // The code is no longer the state signal. It stayed the same green as
  // the word "booked", so a reference number and a fact about the trip
  // read as one thing.
  assert.equal(bookedMark({ booked: true, confirmation_code: 'EVN140982' }), 'EVN140982')
  assert.equal(bookedMark({ booked: true }), '')
})

test('the notes core sends are headed the same way on the page and on paper', () => {
  // Not "Connection check.": `itinerary_notes` also speaks when two legs
  // land and leave from different airports, at any gap, and that heading
  // over an outbound and a return a week apart claims the connection the
  // join cards stopped claiming. The printed plan pins the same literal in
  // `trip_pdf.rs`, which is the only thing keeping the two in step.
  assert.equal(ITINERARY_NOTE, 'Itinerary note.')
})

test('a trip with every flight bought is called booked, not ready to price', () => {
  // The bug from production: a fully ticketed AMS→HKG→AMS trip told its
  // owner it was ready to price, which reads as an invitation to go and
  // shop fares for seats they were already holding. "Needs a decision"
  // would be the other wrong answer — there is no decision left.
  const trip = { readiness: { state: 'booked' }, items: [] }
  const alert = readinessAlert(trip)
  assert.equal(alert.tone, 'ready')
  assert.equal(alert.headline, 'Booked.')
  assert.doesNotMatch(alert.text, /price|decision/i)
})

test('the banner says what is still to book, not only what is still to price', () => {
  // The live report: a fully ticketed trip said "nothing here is waiting
  // on you" while three activities on it were unbooked. Two questions,
  // two sentences — what Scout can price is about flights, what the
  // reader still has to go and get is about everything else.
  const flights = (count) => Array.from({ length: count }, () => ({ kind: 'flight' }))
  const held = readinessAlert({ readiness: { state: 'booked' }, items: flights(2), to_book: [] })
  assert.equal(held.headline, 'Booked.')
  assert.match(held.text, /Nothing is waiting on you/)

  const partly = readinessAlert({
    readiness: { state: 'booked' },
    items: flights(2),
    to_book: ['Lunch with Stanley', 'Obellery silver workshop', 'Pink dolphin tour'],
  })
  assert.equal(partly.headline, 'Flights booked.')
  assert.doesNotMatch(partly.text, /Nothing is waiting on you/)
  assert.match(partly.text, /Lunch with Stanley, Obellery silver workshop and Pink dolphin tour are not booked yet/)

  // A long list stops naming and starts counting: the banner is a glance,
  // not an inventory.
  const many = readinessAlert({
    readiness: { state: 'booked' },
    items: flights(1),
    to_book: ['One', 'Two', 'Three', 'Four', 'Five'],
  })
  assert.match(many.text, /One, Two and Three, and 2 more, are not booked yet/)

  // A city break is not a broken trip: no flights, nothing to price, and
  // the only thing worth saying is what is left to book.
  const city = readinessAlert({ readiness: { state: 'no_flights' }, items: [{ kind: 'stay' }], to_book: ['Hotel Alfama'] })
  assert.equal(city.tone, 'ready')
  assert.doesNotMatch(city.text, /no flights yet|nothing to price/i)
  assert.match(city.text, /Hotel Alfama is not booked yet/)
  const cityHeld = readinessAlert({ readiness: { state: 'no_flights' }, items: [{ kind: 'stay' }], to_book: [] })
  assert.equal(cityHeld.headline, 'Booked.')

  // The pricing half keeps its own sentence, and the booking half is
  // added to it rather than replacing it.
  const both = readinessAlert({
    readiness: { state: 'ready', legs: ['segment 1 (AMS→HKG)'] },
    items: flights(1),
    to_book: ['Hotel Alfama'],
  })
  assert.match(both.text, /refresh live fares/)
  assert.match(both.text, /Hotel Alfama is not booked yet/)
})

test('the legs being priced are named when the rest of the trip is already bought', () => {
  const flights = (count) => Array.from({ length: count }, () => ({ kind: 'flight' }))
  // Nothing booked: every segment is being priced, so the copy that has
  // always said so still fits.
  assert.equal(
    readinessAlert({ readiness: { state: 'ready', legs: ['segment 1 (AMS→HKG)', 'segment 2 (HKG→AMS)'] }, items: flights(2) }).text,
    'Every segment has a flight selected. Ask Scout in chat to refresh live fares and compare one ticket with separate bookings.',
  )
  // One of three bought: naming the other two is the difference between
  // pricing a trip and pricing what is left of it.
  const part = readinessAlert({ readiness: { state: 'ready', legs: ['segment 2 (HKG→BKK)'] }, items: flights(3) })
  assert.equal(part.headline, 'Ready to price.')
  assert.equal(
    part.text,
    'Only segment 2 (HKG→BKK) is still to buy. Ask Scout in chat to price it; the rest of this trip is already booked.',
  )
  // Two of them read as a sentence, not as a joined array.
  const two = readinessAlert({ readiness: { state: 'ready', legs: ['segment 2 (HKG→BKK)', 'segment 3 (BKK→HKG)'] }, items: flights(4) })
  assert.match(two.text, /Only segment 2 \(HKG→BKK\) and segment 3 \(BKK→HKG\) are still to buy\./)
})

test('a readiness this page cannot read says nothing rather than something false', () => {
  // An older server, or a tab open across a deploy. Silence is the only
  // answer that cannot be wrong about whether a trip was bought.
  assert.equal(readinessAlert({ items: [] }), null)
  assert.equal(readinessAlert({ readiness: { state: 'something-new' }, items: [] }), null)
  const undecided = readinessAlert({ readiness: { state: 'not_ready', reason: 'segment 1 still has 2 options' }, items: [] })
  assert.deepEqual(undecided, {
    tone: 'alert', headline: 'Needs a decision.', text: 'segment 1 still has 2 options',
  })
})

test('a flight card with no option says which of the two silences it is', () => {
  // The bug from production: a leg booked by forwarding the airline's
  // confirmation offered to go and search the route the reader had
  // already bought a seat on.
  assert.equal(noFlightLine({ booked: true }), 'Booked. The confirmation did not say which flight.')
  assert.equal(
    noFlightLine({ booked: false }),
    'No flight saved yet. Ask Scout in chat to search this route.',
  )
})

test('a trip PDF filename is bounded and safe for local download', () => {
  assert.equal(tripPdfFilename('Tokyo / spring & friends'), 'tokyo-spring-friends-itinerary.pdf')
  assert.equal(tripPdfFilename('東京'), 'trip-itinerary.pdf')
  assert.ok(tripPdfFilename('a'.repeat(200)).length < 80)
})

test('the composer says which thread a trip message lands in', () => {
  // Three cases, because a trip's owner is not always somewhere the web
  // can post: an owned direct thread, an orphan, and a Telegram group.
  assert.deepEqual(composerTarget({ chat: { id: 7, title: 'Cheap flights in October', scope: 'direct' } }),
    { thread: 7, label: 'to "Cheap flights in October"' })

  assert.deepEqual(composerTarget({ chat: { id: 7, title: null, scope: 'direct' } }),
    { thread: 7, label: 'to an unnamed thread' })

  // Orphaned: sending starts a thread, which then adopts the trip.
  assert.deepEqual(composerTarget({ chat: null }),
    { thread: null, label: 'to a new chat' })

  // A group is a room with other people in it. Offer a new direct thread
  // instead, and do not take the group's ownership away from it.
  assert.deepEqual(composerTarget({ chat: { id: 9, title: 'Trip crew', scope: 'telegram:-100' } }),
    { thread: null, label: 'planned in a Telegram group — replies go to a new chat' })

  // No trip is on screen at all — the empty state, or a selection that
  // hasn't resolved yet. There is nothing to name, so the line says
  // nothing (the caller hides it), and a send still gets a thread of its
  // own rather than reusing whatever thread the page last had open in
  // Chat, which has nothing to do with whatever gets typed here.
  assert.deepEqual(composerTarget(undefined), { thread: null, label: '' })
})

test('a remove with no date on file sends null, not an omitted key', () => {
  // `RemoveItemIn.date` is `Option<String>` on the Rust side, where `null`
  // reads as "nothing to verify" — the same thing a missing key would mean
  // there. Sending `null` explicitly rather than dropping the key keeps the
  // wire shape stable regardless of which of those the server actually
  // requires, and matches the route test that already asserts this exact
  // body for a stale remove.
  const flight = { position: 1, kind: 'flight', origin: 'AMS', destination: 'LIS', date: null }
  assert.deepEqual(JSON.parse(removeItemBody('October', flight)), {
    trip: 'October',
    position: 1,
    origin: 'AMS',
    destination: 'LIS',
    title: null,
    date: null,
  })
})

test('a keep sends only the name, nothing a stale tab could get wrong', () => {
  // Unlike removeItemBody, there is no item state to verify: keeping an
  // already-kept trip still succeeds server-side, so a second press racing
  // the first has nothing to disagree with the server about.
  assert.deepEqual(JSON.parse(keepBody('Atlantic loop')), { trip: 'Atlantic loop' })
})

test('a trip delete sends only the name, like keepBody and unlike removeItemBody', () => {
  // Same shape as `keepBody` and the same reason: `DeleteTripIn` is
  // `deny_unknown_fields`, so this must carry nothing that overlaps
  // `removeItemBody`'s `position` for the server's refusal of that to mean
  // anything.
  assert.deepEqual(JSON.parse(deleteTripBody('Atlantic loop')), { trip: 'Atlantic loop' })
})

test('an empty draft says there is nothing to lose', () => {
  assert.equal(tripDeleteConsequence({ items: [] }), 'Nothing is saved on it yet.')
  // No `items` key at all — the shape a trip with none can arrive in.
  assert.equal(tripDeleteConsequence({}), 'Nothing is saved on it yet.')
  // Nothing on screen yet at all, not just an empty trip.
  assert.equal(tripDeleteConsequence(null), 'Nothing is saved on it yet.')
})

test('one item with nothing saved on it is singular, not "1 items"', () => {
  const trip = { items: [{ candidates: [] }] }
  assert.equal(tripDeleteConsequence(trip), 'Its 1 item goes with it.')
})

test('several items with nothing saved use the plural and "go", not "goes"', () => {
  const trip = { items: [{ candidates: [] }, { candidates: [] }, { candidates: [] }] }
  assert.equal(tripDeleteConsequence(trip), 'Its 3 items go with it.')
})

test('one item and its one saved option are both singular', () => {
  const trip = { items: [{ candidates: [{ candidate: 1 }] }] }
  assert.equal(tripDeleteConsequence(trip), 'Its 1 item and 1 saved flight option go with it.')
})

test('one item with several saved options pluralizes only the options', () => {
  const trip = { items: [{ candidates: [{ candidate: 1 }, { candidate: 2 }, { candidate: 3 }] }] }
  assert.equal(tripDeleteConsequence(trip), 'Its 1 item and 3 saved flight options go with it.')
})

test('several items and their several saved options are both plural', () => {
  // The afternoon-of-price-research case this confirm exists to name.
  const trip = {
    items: [
      { candidates: [{ candidate: 1 }, { candidate: 2 }] },
      { candidates: [{ candidate: 1 }, { candidate: 2 }, { candidate: 3 }] },
    ],
  }
  assert.equal(tripDeleteConsequence(trip), 'Its 2 items and 5 saved flight options go with it.')
})

test('an item with no candidates array at all counts as zero options, not a crash', () => {
  // `renderItem` always sets `candidates` on a flight, but the consequence
  // helper reads trips straight from the wire and should not assume that.
  const trip = { items: [{}, { candidates: [{ candidate: 1 }] }] }
  assert.equal(tripDeleteConsequence(trip), 'Its 2 items and 1 saved flight option go with it.')
})

test('a saved trace becomes one line per row, nested rows marked, events full width', () => {
  const run = { id: 5, outcome: 'cut_short', detail: 'it took too long', started_at: '2026-09-13T10:00:00Z', ended_at: '2026-09-13T10:01:30Z' }
  const rows = [
    { seq: 0, kind: 'tool', tool: 'ask_flights', args: { brief: 'AMS-LIS' }, nested: false, duration_ms: 42000, status: 'ok', result: '{"summary":"x"}', truncated: false },
    { seq: 1, kind: 'tool', tool: 'search_flights', args: { origin: 'AMS' }, nested: true, duration_ms: 8000, status: 'failed', detail: 'duffel 429', result: 'duffel 429', truncated: false },
    { seq: 2, kind: 'event', detail: 'run interrupted; writing up from notes', status: 'ok' },
  ]
  const lines = traceLines(run, rows)
  assert.equal(lines.head, 'cut_short · 1m 30s · it took too long')
  assert.deepEqual(lines.rows.map(r => [r.kind, r.nested, r.status, r.label]), [
    ['tool', false, 'ok', 'ask_flights {"brief":"AMS-LIS"}'],
    ['tool', true, 'failed', 'search_flights {"origin":"AMS"}'],
    ['event', false, 'ok', 'run interrupted; writing up from notes'],
  ])
  assert.equal(lines.rows[0].duration, '42.0s')
  assert.equal(lines.rows[1].detail, 'duffel 429')
})

test('a saved run that never closed reads as unfinished', () => {
  const lines = traceLines({ id: 3, started_at: '2026-09-13T10:00:00Z', ended_at: null, outcome: null, detail: null }, [])
  assert.equal(lines.head, 'unfinished')
  assert.equal(traceLines(null, []).head, '', 'a live panel has no head')
})

test('arguments on a line are cut at 120 characters', () => {
  const rows = [{ seq: 0, kind: 'tool', tool: 't', args: { q: 'x'.repeat(200) }, nested: false, status: 'ok' }]
  const line = traceLines({ id: 1 }, rows).rows[0].label
  // 't', a space, 120 characters, the ellipsis.
  assert.ok(line.length <= 123 && line.endsWith('…'), line)
})

test('live frames build the same rows a saved trace would', () => {
  let rows = []
  rows = applyTraceFrame(rows, { kind: 'started', seq: 0, tool: 'search_web', args: { query: 'beans' }, nested: false })
  assert.equal(rows[0].status, undefined, 'still running')
  rows = applyTraceFrame(rows, { kind: 'finished', seq: 0, duration_ms: 300, status: 'ok', detail: null })
  rows = applyTraceFrame(rows, { kind: 'event', seq: 1, detail: 'dead links survived the correction; stripping', error: true })
  const lines = traceLines(null, rows)
  assert.deepEqual(lines.rows.map(r => [r.kind, r.status, r.duration]), [['tool', 'ok', '0.3s'], ['event', 'failed', '']])
  // A finish for a row that never started is ignored, as on the server.
  assert.equal(applyTraceFrame(rows, { kind: 'finished', seq: 9, duration_ms: 1, status: 'ok' }).length, 2)
  // So is a frame kind this page does not know.
  assert.equal(applyTraceFrame(rows, { kind: 'mystery' }), rows)
})

test('the debug command is the exact word, case-sensitive, as on the server', () => {
  assert.deepEqual(['/debug', '/debug on', '/debug  off '].map(isDebugCommand), [true, true, true])
  assert.deepEqual(['/Debug on', '/debugger', 'debug on', '/debug on please'].map(isDebugCommand), [false, false, false, false])
})

test('a failed run keeps its turn only when there is a trace to keep under it', () => {
  // With debug on, the trace is the whole point of the turn, and no
  // history turn will ever carry it — so the bubble stays, empty.
  assert.equal(keepFailedTurn({ status: 'error' }, true, 3), true)
  assert.equal(keepFailedTurn({ status: 'busy' }, true, 1), true)
  // Nothing was traced: nothing to keep a bubble for.
  assert.equal(keepFailedTurn({ status: 'error' }, true, 0), false)
  // With debug off the bubble goes, as it always did.
  assert.equal(keepFailedTurn({ status: 'error' }, false, 3), false)
  // An answered run is not the question this asks.
  assert.equal(keepFailedTurn({ status: 'ok', answer: '' }, true, 3), false)
})

test('durations read as seconds under a minute and minutes above', () => {
  assert.equal(traceDuration(900), '0.9s')
  assert.equal(traceDuration(42000), '42.0s')
  assert.equal(traceDuration(90000), '1m 30s')
  assert.equal(traceDuration(undefined), '')
})

test('pending arrivals slot into the timeline at their date, after items on the same day', () => {
  // A Plan carries no id, so an arrival is matched to its trip by the
  // name the server put on both; the ids in the fixture are the mail
  // side's and play no part.
  const trip = { id: 5, name: 'Lisbon', items: [
    { position: 1, kind: 'flight', date: '2026-10-12' },
    { position: 2, kind: 'flight', date: '2026-10-19' },
  ] }
  const arrivals = [
    // Listed first but the latest by id: on its day it goes after 9, which
    // pins the order within a day to arrival rather than to the list.
    { id: 12, trip_id: 5, trip_name: 'Lisbon', kind: 'activity', title: 'Fado', date: '2026-10-12', status: 'pending', booking: true },
    { id: 9, trip_id: 5, trip_name: 'Lisbon', kind: 'stay', title: 'Hotel Alfama', date: '2026-10-12', ends_at: '2026-10-15', status: 'pending', booking: true },
    { id: 10, trip_id: 6, trip_name: 'Porto', kind: 'activity', title: 'Elsewhere', date: '2026-10-13', status: 'pending', booking: true },
    { id: 11, trip_id: 5, trip_name: 'Lisbon', kind: 'activity', title: 'Azulejo', date: '2026-10-13', status: 'pending', booking: true },
  ]
  const rows = pendingRowsFor(trip, arrivals)
  assert.deepEqual(rows.map(r => [r.kind, r.kind === 'item' ? r.item.position : r.arrival.id]), [
    ['item', 1], ['pending', 9], ['pending', 12], ['pending', 11], ['item', 2],
  ])
})

test('a decided or non-booking arrival never reaches the timeline', () => {
  const trip = { name: 'Lisbon', items: [] }
  const rows = pendingRowsFor(trip, [
    { id: 1, trip_name: 'Lisbon', kind: 'stay', date: '2026-10-12', status: 'added', booking: true },
    { id: 2, trip_name: 'Lisbon', kind: null, date: '2026-10-12', status: 'pending', booking: false },
    { id: 3, trip_name: 'Lisbon', kind: 'stay', date: '2026-10-12', status: 'pending', booking: true },
  ])
  assert.deepEqual(rows.map(r => r.arrival.id), [3])
})

test('other mail reads as sender, subject, when, reason', () => {
  const lines = otherMailLines([
    { mail_id: 1, from: 'TAP <news@flytap.com>', subject: 'Autumn sale', received_at: '2026-10-01T10:00:00Z', reason: 'not_booking', forwarded: true, attachments: [] },
    { mail_id: 2, from: 'x@y.z', subject: null, received_at: '2026-10-02T10:00:00Z', reason: 'failed', forwarded: false, attachments: [{ id: 3, filename: 'a.pdf', mime: 'application/pdf' }] },
  ], 'en-US')
  assert.equal(lines[0].sender, 'TAP')
  assert.equal(lines[0].address, 'news@flytap.com')
  assert.equal(lines[0].reason, 'not a booking')
  assert.equal(lines[0].note, 'forwarded to you')
  assert.equal(lines[0].when, 'Oct 1')
  assert.equal(lines[1].sender, 'x@y.z')
  assert.equal(lines[1].address, 'x@y.z')
  assert.equal(lines[1].subject, '(no subject)')
  assert.equal(lines[1].reason, 'could not read')
  assert.equal(lines[1].note, 'not forwarded')
  assert.equal(lines[1].attachments.length, 1)
})

test('an other-mail row the reader sent says so rather than reading as a failure', () => {
  // Three states, three notes. "not forwarded" on a mail the person
  // forwarded to Scout themselves reads as something that went wrong,
  // when what happened is that they already hold the mail.
  const [sent, forwarded, not, both] = otherMailLines([
    { mail_id: 1, from: 'Sasha <sasha@example.com>', received_at: '2026-10-01T10:00:00Z', reason: 'not_booking', forwarded: false, sent_by_you: true },
    { mail_id: 2, from: 'news@flytap.com', received_at: '2026-10-01T10:00:00Z', reason: 'not_booking', forwarded: true, sent_by_you: false },
    { mail_id: 3, from: 'news@flytap.com', received_at: '2026-10-01T10:00:00Z', reason: 'not_booking', forwarded: false, sent_by_you: false },
    // Both, which the server can say: the mail was forwarded, and an
    // address matching its sender was linked to the account afterwards.
    // `forwarded` is what happened to this mail and `sent_by_you` is
    // recomputed from the identities as they are now, so the fact wins
    // over the derivation.
    { mail_id: 4, from: 'Sasha <sasha@example.com>', received_at: '2026-10-01T10:00:00Z', reason: 'not_booking', forwarded: true, sent_by_you: true },
  ])
  assert.equal(sent.note, 'you sent this to Scout')
  assert.equal(forwarded.note, 'forwarded to you')
  assert.equal(not.note, 'not forwarded')
  assert.equal(both.note, 'forwarded to you', 'a mail that was forwarded says so, whoever the sender turns out to be today')
})

test('the delete button on an other-mail row names what it would delete', () => {
  // Every × in the list is the same glyph. Read on its own — which is how
  // a screen reader offers it — only the label tells them apart.
  const [sale, nameless] = otherMailLines([
    { mail_id: 1, from: 'TAP <news@flytap.com>', subject: 'Autumn sale', received_at: '2026-10-01T10:00:00Z', reason: 'not_booking' },
    { mail_id: 2, from: 'x@y.z', subject: '   ', received_at: '2026-10-02T10:00:00Z', reason: 'failed' },
  ])
  assert.equal(otherMailDeleteLabel(sale), 'Delete mail from TAP: Autumn sale')
  assert.equal(otherMailDeleteLabel(nameless), 'Delete mail from x@y.z: (no subject)')
})

test('a quoted display name and a bare bracketed address both yield the address', () => {
  const [quoted, bare] = otherMailLines([
    { mail_id: 1, from: '"Booking, Team" <hi@booking.example>', received_at: '2026-10-01T10:00:00Z', reason: 'ignored' },
    { mail_id: 2, from: '<hi@booking.example>', received_at: '2026-10-01T10:00:00Z', reason: 'ignored' },
  ])
  assert.equal(quoted.sender, 'Booking, Team')
  assert.equal(quoted.address, 'hi@booking.example')
  assert.equal(bare.sender, 'hi@booking.example')
  assert.equal(bare.address, 'hi@booking.example')
})

test('the handle form explains the rules before the server does', () => {
  assert.equal(handleProblem('sasha.k'), null)
  assert.equal(handleProblem('  Sasha.K '), null)
  assert.equal(handleProblem('ab'), 'a handle is 3 to 30 characters')
  assert.equal(handleProblem('sa sha'), 'letters, digits and dots only')
  assert.equal(handleProblem('.sasha'), 'a handle cannot start or end with a dot')
  // The Kelvin sign lowercases to an ASCII k in JS; the server sees a
  // non-ASCII byte and refuses, so the charset is checked before the case.
  assert.equal(handleProblem('sasha\u212a'), 'letters, digits and dots only')
})

test('the confirm stays dead longer than a double-click takes', () => {
  // The Delete button appears on the pixel the x occupied, so the second
  // click of a double-click lands on it. Ordinary double-clicks run to
  // about 500ms; anything shorter than that leaves the slower half of them
  // pressing a button nobody read.
  assert.ok(CONFIRM_ARM_MS >= 500, `${CONFIRM_ARM_MS}ms is inside the double-click range`)
})

test('a note is drawn as text, and only an http link inside it is a link', () => {
  // The field exists because a traveller wanted a map link on a lunch, so
  // a link in it has to be pressable. Everything else is the characters
  // they typed: `noteParts` decides which is which, and the page builds
  // each part as a node, so nothing here can become markup.
  assert.deepEqual(noteParts('Queen\'s Cafe — https://maps.example/a?b=1 upstairs'), [
    { text: "Queen's Cafe — " },
    { link: 'https://maps.example/a?b=1' },
    { text: ' upstairs' },
  ])
  assert.deepEqual(noteParts('http://plain.example/x'), [{ link: 'http://plain.example/x' }])
  // A scheme that is not http(s) is text. `javascript:` is the one that
  // matters — a note is free text a traveller pastes, and an anchor with
  // that href runs on click.
  for (const hostile of [
    'javascript:alert(1)',
    'JavaScript:alert(1)',
    'data:text/html,<script>alert(1)</script>',
    'vbscript:msgbox(1)',
    'file:///etc/passwd',
  ]) {
    assert.deepEqual(noteParts(hostile), [{ text: hostile }], hostile)
  }
  // Angle brackets stay characters; there is no markup path here at all.
  assert.deepEqual(noteParts('<script>alert(1)</script>'), [{ text: '<script>alert(1)</script>' }])
  // A link wearing a sentence's punctuation: the full stop is the
  // sentence's, not the URL's, and a trailing bracket closes the aside.
  assert.deepEqual(noteParts('see https://maps.example/a.'), [
    { text: 'see ' },
    { link: 'https://maps.example/a' },
    { text: '.' },
  ])
  assert.deepEqual(noteParts('(https://maps.example/a)'), [
    { text: '(' },
    { link: 'https://maps.example/a' },
    { text: ')' },
  ])
  // A scheme with nothing after it is not a link anybody can follow.
  assert.deepEqual(noteParts('https://'), [{ text: 'https://' }])
  assert.deepEqual(noteParts(''), [])
  assert.deepEqual(noteParts(null), [])
})

test('the note body names the item the card drew, as a removal does', () => {
  // Positions renumber on every write, so the server has to be able to
  // tell a stale tab from a live one — the same reason `removeItemBody`
  // carries what the card showed.
  const stay = JSON.parse(noteBody('Hong Kong', { position: 2, kind: 'activity', title: 'Lunch with Stanley', date: '2026-09-24' }, 'https://maps.example/a'))
  assert.deepEqual(stay, {
    trip: 'Hong Kong',
    position: 2,
    origin: null,
    destination: null,
    title: 'Lunch with Stanley',
    date: '2026-09-24',
    note: 'https://maps.example/a',
  })
  const flight = JSON.parse(noteBody('Hong Kong', { position: 1, kind: 'flight', origin: 'AMS', destination: 'HKG', date: '2026-09-20' }, ''))
  assert.equal(flight.title, null)
  assert.equal(flight.origin, 'AMS')
  // An empty box clears the note, and says so as `null` rather than by
  // omitting the key: the route reads both the same way, and a body that
  // says what it means is the one worth sending.
  assert.equal(flight.note, null)
})

test('the trip reads as a row of days, and every day of it is accounted for', () => {
  // The strip this replaces drew flights only, so a trip with none had no
  // overview at all, a hotel appeared nowhere, and a free day — the thing
  // a traveller most wants to spot — was invisible.
  //
  // The cases live in `day_rows.json` because the printed plan builds the
  // same rows in Rust, and two implementations of one rule with nothing
  // between them is how the two surfaces come to disagree about what a
  // day holds. `trip_pdf.rs` reads this same file.
  const shapeOf = (rows) => rows.map((row) => row.kind === 'free'
    ? `free ${row.days}`
    : `${row.date}:${row.entries.map((e) => /^\d{2}:\d{2}$/.test(e.time) ? `${e.type}@${e.time}` : e.type).join(',')}`)
  const cases = JSON.parse(readFileSync(new URL('./day_rows.json', import.meta.url), 'utf8')).cases
  for (const day of cases) {
    assert.deepEqual(shapeOf(tripDayRows({ items: day.items }, 'en-GB')), day.rows, day.name)
  }

  // What the rows say, which is each side's own business.
  const rows = tripDayRows({ items: cases[0].items }, 'en-GB')
  const at = (date) => rows.find((row) => row.date === date)
  assert.equal(at('2026-09-21').entries[0].text, 'AMS → HKG')
  assert.equal(at('2026-09-21').entries[0].position, 2)
  assert.equal(at('2026-09-22').entries[0].text, 'Lands at HKG')
  assert.equal(at('2026-09-22').entries[0].position, 2, 'the arrival points at the leg it belongs to')
  assert.equal(at('2026-09-22').entries[1].nights, 3)
  assert.equal(at('2026-09-24').label, 'Thu 24')
  assert.equal(at('2026-09-24').entries[0].held, false)
  assert.equal(at('2026-09-21').entries[0].held, true)
  assert.deepEqual(at('2026-09-23').entries, [])

  assert.deepEqual(tripDayRows({ items: [] }), [])
  assert.deepEqual(tripDayRows(null), [])
})

test('the page can say a thing is held, and names the item it means', () => {
  // The owner's case: a lunch arranged over WhatsApp. Held is their word,
  // and until this the only path to the flag was forwarding a
  // confirmation email — so anything agreed in a chat app stayed "to
  // book" for good.
  const held = JSON.parse(holdBody('Hong Kong', { position: 5, kind: 'activity', title: 'Lunch with Stanley', date: '2026-09-24' }, true))
  assert.deepEqual(held, {
    trip: 'Hong Kong',
    position: 5,
    origin: null,
    destination: null,
    title: 'Lunch with Stanley',
    date: '2026-09-24',
    held: true,
  })
  // A leg names its route instead, the way every other write from this
  // page does, so a renumbered position cannot land the flag elsewhere.
  const leg = JSON.parse(holdBody('Hong Kong', { position: 1, kind: 'flight', origin: 'AMS', destination: 'HKG', date: '2026-09-21' }, false))
  assert.equal(leg.title, null)
  assert.equal(leg.origin, 'AMS')
  assert.equal(leg.held, false)
})

// The card's ⋯ menu, in order. Move is for anything but a flight, whose
// date is its ticket's. Held is not offered on something already held.
// Dismiss only where there is a warning to dismiss.
test('the item menu offers what can be done to this item and nothing that cannot', () => {
  assert.deepEqual(itemMenuEntries({ kind: 'activity', title: 'Lunch', booked: false }), ['move', 'hold', 'remove'])
  assert.deepEqual(itemMenuEntries({ kind: 'stay', title: 'Hotel', booked: true }), ['move', 'remove'])
  assert.deepEqual(itemMenuEntries({ kind: 'activity', title: 'Lunch', booked: false, warning: 'closed' }), ['move', 'hold', 'dismiss', 'remove'])
  assert.deepEqual(itemMenuEntries({ kind: 'flight', origin: 'AMS', destination: 'HKG', booked: false }), ['hold', 'remove'])
  assert.deepEqual(itemMenuEntries({ kind: 'flight', origin: 'AMS', destination: 'HKG', booked: true }), ['remove'])
})

// The banner that says what is still to book is the moment to say where
// the confirmation goes — and only then, and only when there is an
// address to name.
test('the to-book banner names the booking address, copyable, and only when there is something to book', () => {
  const flights = (count) => Array.from({ length: count }, () => ({ kind: 'flight' }))
  const partly = readinessAlert({ readiness: { state: 'booked' }, items: flights(1), to_book: ['Lunch with Stanley'] }, 'sasha@goodscout.fyi')
  assert.match(partly.text, /Lunch with Stanley is not booked yet\. Forward each confirmation to sasha@goodscout\.fyi and it lands on this trip\./)
  assert.equal(partly.address, 'sasha@goodscout.fyi')
  const held = readinessAlert({ readiness: { state: 'booked' }, items: flights(1), to_book: [] }, 'sasha@goodscout.fyi')
  assert.doesNotMatch(held.text, /goodscout/)
  assert.equal(held.address, undefined)
  const none = readinessAlert({ readiness: { state: 'booked' }, items: flights(1), to_book: ['Lunch'] }, null)
  assert.doesNotMatch(none.text, /Forward/)
  assert.equal(none.address, undefined)
})

// The address comes before the trips, in the markup and on a phone: it
// closed the column once, under a timeline of unknown length.
test('the booking address sits above the trips on the page and on a phone', () => {
  const page = readFileSync(new URL('./chat.html', import.meta.url), 'utf8')
  assert.ok(page.indexOf('id="handle-line"') < page.indexOf('id="trip-list"'), 'the address is drawn before the trip list')
  const mobile = page.slice(page.indexOf('@media (max-width:720px)'))
  const order = (selector) => Number(mobile.match(new RegExp(`\\${selector}\\{order:(\\d+)`))[1])
  assert.ok(order('.trip-side-head') < order('.handle-line'), 'under the heading')
  assert.ok(order('.handle-line') < order('.trip-list'), 'above the trips')
  assert.ok(order('.trip-list') < order('.trip-detail') && order('.trip-detail') < order('.other-mail'))
})

// Today is a position in the trip, and it gets a row even where the trip
// has nothing on it: "where am I in this" is the question on a trip day.
const todayTrip = {
  items: [
    { position: 1, kind: 'activity', title: 'eSIM', date: '2026-09-12', booked: true },
    { position: 2, kind: 'activity', title: 'Lunch', date: '2026-09-24', starts_at: '2026-09-24T14:30:00', booked: false },
    { position: 3, kind: 'activity', title: 'Tour', date: '2026-09-26', booked: false },
  ],
}
const todayShape = (rows) => rows.map((row) => row.kind === 'free'
  ? `free ${row.days}`
  : `${row.date}${row.today ? '*' : ''}:${row.entries.length}`)

test('today inside a run of free days splits the run around a row of its own', () => {
  assert.deepEqual(todayShape(tripDayRows(todayTrip, 'en-GB', '2026-09-18')), [
    '2026-09-12:1', 'free 5', '2026-09-18*:0', 'free 5', '2026-09-24:1', '2026-09-25:0', '2026-09-26:1',
  ])
  // First day of a run: nothing before it to count.
  assert.deepEqual(todayShape(tripDayRows(todayTrip, 'en-GB', '2026-09-13')), [
    '2026-09-12:1', '2026-09-13*:0', 'free 10', '2026-09-24:1', '2026-09-25:0', '2026-09-26:1',
  ])
})

test('today on a day with something on it, or on the single empty day, marks that row and adds none', () => {
  assert.deepEqual(todayShape(tripDayRows(todayTrip, 'en-GB', '2026-09-24')), [
    '2026-09-12:1', 'free 11', '2026-09-24*:1', '2026-09-25:0', '2026-09-26:1',
  ])
  assert.deepEqual(todayShape(tripDayRows(todayTrip, 'en-GB', '2026-09-25')), [
    '2026-09-12:1', 'free 11', '2026-09-24:1', '2026-09-25*:0', '2026-09-26:1',
  ])
  assert.deepEqual(todayPositions(tripDayRows(todayTrip, 'en-GB', '2026-09-24')), [2])
  assert.deepEqual(todayPositions(tripDayRows(todayTrip, 'en-GB', '2026-09-25')), [])
})

test('a today outside the trip changes nothing, and the day number counts both ends', () => {
  assert.deepEqual(tripDayRows(todayTrip, 'en-GB', '2026-10-01'), tripDayRows(todayTrip, 'en-GB'))
  assert.deepEqual(tripDayRows(todayTrip, 'en-GB', null), tripDayRows(todayTrip, 'en-GB'))
  assert.deepEqual(todayInTrip(todayTrip, '2026-09-12'), { day: 1, of: 15 })
  assert.deepEqual(todayInTrip(todayTrip, '2026-09-26'), { day: 15, of: 15 })
  assert.equal(todayInTrip(todayTrip, '2026-09-11'), null)
  assert.equal(todayInTrip(todayTrip, '2026-09-27'), null)
  assert.equal(todayInTrip(todayTrip, 'yesterday'), null)
  assert.equal(todayInTrip({ items: [] }, '2026-09-12'), null)
})

test('today is the reader\'s own calendar day, not the UTC one', () => {
  // 23:30 local on the 3rd is the 3rd, whatever UTC says.
  assert.equal(localToday(new Date(2026, 8, 3, 23, 30)), '2026-09-03')
  assert.equal(localToday(new Date(2026, 0, 9, 0, 5)), '2026-01-09')
})

// The marks are CSS the script only names: lose either rule and today
// looks like every other day while every test of the rows still passes.
test('the page has a look for today\'s row and today\'s cards', () => {
  const page = readFileSync(new URL('./chat.html', import.meta.url), 'utf8')
  assert.match(page, /\.day-row\.today \.day-label\{/)
  assert.match(page, /\.day-today\{/)
  assert.match(page, /\[data-today\]\{/)
  const script = readFileSync(new URL('./chat.js', import.meta.url), 'utf8')
  assert.match(script, /card\.dataset\.today = ''/)
  assert.match(script, /'day-row today'/)
})

test('a message carries the trip and today only when it has both', () => {
  assert.deepEqual(JSON.parse(sendBody('hi', 7)), { text: 'hi', thread: 7 })
  assert.deepEqual(JSON.parse(sendBody('hi', 7, null)), { text: 'hi', thread: 7 })
  assert.deepEqual(JSON.parse(sendBody('hi', 7, { trip: 'Hong Kong', today: '2026-09-23', day: 3, of: 9 })), {
    text: 'hi', thread: 7, trip: 'Hong Kong', today: '2026-09-23',
  })
  assert.deepEqual(JSON.parse(sendBody('hi', 7, { trip: 'Hong Kong' })), { text: 'hi', thread: 7 })
})

test('the line above the composer says which day of the trip it is', () => {
  assert.equal(composeLabel('to "Hong Kong"', { day: 3, of: 9 }), 'to "Hong Kong" · today is day 3 of 9')
  assert.equal(composeLabel('to "Hong Kong"', null), 'to "Hong Kong"')
  // Nothing to name is still nothing to say.
  assert.equal(composeLabel('', { day: 3, of: 9 }), '')
})

test('a move names the item as the page drew it, and says where it goes', () => {
  const item = { position: 3, kind: 'activity', title: 'Lunch', date: '2026-09-24' }
  assert.deepEqual(JSON.parse(moveBody('Hong Kong', item, '2026-09-23')), {
    trip: 'Hong Kong', position: 3, title: 'Lunch', date: '2026-09-24', to: '2026-09-23', confirm: false,
  })
  assert.equal(JSON.parse(moveBody('Hong Kong', item, '2026-09-23', true)).confirm, true)
  assert.deepEqual(JSON.parse(warningBody('Hong Kong', item)), { trip: 'Hong Kong', position: 3, title: 'Lunch', date: '2026-09-24' })
})

test('the day picker lists every day of the trip, the free ones too', () => {
  const trip = {
    items: [
      { position: 1, kind: 'activity', title: 'Moomin', date: '2026-09-22', booked: false },
      { position: 2, kind: 'activity', title: 'Lunch', date: '2026-09-25', starts_at: '2026-09-25T14:30:00', booked: true },
    ],
  }
  const days = tripDays(trip, '2026-09-23', 'en-GB')
  assert.deepEqual(days.map((day) => day.date), ['2026-09-22', '2026-09-23', '2026-09-24', '2026-09-25'])
  assert.deepEqual(days.map((day) => day.today), [false, true, false, false])
  assert.deepEqual(days.map((day) => day.entries.map((entry) => entry.text)), [['Moomin'], [], [], ['Lunch']])
  assert.equal(days[0].label, 'Tue 22')
  assert.deepEqual(tripDays({ items: [] }), [])
})

test('only an item\'s own chip can be dragged, and polling stops when nothing is being checked', () => {
  assert.equal(dayChipDraggable({ type: 'item' }), true)
  assert.equal(dayChipDraggable({ type: 'stay' }), true)
  // A leg's date is its ticket's; an arrival and a check-out are where
  // another entry ends, not things of their own.
  for (const type of ['flight', 'arrival', 'stay-end']) assert.equal(dayChipDraggable({ type }), false)

  const checking = { items: [{ checking: false }, { checking: true }] }
  assert.equal(shouldPollChecks(checking, false), true)
  assert.equal(shouldPollChecks(checking, true), false, 'a hidden tab asks nobody')
  assert.equal(shouldPollChecks({ items: [{ checking: false }] }, false), false)
  assert.equal(shouldPollChecks(undefined, false), false)
})

test('a row carries the mark of an item Scout flagged', () => {
  const rows = tripDayRows({ items: [
    { position: 1, kind: 'activity', title: 'Moomin', date: '2026-09-22', booked: false, warning: 'closed on Tuesdays' },
    { position: 2, kind: 'activity', title: 'Lunch', date: '2026-09-22', booked: false },
  ] }, 'en-GB')
  assert.deepEqual(rows[0].entries.map((entry) => Boolean(entry.warn)), [true, false])
})

// The script names these and the stylesheet has to have them, or a card
// being checked looks like any other and a warning is grey text.
test('the page has looks for a card being checked, a warning and the day picker', () => {
  const page = readFileSync(new URL('./chat.html', import.meta.url), 'utf8')
  for (const rule of ['.item-checking{', '.item-warning{', '.item-menu-days{', '.day-chip.warn', '.day-row.drop .day-label']) {
    assert.ok(page.includes(rule), `${rule} is missing from the stylesheet`)
  }
  const script = readFileSync(new URL('./chat.js', import.meta.url), 'utf8')
  assert.match(script, /Moving the card won't move the booking\./)
  assert.match(script, /'\/chat\/trips\/item-move'/)
})

test('the people line names the reader first and says when a trip is theirs alone', () => {
  assert.equal(peopleLine({ people: [{ name: 'Sasha', owner: true, you: true }] }), 'Only you')
  assert.equal(peopleLine({ people: [] }), 'Only you')
  assert.equal(peopleLine({}), 'Only you', 'a tab loaded before sharing shipped')
  const shared = { people: [{ name: 'Sasha', owner: true, you: false }, { name: 'Masha', owner: false, you: true }, { name: 'Dan', owner: false, you: false }] }
  assert.equal(peopleLine(shared), 'You, Sasha, Dan')
})

test('an item says who added it only on a shared trip', () => {
  const solo = { people: [{ name: 'Sasha', owner: true, you: true }] }
  const shared = { people: [{ name: 'Sasha', owner: true, you: true }, { name: 'Masha', owner: false, you: false }] }
  const by = (via, name, you = false) => ({ added: { via, name, you } })
  assert.equal(addedLabel(by('page', 'Masha'), solo), null)
  assert.equal(addedLabel({ added: null }, shared), null)
  assert.equal(addedLabel({}, shared), null)
  assert.equal(addedLabel(by('page', 'Masha'), shared), 'Added by Masha')
  assert.equal(addedLabel(by('scout', 'Masha'), shared), 'Added by Masha, via Scout')
  assert.equal(addedLabel(by('mail', 'Sasha', true), shared), 'Added by you, from mail')
  assert.equal(addedLabel(by('page', null), shared), 'Added by someone who left')
})

test('the link line says until when and how many of its places are used', () => {
  assert.equal(linkStateLine({ expires: '2026-10-25', admits: 2, cap: 10 }, 'en-GB'), 'Link works until 25 Oct · 2 of 10 new people used')
  assert.equal(linkStateLine(null), 'No link yet. Copy link makes one.')
})

test('a person is removed by id, a trip shared and left by name', () => {
  assert.deepEqual(JSON.parse(removePersonBody('Lisbon', 7)), { trip: 'Lisbon', person: 7 })
  assert.deepEqual(JSON.parse(tripBody('Lisbon')), { trip: 'Lisbon' })
})

test('handing a trip over says what moves, and a refusal says why', () => {
  assert.equal(
    handOverQuestion('Masha', 'Минводы'),
    'Make Masha the owner of Минводы? You stay on it as an editor. Only Masha will be able to delete it, change its email address, manage its link and take people off it.',
  )
  assert.equal(handOverRefusal(409, 'name_taken', 'Masha', 'Lisbon'), 'Masha already has a trip called Lisbon. One of you renames theirs first.')
  assert.equal(handOverRefusal(409, 'not_on_trip', 'Masha', 'Lisbon'), 'Masha is no longer on Lisbon.')
  assert.equal(handOverRefusal(403, undefined, 'Masha', 'Lisbon'), 'Only the trip’s owner can do that.')
  assert.equal(handOverRefusal(500, undefined, 'Masha', 'Lisbon'), 'That did not work. Reload and try again.')
})

test('a trip with its own address is booked to that, else to the reader\'s', () => {
  const inbox = { handle: 'sasha', domain: 'goodscout.fyi' }
  assert.equal(bookingAddress({ address: 'lisbon-4f9qa' }, inbox), 'lisbon-4f9qa@goodscout.fyi')
  assert.equal(bookingAddress({ address: null }, inbox), 'sasha@goodscout.fyi')
  assert.equal(bookingAddress({}, { handle: null, domain: 'goodscout.fyi' }), null)
  assert.equal(bookingAddress({ address: 'lisbon-4f9qa' }, null), null, 'no domain known yet')
})

test('a trip address is checked by the server\'s rules as it is typed', () => {
  assert.equal(tripAddressProblem('lisbon2026'), null, 'no dash needed')
  assert.equal(tripAddressProblem(' Hong-Kong.Sep '), null)
  assert.equal(tripAddressProblem('lisbon_2026'), 'letters, digits, dots and dashes only')
  assert.equal(tripAddressProblem('ab'), 'an address is 3 to 40 characters')
  assert.equal(tripAddressProblem('a'.repeat(41)), 'an address is 3 to 40 characters')
  assert.equal(tripAddressProblem('-lisbon'), 'an address cannot start or end with a dot or a dash')
  assert.equal(tripAddressProblem('lisbon.'), 'an address cannot start or end with a dot or a dash')
  assert.equal(tripAddressProblem('Admin'), 'that one is reserved')
})

// The trip of the report: in Yerevan from a 04:30 landing on the 29th to a
// flight home on the 4th, with nothing in between.
const yerevan = { name: 'Amsterdam to Yerevan', items: [
  { position: 1, kind: 'flight', origin: 'AMS', destination: 'EVN', date: '2027-04-28', candidates: [
    { candidate: 1, chosen: true, departing_at_local: '2027-04-28T21:40:00', arriving_at_local: '2027-04-29T04:30:00' },
  ] },
  { position: 2, kind: 'flight', origin: 'EVN', destination: 'AMS', date: '2027-05-04', candidates: [] },
] }

test('the free days are the ones the overview counts, first to last', () => {
  // Four, as the overview's "4 free days" says: the landing puts the 29th
  // on the trip, so the run is the 30th to the 3rd.
  assert.deepEqual(freeRuns(yerevan), [{ from: '2027-04-30', to: '2027-05-03', days: 4 }])
  const run = tripDayRows(yerevan).find((row) => row.kind === 'free')
  assert.equal(run.days, freeRuns(yerevan)[0].days, 'the card and the overview count the same days')

  // One empty day is a run too, as it is a row of its own in the overview.
  const one = { items: [
    { position: 1, kind: 'flight', origin: 'AMS', destination: 'LIS', date: '2026-10-12', candidates: [] },
    { position: 2, kind: 'flight', origin: 'LIS', destination: 'AMS', date: '2026-10-14', candidates: [] },
  ] }
  assert.deepEqual(freeRuns(one), [{ from: '2026-10-13', to: '2026-10-13', days: 1 }])

  // Days in a hotel with nothing else on them are free days to the
  // overview, so they are here.
  const stay = { items: [
    { position: 1, kind: 'stay', title: 'Hotel Alfama', date: '2026-10-12', ends_at: '2026-10-16T11:00:00' },
  ] }
  assert.deepEqual(freeRuns(stay), [{ from: '2026-10-13', to: '2026-10-15', days: 3 }])

  const back_to_back = { items: [
    { position: 1, kind: 'flight', origin: 'AMS', destination: 'LIS', date: '2026-10-12', candidates: [] },
    { position: 2, kind: 'flight', origin: 'LIS', destination: 'AMS', date: '2026-10-13', candidates: [] },
  ] }
  assert.deepEqual(freeRuns(back_to_back), [])
  assert.deepEqual(freeRuns({ items: [] }), [])
})

test('a free run says how long it is and which days', () => {
  assert.equal(freeDaysLine({ from: '2027-04-30', to: '2027-05-03', days: 4 }, 'en-US'),
    'No plans yet for 4 days from Fri, Apr 30 to Mon, May 3')
  assert.equal(freeDaysLine({ from: '2026-10-13', to: '2026-10-13', days: 1 }, 'en-US'),
    'No plans yet for Tue, Oct 13')
  // The days as the page draws them: a `<time>` each, its date beside its
  // label, so what the card names does not hang on the reader's language.
  assert.deepEqual(freeDaysParts({ from: '2027-04-30', to: '2027-05-03', days: 4 }, 'en-US'), [
    'No plans yet for 4 days from ', { date: '2027-04-30', label: 'Fri, Apr 30' },
    ' to ', { date: '2027-05-03', label: 'Mon, May 3' },
  ])
})

test('a free run sits in the trip where it falls', () => {
  // Between the leg that lands before it and the one that leaves after.
  const rows = stackRows(yerevan, [])
  assert.deepEqual(rows.map((row) => row.kind === 'item' ? row.item.position : row.kind), [1, 'free', 2])
  assert.deepEqual(rows[1].run, { from: '2027-04-30', to: '2027-05-03', days: 4 })

  // A booking still waiting in the mail for one of those days is not a
  // plan yet; it comes after the card that opens the run.
  const waiting = { id: 3, trip_name: 'Amsterdam to Yerevan', kind: 'stay', title: 'Hotel', date: '2027-05-01', status: 'pending', booking: true }
  assert.deepEqual(stackRows(yerevan, [waiting]).map((row) => row.kind === 'item' ? row.item.position : row.kind),
    [1, 'free', 'pending', 2])

  // And a trip with no free day is exactly its items and its mail.
  const plain = { name: 'Lisbon', items: [{ position: 1, kind: 'flight', date: '2026-10-12', candidates: [] }] }
  assert.deepEqual(stackRows(plain, []), pendingRowsFor(plain, []))
})

test('a free run with nothing after it still gets its card, at the end', () => {
  // A week in a hotel and no way home yet: the stay is dated the day it
  // starts, so no row is dated after its nights, and the overview counts
  // them all the same.
  const stay = { name: 'Lisbon', items: [
    { position: 1, kind: 'flight', origin: 'AMS', destination: 'LIS', date: '2026-10-12', candidates: [] },
    { position: 2, kind: 'stay', title: 'Hotel Alfama', date: '2026-10-12', ends_at: '2026-10-19T11:00:00' },
  ] }
  const rows = stackRows(stay, [])
  assert.deepEqual(rows.map((row) => row.kind === 'item' ? row.item.position : row.kind), [1, 2, 'free'])
  assert.deepEqual(rows[2].run, { from: '2026-10-13', to: '2026-10-18', days: 6 })
})

test('a free card is for days away and on the ground', () => {
  // An eSIM bought a week before the flight out: the overview counts the
  // days between, and they are spent at home, so they get no card.
  const esim = { name: 'Yerevan', items: [
    { position: 1, kind: 'activity', title: 'eSIM', date: '2027-04-20' },
    ...yerevan.items.map((item) => ({ ...item, position: item.position + 1 })),
  ] }
  assert.equal(freeRuns(esim).length, 2, 'the overview counts both')
  assert.deepEqual(stackRows(esim, []).map((row) => row.kind === 'item' ? row.item.position : row.kind), [1, 2, 'free', 3])
  assert.equal(stackRows(esim, [])[2].run.from, '2027-04-30')

  // And a day spent on a flight that lands two days after it leaves.
  const sydney = { name: 'Sydney', items: [
    { position: 1, kind: 'flight', origin: 'LAX', destination: 'SYD', date: '2026-10-12', candidates: [
      { candidate: 1, chosen: true, departing_at_local: '2026-10-12T22:30:00', arriving_at_local: '2026-10-14T08:15:00' },
    ] },
    { position: 2, kind: 'flight', origin: 'SYD', destination: 'LAX', date: '2026-10-20', candidates: [] },
  ] }
  assert.deepEqual(freeRuns(sydney).map((run) => run.from), ['2026-10-13', '2026-10-15'])
  assert.deepEqual(stackRows(sydney, []).filter((row) => row.kind === 'free').map((row) => row.run),
    [{ from: '2026-10-15', to: '2026-10-19', days: 5 }])

  // A train is travel as much as a flight: the days between the hotel's
  // last night and the train home are away, with no bed booked.
  const train = { name: 'Lyon', items: [
    { position: 1, kind: 'flight', origin: 'AMS', destination: 'LYS', date: '2026-10-12', candidates: [] },
    { position: 2, kind: 'stay', title: 'Hotel', date: '2026-10-12', ends_at: '2026-10-15T11:00:00' },
    { position: 3, kind: 'transport', title: 'Train home', date: '2026-10-18' },
  ] }
  assert.deepEqual(stackRows(train, []).filter((row) => row.kind === 'free').map((row) => row.run.from), ['2026-10-13', '2026-10-16'])
  // And the days on a sleeper or a ferry that arrives two days later are
  // spent on it.
  const ferry = { name: 'Islands', items: [
    { position: 1, kind: 'transport', title: 'Ferry', date: '2026-10-10', ends_at: '2026-10-12T07:00:00' },
    { position: 2, kind: 'stay', title: 'Hotel', date: '2026-10-12', ends_at: '2026-10-16T11:00:00' },
  ] }
  assert.deepEqual(stackRows(ferry, []).filter((row) => row.kind === 'free').map((row) => row.run.from), ['2026-10-13'])

  // A trip with no flight, stay or transport has no way to say where away
  // begins, so every run on it is kept.
  const walks = { name: 'Walks', items: [
    { position: 1, kind: 'activity', title: 'Walk', date: '2026-10-12' },
    { position: 2, kind: 'activity', title: 'Walk', date: '2026-10-15' },
  ] }
  assert.equal(stackRows(walks, []).filter((row) => row.kind === 'free').length, 1)
})

test('an airport code is named in full, where it is', () => {
  // Where the name says the city, the country alone; where it does not,
  // the city too.
  assert.equal(airportTitle(['Vienna International Airport', '', 'AT'], 'en-US'), 'Vienna International Airport · Austria')
  assert.equal(airportTitle(['Zvartnots International Airport', 'Yerevan', 'AM'], 'en-US'), 'Zvartnots International Airport · Yerevan, Armenia')
  // The country in the reader's language.
  assert.equal(airportTitle(['Düsseldorf Airport', '', 'DE'], 'de-DE'), 'Düsseldorf Airport · Deutschland')
})

test('the codes in a line are the known three-letter words standing alone', () => {
  const known = (code) => ['AMS', 'EVN', 'LYS', 'VIE', 'DUS'].includes(code)
  assert.deepEqual(codeParts('21:40 AMS → EVN', known), ['21:40 ', { code: 'AMS' }, ' → ', { code: 'EVN' }])
  assert.deepEqual(codeParts('1 stop · 1h 30m at LYS', known), ['1 stop · 1h 30m at ', { code: 'LYS' }])
  assert.deepEqual(codeParts('segment 2 (EVN→AMS) still has', known), ['segment 2 (', { code: 'EVN' }, '→', { code: 'AMS' }, ') still has'])
  // Not a code: one the table does not name, one inside a longer word or
  // a flight number, or lower case.
  assert.deepEqual(codeParts('XYZ VIENNA TO7501 dus', known), ['XYZ VIENNA TO7501 dus'])
  assert.deepEqual(codeParts('', known), [])
})

test("a tapped code's name shows under it, inside the window", () => {
  const view = { width: 500, height: 844 }
  const tip = { width: 240, height: 34 }
  const code = (left, top) => ({ left, right: left + 30, top, bottom: top + 18 })
  // Centred under the code, 6px below it.
  assert.deepEqual(codeTipPlace(code(235, 100), tip, view), { left: 130, top: 124 })
  // Kept 8px inside either side of the window rather than centred past it.
  assert.deepEqual(codeTipPlace(code(460, 100), tip, view), { left: 252, top: 124 })
  assert.deepEqual(codeTipPlace(code(4, 100), tip, view), { left: 8, top: 124 })
  // Above the code where under it would run off the bottom, or into the
  // last 8px of the window.
  assert.deepEqual(codeTipPlace(code(235, 800), tip, view), { left: 130, top: 760 })
  assert.deepEqual(codeTipPlace(code(235, 782), tip, view), { left: 130, top: 742 })
  // Under it still where above has no room either: a window shorter than
  // the code and its name together.
  assert.deepEqual(codeTipPlace(code(235, 20), tip, { width: 500, height: 70 }), { left: 130, top: 44 })
  // A name wider than the window starts at its left margin; the page caps
  // the card's width so it is not.
  assert.equal(codeTipPlace(code(235, 100), { width: 600, height: 34 }, view).left, 8)
})

test('a finger on a code, or within reach of it, is tapping it', () => {
  const code = { left: 100, right: 130, top: 50, bottom: 68 }
  assert.equal(fingerReaches({ x: 115, y: 59 }, code, 10), true)
  // A near miss the browser moves the click of: 10px off any side.
  assert.equal(fingerReaches({ x: 140, y: 59 }, code, 10), true)
  assert.equal(fingerReaches({ x: 90, y: 40 }, code, 10), true)
  assert.equal(fingerReaches({ x: 115, y: 78 }, code, 10), true)
  // Past it: another tap, somewhere else.
  assert.equal(fingerReaches({ x: 141, y: 59 }, code, 10), false)
  assert.equal(fingerReaches({ x: 115, y: 39 }, code, 10), false)
  assert.equal(fingerReaches({ x: 89, y: 59 }, code, 10), false)
  assert.equal(fingerReaches({ x: 115, y: 79 }, code, 10), false)
})

test('the airport table names every code it has, with its country', () => {
  const { source, airports } = JSON.parse(readFileSync(new URL('./airports.json', import.meta.url), 'utf8'))
  assert.match(source, /OurAirports/)
  for (const code of ['AMS', 'VIE', 'DUS', 'EVN', 'LYS', 'IST', 'MRV', 'LIS', 'LON', 'NYC']) {
    assert.ok(airports[code], `${code} is not in the table`)
  }
  for (const [code, entry] of Object.entries(airports)) {
    assert.match(code, /^[A-Z]{3}$/)
    assert.equal(entry.length, 3, code)
    assert.ok(entry[0], `${code} has no name`)
    assert.match(entry[2], /^[A-Z]{2}$/, `${code}'s country`)
  }
})

test('a decision names what is still to book apart, so its titles are not taken for codes', () => {
  const trip = { readiness: { state: 'not_ready', reason: 'segment 2 (EVN→AMS) still has 2 options and none chosen.' },
    items: [{ kind: 'flight' }, { kind: 'flight' }], to_book: ['ACE Hotel'] }
  const alert = readinessAlert(trip)
  assert.equal(alert.booking, 'ACE Hotel is not booked yet.')
  assert.ok(alert.text.endsWith(alert.booking), alert.text)
  assert.ok(alert.text.startsWith('segment 2 (EVN→AMS)'), alert.text)
  // Nothing to book, nothing apart.
  assert.equal(readinessAlert({ ...trip, to_book: [] }).booking, undefined)
})

test('sharing asks first, and says who will be able to read what', () => {
  const q = shareQuestion('cheapest beans')
  assert.match(q, /^Share "cheapest beans"\?/)
  assert.match(q, /Anyone with the link can read everything said here so far, including what you wrote/)
  assert.match(q, /What is said later is not added/)
  assert.match(q, /account page/)
})

test('a share that was refused says why in the server\'s own words, and otherwise in ours', () => {
  assert.equal(shareFailure(409, 'Nothing has been said here yet.'), 'Nothing has been said here yet.')
  assert.equal(shareFailure(409, ''), 'Could not make a link. Try again.')
  assert.equal(shareFailure(429, 'whatever'), 'Too many links asked for in a row. Give it a few minutes.')
  // A 500 is our `sorry` page: markup, never shown as a sentence.
  assert.equal(shareFailure(500, '<html>'), 'Could not make a link. Try again.')
})

test('a row is marked only when the thread has a live link', () => {
  assert.equal(sharedMark({ shared: 0 }), null)
  assert.equal(sharedMark({}), null)
  assert.equal(sharedMark({ shared: 1 }), 'Shared: 1 public link')
  assert.equal(sharedMark({ shared: 3 }), 'Shared: 3 public links')
})

// Priority chips under a flight answer.
{
  const { chipRow, afterRerank, saidByPress } = await import('./chat.js')

  test('a run with no priority in force draws the four chips and no Balanced', () => {
    const row = chipRow({ run_id: 12, active: null })
    assert.deepEqual(row.map((c) => c.label), ['Cheaper', 'Faster', 'Fewer stops', 'Better hours'])
    assert.ok(row.every((c) => !c.active))
    assert.deepEqual(row.map((c) => c.priority), ['cheaper', 'faster', 'fewer_stops', 'better_hours'])
  })

  test('the priority in force is marked and Balanced is offered to clear it', () => {
    const row = chipRow({ run_id: 12, active: 'fewer_stops' })
    assert.deepEqual(row.filter((c) => c.active).map((c) => c.label), ['Fewer stops'])
    assert.deepEqual(row.at(-1), { priority: null, label: 'Balanced', active: false })
    assert.equal(row.length, 5)
  })

  test('no chips, or chips that name no run, draw nothing', () => {
    assert.deepEqual(chipRow(null), [])
    assert.deepEqual(chipRow(undefined), [])
    assert.deepEqual(chipRow({ active: 'cheaper' }), [])
  })

  test('a priority this page has never heard of marks nothing and still offers a way back', () => {
    const row = chipRow({ run_id: 12, active: 'shortest_layover' })
    assert.ok(row.slice(0, 4).every((c) => !c.active))
    assert.equal(row.at(-1).label, 'Balanced')
  })

  test('a ranking is shown with the chips that came with it', () => {
    const chips = { run_id: 12, active: 'faster' }
    assert.deepEqual(afterRerank(200, { text: 'Ranked for a shorter journey', chips }), { text: 'Ranked for a shorter journey', chips })
    assert.deepEqual(afterRerank(200, { text: 'x' }), { text: 'x', chips: null })
  })

  test('expired fares say so in the server\'s words and take the chips away', () => {
    assert.deepEqual(afterRerank(410, { message: 'Those fares have expired. Ask me again.' }), {
      notice: 'Those fares have expired. Ask me again.',
      gone: true,
    })
    assert.equal(afterRerank(410, null).gone, true)
    assert.ok(afterRerank(410, null).notice.length > 0)
  })

  test('a refusal that may pass keeps the chips', () => {
    for (const status of [403, 409]) {
      const out = afterRerank(status, { message: 'One moment.' })
      assert.deepEqual(out, { notice: 'One moment.', gone: false })
    }
    assert.equal(afterRerank(422, null).gone, false)
    assert.equal(afterRerank(500, { message: 'x' }).notice, 'Could not re-rank those flights. Try again in a moment.')
    assert.equal(afterRerank(0, null).gone, false, 'a dead network')
    assert.equal(afterRerank(200, { nothing: true }).gone, false, 'a 200 with no text is not a ranking')
  })

  test('a press is written down the way the server writes it', () => {
    assert.equal(saidByPress('fewer_stops'), 'Fewer stops first')
    assert.equal(saidByPress('cheaper'), 'Cheaper first')
    assert.equal(saidByPress(null), 'Balanced')
  })
}
