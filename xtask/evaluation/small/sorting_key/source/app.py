from dataclasses import dataclass


@dataclass
class Task:
    priority: int
    title: str


def by_priority(task: Task) -> int:
    return task.priority


def by_title(task: Task) -> str:
    return task.title.casefold()


if __name__ == "__main__":
    tasks = [Task(2, "send"), Task(1, "write")]
    print(sorted(tasks, key=by_priority))
