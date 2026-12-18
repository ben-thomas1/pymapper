def cents(amount: int) -> int:
    return amount * 100


def xml_field(amount: int) -> str:
    return f"<amount>{cents(amount)}</amount>"


def old_export(records: list[int]) -> list[str]:
    return [xml_field(amount) for amount in records]


def total(records: list[int]) -> int:
    return cents(sum(records))


if __name__ == "__main__":
    print(total([1, 2, 3]))
