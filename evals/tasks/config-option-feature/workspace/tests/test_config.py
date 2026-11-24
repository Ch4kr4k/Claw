import unittest

from imgtool.config import ConfigError, parse_config
from imgtool.render import render_plan


class ConfigTest(unittest.TestCase):
    def test_defaults(self):
        self.assertEqual(parse_config("")["width"], 800)

    def test_grayscale_filter(self):
        plan = render_plan(parse_config("grayscale = yes"))
        self.assertEqual(plan["filters"], [{"name": "grayscale"}])

    def test_bad_width(self):
        with self.assertRaises(ConfigError):
            parse_config("width = 0")
