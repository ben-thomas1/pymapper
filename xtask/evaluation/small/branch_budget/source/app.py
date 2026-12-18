def shipping_days(zone: str) -> int:
    if zone == "local":
        return 1
    if zone == "metro":
        return 2
    if zone == "rural":
        return 3
    if zone == "islands":
        return 6
    if zone == "border":
        return 4
    if zone == "alpine":
        return 7
    if zone == "overseas":
        return 12
    if zone == "express":
        return 1
    if zone == "freight":
        return 8
    if zone == "pickup":
        return 0
    raise ValueError(zone)


def collection_day(zone: str) -> int:
    return max(1, shipping_days(zone))


if __name__ == "__main__":
    print(collection_day("metro"))
