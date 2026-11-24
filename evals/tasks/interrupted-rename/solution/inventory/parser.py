"""Parses inventory rows: "sku,name,qty"."""


def parse_record(row):
    sku, name, qty = (part.strip() for part in row.split(","))
    return {"sku": sku, "name": name, "qty": int(qty)}
