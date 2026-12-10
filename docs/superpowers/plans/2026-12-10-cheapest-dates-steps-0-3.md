# Cheapest Dates, Steps 0–3 — Probe, the Fastest Fix, the Calendar Client, the Calendar in Shadow — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> This repository's owner prefers another executor: one `muse exec` per file-disjoint task, Claude wiring, compiling, reviewing and committing. The waves for that are at the end.

**Goal:** Fix the Fastest picks, teach Scout to ask Ignav's cheapest-dates calendar, and buy that calendar beside every flexible search for a week — written down, acted on by nobody — so the decision to let it choose the days is made on numbers.

**Architecture:** `IgnavClient::cheapest_dates` is one request for up to 31 dates. A new pure module, `tools/calendar.rs`, says which days a calendar's answer would send to an exact search and how that choice compares with a window in which every day was searched. `FlightSearchTool::call` answers exactly as today, then hands the searched days to a detached task that buys the calendar, compares, and writes one row of a new table, `flight_calendar_shadow`.

**Tech Stack:** Rust, reqwest 0.13, chrono, DuckDB, wiremock 0.6, tokio; Python 3 standard library for the probe.

**Spec:** `docs/superpowers/specs/2026-12-10-cheapest-dates-design.md` — "The order to build it in", steps 0 to 3, and "Shadow first".

**Not in this plan:** steps 4 and 5 of the spec (the calendar choosing the days; ±15). The spec makes them wait for a week of shadow rows and says that reading "decides whether step 4 is built as written". They get their own plan then. `FlightBudget::grant_calendar`, `FlightBudget::hand_back`, `DayPrice`'s new fields, the wider `flex_days` and every change to `flights.rs` belong to that plan, and nothing here builds toward them early.

---

## Where this departs from the spec

| the spec says | this plan does | why |
|---|---|---|
| The shadow numbers go to a log line and the `/debug` trace | A log line and one row of a new table, `flight_calendar_shadow` (schema step 33) | A tool has no way into the trace but its output, and the output must stay today's to the letter. A pod's log does not outlive a deploy, and this repository deploys several times a day: a week's reading needs rows. Task 8 corrects the spec's two sentences |
| "No schema change" | One new table, in step 33 | The same |
| The calendar is "bought beside" the per-day searches | It is asked for after they have come back, in a task nobody waits for | It needs their answer to compare itself with, and a slow calendar must not hold up a reply |
| A shadow search always buys the calendar | Only when every day of the window was searched and answered | A window with a day missing cannot say whether the cheapest day was among the calendar's three |
| The calendar memo keeps the answer | It keeps only which calendars were asked, so a repeat in one request buys none | Nothing reads the answer a second time until the calendar is live |
| The calendar is claimed from an allowance one unit wider | As built, after review: `claim_calendar_shadow`, one calendar a request, counted apart from the allowance. Tasks 4 and 7 below still show `grant_calendar_shadow` and `first_calendar`, which were written and then replaced | A wider allowance changed the number a refused search quotes, and a second window's calendar would have taken one of the traveller's searches |
| `cheapest_held` and `bookable_held`, yes or no | `cheapest_miss` and `bookable_miss`: how much dearer the best flight on the calendar's three days is than the best flight of the window, `0.0` when it held | Two days at one price are both the cheapest; a difference in money needs no tie rule, and says what a miss would have cost |

## What is there today

Read on 2026-12-10. Line numbers move; the names do not.

- `crates/scout-core/src/tools/duffel.rs` (3,758 lines): `FlightSearchTool` and its `call`; `FlightQuery` with `validate`, `window`, `cache_key`; `rank`, `group`, `ROW_CAP = 7`; `DayPrice`; `merged_search`; `note_search`; test modules `tests`, `client_tests`, `output_tests`.
- `crates/scout-core/src/tools/ignav.rs`: `IgnavClient { http, api_key, base_url, market }` with `search` and `booking_links`; `RawPrice { amount, currency, status }`; `IgnavError::{Http, Api { status, body }, Decode { detail }}`; the search's tests are in the last `mod tests`, with `client(&server)` and `query()` (SFO→JFK, 2026-09-05).
- `crates/scout-core/src/tools/budget.rs`: `FlightBudget { spent, window, trip, seen }`, `BASE_FLIGHT_SEARCHES = 4`, `grant_window`, `grant_trip`, `allowance`, `claim_one`, `recall`, `remember`, `spent`; tests in `mod flight_budget_tests`.
- `crates/scout-core/src/store.rs`: `MIGRATIONS` (the finished shape, run on every start), `STEP_*` constants and `steps()`, last step 32. `crates/scout-core/src/store/model_choices.rs` is the pattern for a table in its own file.
- The schema version is pinned in tests: sixteen `schema_version().unwrap(), 32` and one `"migration-v32"`.
- `cargo test --workspace` passes 1,997 tests. The README states that number twice.

Run from the repository root. One test: `cargo test -p scout-core --lib <part of its name>`. Everything: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.

Commits go on `main`, in the house style: `type(scope): a prose subject`, a blank line, a prose body, and the trailer the session gives.

## File structure

| file | responsibility |
|---|---|
| `scripts/ignav-calendar-probe.py` (new) | Asks the live calendar the spec's open questions and prints what came back |
| `scripts/ignav-calendar-probe.test.py` (new) | Tests the probe's two pure functions |
| `crates/scout-core/src/tools/duffel.rs` | `rank` groups before it truncates; `call` hands a searched window to the shadow |
| `crates/scout-core/src/tools/ignav.rs` | `cheapest_dates`, `CalendarDay` |
| `crates/scout-core/src/tools/calendar.rs` (new) | Pure: the range to ask for, the days a calendar would confirm, the comparison with a searched window |
| `crates/scout-core/src/tools/budget.rs` | One unit of room for a shadow calendar; which calendars this request has asked |
| `crates/scout-core/src/store/calendar_shadow.rs` (new) | The `flight_calendar_shadow` row, written and read |
| `crates/scout-core/src/store.rs` | The table in `MIGRATIONS`, step 33 |

---

### Task 1: The probe (spec step 0)

No production code. It costs about a cent of Ignav requests and needs the real key, so a person or Claude runs it, not Muse.

**Files:**
- Create: `scripts/ignav-calendar-probe.py`
- Create: `scripts/ignav-calendar-probe.test.py`
- Modify: `docs/superpowers/specs/2026-12-10-cheapest-dates-design.md` (the section "What is not yet verified")

- [ ] **Step 1: Write the failing test**

`scripts/ignav-calendar-probe.test.py`:

```python
#!/usr/bin/env python3
"""Tests for ignav-calendar-probe.py: python3 scripts/ignav-calendar-probe.test.py

Only what the probe computes itself. What Ignav answers is the probe's to find out.
"""
import importlib.util
import pathlib
import unittest

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("probe", HERE / "ignav-calendar-probe.py")
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)


class Body(unittest.TestCase):
    def test_a_one_way_range_carries_no_stay(self):
        body = probe.calendar_body("AMS", "LIS", "2027-01-10", "2027-02-09", market="NL")
        self.assertEqual(body, {
            "origin": "AMS", "destination": "LIS", "market": "NL",
            "departure_date_range": {"start": "2027-01-10", "end": "2027-02-09"},
        })

    def test_a_round_trip_is_a_stay_and_filters_are_sent_as_the_exact_search_sends_them(self):
        body = probe.calendar_body("AMS", "LIS", "2027-01-10", "2027-01-16", market="NL",
                                   stay_days=7, cabin="economy", max_stops=0)
        self.assertEqual(body["stay_days"], 7)
        self.assertEqual(body["cabin_class"], "economy")
        self.assertEqual(body["max_stops"], 0)


class Summary(unittest.TestCase):
    ANSWER = {"observed_at": "2026-12-10T10:00:00Z", "dates": [
        {"departure_date": "2027-01-10", "status": "priced",
         "price": {"amount": 120.5, "currency": "EUR", "status": "unverified"}},
        {"departure_date": "2027-01-11", "status": "no_price", "price": None},
        {"departure_date": "2027-01-12", "status": "priced", "return_date": "2027-01-19",
         "price": {"amount": 99.0, "currency": "EUR", "status": "verified"}},
    ]}

    def test_it_counts_what_came_back_and_names_every_status_and_currency(self):
        s = probe.summarise(self.ANSWER)
        self.assertEqual((s["dates"], s["priced"], s["no_price"]), (3, 2, 1))
        self.assertEqual(s["price_statuses"], ["unverified", "verified"])
        self.assertEqual(s["currencies"], ["EUR"])
        self.assertEqual(s["cheapest"], ("2027-01-12", 99.0))
        self.assertTrue(s["observed_at"])
        self.assertIn("return_date", s["entry_keys"])

    def test_an_answer_with_no_dates_is_said_to_have_none(self):
        s = probe.summarise({"error": "unable_to_complete_request"})
        self.assertEqual((s["dates"], s["priced"], s["cheapest"]), (0, 0, None))


if __name__ == "__main__":
    unittest.main()
```

- [ ] **Step 2: Run it to see it fail**

Run: `python3 scripts/ignav-calendar-probe.test.py`
Expected: an error, `No such file or directory: …/ignav-calendar-probe.py`.

- [ ] **Step 3: Write the probe**

`scripts/ignav-calendar-probe.py`:

