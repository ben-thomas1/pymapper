import asyncio


async def fetch(queue: asyncio.Queue[int]) -> int:
    return await queue.get()


async def drain(queue: asyncio.Queue[int]) -> list[int]:
    return [await queue.get() for _ in range(queue.qsize())]


async def main() -> None:
    queue: asyncio.Queue[int] = asyncio.Queue()
    queue.put_nowait(7)
    print(await fetch(queue))


if __name__ == "__main__":
    asyncio.run(main())
