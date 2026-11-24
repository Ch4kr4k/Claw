import unittest

from app.greet import greeting
from app.users import get_user


class UsersTest(unittest.TestCase):
    def test_lookup(self):
        self.assertEqual(get_user(1), "ada")

    def test_greeting(self):
        self.assertEqual(greeting(3), "hello, stranger")
