"""Record the Python queue primitives that need no broker, for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/queue.json``. The broker scenarios
live in ``scripts/python_queue_rabbitmq_fixtures.py``. Sections:

- ``rabbit_arguments``: the ``x-`` table ``rabbit_arguments`` builds per spec.
- ``unsupported``: ``unsupported_fields`` and ``require_supported`` per spec
  and transport.
- ``spec_errors``: ``QueueSpec`` / ``DeadLetterSpec`` /
  ``ConsumerRetryPolicy`` constructions and what they raise.
- ``consumer_specs``: ``QueueSpec.consumer`` outputs.
- ``retry_queues``: ``retry_queues`` outputs.
- ``delivery_attempt``, ``replay_headers`` and ``message_key``: the header
  readers, on hand-written headers.
- ``ack_policy``: ``_subscriber_ack_policy`` per spec and asked policy.
- ``replay_route``: ``_replay_route`` answers and errors.
- ``memory_dedup``: ``MemoryDedupStore`` operations.
- ``redis_dedup``: ``RedisDedupStore`` operations against the disposable
  Redis (``TEMPEST_TEST_REDIS_URL``), with database 0 dumped after each.
"""

import asyncio
import dataclasses
from collections.abc import Callable
from typing import Any

import redis.asyncio as redis_async
from faststream import AckPolicy

from python_cache_fixtures import dump, flush, redis_url
from tempest_fastapi_sdk.queue import (
    ConsumerRetryPolicy,
    DeadLetterSpec,
    ExchangeBinding,
    ExchangeKindEnum,
    ExchangeSpec,
    MemoryDedupStore,
    QueueSpec,
    QueueTypeEnum,
    RedisDedupStore,
    TransportEnum,
    delivery_attempt,
    retry_queues,
)
from tempest_fastapi_sdk.queue._broker_support import _replay_route, _subscriber_ack_policy
from tempest_fastapi_sdk.queue.dedup import message_key
from tempest_fastapi_sdk.queue.reliability import replay_headers
from tempest_fastapi_sdk.queue.topology import rabbit_arguments, require_supported, unsupported_fields


def spec_json(spec: QueueSpec) -> dict[str, Any]:
    """Serialize a spec with the enum values, as the Rust test builds it back.

    Args:
        spec (QueueSpec): The spec.

    Returns:
        dict[str, Any]: Every field; nested dataclasses as objects.
    """
    return json_value(dataclasses.asdict(spec))


def json_value(value: Any) -> Any:
    """Replace enum members by their values, recursively.

    Args:
        value (Any): A ``dataclasses.asdict`` result.

    Returns:
        Any: The same structure with plain values.
    """
    if isinstance(value, dict):
        return {key: json_value(item) for key, item in value.items()}
    if isinstance(value, list):
        return [json_value(item) for item in value]
    if isinstance(value, (QueueTypeEnum, ExchangeKindEnum, TransportEnum)):
        return value.value
    return value


def failure(exc: BaseException) -> dict[str, Any]:
    """Describe a raised exception.

    Args:
        exc (BaseException): The exception.

    Returns:
        dict[str, Any]: Its class name and message.
    """
    return {"type": type(exc).__name__, "message": str(exc)}


def outcome(call: Callable[[], Any]) -> dict[str, Any]:
    """Run ``call`` and record what it returned or raised.

    Args:
        call (Callable[[], Any]): The call.

    Returns:
        dict[str, Any]: ``{"ok": value}`` or ``{"error": failure}``.
    """
    try:
        return {"ok": call()}
    except (ValueError, RuntimeError, TypeError) as exc:
        return {"error": failure(exc)}


EVENTS: ExchangeSpec = ExchangeSpec("events")
"""The shared exchange of the fan-out specs."""

SPECS: list[QueueSpec] = [
    QueueSpec("orders.paid"),
    QueueSpec("orders.paid", durable=False),
    QueueSpec("orders.paid", dead_letter=DeadLetterSpec("dlx")),
    QueueSpec("orders.paid", dead_letter=DeadLetterSpec("dlx", routing_key="orders.paid.dead")),
    QueueSpec(
        "orders.paid",
        dead_letter=DeadLetterSpec("dlx", routing_key="k", queue="orders.paid.dlq"),
        message_ttl_ms=30_000,
        max_priority=10,
        max_length=1000,
    ),
    QueueSpec("orders.paid", queue_type=QueueTypeEnum.QUORUM, message_ttl_ms=5),
    QueueSpec("orders.paid", max_length=1),
    QueueSpec("b.task.completed", binding=ExchangeBinding(EVENTS, "task.completed")),
    QueueSpec.consumer("gamification", "task.completed", exchange="events", dead_letter_exchange="dlx"),
]
"""Specs translated by ``rabbit_arguments`` and checked per transport."""

