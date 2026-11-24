USERS = {1: "ada", 2: "grace"}


def get_user(user_id):
    """The name of the user with `user_id`, or None."""
    return USERS.get(user_id)
