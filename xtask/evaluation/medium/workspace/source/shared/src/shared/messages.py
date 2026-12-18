import json


def encode(data: object) -> str:
    return json.dumps(data)


def _archive(data: object) -> None:
    print(data)
