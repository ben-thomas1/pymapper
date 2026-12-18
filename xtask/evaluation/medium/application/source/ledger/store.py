import json
from pathlib import Path

from ledger.model import Entry


def load() -> list[Entry]:
    data = json.loads(Path("ledger.json").read_text())
    return [Entry(row["label"], row["cents"]) for row in data]


def save_xml(entries: list[Entry]) -> None:
    raise NotImplementedError
