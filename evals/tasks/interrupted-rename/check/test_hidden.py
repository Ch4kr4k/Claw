import unittest

from inventory import parser
from inventory.stock import total


class Hidden(unittest.TestCase):
    def test_new_name(self):
        self.assertEqual(parser.parse_record("C3, washer, 7")["qty"], 7)

    def test_no_old_names(self):
        for old in ("split_row", "parse_line"):
            self.assertFalse(hasattr(parser, old), f"{old} is still defined")

    def test_callers(self):
        self.assertEqual(total("A1,bolt,4\nB2,nut,6\n"), 10)
