from .search import search


def contains(words: list[str], query: str) -> str:
    return "yes" if search(words, query) else "no"
