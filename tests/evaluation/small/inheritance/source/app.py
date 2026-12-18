class Writer:
    def render(self) -> str:
        return "base"

    def discard(self) -> None:
        pass


class Console(Writer):
    def render(self) -> str:
        return super().render().upper()


class OldPrinter:
    pass


if __name__ == "__main__":
    printer = Console()
    print(printer.render())