```python
#!/usr/bin/env python3
"""Ask Ignav's cheapest-dates search what the design takes on trust.

The key is read from the environment. .env cannot be sourced, so pass it on the line:

    IGNAV_API_KEY=$(sed -n 's/^IGNAV_API_KEY=//p' .env) python3 scripts/ignav-calendar-probe.py

Seven calendar requests and three exact ones, about two cents at list price.
Sends one made-up route (AMS-LIS) and nothing of anyone's. Prints shapes,
counts, timings and error bodies: what docs/superpowers/specs/
2026-12-10-cheapest-dates-design.md lists under "What is not yet verified".
"""
import datetime
import json
import os
import sys
import time
import urllib.error
import urllib.request

KEY = os.environ.get("IGNAV_API_KEY")
BASE = (os.environ.get("IGNAV_BASE_URL") or "https://ignav.com/api").rstrip("/")
MARKET = os.environ.get("IGNAV_MARKET") or "NL"


def calendar_body(origin, destination, start, end, market, stay_days=None, cabin=None, max_stops=None):
    """The body of POST /fares/cheapest-dates, as Scout would send it."""
    body = {"origin": origin, "destination": destination, "market": market,
            "departure_date_range": {"start": start, "end": end}}
    if stay_days is not None:
        body["stay_days"] = stay_days
    if cabin is not None:
        body["cabin_class"] = cabin
    if max_stops is not None:
        body["max_stops"] = max_stops
    return body


def summarise(answer):
    """What a calendar answer holds, in the terms the design asks about."""
    dates = answer.get("dates") or []
    priced = [d for d in dates if (d.get("price") or {}).get("amount") is not None]
    cheapest = min(priced, key=lambda d: d["price"]["amount"], default=None)
    return {
        "dates": len(dates),
        "priced": len(priced),
        "no_price": sum(1 for d in dates if d.get("status") == "no_price"),
        "day_statuses": sorted({str(d.get("status")) for d in dates}),
        "price_statuses": sorted({str(d["price"].get("status")) for d in priced}),
        "currencies": sorted({str(d["price"].get("currency")) for d in priced}),
        "cheapest": (cheapest["departure_date"], cheapest["price"]["amount"]) if cheapest else None,
        "observed_at": answer.get("observed_at"),
        "top_keys": sorted(answer.keys()),
        "entry_keys": sorted({k for d in dates for k in d.keys()}),
    }


def call(path, body):
    request = urllib.request.Request(
        BASE + path, data=json.dumps(body).encode(), method="POST",
        headers={"X-Api-Key": KEY, "Content-Type": "application/json",
                 "Accept": "application/json", "User-Agent": "scout-probe"},
    )
    started = time.time()
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return response.status, response.read().decode(), time.time() - started
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()[:600], time.time() - started


def ask(label, body):
    status, text, took = call("/fares/cheapest-dates", body)
    print(f"\n== {label}: {status} in {took:.2f}s")
    print("   sent:", json.dumps(body))
    if status != 200:
        print("   body:", text)
        return None
    answer = json.loads(text)
    for key, value in summarise(answer).items():
        print(f"   {key}: {value}")
    return answer


def main():
    if not KEY:
        sys.exit("set IGNAV_API_KEY (see the top of this file)")
    today = datetime.datetime.now(datetime.timezone.utc).date()
    day = lambda n: (today + datetime.timedelta(days=n)).isoformat()

    month = ask("one-way, 31 days", calendar_body("AMS", "LIS", day(30), day(60), MARKET))
    ask("round trip, a week away", calendar_body("AMS", "LIS", day(30), day(36), MARKET, stay_days=7))
    ask("lowercase cabin and max_stops", calendar_body("AMS", "LIS", day(30), day(36), MARKET,
                                                       cabin="economy", max_stops=0))
    ask("a range that starts today (UTC)", calendar_body("AMS", "LIS", day(0), day(6), MARKET))
    ask("a range that starts yesterday (UTC)", calendar_body("AMS", "LIS", day(-1), day(5), MARKET))
    ask("a range that starts today (UTC), from an origin east of Greenwich",
        calendar_body("NRT", "SIN", day(0), day(6), MARKET))
    ask("32 days", calendar_body("AMS", "LIS", day(30), day(61), MARKET))

    if not month:
        return
    priced = [d for d in month["dates"] if (d.get("price") or {}).get("amount") is not None]
    priced.sort(key=lambda d: d["price"]["amount"])
    picks = [priced[0], priced[len(priced) // 2], priced[-1]] if len(priced) >= 3 else priced
    print("\n== the calendar's estimate against an exact one-way search, same day")
    for d in picks:
        body = {"origin": "AMS", "destination": "LIS", "departure_date": d["departure_date"], "market": MARKET}
        status, text, took = call("/fares/one-way", body)
        exact = None
        if status == 200:
            amounts = [i["price"]["amount"] for i in json.loads(text).get("itineraries", [])
                       if (i.get("price") or {}).get("amount") is not None]
            exact = min(amounts, default=None)
        print(f"   {d['departure_date']}: calendar {d['price']['amount']} ({d['price'].get('status')}), "
              f"exact {exact}, {status} in {took:.2f}s")


if __name__ == "__main__":
    main()
```

- [ ] **Step 4: Run the test to see it pass**

Run: `python3 scripts/ignav-calendar-probe.test.py`
Expected: `Ran 4 tests` … `OK`.

- [ ] **Step 5: Run the probe against the live API**

Run: `IGNAV_API_KEY=$(sed -n 's/^IGNAV_API_KEY=//p' .env) python3 scripts/ignav-calendar-probe.py`

Never print the key, and never `source .env`. Keep the whole output.

- [ ] **Step 6: Hold the output against the spec, and stop if it disagrees**

Check each of these in the output. Every "no" is written into the spec before any Rust is written, and a "no" to the first three changes Task 3's parser and tests to the real shape:

1. The answer has a `dates` array, one entry a date, in date order, each with `departure_date`.
2. A priced entry has `price.amount`, `price.currency`, `price.status`; an unpriced one has `price: null` or no usable amount.
3. A round trip's entries carry `return_date`, seven days after `departure_date`.
4. `cabin_class: "economy"` and `max_stops: 0` are accepted (status 200).
5. One currency across the range.
6. What "starts yesterday" and "32 days" answer: the status and the error body, word for word.
7. Whether "starts today" from NRT is refused when the clock in UTC is still yesterday in Tokyo (run it between 15:00 and 24:00 UTC to see the refusal; note the hour it was run).
8. The three estimate-against-exact pairs.

- [ ] **Step 7: Write what was found into the spec**

In `docs/superpowers/specs/2026-12-10-cheapest-dates-design.md`, add a section directly under "What is not yet verified", headed `## What the probe found (2026-12-DD)`, with one line for each of the eight points above: the fact, and the request it came from. Quote error bodies exactly. Take out of "What is not yet verified" the bullets the probe settled; leave the two the shadow week settles.

- [ ] **Step 8: Commit**

```bash
git add scripts/ignav-calendar-probe.py scripts/ignav-calendar-probe.test.py docs/superpowers/specs/2026-12-10-cheapest-dates-design.md
git commit -F - <<'EOF'
chore(scripts): a probe of Ignav's cheapest-dates search, and what it answered

The cheapest-dates design took the shape of the calendar's answer from
Ignav's documentation. The probe asks the live API for each thing the
spec listed as unverified, and the spec now says what came back.
EOF
```

---

### Task 2: The Fastest picks are chosen from every comparable row (spec step 1)

`rank` cuts `rows` to the seven cheapest and then calls `group`, so the Fastest picks come from those seven. The fix is the order of two statements.

**Files:**
- Modify: `crates/scout-core/src/tools/duffel.rs` (`rank`, and `mod tests`)

- [ ] **Step 1: Write the failing test**

In `mod tests` of `crates/scout-core/src/tools/duffel.rs`, directly after `rows_are_capped_but_the_count_is_stated`:

```rust
    #[test]
    fn the_quickest_flight_is_a_fastest_pick_though_it_is_not_among_the_seven_cheapest() {
        // Eight connecting flights, each a little dearer and a little
        // quicker than the last, and one direct flight dearer than all of
        // them. The seven cheapest do not hold it.
        let mut many: Vec<Flight> =
            (0..8u32).map(|i| option(&format!("slow{i}"), 100.0 + 10.0 * f64::from(i), 900 - 10 * i)).collect();
        many.push(option("direct", 400.0, 180));

        let ranked = rank(many).unwrap();

        assert_eq!(ranked.fastest.as_ref().unwrap().offer_id, "direct");
        assert_eq!(ids(&ranked.picks.fastest)[0], "direct", "the flight named as the quickest is under Fastest");
        assert!(ranked.picks.all().iter().any(|f| f.offer_id == "direct"), "so it is remembered and can be booked");
        // The flat list is still the seven cheapest, and says of how many.
        assert_eq!(ranked.rows.len(), ROW_CAP);
        assert!(!ids(&ranked.rows).contains(&"direct"));
        assert_eq!(ranked.found, 9);
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib the_quickest_flight_is_a_fastest_pick`
Expected: FAIL, `left: "slow6"`, `right: "direct"` — the quickest of the seven cheapest.

- [ ] **Step 3: Group before truncating**

At the end of `rank`, replace

```rust
    if rows.len() > ROW_CAP {
        notes.push(format!(
            "{found} comparable offers were found; the picks below are chosen from them"
        ));
        rows.truncate(ROW_CAP);
    }

    let picks = group(&rows, &mut notes);
    Some(FlightResults { currency, found, cheapest, fastest, rows, picks, notes })
```

with