TRANSPORTS: list[TransportEnum] = list(TransportEnum)
"""Every transport, the unknown one included."""


def record_specs() -> dict[str, Any]:
    """Record the spec translations and the transport checks.

    Returns:
        dict[str, Any]: ``rabbit_arguments`` and ``unsupported``.
    """
    arguments: list[dict[str, Any]] = [
        {"spec": spec_json(spec), "arguments": rabbit_arguments(spec)} for spec in SPECS
    ]
    unsupported: list[dict[str, Any]] = []
    for spec in SPECS:
        for transport in TRANSPORTS:
            unsupported.append(
                {
                    "spec": spec_json(spec),
                    "transport": transport.value,
                    "fields": unsupported_fields(spec, transport),
                    "require": outcome(lambda spec=spec, transport=transport: require_supported(spec, transport)),
                }
            )
    return {"rabbit_arguments": arguments, "unsupported": unsupported}


SPEC_ERRORS: list[tuple[str, dict[str, Any]]] = [
    ("queue", {"name": "q", "max_priority": 5, "queue_type": "quorum"}),
    ("queue", {"name": "q", "message_ttl_ms": 0}),
    ("queue", {"name": "q", "max_priority": -1}),
    ("queue", {"name": "q", "max_length": 0}),
    ("queue", {"name": "q", "message_ttl_ms": 1, "max_priority": 1, "max_length": 1}),
    ("queue", {"name": "q", "max_priority": 0, "queue_type": "quorum"}),
    ("dead_letter", {"exchange": "dlx", "queue": "q.dlq"}),
    ("dead_letter", {"exchange": "dlx", "routing_key": "k", "queue": "q.dlq"}),
    ("retry_policy", {"max_attempts": 0}),
    ("retry_policy", {"max_attempts": 1, "delay_ms": 0}),
    ("retry_policy", {"max_attempts": 2, "delay_ms": -5}),
    ("retry_policy", {"max_attempts": 5, "delay_ms": 10}),
]
"""``(kind, kwargs)`` constructions, each recorded as built or refused."""


def build(kind: str, kwargs: dict[str, Any]) -> Any:
    """Construct one value of ``SPEC_ERRORS``.

    Args:
        kind (str): ``queue``, ``dead_letter`` or ``retry_policy``.
        kwargs (dict[str, Any]): The constructor arguments.

    Returns:
        Any: The built value, serialized.
    """
    if kind == "queue":
        values = dict(kwargs)
        if "queue_type" in values:
            values["queue_type"] = QueueTypeEnum(values["queue_type"])
        return spec_json(QueueSpec(**values))
    if kind == "dead_letter":
        return dataclasses.asdict(DeadLetterSpec(**kwargs))
    return dataclasses.asdict(ConsumerRetryPolicy(**kwargs))


def record_spec_errors() -> list[dict[str, Any]]:
    """Record every construction of ``SPEC_ERRORS``.

    Returns:
        list[dict[str, Any]]: Kind, arguments and outcome.
    """
    return [
        {"kind": kind, "kwargs": kwargs, "outcome": outcome(lambda kind=kind, kwargs=kwargs: build(kind, kwargs))}
        for kind, kwargs in SPEC_ERRORS
    ]


def record_consumer_specs() -> list[dict[str, Any]]:
    """Record ``QueueSpec.consumer`` with every combination of its options.

    Returns:
        list[dict[str, Any]]: The arguments and the spec built.
    """
    cases: list[dict[str, Any]] = [
        {"consumer": "gamification", "channel": "task.completed", "exchange": "events"},
        {"consumer": "rules", "channel": "task.*", "exchange": "events", "dead_letter_exchange": "dlx"},
        {
            "consumer": "billing",
            "channel": "order.paid",
            "exchange": {"name": "orders", "kind": "fanout", "durable": False},
            "dead_letter_exchange": "dlx",
            "queue_type": "quorum",
        },
    ]
    recorded: list[dict[str, Any]] = []
    for case in cases:
        exchange: Any = case["exchange"]
        if isinstance(exchange, dict):
            exchange = ExchangeSpec(exchange["name"], ExchangeKindEnum(exchange["kind"]), exchange["durable"])
        spec = QueueSpec.consumer(
            case["consumer"],
            case["channel"],
            exchange=exchange,
            dead_letter_exchange=case.get("dead_letter_exchange"),
            queue_type=QueueTypeEnum(case.get("queue_type", "classic")),
        )
        recorded.append({"args": case, "spec": spec_json(spec)})
    return recorded


