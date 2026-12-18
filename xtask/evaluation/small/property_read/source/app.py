class Parcel:
    def __init__(self, grams: int) -> None:
        self.grams = grams

    @property
    def kilograms(self) -> float:
        return self.grams / 1000

    def as_pounds(self) -> float:
        return self.grams / 453.592


if __name__ == "__main__":
    parcel = Parcel(1250)
    print(parcel.kilograms)
