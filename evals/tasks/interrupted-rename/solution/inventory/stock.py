from inventory.parser import parse_record


def load(text):
    return [parse_record(row) for row in text.splitlines() if row.strip()]


def total(text):
    return sum(item["qty"] for item in load(text))
