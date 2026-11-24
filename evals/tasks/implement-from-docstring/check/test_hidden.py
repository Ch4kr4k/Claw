import unittest

from slug import slugify


class Hidden(unittest.TestCase):
    def test_basic(self):
        self.assertEqual(slugify("Hello, World!"), "hello-world")

    def test_accents(self):
        self.assertEqual(slugify("Crème Brûlée"), "creme-brulee")

    def test_separators(self):
        self.assertEqual(slugify("  a__b -- c  "), "a-b-c")

    def test_cut_at_hyphen(self):
        self.assertEqual(slugify("alpha beta gamma", max_length=12), "alpha-beta")

    def test_long_word(self):
        self.assertEqual(slugify("abcdefghij", max_length=4), "abcd")

    def test_empty(self):
        self.assertEqual(slugify("!!!"), "untitled")