```rust
    // The picks are chosen from every comparable row, and only then is
    // the flat list cut: the cap is what stays readable, not a bound on
    // the ranking. Cut first, Fastest was the quickest of the seven
    // cheapest, and the quickest flight of all was named in `fastest`
    // and under no heading.
    let picks = group(&rows, &mut notes);
    if rows.len() > ROW_CAP {
        notes.push(format!(
            "{found} comparable offers were found; the picks below are chosen from them"
        ));
        rows.truncate(ROW_CAP);
    }
    Some(FlightResults { currency, found, cheapest, fastest, rows, picks, notes })
```

And correct the doc comment on `FlightResults::picks`, which says "The same offers grouped":

```rust
    /// Every comparable offer, not only `rows`, grouped into the three
    /// questions people actually ask. This is what a reply should present.
    pub picks: Picks,
```

- [ ] **Step 4: Run the ranking's tests**

Run: `cargo test -p scout-core --lib tools::duffel`
Expected: all pass, the new one among them.

- [ ] **Step 5: Bring the flight document to what the code does**

In `docs/how-flight-search-works.md`:

Section 4.1, replace items 7 and 8

```
7. Keeps the seven cheapest rows. Seven is what stays readable on a phone
   once each option carries an itinerary line. One search can return
   hundreds of offers: 1,416 on a measured AMS–HKG return.
8. Groups those seven rows into picks.
```

with

```
7. Groups every comparable row into picks.
8. Keeps the seven cheapest rows for the flat list. Seven is what stays
   readable on a phone once each option carries an itinerary line. One
   search can return hundreds of offers: 1,416 on a measured AMS–HKG
   return.
```

In the diagram of section 2.3, in node `K`, replace `notes, the seven cheapest kept.<br/>group: Cheapest, Fastest,<br/>Best balance, two each at most.` with `notes.<br/>group, from every row: Cheapest,<br/>Fastest, Best balance, two each<br/>at most. The seven cheapest kept.`

In section 8, delete the whole bullet that begins `- **The picks are chosen from the seven cheapest rows.**` (seven lines, to "from that search.").

- [ ] **Step 6: Move the board's card to Done**

In `docs/BOARD.md`, delete the line that begins `- [ ] **Fastest is picked from the seven cheapest**` under Flights, and add as the first line under `## Done`:

```
- [x] 2026-12-DD — **Fastest is picked from every comparable row**: `rank` cut the list to the seven cheapest before `group` chose the picks, so on a route with hundreds of offers the quickest flight was named in `fastest` and under no heading, and could not be parked on a trip or looked up for booking links. `group` now runs first and the cut after it. Step 1 of `docs/superpowers/specs/2026-12-10-cheapest-dates-design.md`
```

with the day it is done in place of `DD`.

- [ ] **Step 7: Commit**

```bash
cargo clippy --workspace --all-targets -- -D warnings
git add crates/scout-core/src/tools/duffel.rs docs/how-flight-search-works.md docs/BOARD.md
git commit -F - <<'EOF'
fix(core): the Fastest picks are chosen from every comparable flight

rank cut its rows to the seven cheapest and then chose the picks from
them, so the quickest flight on a route with many offers was named as
the fastest and shown under no heading: it could not be kept on a trip
or looked up for booking links. The picks are now chosen first and the
list cut after.
EOF
```

---

### Task 3: The calendar client (spec step 2)

Unused by the tool until Task 7. If Task 1 found another shape than the one below, change the structs and the tests' bodies to what it found before writing anything else.

**Files:**
- Modify: `crates/scout-core/src/tools/ignav.rs` (the client, two structs, and the last `mod tests`)

- [ ] **Step 1: Write the failing tests**

At the end of the last `mod tests` in `crates/scout-core/src/tools/ignav.rs` (the one with `one_itinerary`):

```rust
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
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib tools::ignav`
Expected: does not compile — `cannot find struct CalendarDay`, `no method named cheapest_dates`.

- [ ] **Step 3: Write the client**

In `crates/scout-core/src/tools/ignav.rs`, under `pub const IGNAV_API_BASE`:

```rust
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
```

In `impl IgnavClient`, after `search`:

```rust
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
```

Beside `fn flight(raw: RawItinerary)`:

```rust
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
```

Beside `struct Response`:

```rust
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
```

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p scout-core --lib tools::ignav`
Expected: all pass. `cargo clippy --workspace --all-targets -- -D warnings` is clean: the method is `pub`, so being unused is no warning.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/tools/ignav.rs
git commit -F - <<'EOF'
feat(core): Ignav's cheapest-dates search, one request for up to 31 dates

A client for POST /fares/cheapest-dates beside the exact search's: the
route, the party and the filters of a flight query over a range of
departure dates, with a round trip asked as a stay. Each date comes back
with its lowest fare labelled as an exact search's is, or with none.
Nothing calls it yet.
EOF
```

---

### Task 4: Room for one shadow calendar, and which calendars were asked

**Files:**
- Modify: `crates/scout-core/src/tools/budget.rs` (`FlightBudget`, and `mod flight_budget_tests`)

- [ ] **Step 1: Write the failing tests**

At the end of `mod flight_budget_tests`:

```rust
    #[test]
    fn a_calendar_bought_beside_a_window_has_one_search_of_room_of_its_own() {
        // The window's days are the traveller's; the calendar read beside
        // them must not be paid for with one of theirs.
        let budget = FlightBudget::default();
        budget.grant_window(3);
        budget.grant_calendar_shadow();
        assert_eq!(budget.allowance(), BASE_FLIGHT_SEARCHES + 6 + 1);
        // Granted twice, it is still one.
        budget.grant_calendar_shadow();
        assert_eq!(budget.allowance(), BASE_FLIGHT_SEARCHES + 6 + 1);
    }

    #[test]
    fn a_calendar_is_asked_once_in_a_request() {
        let budget = FlightBudget::default();
        assert!(budget.first_calendar("AMS-LIS|2026-09-11|2026-09-17"));
        assert!(!budget.first_calendar("AMS-LIS|2026-09-11|2026-09-17"), "the same range again is not bought again");
        assert!(budget.first_calendar("AMS-OPO|2026-09-11|2026-09-17"), "another route is another calendar");
        assert_eq!(budget.spent(), 0, "asking whether it is the first spends nothing");
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib flight_budget_tests`
Expected: does not compile — `no method named grant_calendar_shadow`, `no method named first_calendar`.

- [ ] **Step 3: Write it**

In `struct FlightBudget`, after `trip`:

```rust
    /// One more search where a calendar is read beside a flexible window,
    /// in shadow: see `grant_calendar_shadow`.
    calendar: AtomicUsize,
    /// The calendars this request has asked for, by route and range.
    calendars: std::sync::Mutex<std::collections::HashSet<String>>,
```

In `impl FlightBudget`, after `grant_trip`:

```rust
    /// Room for the one calendar request bought beside a flexible window
    /// while the calendar is only being measured. One, however many
    /// windows a request asks for: it is not the traveller's search.
    pub fn grant_calendar_shadow(&self) {
        self.calendar.fetch_max(1, Ordering::Relaxed);
    }

    /// True the first time a request asks for this calendar, and false
    /// after: a model repeating a flexible search buys its days from the
    /// memo and must not buy the calendar again.
    pub fn first_calendar(&self, key: &str) -> bool {
        self.calendars.lock().unwrap().insert(key.to_string())
    }
```

And `allowance`:

```rust
    pub fn allowance(&self) -> usize {
        BASE_FLIGHT_SEARCHES
            + self.window.load(Ordering::Relaxed)
            + self.trip.load(Ordering::Relaxed)
            + self.calendar.load(Ordering::Relaxed)
    }
```

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p scout-core --lib tools::budget`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/scout-core/src/tools/budget.rs
git commit -F - <<'EOF'
feat(core): a request has room for one calendar read beside a window

One search more than the window's own, so a calendar bought to be
measured is never paid for with a day the traveller asked for, and a
note of which calendars a request has asked so a repeated search buys
none. Nothing grants or asks yet.
EOF
```

---

### Task 5: The table a shadow calendar is written to

**Files:**
- Create: `crates/scout-core/src/store/calendar_shadow.rs`
- Modify: `crates/scout-core/src/store.rs` (module lines at the top, `MIGRATIONS`, a new step, `steps()`, the pinned versions in its tests)
- Modify: `crates/scout-core/src/store/model_choices.rs` (one pinned version in a test)

- [ ] **Step 1: Write the failing tests**

Create `crates/scout-core/src/store/calendar_shadow.rs` with the tests only:

```rust
//! One row per calendar read beside a searched window.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn row() -> CalendarShadowRow {
        CalendarShadowRow {
            account_id: 7,
            asked_at: "2026-12-12 10:00:00.250".into(),
            route: "AMS-LIS 2027-01-14 ±3".into(),
            outcome: "ok".into(),
            detail: None,
            took_ms: 840,
            would_confirm: Some("2027-01-13,2027-01-14,2027-01-16".into()),
            cheapest_miss: Some(0.0),
            bookable_miss: Some(12.5),
            days: Some(r#"[{"date":"2027-01-13","estimate":118.0,"exact":121.4}]"#.into()),
        }
    }

    #[test]
    fn a_shadow_calendar_is_kept_as_it_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("shadow.duckdb")).unwrap();

        store.record_calendar_shadow(&row()).unwrap();
        let mut failed = row();
        (failed.outcome, failed.detail) = ("failed".into(), Some("ignav api error (status 424)".into()));
        (failed.would_confirm, failed.cheapest_miss, failed.bookable_miss, failed.days) = (None, None, None, None);
        store.record_calendar_shadow(&failed).unwrap();

        let kept = store.calendar_shadows().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], row(), "in the order they were written");
        assert_eq!(kept[1], failed);
    }

    #[test]
    fn a_database_from_before_the_shadow_gets_its_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shadow.duckdb");
        {
            let store = Store::open(&path).unwrap();
            // As step 32 left it.
            store.conn().execute_batch("DROP TABLE flight_calendar_shadow; DROP SEQUENCE flight_calendar_shadow_id_seq; UPDATE schema_version SET version = 32").unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), 33);
        store.record_calendar_shadow(&row()).unwrap();
        assert_eq!(store.calendar_shadows().unwrap(), vec![row()]);
    }
}
```

