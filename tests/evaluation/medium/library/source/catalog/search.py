from .index import build_index


def search(words: list[str], query: str) -> bool:
    return query in build_index(words)


def _retired_search(words: list[str], query: str) -> bool:
    return query in words
