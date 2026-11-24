from app import users


def names(ids):
    return [users.get_usr(user_id) for user_id in ids]
