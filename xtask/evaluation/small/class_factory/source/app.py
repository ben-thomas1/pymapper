class JsonWriter:
    def write(self, value: int) -> str:
        return str(value)


class CsvWriter:
    def write(self, value: int) -> str:
        return f"{value},"


class XmlWriter:
    def write(self, value: int) -> str:
        return f"<n>{value}</n>"


def choose(csv: bool) -> type[CsvWriter] | type[JsonWriter]:
    return CsvWriter if csv else JsonWriter


if __name__ == "__main__":
    for flag in (True, False):
        writer = choose(flag)
        print(writer().write(42))
