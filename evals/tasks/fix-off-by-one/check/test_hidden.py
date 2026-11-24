import unittest

from stats import moving_average


class Hidden(unittest.TestCase):
    def test_pairs(self):
        self.assertEqual(moving_average([1, 2, 3, 4], 2), [1.5, 2.5, 3.5])

    def test_whole_list_is_one_window(self):
        self.assertEqual(moving_average([2, 4, 6], 3), [4.0])

    def test_window_longer_than_list(self):
        self.assertEqual(moving_average([1, 2], 3), [])

    def test_bad_window(self):
        with self.assertRaises(ValueError):
            moving_average([1], 0)
