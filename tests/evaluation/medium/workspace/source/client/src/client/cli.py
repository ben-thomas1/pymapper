import yaml
from shared.messages import encode


def main() -> None:
    print(encode(yaml.safe_load("id: 5")))
