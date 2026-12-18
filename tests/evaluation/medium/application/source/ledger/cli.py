from ledger import exports
from ledger.store import load


def main() -> None:
    entries = load()
    print(exports.statement(entries))
