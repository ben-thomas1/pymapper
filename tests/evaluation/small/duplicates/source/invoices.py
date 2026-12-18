def domestic(items: list[int], rate: float) -> list[int]:
    prices: list[int] = []
    for value in items:
        if value <= 0:
            continue
        charge = round(value * rate)
        if charge > 1000:
            charge = 1000
        prices.append(value + charge)
    prices.sort()
    return prices


def overseas(items: list[int], rate: float) -> list[int]:
    prices: list[int] = []
    for value in items:
        if value <= 0:
            continue
        charge = round(value * rate)
        if charge > 1000:
            charge = 1000
        prices.append(value + charge)
    prices.sort()
    return prices
