"""Record ``TaskQueue`` against a real RabbitMQ and Redis for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/tasks_broker.json``. Needs the
disposable brokers of ``scripts/with_rabbitmq.sh`` and
``scripts/with_redis.sh``; every RabbitMQ scenario runs in a vhost of its
own, every Redis one in a database it flushes first. The Redis clock is
frozen, so stream ids and ``TTL`` are fixed; task ids come from a counter.

- ``topology``: what ``TaskQueue.rabbitmq(...).connect()`` declares.
- ``publish``: each ``enqueue`` / ``enqueue_by_name`` and the message it left
  in the ``taskiq`` queue.
- ``worker``: a TaskIQ worker draining those calls with retries and a
  dead-letter sink: the results in Redis, the sink calls, and what is left in
  the queue.
- ``retry_message``: the message ``SimpleRetryMiddleware`` sends again.
- ``stream``: the same calls over Redis Streams, the stream after publishing
  and after a worker drained it.
- ``lock``: ``RedisSchedulerLock`` acquire, renew, takeover and release.
- ``cancellation``: ``run_cancellable`` over scripted predicates.
"""

import asyncio
import itertools
import os
import re
from collections.abc import Callable
from typing import Any

import redis
import redis.asyncio as aioredis
from taskiq.receiver import Receiver

from python_queue_rabbitmq_fixtures import broker_state, create_vhost, drop_vhost, normalize, take
from tempest_fastapi_sdk.tasks import (
    DeadLetter,
    RedisSchedulerLock,
    RetryPolicy,
    StageInterruptedError,
    TaskQueue,
    run_cancellable,
)

RESULT_DB: int = 12
"""Redis database of the RabbitMQ worker results."""

STREAM_DB: int = 13
"""Redis database of the Redis Streams scenario."""

LOCK_DB: int = 14
"""Redis database of the scheduler lease."""

SECONDS_RE: re.Pattern[str] = re.compile(r'"execution_time": [-0-9.e+]+')
"""The measured execution time inside a stored result."""

SCOPE_RE: re.Pattern[str] = re.compile(r"cancel scope [0-9a-f]+")
"""The id of the ``anyio`` cancel scope a timeout names."""

TOKEN_RE: re.Pattern[str] = re.compile(r"[0-9a-f]{32}")
"""A lock token: ``uuid1().hex`` in Python, ``uuid4`` simple in Rust."""

CALLS: list[tuple[str, list[Any], dict[str, Any], bool]] = [
    ("math:add", [], {"a": 2, "b": 3}, False),
    ("echo", ["x", 1.5], {"k": "café"}, False),
    ("fail:value", [7], {}, False),
    ("fail:noretry", [], {}, False),
    ("slow:timeout", [], {}, False),
    ("ghost:task", [1], {}, True),
    ("math:add", [], {"a": 10, "b": -4}, True),
]
"""``(task, args, kwargs, by_name)`` enqueued by every broker scenario."""

DELIVERIES: int = 8
"""Messages a worker handles for ``CALLS``: two extra for retries, minus ``ghost:task`` which the undeliverable guard handles."""


def redis_url(db: int) -> str:
    """The URL of database ``db`` on the disposable Redis.

    Args:
        db (int): The database.

    Returns:
        str: Its URL.

    Raises:
        RuntimeError: When ``TEMPEST_TEST_REDIS_URL`` is not set.
    """
    base: str | None = os.environ.get("TEMPEST_TEST_REDIS_URL")
    if not base:
        raise RuntimeError("TEMPEST_TEST_REDIS_URL is not set: run through scripts/with_redis.sh")
    return f"{base}/{db}"


def flush(db: int) -> None:
    """Empty database ``db``.

    Args:
        db (int): The database.
    """
    redis.Redis.from_url(redis_url(db)).flushdb()


