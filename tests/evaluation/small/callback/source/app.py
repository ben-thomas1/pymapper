def helper(x: int) -> int:
    return x + 1


def increment(x: int) -> int:
    return helper(x)


def obsolete() -> int:
    return increment(1)


if __name__ == "__main__":
    print(list(map(increment, [1, 2])))