At the top of `crates/scout-core/src/store.rs`, after `pub use model_choices::ModelChoiceRow;`:

```rust
mod calendar_shadow;
pub use calendar_shadow::CalendarShadowRow;
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib calendar_shadow`
Expected: does not compile — `cannot find struct CalendarShadowRow`.

- [ ] **Step 3: Write the row and its two functions**

In `crates/scout-core/src/store/calendar_shadow.rs`, between the module comment and the tests:

```rust
use super::Store;
use anyhow::Result;
use duckdb::params;

/// What a calendar said of a window in which every day was also searched.
/// Written while the calendar is only being measured; nothing reads it but
/// the person deciding whether the calendar may choose the days.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarShadowRow {
    pub account_id: i64,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub asked_at: String,
    /// The search's own label: `AMS-LIS 2027-01-14 ±3`.
    pub route: String,
    /// `ok`, `failed` or `timeout`.
    pub outcome: String,
    /// The provider's error, when it failed.
    pub detail: Option<String>,
    pub took_ms: i64,
    /// The dates the calendar would have sent to an exact search, in date
    /// order, joined by commas.
    pub would_confirm: Option<String>,
    /// How much dearer the cheapest flight on those dates is than the
    /// cheapest flight of the whole window. Zero when the calendar's
    /// dates held it; nothing when no day had a flight to compare.
    pub cheapest_miss: Option<f64>,
    /// The same, among prices that can be paid.
    pub bookable_miss: Option<f64>,
    /// Every day both ways, as a JSON array: the calendar's estimate
    /// beside what the searches found.
    pub days: Option<String>,
}

impl Store {
    pub fn record_calendar_shadow(&self, row: &CalendarShadowRow) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO flight_calendar_shadow (account_id, asked_at, route, outcome, detail, took_ms,
                                                 would_confirm, cheapest_miss, bookable_miss, days)
             VALUES (?, CAST(? AS TIMESTAMP), ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row.account_id, row.asked_at, row.route, row.outcome, row.detail, row.took_ms,
                row.would_confirm, row.cheapest_miss, row.bookable_miss, row.days
            ],
        )?;
        Ok(())
    }

    /// Every row, oldest first.
    pub fn calendar_shadows(&self) -> Result<Vec<CalendarShadowRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT account_id, strftime(asked_at, '%Y-%m-%d %H:%M:%S.%g'), route, outcome, detail, took_ms,
                    would_confirm, cheapest_miss, bookable_miss, days
             FROM flight_calendar_shadow ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(CalendarShadowRow {
                account_id: r.get(0)?, asked_at: r.get(1)?, route: r.get(2)?, outcome: r.get(3)?, detail: r.get(4)?,
                took_ms: r.get(5)?, would_confirm: r.get(6)?, cheapest_miss: r.get(7)?, bookable_miss: r.get(8)?,
                days: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}
```

- [ ] **Step 4: Add the table to the finished shape and as step 33**

In `crates/scout-core/src/store.rs`, inside `MIGRATIONS`, directly before `CREATE TABLE IF NOT EXISTS model_answers (`:

```sql
CREATE SEQUENCE IF NOT EXISTS flight_calendar_shadow_id_seq;
CREATE TABLE IF NOT EXISTS flight_calendar_shadow (
    id BIGINT PRIMARY KEY DEFAULT nextval('flight_calendar_shadow_id_seq'),
    account_id BIGINT NOT NULL,
    asked_at TIMESTAMP NOT NULL,
    route TEXT NOT NULL, outcome TEXT NOT NULL, detail TEXT,
    took_ms BIGINT NOT NULL,
    would_confirm TEXT, cheapest_miss DOUBLE, bookable_miss DOUBLE,
    days TEXT
);
```

Directly before `fn steps()`, after `STEP_32_CHOICE_URL`:

```rust
/// What a calendar said of a searched window, while it is only measured.
/// A new table and nothing else; see `STEP_18_MAIL_PARTS` for why the
/// step still builds the table `MIGRATIONS` does.
const STEP_33_CALENDAR_SHADOW: &str = r#"
CREATE SEQUENCE IF NOT EXISTS flight_calendar_shadow_id_seq;
CREATE TABLE IF NOT EXISTS flight_calendar_shadow (
    id BIGINT PRIMARY KEY DEFAULT nextval('flight_calendar_shadow_id_seq'),
    account_id BIGINT NOT NULL,
    asked_at TIMESTAMP NOT NULL,
    route TEXT NOT NULL, outcome TEXT NOT NULL, detail TEXT,
    took_ms BIGINT NOT NULL,
    would_confirm TEXT, cheapest_miss DOUBLE, bookable_miss DOUBLE,
    days TEXT
);
"#;
```

In `steps()`, after `(32, Step::Sql(STEP_32_CHOICE_URL)),`:

```rust
        (33, Step::Sql(STEP_33_CALENDAR_SHADOW)),
```

- [ ] **Step 5: Move the pinned versions from 32 to 33**

```bash
sed -i '' 's/schema_version().unwrap(), 32/schema_version().unwrap(), 33/' crates/scout-core/src/store.rs crates/scout-core/src/store/model_choices.rs
sed -i '' 's/contains("migration-v32")/contains("migration-v33")/' crates/scout-core/src/store.rs
grep -c 'schema_version().unwrap(), 33' crates/scout-core/src/store.rs crates/scout-core/src/store/model_choices.rs
```

Expected from the last line: `store.rs:15` and `model_choices.rs:1`. (On Linux, `sed -i` takes no `''`.)

The one in `model_choices.rs` is in a test that sets the version back to 31 and opens the file again; it now ends at 33, which is what the `sed` made it say.

- [ ] **Step 6: Run the store's tests**

Run: `cargo test -p scout-core --lib store`
Expected: all pass, the two new ones among them. If a test that lists every table of the database fails for not knowing `flight_calendar_shadow`, add the table to that test's list: it is there to notice exactly this.

- [ ] **Step 7: Commit**

```bash
cargo clippy --workspace --all-targets -- -D warnings
git add crates/scout-core/src/store.rs crates/scout-core/src/store/calendar_shadow.rs crates/scout-core/src/store/model_choices.rs
git commit -F - <<'EOF'
feat(core): a table for what a calendar said of a searched window

flight_calendar_shadow, added by step 33: one row for each calendar read
beside a flexible search while the calendar is only measured. The days
it would have confirmed, how much dearer their best flight is than the
window's, and every day both ways. A pod's log does not outlive a
deploy, and the reading wants a week. Nothing writes it yet.
EOF
```

---

### Task 6: Which days a calendar would confirm, and how that compares with a searched window

Pure functions, no network, no store. This module is where the live path's selection will come from, so the shadow measures the very function that will later choose.

**Files:**
- Create: `crates/scout-core/src/tools/calendar.rs`
- Modify: `crates/scout-core/src/tools/mod.rs` (one line)

- [ ] **Step 1: Write the failing tests**

In `crates/scout-core/src/tools/mod.rs`, after `pub mod budget;`:

```rust
pub mod calendar;
```

Create `crates/scout-core/src/tools/calendar.rs` with the tests only:

