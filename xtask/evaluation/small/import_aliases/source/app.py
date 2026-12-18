from statistics import mean as average, median as midpoint
import json as codec


def summarise(values: list[int]) -> str:
    return codec.dumps({"average": average(values)})


if __name__ == "__main__":
    print(summarise([3, 5, 8]))
