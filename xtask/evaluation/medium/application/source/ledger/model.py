from dataclasses import dataclass

from ledger.store import load


@dataclass
class Entry:
    label: str
    cents: int

    def as_text(self) -> str:
        return f"{self.label} {self.cents / 100:.2f}"

    def reset(self) -> None:
        self.cents = 0
