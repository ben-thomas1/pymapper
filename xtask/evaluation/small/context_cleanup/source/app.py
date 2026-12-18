class Batch:
    def __enter__(self) -> "Batch":
        return self

    def __exit__(self, *exc: object) -> None:
        self.flush()

    def flush(self) -> None:
        print("flushed")

    def discard(self) -> None:
        print("discarded")


if __name__ == "__main__":
    with Batch():
        print("processed")
