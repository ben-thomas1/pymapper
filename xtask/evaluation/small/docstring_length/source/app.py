def decode(raw: str) -> tuple[str, int]:
    """Decode a record.

    Input is a key and a count
    separated by a comma.
    """
    key, count = raw.split(",")
    return key.strip(), int(count)


def aggregate(lines: list[str]) -> dict[str, int]:
    totals: dict[str, int] = {}
    for line in lines:
        key, count = decode(line)
        if key:
            totals[key] = totals.get(key, 0) + count
    return totals


if __name__ == "__main__":
    print(aggregate(["a,2", "a,3"]))
