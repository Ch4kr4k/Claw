import unittest
from datetime import date

from billing import days_in_period, prorate


class BillingTest(unittest.TestCase):
    def test_one_day(self):
        self.assertEqual(days_in_period(date(2026, 3, 1), date(2026, 3, 1)), 1)

    def test_full_month(self):
        self.assertEqual(prorate(3100, date(2026, 3, 1), date(2026, 3, 31), date(2026, 3, 1), date(2026, 3, 31)), 3100)

    def test_half_cent_rounds_up(self):
        # 1 of 4 days of 250 cents = 62.5 -> 63
        self.assertEqual(prorate(250, date(2026, 1, 1), date(2026, 1, 1), date(2026, 1, 1), date(2026, 1, 4)), 63)
