def quantities(orders: list[dict[str, list[int]]]) -> int:
    total = 0
    for order in orders:
        if order:
            for amounts in order.values():
                if amounts:
                    for quantity in amounts:
                        if quantity > 0:
                            total += quantity
    return total


def net(orders: list[dict[str, list[int]]]) -> int:
    return sum(sum(amounts) for order in orders for amounts in order.values())


if __name__ == "__main__":
    data = [{"fruit": [1, -2, 3]}]
    print(quantities(data), net(data))
