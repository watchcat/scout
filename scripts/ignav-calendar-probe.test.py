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
