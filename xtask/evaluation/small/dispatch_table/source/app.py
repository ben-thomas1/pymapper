from collections.abc import Callable


def compress(text: str) -> str:
    return " ".join(text.split())


def lowercase(text: str) -> str:
    return text.lower()


def uppercase(text: str) -> str:
    return text.upper()


operations: dict[str, Callable[[str], str]] = {"compact": compress, "lower": lowercase}


if __name__ == "__main__":
    for name in ("compact", "lower"):
        print(operations[name](" A  B "))