def redis_dump(db: int) -> list[dict[str, Any]]:
    """Every key of ``db`` with type, ``TTL`` and value, markers applied.

    Args:
        db (int): The database.

    Returns:
        list[dict[str, Any]]: Sorted by key; a stream lists its entries and
        its groups.
    """
    client: redis.Redis = redis.Redis.from_url(redis_url(db))
    if client.time() != (1767225600, 0):
        raise RuntimeError("the Redis clock runs: run through scripts/with_redis.sh")
    dumped: list[dict[str, Any]] = []
    for key in sorted(client.keys("*")):
        kind: str = client.type(key).decode()
        entry: dict[str, Any] = {"key": key.decode(), "type": kind, "ttl": client.ttl(key)}
        if kind == "string":
            text: str = SECONDS_RE.sub('"execution_time": "<seconds>"', client.get(key).decode())
            entry["value"] = SCOPE_RE.sub("cancel scope <scope>", text)
        elif kind == "stream":
            entry["entries"] = [
                {"id": entry_id.decode(), "fields": {name.decode(): value.decode() for name, value in fields.items()}}
                for entry_id, fields in client.xrange(key)
            ]
            entry["groups"] = [
                {
                    "name": group["name"].decode(),
                    "pending": group["pending"],
                    "last-delivered-id": group["last-delivered-id"].decode(),
                }
                for group in client.xinfo_groups(key)
            ]
        dumped.append(entry)
    return dumped


def counter() -> Callable[[], str]:
    """Task ids ``000…001``, ``000…002``, … instead of random ones.

    Returns:
        Callable[[], str]: The id generator.
    """
    numbers: itertools.count[int] = itertools.count(1)
    return lambda: f"{next(numbers):032x}"


def register(queue: TaskQueue) -> None:
    """Register the tasks every scenario calls.

    Args:
        queue (TaskQueue): The queue to register on.
    """

    @queue.task(name="math:add")
    async def add(a: int, b: int) -> int:
        """Add two numbers."""
        return a + b

    @queue.task(name="echo")
    async def echo(*args: Any, **kwargs: Any) -> dict[str, Any]:
        """Return the call."""
        return {"args": list(args), "kwargs": kwargs}

    @queue.task(name="fail:value", retry=RetryPolicy(max_retries=3))
    async def fail_value(*args: Any, **kwargs: Any) -> None:
        """Fail every attempt."""
        raise ValueError("boom")

    @queue.task(name="fail:noretry")
    async def fail_noretry() -> None:
        """Fail once, without retries."""
        raise RuntimeError("nope")

    @queue.task(name="slow:timeout", timeout=0.2)
    async def slow() -> None:
        """Outlive the timeout."""
        await asyncio.sleep(5)


async def enqueue_all(queue: TaskQueue) -> None:
    """Send every call of ``CALLS``.

    Args:
        queue (TaskQueue): The connected queue.
    """
    for name, args, kwargs, by_name in CALLS:
        if by_name:
            await queue.enqueue_by_name(name, *args, **kwargs)
        else:
            await queue.broker.find_task(name).kiq(*args, **kwargs)


def letter(dead: DeadLetter) -> dict[str, Any]:
    """Describe a dead letter as JSON.

    Args:
        dead (DeadLetter): What the sink received.

    Returns:
        dict[str, Any]: Its fields, the exception as type and arguments.
    """
    return {
        "task_name": dead.task_name,
        "task_id": dead.task_id,
        "exception": [type(dead.exception).__name__, [str(arg) for arg in dead.exception.args]],
        "retries": dead.retries,
        "args": dead.args,
        "kwargs": dead.kwargs,
    }


async def drain(queue: TaskQueue, count: int) -> None:
    """Run a TaskIQ worker over the queue until ``count`` messages were handled.

    Args:
        queue (TaskQueue): The connected queue, started as a worker.
        count (int): Messages to handle, one at a time.
    """
    receiver: Receiver = Receiver(queue.broker, max_async_tasks=1, run_startup=False)
    handled: int = 0
    async for message in queue.broker.listen():
        await receiver.callback(message)
        handled += 1
        if handled == count:
            return


def worker_queue(url: str, letters: list[dict[str, Any]]) -> TaskQueue:
    """Build the worker side of a RabbitMQ scenario.

    Args:
        url (str): The vhost's AMQP URL.
        letters (list[dict[str, Any]]): Collects the dead letters.

    Returns:
        TaskQueue: A queue with results in Redis, retries and a sink.
    """
    queue: TaskQueue = TaskQueue.rabbitmq(url, task_id_generator=counter())
    queue._attach_redis_results(redis_url(RESULT_DB))
    queue.broker.is_worker_process = True
    register(queue)
    queue.enable_retries()

    async def sink(dead: DeadLetter) -> None:
        """Keep the dead letter."""
        letters.append(letter(dead))

    queue.dead_letter(sink)
    return queue


