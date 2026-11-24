from inventory.parser import split_row


def load(text):
    return [split_row(row) for row in text.splitlines() if row.strip()]


def total(text):
    return sum(item["qty"] for item in load(text))