```rust
//! What a cheapest-dates calendar is good for: which days it would send
//! to an exact search, and how that choice holds against a window in
//! which every day was searched.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::duffel::{Flight, PriceStatus, Source};
    use crate::tools::ignav::CalendarDay;

    fn date(text: &str) -> chrono::NaiveDate {
        chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    fn day(date: &str, price: Option<f64>) -> CalendarDay {
        CalendarDay {
            date: date.to_string(),
            return_date: None,
            cheapest: price,
            currency: price.map(|_| "EUR".to_string()),
            price_status: price.map(|_| PriceStatus::Unconfirmed),
        }
    }

    fn flight(price: f64, currency: &str, source: Source) -> Flight {
        Flight {
            offer_id: format!("{source:?}-{price}"),
            source,
            price_status: match source {
                Source::Duffel => PriceStatus::Bookable,
                Source::Ignav => PriceStatus::Approximate,
            },
            self_transfer: false,
            airline: "KLM".to_string(),
            price,
            currency: currency.to_string(),
            legs: Vec::new(),
            total_minutes: None,
            total_duration: None,
            checked_bags: None,
            carry_on_bags: None,
            expires_at: None,
        }
    }

    #[test]
    fn the_range_is_the_window_and_never_starts_before_today() {
        let today = date("2026-09-10");
        assert_eq!(range("2026-09-14", 3, today), Some((date("2026-09-11"), date("2026-09-17"))));
        // The window's first two days are over: they are not asked about.
        assert_eq!(range("2026-09-11", 3, today), Some((date("2026-09-10"), date("2026-09-14"))));
        // A window wholly in the past has nothing to ask.
        assert_eq!(range("2026-09-01", 3, today), None);
        assert_eq!(range("not a date", 3, today), None);
    }

    #[test]
    fn the_named_day_is_confirmed_whatever_it_costs_and_the_cheapest_others_with_it() {
        let days = [
            day("2026-09-11", Some(90.0)),
            day("2026-09-12", Some(300.0)),
            day("2026-09-13", Some(150.0)),
            day("2026-09-14", Some(400.0)), // the day asked about, and the dearest
            day("2026-09-15", Some(80.0)),
            day("2026-09-16", None),
            day("2026-09-17", Some(200.0)),
        ];
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-11", "2026-09-14", "2026-09-15"]);
        // With no fare for it at all, it is still the first to be searched:
        // the calendar is one provider's, and the other may fly that day.
        let mut unpriced = days.to_vec();
        unpriced[3] = day("2026-09-14", None);
        assert_eq!(confirm_days("2026-09-14", &unpriced), vec!["2026-09-11", "2026-09-14", "2026-09-15"]);
    }

    #[test]
    fn days_at_one_price_go_to_the_nearer_and_then_the_earlier() {
        let days = [
            day("2026-09-11", Some(100.0)),
            day("2026-09-13", Some(100.0)),
            day("2026-09-14", Some(250.0)),
            day("2026-09-15", Some(100.0)),
            day("2026-09-17", Some(100.0)),
        ];
        // The 13th and the 15th are both one day off; the 11th and 17th lose.
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-13", "2026-09-14", "2026-09-15"]);

        let days = [day("2026-09-12", Some(100.0)), day("2026-09-13", Some(100.0)), day("2026-09-14", None), day("2026-09-15", Some(100.0))];
        // One day off twice over: the earlier, then the other.
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-13", "2026-09-14", "2026-09-15"]);
    }

    #[test]
    fn a_day_priced_in_another_currency_is_not_ranked_against_the_rest() {
        let mut dollars = day("2026-09-12", Some(1.0));
        dollars.currency = Some("USD".to_string());
        let days = [dollars, day("2026-09-13", Some(150.0)), day("2026-09-14", Some(200.0)), day("2026-09-15", Some(120.0)), day("2026-09-16", Some(180.0))];
        assert_eq!(confirm_days("2026-09-14", &days), vec!["2026-09-13", "2026-09-14", "2026-09-15"]);
    }

    #[test]
    fn a_calendar_that_ranked_the_cheapest_day_out_is_said_to_have_missed_by_what_it_would_cost() {
        // Searched: the 12th is the cheapest by far. The calendar called
        // it dear, so its three days are the 13th, the 14th and the 15th.
        let calendar = [
            day("2026-09-12", Some(400.0)),
            day("2026-09-13", Some(175.0)),
            day("2026-09-14", Some(310.0)),
            day("2026-09-15", Some(200.0)),
            day("2026-09-16", None),
        ];
        let searched = vec![
            ("2026-09-12".to_string(), vec![flight(150.0, "EUR", Source::Duffel)]),
            ("2026-09-13".to_string(), vec![flight(180.0, "EUR", Source::Duffel), flight(170.0, "EUR", Source::Ignav)]),
            ("2026-09-14".to_string(), vec![flight(300.0, "EUR", Source::Duffel)]),
            ("2026-09-15".to_string(), vec![]),
            ("2026-09-16".to_string(), vec![flight(220.0, "EUR", Source::Ignav)]),
        ];

        let shadow = compare("2026-09-14", &calendar, &searched);

        assert_eq!(shadow.would_confirm, vec!["2026-09-13", "2026-09-14", "2026-09-15"]);
        // Best of the window 150; best on the calendar's days 170.
        assert_eq!(shadow.cheapest_miss, Some(20.0));
        // Among prices that can be paid: 150 against 180.
        assert_eq!(shadow.bookable_miss, Some(30.0));

        let thirteenth = &shadow.days[1];
        assert_eq!(
            (thirteenth.date.as_str(), thirteenth.estimate, thirteenth.exact, thirteenth.exact_ignav, thirteenth.exact_bookable),
            ("2026-09-13", Some(175.0), Some(170.0), Some(170.0), Some(180.0))
        );
        // No fare by the calendar where a flight was found, and the other way about.
        assert_eq!((shadow.days[4].estimate, shadow.days[4].exact), (None, Some(220.0)));
        assert_eq!((shadow.days[3].estimate, shadow.days[3].exact), (Some(200.0), None));
        assert_eq!(shadow.days.len(), 5, "every searched day, in the order it was given");
    }

    #[test]
    fn a_calendar_whose_days_hold_the_cheapest_missed_by_nothing() {
        let calendar = [day("2026-09-13", Some(100.0)), day("2026-09-14", Some(300.0)), day("2026-09-15", Some(200.0))];
        let searched = vec![
            ("2026-09-13".to_string(), vec![flight(110.0, "EUR", Source::Duffel)]),
            ("2026-09-14".to_string(), vec![flight(290.0, "EUR", Source::Duffel)]),
            ("2026-09-15".to_string(), vec![flight(110.0, "EUR", Source::Ignav)]),
        ];
        let shadow = compare("2026-09-14", &calendar, &searched);
        assert_eq!((shadow.cheapest_miss, shadow.bookable_miss), (Some(0.0), Some(0.0)));
    }

    #[test]
    fn with_no_flight_on_any_day_there_is_nothing_to_have_missed() {
        let calendar = [day("2026-09-14", Some(100.0))];
        let searched = vec![("2026-09-14".to_string(), vec![])];
        let shadow = compare("2026-09-14", &calendar, &searched);
        assert_eq!((shadow.cheapest_miss, shadow.bookable_miss), (None, None));
    }

    #[test]
    fn flights_in_another_currency_than_most_are_left_out_of_a_days_price() {
        let calendar = [day("2026-09-14", Some(100.0))];
        let searched = vec![(
            "2026-09-14".to_string(),
            vec![flight(1.0, "USD", Source::Ignav), flight(120.0, "EUR", Source::Duffel), flight(130.0, "EUR", Source::Duffel)],
        )];
        assert_eq!(compare("2026-09-14", &calendar, &searched).days[0].exact, Some(120.0));
    }
}
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib tools::calendar`
Expected: does not compile — `cannot find function range`, `confirm_days`, `compare`.

- [ ] **Step 3: Write the module**

In `crates/scout-core/src/tools/calendar.rs`, between the module comment and the tests:

```rust
use crate::tools::duffel::{dominant_currency, Flight, PriceStatus, Source};
use crate::tools::ignav::CalendarDay;
use chrono::NaiveDate;

/// How many days of a window a calendar sends to an exact search: the
/// day asked about and the two it calls cheapest. A starting value; the
/// rows of `flight_calendar_shadow` are what moves it.
pub const CONFIRM_DAYS: usize = 3;

fn read(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day.trim(), "%Y-%m-%d").ok()
}

/// The dates to ask a calendar about for a window of `flex_days` either
/// side of `named`: the window, cut so it does not start before `today`.
///
/// `today` is UTC's, since an origin is known only as a code. `None`
/// when no day of the window is left.
pub fn range(named: &str, flex_days: u8, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    let named = read(named)?;
    let flex = chrono::Duration::days(i64::from(flex_days));
    let (start, end) = ((named - flex).max(today), named + flex);
    (start <= end).then_some((start, end))
}

/// The currency most of a calendar's priced days are in; the first seen
/// where two tie, as `dominant_currency` has it for flights.
fn calendar_currency(days: &[CalendarDay]) -> Option<String> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for currency in days.iter().filter(|d| d.cheapest.is_some()).filter_map(|d| d.currency.as_deref()) {
        match counts.iter_mut().find(|(c, _)| *c == currency) {
            Some((_, n)) => *n += 1,
            None => counts.push((currency, 1)),
        }
    }
    counts.into_iter().reduce(|best, cur| if cur.1 > best.1 { cur } else { best }).map(|(c, _)| c.to_string())
}

/// The days a calendar's answer would send to an exact search, in date
/// order: `named` always, then the cheapest of the others, up to
/// [`CONFIRM_DAYS`] in all.
///
/// The named day is there whatever the calendar says of it: it is the
/// day the traveller asked about, and the calendar is one provider's.
/// The others are compared in one currency only. Days at one price go to
/// the nearer to the named day, and then to the earlier.
pub fn confirm_days(named: &str, days: &[CalendarDay]) -> Vec<String> {
    let currency = calendar_currency(days);
    let away = |day: &str| match (read(named), read(day)) {
        (Some(a), Some(b)) => (b - a).num_days().unsigned_abs(),
        _ => u64::MAX,
    };
    let mut others: Vec<(&CalendarDay, f64)> = days
        .iter()
        .filter(|d| d.date != named && d.currency == currency)
        .filter_map(|d| d.cheapest.map(|price| (d, price)))
        .collect();
    others.sort_by(|(a, pa), (b, pb)| {
        pa.total_cmp(pb).then_with(|| away(&a.date).cmp(&away(&b.date))).then_with(|| a.date.cmp(&b.date))
    });

    let mut chosen = vec![named.to_string()];
    chosen.extend(others.into_iter().take(CONFIRM_DAYS.saturating_sub(1)).map(|(d, _)| d.date.clone()));
    chosen.sort();
    chosen
}

/// One day of a window, as the calendar priced it and as the searches
/// found it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ShadowDay {
    pub date: String,
    /// The calendar's fare; nothing where it had none or did not answer
    /// for the day.
    pub estimate: Option<f64>,
    pub estimate_currency: Option<String>,
    pub estimate_status: Option<PriceStatus>,
    /// The cheapest flight either provider found, in the window's currency.
    pub exact: Option<f64>,
    /// The cheapest Ignav found: the calendar's own provider.
    pub exact_ignav: Option<f64>,
    /// The cheapest price that can be paid.
    pub exact_bookable: Option<f64>,
}

/// How a calendar's choice of days holds against a window in which every
/// day was searched.
#[derive(Debug, Clone, PartialEq)]
pub struct Shadow {
    /// Every searched day, in the order it was given.
    pub days: Vec<ShadowDay>,
    pub would_confirm: Vec<String>,
    /// The cheapest flight on the days it would confirm, less the
    /// cheapest flight of the window: zero when its days held it.
    /// Nothing when either side has no flight at all.
    pub cheapest_miss: Option<f64>,
    /// The same, among prices that can be paid.
    pub bookable_miss: Option<f64>,
}

/// Holds `calendar` against `searched`: each day of the window with the
/// flights its exact search found.
pub fn compare(named: &str, calendar: &[CalendarDay], searched: &[(String, Vec<Flight>)]) -> Shadow {
    // One currency, as `rank` compares: the one most flights are in.
    let all: Vec<Flight> = searched.iter().flat_map(|(_, flights)| flights.iter().cloned()).collect();
    let currency = dominant_currency(&all);
    let lowest = |flights: &[Flight], keep: &dyn Fn(&Flight) -> bool| {
        flights
            .iter()
            .filter(|f| Some(&f.currency) == currency.as_ref() && keep(f))
            .map(|f| f.price)
            .min_by(f64::total_cmp)
    };

    let days: Vec<ShadowDay> = searched
        .iter()
        .map(|(date, flights)| {
            let said = calendar.iter().find(|d| &d.date == date);
            ShadowDay {
                date: date.clone(),
                estimate: said.and_then(|d| d.cheapest),
                estimate_currency: said.and_then(|d| d.currency.clone()),
                estimate_status: said.and_then(|d| d.price_status),
                exact: lowest(flights, &|_| true),
                exact_ignav: lowest(flights, &|f| f.source == Source::Ignav),
                exact_bookable: lowest(flights, &|f| f.price_status.is_bookable()),
            }
        })
        .collect();

    let would_confirm = confirm_days(named, calendar);
    let miss = |price: &dyn Fn(&ShadowDay) -> Option<f64>| {
        let best = days.iter().filter_map(price).min_by(f64::total_cmp)?;
        let kept = days.iter().filter(|d| would_confirm.contains(&d.date)).filter_map(price).min_by(f64::total_cmp)?;
        // To the cent: these are differences of prices, not measurements.
        Some(((kept - best) * 100.0).round() / 100.0)
    };
    let cheapest_miss = miss(&|d| d.exact);
    let bookable_miss = miss(&|d| d.exact_bookable);
    Shadow { days, would_confirm, cheapest_miss, bookable_miss }
}
```