def record_amqp() -> dict[str, Any]:
    """Record topology, publishing and a worker over RabbitMQ.

    Returns:
        dict[str, Any]: The ``topology``, ``publish``, ``worker`` and
        ``retry_message`` scenarios.
    """
    recorded: dict[str, Any] = {}
    vhost: str = "tasks"
    url: str = create_vhost(vhost)
    try:

        async def publish() -> None:
            """Declare, then send every call from a client."""
            client: TaskQueue = TaskQueue.rabbitmq(url, task_id_generator=counter())
            register(client)
            await client.connect()
            recorded["topology"] = broker_state(vhost)
            await enqueue_all(client)
            await client.disconnect()

        asyncio.run(publish())
        recorded["publish"] = take(vhost, "taskiq")
    finally:
        drop_vhost(vhost)
    vhost = "tasks-worker"
    url = create_vhost(vhost)
    flush(RESULT_DB)
    letters: list[dict[str, Any]] = []
    try:

        async def work() -> None:
            """Send every call, then drain them with a worker."""
            queue: TaskQueue = worker_queue(url, letters)
            await queue.connect()
            await enqueue_all(queue)
            await drain(queue, DELIVERIES)
            await queue.disconnect()

        asyncio.run(work())
        recorded["worker"] = {
            "results": redis_dump(RESULT_DB),
            "dead_letters": letters,
            "left": take(vhost, "taskiq"),
            "dead_letter_queue": take(vhost, "taskiq.dead_letter"),
        }
    finally:
        drop_vhost(vhost)
    vhost = "tasks-retry"
    url = create_vhost(vhost)
    flush(RESULT_DB)
    try:

        async def retry() -> None:
            """Fail one attempt, with no consumer running, and leave the retry queued."""
            queue: TaskQueue = worker_queue(url, [])
            queue.broker.is_worker_process = False
            await queue.connect()
            await queue.broker.find_task("fail:value").kiq(7, flag=True)
            body: str = take(vhost, "taskiq")[0]["payload"]
            await Receiver(queue.broker, max_async_tasks=1, run_startup=False).callback(body.encode())
            await queue.disconnect()

        asyncio.run(retry())
        recorded["retry_message"] = {"queued": take(vhost, "taskiq"), "results": redis_dump(RESULT_DB)}
    finally:
        drop_vhost(vhost)
    return recorded


def record_stream() -> dict[str, Any]:
    """Record the Redis Streams transport: publishing, then a worker.

    Returns:
        dict[str, Any]: The database after each phase.
    """
    flush(STREAM_DB)
    letters: list[dict[str, Any]] = []
    recorded: dict[str, Any] = {}

    async def run() -> None:
        """Publish from a client, then drain from a worker."""
        client: TaskQueue = TaskQueue.redis(redis_url(STREAM_DB))
        client.broker.with_id_generator(counter())
        register(client)
        await client.connect()
        recorded["after_connect"] = redis_dump(STREAM_DB)
        await enqueue_all(client)
        recorded["after_publish"] = redis_dump(STREAM_DB)
        await client.disconnect()
        worker: TaskQueue = TaskQueue.redis(redis_url(STREAM_DB), consumer_name="worker-1")
        worker.broker.with_id_generator(counter())
        worker.broker.is_worker_process = True
        register(worker)
        worker.enable_retries()

        async def sink(dead: DeadLetter) -> None:
            """Keep the dead letter."""
            letters.append(letter(dead))

        worker.dead_letter(sink)
        await worker.connect()
        await drain(worker, DELIVERIES)
        await worker.disconnect()

    asyncio.run(run())
    recorded["after_worker"] = redis_dump(STREAM_DB)
    recorded["dead_letters"] = letters
    return recorded


def lock_state(client: redis.Redis, name: str) -> dict[str, Any]:
    """Read the lease key.

    Args:
        client (redis.Redis): A client on the lock database.
        name (str): The key.

    Returns:
        dict[str, Any]: Its value (tokens as ``<token>``) and ``PTTL``.
    """
    value: bytes | None = client.get(name)
    text: str | None = None if value is None else TOKEN_RE.sub("<token>", value.decode())
    return {"value": text, "pttl": client.pttl(name)}


