from ledger.model import Entry


def statement(entries: list[Entry]) -> str:
    rows = [entry.as_text() for entry in entries]
    rows.append(f"total {sum(entry.cents for entry in entries) / 100:.2f}")
    return "\n".join(rows)