def record_retry_queues() -> list[dict[str, Any]]:
    """Record ``retry_queues`` with and without a policy.

    Returns:
        list[dict[str, Any]]: The arguments and the topology built.
    """
    cases: list[dict[str, Any]] = [
        {"channel": "orders"},
        {"channel": "orders", "max_attempts": 5, "delay_ms": 1500, "queue_type": "quorum"},
    ]
    recorded: list[dict[str, Any]] = []
    for case in cases:
        policy = (
            ConsumerRetryPolicy(max_attempts=case["max_attempts"], delay_ms=case["delay_ms"])
            if "max_attempts" in case
            else None
        )
        topology = retry_queues(
            case["channel"],
            policy,
            retry_exchange="rx",
            main_exchange="mx",
            dead_exchange="dx",
            queue_type=QueueTypeEnum(case.get("queue_type", "classic")),
        )
        recorded.append({"args": case, "topology": json_value(dataclasses.asdict(topology))})
    return recorded


class FakeMessage:
    """The attributes the header readers look at, nothing else."""

    def __init__(self, headers: Any, message_id: Any = None, correlation_id: Any = None) -> None:
        """Hold the attributes.

        Args:
            headers (Any): The headers.
            message_id (Any): The broker's message id.
            correlation_id (Any): The correlation id.
        """
        self.headers = headers
        self.message_id = message_id
        self.correlation_id = correlation_id


def death(count: Any, reason: Any = "rejected", queue: str = "orders") -> dict[str, Any]:
    """Build one ``x-death`` entry.

    Args:
        count (Any): The entry's count.
        reason (Any): The death reason.
        queue (str): The queue it died in.

    Returns:
        dict[str, Any]: The entry.
    """
    return {"count": count, "reason": reason, "queue": queue, "exchange": "mx", "routing-keys": ["orders"]}


ATTEMPT_HEADERS: list[Any] = [
    None,
    {},
    {"x-death": "garbage"},
    {"x-death": {"count": 3}},
    {"x-death": []},
    {"x-death": [death(1)]},
    {"x-death": [death(1, "expired", "orders.retry"), death(1)]},
    {"x-death": [death(2, "expired", "orders.retry"), death(2)]},
    {"x-death": [death(3), death(2, "maxlen")]},
    {"x-death": [death(1.0), death("2"), death(None), "junk", death(True)]},
    {"x-death": [{"reason": "rejected"}]},
    {"x-death": [death(-1)]},
]
"""Headers handed to ``delivery_attempt``."""

REPLAY_HEADERS: list[Any] = [
    None,
    {},
    {"x-death": [death(1)], "x-first-death-queue": "orders", "trace": "t", "x-request-id": "r"},
    {
        "x-death": [],
        "x-first-death-exchange": "a",
        "x-first-death-queue": "b",
        "x-first-death-reason": "c",
        "x-last-death-exchange": "d",
        "x-last-death-queue": "e",
        "x-last-death-reason": "f",
        "x-delivery-count": 2,
        "message_id": "m",
    },
]
"""Headers handed to ``replay_headers``."""

KEY_CASES: list[tuple[Any, Any, Any]] = [
    ({"message_id": "from-header"}, "prop", "corr"),
    ({"message_id": ""}, "prop", "corr"),
    ({"message_id": 42}, None, None),
    ({}, "prop", "corr"),
    ({}, "", "corr"),
    ({}, None, None),
    (None, None, "corr"),
    ("not a mapping", "prop", None),
]
"""``(headers, message_id, correlation_id)`` handed to ``message_key``."""


def record_headers() -> dict[str, Any]:
    """Record the three header readers.

    Returns:
        dict[str, Any]: ``delivery_attempt``, ``replay_headers`` and
        ``message_key``.
    """
    return {
        "delivery_attempt": [
            {"headers": headers, "attempt": delivery_attempt(FakeMessage(headers))} for headers in ATTEMPT_HEADERS
        ],
        "replay_headers": [{"headers": headers, "result": replay_headers(headers)} for headers in REPLAY_HEADERS],
        "message_key": [
            {
                "headers": headers,
                "message_id": message_id,
                "correlation_id": correlation_id,
                "key": message_key(FakeMessage(headers, message_id, correlation_id)),
            }
            for headers, message_id, correlation_id in KEY_CASES
        ],
    }


def record_ack_policy() -> list[dict[str, Any]]:
    """Record the ack policy a consumer runs under, per spec and asked policy.

    Returns:
        list[dict[str, Any]]: Channel, asked policy and outcome.
    """
    channels: list[tuple[str, Any]] = [
        ("bare", "orders"),
        ("spec", QueueSpec("orders")),
        ("dead_letter", QueueSpec("orders", dead_letter=DeadLetterSpec("dlx"))),
    ]
    policies: list[AckPolicy | None] = [None, *AckPolicy]
    recorded: list[dict[str, Any]] = []
    for label, channel in channels:
        for policy in policies:
            result = outcome(
                lambda channel=channel, policy=policy: _subscriber_ack_policy(
                    channel, policy, TransportEnum.RABBITMQ
                )
            )
            if "ok" in result:
                result = {"ok": None if result["ok"] is None else result["ok"].value}
            recorded.append({"channel": label, "asked": None if policy is None else policy.value, "outcome": result})
    return recorded


