import unittest

from inventory.parser import parse_record
from inventory.stock import total


class Stock(unittest.TestCase):
    def test_row(self):
        self.assertEqual(parse_record("A1, bolt, 4")["qty"], 4)

    def test_total(self):
        self.assertEqual(total("A1,bolt,4\nB2,nut,6\n"), 10)
