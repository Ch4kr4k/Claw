from datetime import date


def days_in_period(start: date, end: date) -> int:
    """Days from `start` to `end`, both included (a one-day period is 1)."""
    return (end - start).days + 1


def prorate(amount_cents: int, used_from: date, used_to: date, period_from: date, period_to: date) -> int:
    """The share of `amount_cents` for the days used (both ends included) out
    of the billing period (both ends included), in whole cents, rounding
    half a cent up."""
    used = days_in_period(used_from, used_to)
    total = days_in_period(period_from, period_to)
    return (2 * amount_cents * used + total) // (2 * total)
