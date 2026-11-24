import unittest

from app import users
from app.report import names


class Hidden(unittest.TestCase):
    def test_new_name(self):
        self.assertEqual(users.get_user(2), "grace")

    def test_no_alias(self):
        self.assertFalse(hasattr(users, "get_usr"))

    def test_callers(self):
        self.assertEqual(names([1, 2]), ["ada", "grace"])
