def moving_average(values, window):
    """Averages of every run of `window` consecutive values, in order.

    moving_average([1, 2, 3, 4], 2) == [1.5, 2.5, 3.5]
    """
    if window <= 0:
        raise ValueError("window must be positive")
    result = []
    for start in range(len(values) - window + 1):
        chunk = values[start:start + window]
        result.append(sum(chunk) / window)
    return result
