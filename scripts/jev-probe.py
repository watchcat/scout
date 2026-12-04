#!/usr/bin/env python3
"""Ask Jev one routing question three times and print what came back.

The key is read from the environment (JEV_API_KEY, or JDEV_API_KEY):
.env cannot be sourced, so pass it on the line —

    JEV_API_KEY=$(sed -n 's/^JEV_API_KEY=//p' .env) python3 scripts/jev-probe.py

Sends one made-up message and nothing of anyone's. Counts and timings only.
"""
import json
import os
import sys
import time
import urllib.error
import urllib.request

KEY = os.environ.get("JEV_API_KEY") or os.environ.get("JDEV_API_KEY")
BASE = (os.environ.get("JEV_BASE_URL") or "https://api.typesafe.ai").rstrip("/")
MODEL = os.environ.get("JEV_MODEL") or "jev-latest"

QUESTION = {
    "model": MODEL,
    "state": {
        "asked_of": "main",
        "message": "Find me the cheapest return flight from Amsterdam to Lisbon in March, "
                   "flexible by two days, and compare it with taking the train.",
        "earlier": [],
    },
    "questions": {
        "tier": {
            "type": "choice",
            "instructions": "Scout is a shopping and travel assistant that answers with tools. "
                            "Which kind of model should answer this message?",
            "criteria": {
                "cheap": "A short or simple request: one lookup, a greeting, a follow-up that needs little reasoning.",
                "standard": "A request that needs several tool calls, a comparison or a plan.",
            },
        }
    },
}


def call(method, path, body=None):
    request = urllib.request.Request(
        BASE + path,
        data=json.dumps(body).encode() if body else None,
        method=method,
        headers={"Authorization": "Bearer " + KEY, "Content-Type": "application/json", "User-Agent": "scout-probe"},
    )
    started = time.time()
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.status, response.read().decode(), time.time() - started
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()[:500], time.time() - started


def main():
    if not KEY:
        sys.exit("set JEV_API_KEY (see the top of this file)")
    status, body, took = call("GET", "/v1/models")
    print(f"models: {status} {took:.2f}s {body[:300]}")
    for _ in range(3):
        status, body, took = call("POST", "/v1/systemone", QUESTION)
        print(f"choice: {status} {took:.2f}s {body[:500]}")


if __name__ == "__main__":
    main()
