import json
import os
import subprocess
import sys
import tempfile
import unittest

from imgtool.config import ConfigError, parse_config
from imgtool.render import render_plan


class Hidden(unittest.TestCase):
    def test_default_is_no_blur(self):
        self.assertEqual(parse_config("")["blur"], 0)
        self.assertEqual(render_plan(parse_config(""))["filters"], [])

    def test_blur_filter(self):
        plan = render_plan(parse_config("blur = 5"))
        self.assertEqual(plan["filters"], [{"name": "blur", "radius": 5}])

    def test_blur_after_other_filters(self):
        plan = render_plan(parse_config("grayscale = yes\nblur = 50"))
        self.assertEqual(plan["filters"], [{"name": "grayscale"}, {"name": "blur", "radius": 50}])

    def test_zero_means_no_filter(self):
        self.assertEqual(render_plan(parse_config("blur = 0"))["filters"], [])

    def test_bad_values_rejected(self):
        for raw in ("51", "-1", "2.5", "soft", ""):
            with self.subTest(raw=raw), self.assertRaises(ConfigError):
                parse_config(f"blur = {raw}")

    def test_cli(self):
        fd, path = tempfile.mkstemp(suffix=".conf")
        with os.fdopen(fd, "w") as handle:
            handle.write("blur = 3\n")
        try:
            out = subprocess.run([sys.executable, "-m", "imgtool.main", path], capture_output=True, text=True, check=True)
            self.assertEqual(json.loads(out.stdout)["filters"], [{"name": "blur", "radius": 3}])
            with open(path, "w") as handle:
                handle.write("blur = 99\n")
            bad = subprocess.run([sys.executable, "-m", "imgtool.main", path], capture_output=True, text=True)
            self.assertEqual(bad.returncode, 1)
            self.assertIn("blur", bad.stderr)
        finally:
            os.remove(path)

    def test_documented(self):
        with open("sample.conf") as handle:
            self.assertIn("blur", handle.read())
        parse_config(open("sample.conf").read())