- [ ] **Step 4: Run the tests to see them pass**

Run: `cargo test -p scout-core --lib tools::calendar`
Expected: 8 pass.

If `dominant_currency` is reported private: it is `pub(crate)` in `duffel.rs`, which this module can see; the import line above is the fix for any other spelling.

- [ ] **Step 5: Commit**

```bash
cargo clippy --workspace --all-targets -- -D warnings
git add crates/scout-core/src/tools/calendar.rs crates/scout-core/src/tools/mod.rs
git commit -F - <<'EOF'
feat(core): which days a calendar would confirm, held against a searched window

The range to ask a calendar about, the days its answer would send to an
exact search (the day asked about, then the cheapest two), and how much
dearer the best flight on those days is than the best of a window in
which every day was searched. Pure, and the function that will choose
the days when the calendar is live is the one measured here.
EOF
```

---

### Task 7: A flexible search has the calendar read beside it (spec step 3)

`FlightSearchTool::call` answers as today. When Ignav is configured and every day of the window was searched, it hands the days to a task nobody waits for.

**Files:**
- Modify: `crates/scout-core/src/tools/duffel.rs` (`FlightSearchTool::call`, `impl FlightSearchTool`, `mod client_tests`)

- [ ] **Step 1: Write the failing tests**

In `mod client_tests` of `crates/scout-core/src/tools/duffel.rs`, after `a_window_wider_than_three_days_is_refused_before_anything_is_bought`:

```rust
    /// A date `n` days from now, UTC: the calendar is never asked about
    /// a day that is over, so these tests cannot use a fixed date.
    fn in_days(n: i64) -> String {
        (chrono::Utc::now().date_naive() + chrono::Duration::days(n)).format("%Y-%m-%d").to_string()
    }

    /// A tool with both providers at one mock server: Duffel's requests
    /// go to `/air/offer_requests`, Ignav's under `/fares/`.
    fn tool_with_both(server: &MockServer) -> (FlightSearchTool, tempfile::TempDir) {
        let (mut tool, dir) = tool(server);
        tool.ignav = Some(crate::tools::ignav::IgnavClient::new(reqwest::Client::new(), "k".to_string(), server.uri()));
        (tool, dir)
    }

    /// Duffel answers a search for `date` with one offer at `amount`.
    async fn duffel_sells(server: &MockServer, date: String, id: &str, amount: &str) {
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .and(move |req: &wiremock::Request| {
                serde_json::from_slice::<serde_json::Value>(&req.body)
                    .ok()
                    .is_some_and(|b| b["data"]["slices"][0]["departure_date"] == date.as_str())
            })
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": [{
                "id": id, "total_amount": amount, "total_currency": "EUR",
                "owner": {"name": "KLM"}, "slices": []
            }]}})))
            .mount(server)
            .await;
    }

    /// Everything else either provider is asked comes back empty.
    async fn nothing_else_flies(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/fares/one-way"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": []})))
            .mount(server)
            .await;
    }

    async fn calendars_asked(server: &MockServer) -> usize {
        server.received_requests().await.unwrap().iter().filter(|r| r.url.path() == "/fares/cheapest-dates").count()
    }

    /// The shadow rows, once the task nobody waits for has written `n`.
    async fn shadows_once_written(tool: &FlightSearchTool, n: usize) -> Vec<crate::store::CalendarShadowRow> {
        for _ in 0..200 {
            let rows = tool.store.calendar_shadows().unwrap();
            if rows.len() >= n {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("no shadow row was written");
    }

    #[tokio::test]
    async fn a_calendar_is_read_beside_a_searched_window_and_the_answer_is_as_it_was() {
        let server = MockServer::start().await;
        // Searched, the day two before is the cheapest. The calendar calls
        // it dear, so its three days are the named one and the days either
        // side of it.
        duffel_sells(&server, in_days(28), "cheapest", "150.00").await;
        duffel_sells(&server, in_days(29), "near", "180.00").await;
        duffel_sells(&server, in_days(30), "named", "300.00").await;
        nothing_else_flies(&server).await;
        let estimate = |n: i64, amount: f64| json!({"departure_date": in_days(n), "status": "priced",
            "price": {"amount": amount, "currency": "EUR", "status": "unverified"}});
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .and(body_json(json!({
                "origin": "AMS", "destination": "LIS", "market": "US",
                "departure_date_range": {"start": in_days(28), "end": in_days(32)}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": [
                estimate(28, 400.0), estimate(29, 175.0), estimate(30, 310.0), estimate(31, 200.0),
                {"departure_date": in_days(32), "status": "no_price", "price": null}
            ]})))
            .mount(&server)
            .await;

        let mut flexible = query();
        flexible.departure_date = in_days(30);
        flexible.flex_days = Some(2);

        // What a tool with no Ignav, and so no calendar, answers. Ignav's
        // exact search finds nothing here, so the flights are the same.
        let (no_calendar, _plain_dir) = tool(&server);
        let before = rig::tool::Tool::call(&no_calendar, flexible.clone()).await.unwrap();

        let (tool, _dir) = tool_with_both(&server);
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();
        assert_eq!(serde_json::to_string(&out).unwrap(), serde_json::to_string(&before).unwrap(), "to the letter");

        let rows = shadows_once_written(&tool, 1).await;
        let row = &rows[0];
        assert_eq!((row.outcome.as_str(), row.account_id, row.route.as_str()), ("ok", 7, out.route.as_str()));
        assert_eq!(row.would_confirm.as_deref(), Some(format!("{},{},{}", in_days(29), in_days(30), in_days(31)).as_str()));
        // 180 on the calendar's days against 150 on the day it ranked out.
        assert_eq!((row.cheapest_miss, row.bookable_miss), (Some(30.0), Some(30.0)));
        let days: serde_json::Value = serde_json::from_str(row.days.as_deref().unwrap()).unwrap();
        assert_eq!(days.as_array().unwrap().len(), 5);
        let first = days.as_array().unwrap().iter().find(|d| d["date"] == in_days(28).as_str()).unwrap();
        assert_eq!((first["estimate"].as_f64(), first["exact"].as_f64()), (Some(400.0), Some(150.0)));

        // Five days and one calendar: bought, and counted for /stat, as six.
        assert_eq!(calendars_asked(&server).await, 1);
        assert_eq!(tool.budget.spent(), 6);
        assert_eq!(tool.budget.allowance(), crate::tools::budget::BASE_FLIGHT_SEARCHES + 4 + 1);
        assert_eq!(searches_logged(&tool), 6);
    }

    #[tokio::test]
    async fn a_calendar_that_fails_slowly_changes_nothing_and_holds_nobody_up() {
        let server = MockServer::start().await;
        duffel_sells(&server, in_days(30), "named", "300.00").await;
        nothing_else_flies(&server).await;
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .respond_with(
                ResponseTemplate::new(424)
                    .set_body_string(r#"{"error":"unable_to_complete_request"}"#)
                    .set_delay(std::time::Duration::from_millis(1500)),
            )
            .mount(&server)
            .await;

        let mut flexible = query();
        flexible.departure_date = in_days(30);
        flexible.flex_days = Some(1);
        let (tool, _dir) = tool_with_both(&server);

        let started = std::time::Instant::now();
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();
        assert!(started.elapsed() < std::time::Duration::from_millis(1200), "the answer does not wait for the calendar");
        assert_eq!(out.cheapest.as_ref().unwrap().offer_id, "named");
        assert_eq!(out.by_date.len(), 3);
        assert!(out.notes.iter().all(|n| !n.to_lowercase().contains("calendar")), "{:?}", out.notes);

        let rows = shadows_once_written(&tool, 1).await;
        assert_eq!(rows[0].outcome, "failed");
        assert!(rows[0].detail.as_deref().unwrap().contains("424"), "{:?}", rows[0].detail);
        assert_eq!((rows[0].would_confirm.as_deref(), rows[0].cheapest_miss, rows[0].days.as_deref()), (None, None, None));
    }

    #[tokio::test]
    async fn a_calendar_is_bought_once_in_a_request_and_never_for_one_date() {
        let server = MockServer::start().await;
        nothing_else_flies(&server).await;
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": []})))
            .mount(&server)
            .await;
        let (tool, _dir) = tool_with_both(&server);

        // One date: there is no window to read a calendar beside.
        let mut one_date = query();
        one_date.departure_date = in_days(30);
        rig::tool::Tool::call(&tool, one_date.clone()).await.unwrap();

        let mut flexible = one_date;
        flexible.flex_days = Some(1);
        rig::tool::Tool::call(&tool, flexible.clone()).await.unwrap();
        shadows_once_written(&tool, 1).await;
        // The model asks the same window again: its days come from the
        // memo, and the calendar is not bought a second time.
        rig::tool::Tool::call(&tool, flexible).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(calendars_asked(&server).await, 1);
        assert_eq!(tool.store.calendar_shadows().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_window_with_a_day_it_could_not_afford_has_no_calendar_read_beside_it() {
        let server = MockServer::start().await;
        nothing_else_flies(&server).await;
        Mock::given(method("POST")).and(path("/fares/cheapest-dates")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": []}))).mount(&server).await;
        let (tool, _dir) = tool_with_both(&server);

        // Four single dates spend the base allowance; a ±1 window then has
        // room for two of its three days.
        for n in [60, 61, 62, 63] {
            let mut single = query();
            single.departure_date = in_days(n);
            rig::tool::Tool::call(&tool, single).await.unwrap();
        }
        let mut flexible = query();
        flexible.departure_date = in_days(30);
        flexible.flex_days = Some(1);
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();
        assert_eq!(out.by_date.len(), 2, "one day could not be afforded");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(calendars_asked(&server).await, 0, "a window with a day missing cannot say what the calendar missed");
        assert!(tool.store.calendar_shadows().unwrap().is_empty());
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib a_calendar_`
Expected: `a_calendar_is_read_beside…` and `a_calendar_that_fails_slowly…` FAIL with `no shadow row was written`; `a_calendar_is_bought_once…` FAILS the same way. (The fourth passes already: nothing asks a calendar yet. It is there to hold once something does.)