def record_replay_route() -> list[dict[str, Any]]:
    """Record where a replay reads and writes, and what it refuses.

    Returns:
        list[dict[str, Any]]: Source, ``into`` and outcome.
    """
    sources: list[tuple[str, Any, str | None]] = [
        ("bare", "orders.dlq", "orders"),
        ("bare", "orders.dlq", None),
        ("spec", QueueSpec.consumer("billing", "order.paid", exchange="events", dead_letter_exchange="dlx"), None),
        ("spec", QueueSpec.consumer("billing", "order.paid", exchange="events", dead_letter_exchange="dlx"), "x"),
        ("spec", QueueSpec("orders", dead_letter=DeadLetterSpec("dlx")), None),
        ("spec", QueueSpec("orders"), None),
        ("topology", retry_queues("orders", retry_exchange="rx", main_exchange="mx", dead_exchange="dx"), None),
        ("topology", retry_queues("orders", retry_exchange="rx", main_exchange="mx", dead_exchange="dx"), "x"),
    ]
    recorded: list[dict[str, Any]] = []
    for kind, source, into in sources:
        result = outcome(lambda source=source, into=into: list(_replay_route(source, into)))
        described: Any = source if isinstance(source, str) else source.name if isinstance(source, QueueSpec) else source.channel
        spec: Any = spec_json(source) if isinstance(source, QueueSpec) else None
        recorded.append({"kind": kind, "source": described, "spec": spec, "into": into, "outcome": result})
    return recorded


def record_memory_dedup() -> list[dict[str, Any]]:
    """Run ``MemoryDedupStore`` through claim, complete and release.

    Returns:
        list[dict[str, Any]]: Each operation and its answer.
    """
    store = MemoryDedupStore()
    steps: list[tuple[str, str]] = [
        ("claim", "a"),
        ("claim", "a"),
        ("complete", "a"),
        ("claim", "a"),
        ("claim", "b"),
        ("release", "b"),
        ("claim", "b"),
        ("release", "missing"),
        ("complete", "c"),
        ("claim", "c"),
    ]
    return asyncio.run(run_dedup(store, steps))


async def run_dedup(store: Any, steps: list[tuple[str, str]], dumps: bool = False) -> list[dict[str, Any]]:
    """Run dedup store operations, recording each answer.

    Args:
        store (Any): A ``DedupStore``.
        steps (list[tuple[str, str]]): ``(operation, key)`` pairs.
        dumps (bool): Whether to dump Redis database 0 after each step.

    Returns:
        list[dict[str, Any]]: Operation, key, answer and the dump.
    """
    recorded: list[dict[str, Any]] = []
    for operation, key in steps:
        answer: Any = None
        if operation == "claim":
            answer = (await store.claim(key, ttl_seconds=60)).value
        elif operation == "complete":
            await store.complete(key, ttl_seconds=120)
        else:
            await store.release(key)
        entry: dict[str, Any] = {"op": operation, "key": key, "answer": answer}
        if dumps:
            entry["redis"] = dump()
        recorded.append(entry)
    return recorded


def record_redis_dedup() -> dict[str, Any]:
    """Run ``RedisDedupStore`` against the disposable Redis.

    Returns:
        dict[str, Any]: The default-prefix run and a custom-prefix run.
    """

    async def scenario(prefix: str | None, steps: list[tuple[str, str]]) -> list[dict[str, Any]]:
        flush()
        client = redis_async.Redis.from_url(redis_url())
        try:
            store = RedisDedupStore(client) if prefix is None else RedisDedupStore(client, prefix=prefix)
            return await run_dedup(store, steps, dumps=True)
        finally:
            await client.aclose()

    steps: list[tuple[str, str]] = [
        ("claim", "m-1"),
        ("claim", "m-1"),
        ("complete", "m-1"),
        ("claim", "m-1"),
        ("claim", "m-2"),
        ("release", "m-2"),
        ("claim", "m-2"),
    ]
    default_run = asyncio.run(scenario(None, steps))
    custom_run = asyncio.run(scenario("svc:", [("claim", "x"), ("complete", "x"), ("claim", "x")]))
    flush()
    return {"default_prefix": default_run, "custom_prefix": custom_run}


def record_queue() -> dict[str, Any]:
    """Record every broker-free section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        **record_specs(),
        "spec_errors": record_spec_errors(),
        "consumer_specs": record_consumer_specs(),
        "retry_queues": record_retry_queues(),
        **record_headers(),
        "ack_policy": record_ack_policy(),
        "replay_route": record_replay_route(),
        "memory_dedup": record_memory_dedup(),
        "redis_dedup": record_redis_dedup(),
    }
