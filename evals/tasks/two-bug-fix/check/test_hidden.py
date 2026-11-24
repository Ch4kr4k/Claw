import unittest
from datetime import date

from billing import days_in_period, prorate


class Hidden(unittest.TestCase):
    def test_days(self):
        self.assertEqual(days_in_period(date(2026, 2, 1), date(2026, 2, 28)), 28)
        self.assertEqual(days_in_period(date(2024, 2, 1), date(2024, 2, 29)), 29)

    def test_rounding_half_up_everywhere(self):
        # 1/4 of 2 cents = 0.5 -> 1; 3/4 of 10 = 7.5 -> 8; 1/4 of 10 = 2.5 -> 3
        self.assertEqual(prorate(2, date(2026, 1, 1), date(2026, 1, 1), date(2026, 1, 1), date(2026, 1, 4)), 1)
        self.assertEqual(prorate(10, date(2026, 1, 1), date(2026, 1, 3), date(2026, 1, 1), date(2026, 1, 4)), 8)
        self.assertEqual(prorate(10, date(2026, 1, 2), date(2026, 1, 2), date(2026, 1, 1), date(2026, 1, 4)), 3)

    def test_exact_and_large(self):
        self.assertEqual(prorate(999_999, date(2026, 3, 1), date(2026, 3, 10), date(2026, 3, 1), date(2026, 3, 31)), 322580)
        self.assertEqual(prorate(0, date(2026, 3, 1), date(2026, 3, 10), date(2026, 3, 1), date(2026, 3, 31)), 0)