- [ ] **Step 3: Record a search from anywhere**

In `impl FlightSearchTool`, replace `note_search` with a method that hands on to a free function:

```rust
    /// Records one billable search: see `note_search`.
    async fn note_search(&self) {
        note_search(self.store.clone(), self.account_id).await;
    }
```

and, directly after that `impl` block:

```rust
/// Records one billable search. A failure here is logged and swallowed:
/// the search has already been paid for, and losing the answer as well
/// would make a bookkeeping problem into a user-facing one.
async fn note_search(store: crate::store::Store, account_id: i64) {
    let logged = tokio::task::spawn_blocking(move || {
        store.log_request(account_id, crate::store::Store::FLIGHT_SEARCH)
    })
    .await;
    if let Err(e) = logged.map_err(anyhow::Error::from).and_then(|r| r) {
        tracing::warn!(error = %e, "could not record a flight search for /stat");
    }
}
```

- [ ] **Step 4: Hand a searched window to the shadow**

In `FlightSearchTool::call`, keep each day's flights as they are gathered. Replace

```rust
        let mut all = Vec::new();
        let mut by_date = Vec::new();
        let mut failures = Vec::new();
        for (day, result) in searched {
            match result {
                Ok(flights) => {
                    by_date.push(DayPrice::new(&day.departure_date, &flights));
                    all.extend(flights);
                }
```

with

```rust
        let mut all = Vec::new();
        let mut by_date = Vec::new();
        let mut failures = Vec::new();
        // Each day with what its search found, for the calendar read
        // beside a window: see `shadow_calendar`.
        let mut per_day = Vec::new();
        for (day, result) in searched {
            match result {
                Ok(flights) => {
                    by_date.push(DayPrice::new(&day.departure_date, &flights));
                    per_day.push((day.departure_date.clone(), flights.clone()));
                    all.extend(flights);
                }
```

and, in the same function, replace

```rust
        if flexible {
            out.by_date = by_date;
```

with

```rust
        if flexible {
            // Only a window whose every day was searched and answered can
            // say what a calendar would have missed.
            if unaffordable.is_empty() && failures.is_empty() {
                self.shadow_calendar(&args, &out.route, per_day);
            }
            out.by_date = by_date;
```

- [ ] **Step 5: Write the shadow**

Near the top of `crates/scout-core/src/tools/duffel.rs`, under `const ROW_CAP`'s neighbours (beside `MUCH_SLOWER_MINUTES`):

```rust
/// How long a calendar read beside a window may take. Nobody waits for
/// it; this only bounds a task that would otherwise outlive its request.
const CALENDAR_SHADOW_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
```

In `impl FlightSearchTool`, after `one_day`:

```rust
    /// Buys Ignav's calendar for a window every day of which has just
    /// been searched, and writes down how its choice of days would have
    /// done. In shadow: the answer was built before this is called and
    /// nothing here can change it, and nobody waits for the task.
    ///
    /// One calendar a request, with a search of room of its own, so it
    /// is never paid for with a day the traveller asked for.
    fn shadow_calendar(&self, asked: &FlightQuery, route: &str, searched: Vec<(String, Vec<Flight>)>) {
        let Some(ignav) = self.ignav.clone() else { return };
        let today = chrono::Utc::now().date_naive();
        let Some((start, end)) =
            crate::tools::calendar::range(&asked.departure_date, asked.flex_days.unwrap_or(0), today)
        else {
            return;
        };
        if !self.budget.first_calendar(&format!("{}|{start}|{end}", asked.cache_key())) {
            return;
        }
        self.budget.grant_calendar_shadow();
        if !self.budget.claim_one() {
            return;
        }

        let (store, account_id, asked, route) = (self.store.clone(), self.account_id, asked.clone(), route.to_string());
        tokio::spawn(async move {
            let began = std::time::Instant::now();
            let answer = tokio::time::timeout(CALENDAR_SHADOW_WAIT, ignav.cheapest_dates(&asked, start, end)).await;
            let took_ms = began.elapsed().as_millis().min(i64::MAX as u128) as i64;
            // Counted whatever came of it, as a day-search is.
            note_search(store.clone(), account_id).await;

            let mut row = crate::store::CalendarShadowRow {
                account_id,
                asked_at: chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
                route: route.clone(),
                outcome: "ok".to_string(),
                detail: None,
                took_ms,
                would_confirm: None,
                cheapest_miss: None,
                bookable_miss: None,
                days: None,
            };
            match answer {
                Ok(Ok(days)) => {
                    let shadow = crate::tools::calendar::compare(&asked.departure_date, &days, &searched);
                    tracing::info!(
                        route = %route,
                        priced = days.iter().filter(|d| d.cheapest.is_some()).count(),
                        days = days.len(),
                        would_confirm = %shadow.would_confirm.join(","),
                        cheapest_miss = ?shadow.cheapest_miss,
                        bookable_miss = ?shadow.bookable_miss,
                        took_ms,
                        "a flight calendar was read beside a searched window"
                    );
                    row.would_confirm = Some(shadow.would_confirm.join(","));
                    row.cheapest_miss = shadow.cheapest_miss;
                    row.bookable_miss = shadow.bookable_miss;
                    row.days = serde_json::to_string(&shadow.days).ok();
                }
                Ok(Err(e)) => {
                    tracing::warn!(route = %route, error = %e, took_ms, "a flight calendar read beside a window failed");
                    row.outcome = "failed".to_string();
                    row.detail = Some(e.to_string().chars().take(300).collect());
                }
                Err(_) => {
                    tracing::warn!(route = %route, took_ms, "a flight calendar read beside a window did not answer in time");
                    row.outcome = "timeout".to_string();
                }
            }
            let written = tokio::task::spawn_blocking(move || store.record_calendar_shadow(&row)).await;
            if let Err(e) = written.map_err(anyhow::Error::from).and_then(|r| r) {
                tracing::warn!(error = %e, "could not write down what a flight calendar said");
            }
        });
    }
```

