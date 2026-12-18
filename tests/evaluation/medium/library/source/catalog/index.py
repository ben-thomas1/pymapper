from .normalise import slug


def build_index(words: list[str]) -> set[str]:
    return {slug(word) for word in words}


def _slow_index(words: list[str]) -> list[str]:
    return sorted(words)
