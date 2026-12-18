from collections.abc import Callable


def scale(factor: int) -> Callable[[int], int]:
    def apply(value: int) -> int:
        return value * factor

    def inverse(value: int) -> int:
        return value // factor

    return apply


if __name__ == "__main__":
    double = scale(2)
    print(double(4))