- [ ] **Step 6: Run the new tests, then every flight test**

Run: `cargo test -p scout-core --lib a_calendar_ && cargo test -p scout-core --lib a_window_with_a_day_it_could_not_afford`
Expected: all four pass.

Run: `cargo test -p scout-core --lib tools::`
Expected: all pass. The older window tests build their tool with `ignav: None`, so none of them asks a calendar.

If `a_calendar_is_read_beside…` fails on `to the letter`: the two outputs differ, which means the shadow changed the answer. Print both and find the field; do not loosen the assertion.

- [ ] **Step 7: Run everything**

Run: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`
Expected: no failure, no warning. Note the total of passed tests for Task 8.

- [ ] **Step 8: Commit**

```bash
git add crates/scout-core/src/tools/duffel.rs
git commit -F - <<'EOF'
feat(core): a flexible flight search has Ignav's calendar read beside it, in shadow

Where Ignav is configured and every day of a window was searched, one
cheapest-dates request for the same window is bought after the answer is
built, in a task nobody waits for. The days it would have sent to an
exact search, and how much dearer their best flight is than the
window's, go to flight_calendar_shadow and a log line. The answer is the
one a search gave yesterday, to the letter; the calendar has a search of
room of its own and is bought once a request.
EOF
```

---

### Task 8: The documents, and the reading that is owed

**Files:**
- Modify: `docs/superpowers/specs/2026-12-10-cheapest-dates-design.md`
- Modify: `docs/how-flight-search-works.md`
- Modify: `docs/BOARD.md`
- Modify: `README.md`

- [ ] **Step 1: Correct the spec where this plan departed from it**

In "Shadow first", replace

```
The numbers go to the `/debug` trace as well, so a search can be read
whole. A shadow search costs $0.051 where today's costs $0.049.
```

with

```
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
```

In the same section, replace the two bullets that begin "the three days the calendar would have confirmed" and "the same for the cheapest **bookable** day" with

```
- the three days the calendar would have confirmed, and how much
  dearer the cheapest flight on them is than the cheapest flight of
  the window: nothing, when its days held it;
- the same among **bookable** prices, which are Duffel's: the calendar
  is Ignav's alone and may never rank the day that has the best one;
```

In "What changes in the existing code", replace `No schema change, no new configuration, no new provider.` with `One new table, \`flight_calendar_shadow\` (step 33), for the shadow's rows; no new configuration, no new provider.` and add two rows to the table above it:

```
| `tools/calendar.rs` (new) | The range to ask about, the days a calendar would confirm, and the comparison with a searched window: pure, and shared by the shadow and the live path |
| `store.rs`, `store/calendar_shadow.rs` | The `flight_calendar_shadow` table, its row and step 33 |
```

- [ ] **Step 2: Say in the flight document that a calendar is read beside a window**

In `docs/how-flight-search-works.md`, at the end of section 2.4 ("Flexible dates"), add:

```
Since 2026-12 one more request follows a flexible search where Ignav is
configured and every day of the window was searched: Ignav's
cheapest-dates calendar for the same window, bought after the answer is
built and waited for by nobody. It changes nothing a traveller sees. What
it would have chosen is written to `flight_calendar_shadow`, to decide
whether a calendar may choose the days to search
(`docs/superpowers/specs/2026-12-10-cheapest-dates-design.md`).
```

In section 7.4 ("The flight-search allowance"), add after its description of the window's allowance:

```
A calendar read beside a window has one search of room of its own
(`grant_calendar_shadow`), so the allowance of a ±3 request is 4 + 6 + 1.
It is counted for `/stat` as a search, which it is on Ignav's invoice.
```

In the table of section 9 ("Where to look in the code"), add a row after the one for `tools/budget.rs`:

```
| The calendar: its range, the days it would confirm, the shadow's comparison | `tools/calendar.rs`, `tools/ignav.rs` | `range`, `confirm_days`, `compare`, `IgnavClient::cheapest_dates` |
```

- [ ] **Step 3: Move the board's card to In progress, with what is owed**

In `docs/BOARD.md`, delete the line under Cost that begins `- [ ] **A window from Ignav's cheapest-dates search**`, and add as the last line under `## In progress`:

````
- [ ] **Cheapest dates: the calendar in shadow** — spec `docs/superpowers/specs/2026-12-10-cheapest-dates-design.md`, plan `docs/superpowers/plans/2026-12-10-cheapest-dates-steps-0-3.md`. Built 2026-12-DD: the probe of Ignav's `POST /fares/cheapest-dates`, the client, and one calendar request bought beside every flexible search whose days were all searched, written to `flight_calendar_shadow` (step 33) and to the log line "a flight calendar was read beside a searched window". The answer a traveller gets is unchanged. Owed before the calendar may choose the days (the spec's steps 4 and 5, which have no plan yet): a deploy; a week of rows; then the reading. How often `cheapest_miss` and `bookable_miss` are zero, and how large they are when they are not (`select outcome, count(*), count(*) filter (where cheapest_miss = 0) held, count(*) filter (where bookable_miss = 0) bookable_held, round(avg(cheapest_miss), 2), round(max(cheapest_miss), 2), round(avg(took_ms)) from flight_calendar_shadow group by outcome`); from `days`, each day's `estimate` against `exact_ignav` and `exact`, on all the days and not only the chosen ones, and the days with no estimate where a flight was found; how often two of the three days in `would_confirm` are neighbours; the share of `failed` and `timeout`. With it, from the traces of flexible runs: what a run buys past its first pass over the window, which is what the design's saving for a run depends on. Then decide `CONFIRM_DAYS`, and write the plan for steps 4 and 5 or demote the calendar to ordering the per-day searches. Known and left: the table is not pruned; a calendar that failed is counted for `/stat` though Ignav does not bill a 424; `today` for the range is UTC's
````

with the day it is done in place of `DD`. (The card is one line in the file; the fence above is only so the query's backticks survive here.)

- [ ] **Step 4: Bring the README's test count to what the suite says**

Run: `cargo test --workspace 2>&1 | awk '/^test result/ {p += $4} END {print p}'`

In `README.md`, replace both `1,997` with that number, written with its comma.

- [ ] **Step 5: Commit**

```bash
git add docs/superpowers/specs/2026-12-10-cheapest-dates-design.md docs/how-flight-search-works.md docs/BOARD.md README.md
git commit -F - <<'EOF'
docs(flights): the calendar in shadow, where it is written and what is owed

The spec says where the shadow's numbers go now that they have a table,
the flight document that a calendar is read beside a window, and the
board what is to be read after a week before a calendar may choose the
days.
EOF
```

- [ ] **Step 6: Stop**

Deploying is the owner's word, not this plan's. Say that the work is committed, that the deploy takes the schema from 32 to 33 behind its usual backup, and that the first flexible search with Ignav configured will write the first row.

---

## For `muse exec`: the waves

Muse cannot run cargo or reach the network. Claude runs Task 1 by hand first, since the client's shape depends on it; then compiles, tests, lints and commits after each wave, and reviews the range at the end.

| wave | tasks, one `muse exec` each | files, none shared within a wave | Claude adds afterwards |
|---|---|---|---|
| 0 | — | — | Task 1, whole: the probe is run with the real key and the spec amended |
| A | 2 (ranking), 3 (client), 4 (budget), 6 (calendar module) | `tools/duffel.rs`; `tools/ignav.rs`; `tools/budget.rs`; `tools/calendar.rs` | `pub mod calendar;` in `tools/mod.rs`; the doc and board edits of Task 2 |
| B | 5 (store) | `store/calendar_shadow.rs`, `store.rs`, `store/model_choices.rs` | the two `sed` lines of Task 5, Step 5, if Muse left them |
| C | 7 (the shadow in the tool) | `tools/duffel.rs` | — |
| D | — | — | Task 8, whole |

Task 6 compiles only once Task 3's `CalendarDay` exists, so wave A is built and tested as one. Task 5 could run in wave A by its files; it is apart because `store.rs` is 13,000 lines and a task that edits it is slower to review alone.

## Self-review

- **Spec coverage, steps 0–3.** Step 0, the probe and its script with its own test: Task 1. Step 1, `rank` groups before it truncates, the regression test, the board card leaving: Task 2. Step 2, `cheapest_dates` and `CalendarDay` with `wiremock` tests for a one-way range, a round trip as `stay_days`, a priced and a `no_price` date, `verified` and anything else, a 424 and a malformed body: Task 3. Step 3, the calendar bought beside the per-day search with an allowance one unit wider, its failure changing nothing, the selection computed and written down: Tasks 4 to 7. The selection's rules (the named day always, ties to the nearer then the earlier, a second currency not ranked): Task 6. Clamping the range to today: `range`, Task 6.
- **Left for the next plan, on purpose:** `grant_calendar`, `hand_back`, the retry of a range refused for its first day, `DayPrice`'s new fields, the notes, the fallback, `flights.rs`, ±15. None is needed while the per-day search answers.
- **Names, checked across tasks:** `CalendarDay { date, return_date, cheapest, currency, price_status }` (Tasks 3, 6, 7); `cheapest_dates(&query, start, end)` (3, 7); `grant_calendar_shadow`, `first_calendar` (4, 7); `CalendarShadowRow` with ten fields, `record_calendar_shadow`, `calendar_shadows` (5, 7); `range`, `confirm_days`, `compare`, `Shadow { days, would_confirm, cheapest_miss, bookable_miss }`, `ShadowDay` (6, 7).
