from collections.abc import Callable

handlers: dict[str, Callable[[], str]] = {}


def register(fn: Callable[[], str]) -> Callable[[], str]:
    handlers[fn.__name__] = fn
    return fn


@register
def status() -> str:
    return "OK"


def retired() -> str:
    return "gone"


if __name__ == "__main__":
    print(handlers["status"]())
