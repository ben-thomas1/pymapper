from typing import Protocol


class Reader(Protocol):
    def read_row(self) -> str: ...


class Memory:
    def read_row(self) -> str:
        return "row"


def display(reader: Reader) -> None:
    print(reader.read_row())


if __name__ == "__main__":
    display(Memory())
