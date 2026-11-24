import os
import subprocess
import sys
import tempfile
import unittest


def run(*args):
    out = subprocess.run([sys.executable, "count.py", *args], capture_output=True, text=True, check=True)
    return out.stdout.strip()


class Hidden(unittest.TestCase):
    def setUp(self):
        fd, self.path = tempfile.mkstemp(suffix=".txt")
        with os.fdopen(fd, "w") as handle:
            handle.write("one two three\nfour five\n\nsix\n")

    def tearDown(self):
        os.remove(self.path)

    def test_words_by_default(self):
        self.assertEqual(run(self.path), "6")

    def test_lines_flag(self):
        self.assertEqual(run("--lines", self.path), "4")

    def test_flag_after_file(self):
        self.assertEqual(run(self.path, "--lines"), "4")
