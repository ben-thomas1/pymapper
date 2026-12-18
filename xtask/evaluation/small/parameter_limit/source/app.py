class Receipt:
    def subtotal(self, base: int, tip: int, tax: int, fee: int, credit: int, discount: int, rebate: int) -> int:
        return base + tip + tax + fee - credit - discount - rebate

    def total(self, base: int, tip: int, tax: int, fee: int, credit: int, discount: int, rebate: int, *, postage: int) -> int:
        return self.subtotal(base, tip, tax, fee, credit, discount, rebate) + postage


if __name__ == "__main__":
    receipt = Receipt()
    print(receipt.total(50, 5, 4, 1, 0, 0, 0, postage=2))