def record_lock() -> dict[str, Any]:
    """Record a lease taken, contended, renewed, lost and released.

    Returns:
        dict[str, Any]: The steps and the refused TTLs.
    """
    flush(LOCK_DB)
    sync: redis.Redis = redis.Redis.from_url(redis_url(LOCK_DB))
    steps: list[dict[str, Any]] = []

    async def run() -> None:
        """Walk two replicas through the lease."""
        first: RedisSchedulerLock = RedisSchedulerLock(aioredis.Redis.from_url(redis_url(LOCK_DB)))
        second: RedisSchedulerLock = RedisSchedulerLock(aioredis.Redis.from_url(redis_url(LOCK_DB)))
        custom: RedisSchedulerLock = RedisSchedulerLock(
            aioredis.Redis.from_url(redis_url(LOCK_DB)), name="svc:lease", ttl_seconds=2.5
        )
        name: str = "tempest:tasks:scheduler"

        def step(what: str, answer: Any, key: str = name) -> None:
            """Record one call and the key after it."""
            steps.append({"step": what, "answer": answer, **lock_state(sync, key)})

        step("first.renew before acquire", await first.renew())
        step("first.acquire", await first.acquire())
        step("second.acquire", await second.acquire())
        step("first.renew", await first.renew())
        step("second.renew", await second.renew())
        sync.set(name, "taken-over", px=10000)
        step("first.renew after takeover", await first.renew())
        step("first.acquire after takeover", await first.acquire())
        sync.delete(name)
        step("second.acquire after expiry", await second.acquire())
        await first.release()
        step("first.release (not held)", None)
        await second.release()
        step("second.release", None)
        await second.release()
        step("second.release again", None)
        step("custom.acquire", await custom.acquire(), "svc:lease")
        sync.pexpire("svc:lease", 1000)
        step("custom.renew", await custom.renew(), "svc:lease")
        await custom.release()
        step("custom.release", None, "svc:lease")

    asyncio.run(run())
    refused: list[dict[str, Any]] = []
    for ttl in [0.0, -1.0]:
        try:
            RedisSchedulerLock(aioredis.Redis.from_url(redis_url(LOCK_DB)), ttl_seconds=ttl)
        except ValueError as exc:
            refused.append({"ttl_seconds": ttl, "error": str(exc)})
    return {"steps": steps, "refused": refused}


def record_cancellation() -> list[dict[str, Any]]:
    """Record ``run_cancellable`` over scripted predicates.

    Returns:
        list[dict[str, Any]]: Per case, the outcome and the predicate calls.
    """
    cases: list[dict[str, Any]] = []

    async def case(name: str, answers: list[Any], finishes: bool, fails: bool, poll: float) -> None:
        """Run one scenario."""
        calls: list[int] = []
        cancelled: list[bool] = []

        async def interrupted() -> bool:
            """Answer from the script; an exception instance is raised."""
            calls.append(len(calls))
            answer: Any = answers[min(len(calls) - 1, len(answers) - 1)]
            if isinstance(answer, Exception):
                raise answer
            return bool(answer)

        async def work() -> str:
            """Finish, fail or wait to be cancelled."""
            if finishes:
                return "done"
            if fails:
                raise KeyError("missing")
            try:
                await asyncio.sleep(3600)
            except asyncio.CancelledError:
                cancelled.append(True)
                raise
            return "late"

        outcome: dict[str, Any]
        try:
            value: str = await run_cancellable(work(), interrupted=interrupted, poll_seconds=poll)
            outcome = {"value": value}
        except StageInterruptedError:
            outcome = {"interrupted": True}
        except Exception as exc:
            outcome = {"error": [type(exc).__name__, str(exc)]}
        cases.append({"case": name, **outcome, "predicate_calls": len(calls), "work_cancelled": bool(cancelled)})

    async def run() -> None:
        """Run every scenario."""
        await case("finishes_first", [False], True, False, 0.01)
        await case("stops_on_third_poll", [False, False, True], False, False, 0.01)
        await case("predicate_errors_are_skipped", [RuntimeError("db"), RuntimeError("db"), True], False, False, 0.01)
        await case("work_error_propagates", [False], False, True, 0.01)
        await case("zero_poll_refused", [False], True, False, 0.0)
        await case("negative_poll_refused", [False], True, False, -1.0)

    asyncio.run(run())
    return cases


def record_tasks_broker() -> dict[str, Any]:
    """Record every broker scenario.

    Returns:
        dict[str, Any]: The ``tasks_broker.json`` document.
    """
    return {
        "amqp": normalize(record_amqp()),
        "stream": normalize(record_stream()),
        "lock": record_lock(),
        "cancellation": record_cancellation(),
    }


if __name__ == "__main__":
    import json

    print(json.dumps(record_tasks_broker(), ensure_ascii=False, indent=2))
