import unittest

from inventory.parser import split_row
from inventory.stock import total


class Stock(unittest.TestCase):
    def test_row(self):
        self.assertEqual(split_row("A1, bolt, 4")["qty"], 4)

    def test_total(self):
        self.assertEqual(total("A1,bolt,4\nB2,nut,6\n"), 10)
