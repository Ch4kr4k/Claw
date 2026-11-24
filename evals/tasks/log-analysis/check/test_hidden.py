import json
import unittest


class Hidden(unittest.TestCase):
    def test_answer(self):
        with open("ANSWER.json") as handle:
            answer = json.load(handle)
        top = [(entry["ip"], int(entry["count"])) for entry in answer["top"]]
        self.assertEqual(top, [("10.0.2.30", 20), ("10.0.2.3", 17), ("10.0.3.7", 13)])
