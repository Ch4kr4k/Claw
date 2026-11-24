from app import users


def names(ids):
    return [users.get_user(user_id) for user_id in ids]
