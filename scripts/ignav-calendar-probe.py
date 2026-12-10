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
