"""Record the Python ``MessageBroker`` against a real RabbitMQ for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/queue_rabbitmq.json``. Needs the
disposable broker ``scripts/with_rabbitmq.sh`` starts
(``TEMPEST_TEST_AMQP_URL`` plus the management API). Every scenario runs in a
vhost of its own, created before and deleted after, so names are fixed and
nothing leaks between scenarios. What the broker holds is read back through
the management API, the same way the Rust tests read it:

- ``publish``: each ``publish`` call and the message it left in the queue
  (payload, properties, routing). Random ids and the clock are replaced by
  markers (``<uuid4>``, ``<now>``).
- ``topology``: the queues, exchanges and bindings a set of subscribers,
  specs and retry chains declares, plus what ``declare_topology`` returned.
- ``consume``: what a handler receives per payload and annotation, and
  which messages it rejected into the dead-letter queue.
- ``dedup``: a message id published three times, run once.
- ``dead_letter``: a failing consumer with a dead-letter queue and
  ``max_attempts=1``: the sink record and the dead-lettered message.
- ``retry``: a failing consumer on a ``retry_queues`` chain: the attempt and
  ``x-death`` of the first five deliveries and the sink calls so far.
- ``replay``: ``replay_dead_letters`` over messages placed in a dead-letter
  queue, and what reached the origin queue.
"""

import asyncio
import base64
import json
import os
import re
import time
import urllib.parse
import urllib.request
from collections.abc import Awaitable, Callable
from typing import Any

from faststream import BaseMiddleware
from pydantic import BaseModel

from tempest_fastapi_sdk.core.context import clear_request_id, set_request_id
from tempest_fastapi_sdk.queue import (
    ConsumerRetryPolicy,
    DeadLetterSpec,
    ExchangeKindEnum,
    ExchangeSpec,
    MemoryDedupStore,
    MessageBroker,
    QueueSpec,
    QueueTypeEnum,
    delivery_attempt,
    retry_queues,
)

UUID4: re.Pattern[str] = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}")
"""A random id the SDK generated."""

UUID4_HEX: re.Pattern[str] = re.compile(r"[0-9a-f]{12}4[0-9a-f]{3}[89ab][0-9a-f]{15}")
"""A random id ``aio_pika`` generated, without dashes."""

DEADLINE_SECONDS: float = 15.0
"""Upper bound on waiting for the broker; bounds the failure, not the pass."""


def env(name: str) -> str:
    """Read a variable ``scripts/with_rabbitmq.sh`` exports.

    Args:
        name (str): The variable.

    Returns:
        str: Its value.

    Raises:
        RuntimeError: When it is not set.
    """
    value: str | None = os.environ.get(name)
    if not value:
        raise RuntimeError(f"{name} is not set: run through scripts/with_rabbitmq.sh")
    return value


def api(method: str, path: str, body: Any = None) -> Any:
    """Call the management API.

    Args:
        method (str): The HTTP method.
        path (str): The path under ``/api``.
        body (Any): A JSON body, or ``None``.

    Returns:
        Any: The decoded answer, or ``None`` when it is empty.
    """
    request = urllib.request.Request(
        env("TEMPEST_TEST_RABBITMQ_API") + "/api" + path,
        method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"content-type": "application/json"},
    )
    credentials: str = f"{env('TEMPEST_TEST_RABBITMQ_USER')}:{env('TEMPEST_TEST_RABBITMQ_PASSWORD')}"
    request.add_header("Authorization", "Basic " + base64.b64encode(credentials.encode()).decode())
    with urllib.request.urlopen(request, timeout=30) as response:
        raw: bytes = response.read()
    return json.loads(raw) if raw else None


def vhost_path(vhost: str) -> str:
    """Percent-encode a vhost for an API path.

    Args:
        vhost (str): The vhost.

    Returns:
        str: The encoded segment.
    """
    return urllib.parse.quote(vhost, safe="")


def create_vhost(vhost: str) -> str:
    """Create ``vhost`` with every permission for the test user.

    Args:
        vhost (str): The vhost.

    Returns:
        str: The AMQP URL of the vhost.
    """
    if vhost in {existing["name"] for existing in api("GET", "/vhosts")}:
        drop_vhost(vhost)
    api("PUT", f"/vhosts/{vhost_path(vhost)}")
    api(
        "PUT",
        f"/permissions/{vhost_path(vhost)}/{env('TEMPEST_TEST_RABBITMQ_USER')}",
        {"configure": ".*", "write": ".*", "read": ".*"},
    )
    return f"{env('TEMPEST_TEST_AMQP_URL')}/{vhost_path(vhost)}"


def drop_vhost(vhost: str) -> None:
    """Delete ``vhost`` and everything in it.

    Args:
        vhost (str): The vhost.
    """
    api("DELETE", f"/vhosts/{vhost_path(vhost)}")


def broker_state(vhost: str) -> dict[str, Any]:
    """Read the queues, exchanges and bindings of ``vhost``.

    The default exchange and the ``amq.*`` ones every vhost has are left out,
    as are the default-exchange bindings every queue gets.

    Args:
        vhost (str): The vhost.

    Returns:
        dict[str, Any]: Sorted ``queues``, ``exchanges`` and ``bindings``.
    """
    path: str = vhost_path(vhost)
    queues = [
        {key: queue[key] for key in ("name", "durable", "auto_delete", "exclusive", "arguments")}
        for queue in api("GET", f"/queues/{path}")
    ]
    exchanges = [
        {key: exchange[key] for key in ("name", "type", "durable", "auto_delete", "internal", "arguments")}
        for exchange in api("GET", f"/exchanges/{path}")
        if exchange["name"] and not exchange["name"].startswith("amq.")
    ]
    bindings = [
        {key: binding[key] for key in ("source", "destination", "destination_type", "routing_key", "arguments")}
        for binding in api("GET", f"/bindings/{path}")
        if binding["source"]
    ]
    return {
        "queues": sorted(queues, key=lambda item: item["name"]),
        "exchanges": sorted(exchanges, key=lambda item: item["name"]),
        "bindings": sorted(bindings, key=lambda item: (item["source"], item["destination"], item["routing_key"])),
    }


def normalize(value: Any) -> Any:
    """Replace random ids, clock readings and ``x-death`` times by markers.

    Args:
        value (Any): A message read through the API.

    Returns:
        Any: The same structure, stable across runs.
    """
    if isinstance(value, dict):
        return {key: "<time>" if key == "time" else normalize(item) for key, item in value.items()}
    if isinstance(value, list):
        return [normalize(item) for item in value]
    if isinstance(value, str) and UUID4.fullmatch(value):
        return "<uuid4>"
    if isinstance(value, str) and UUID4_HEX.fullmatch(value):
        return "<uuid4-hex>"
    return value


def take(vhost: str, queue: str, count: int = 100) -> list[dict[str, Any]]:
    """Remove up to ``count`` messages from ``queue`` and describe them.

    Args:
        vhost (str): The vhost.
        queue (str): The queue.
        count (int): Most messages to take.

    Returns:
        list[dict[str, Any]]: Payload, encoding, routing and properties, with
        the timestamp replaced by ``<now>`` when it is within a minute of the
        clock.
    """
    messages = api(
        "POST",
        f"/queues/{vhost_path(vhost)}/{urllib.parse.quote(queue, safe='')}/get",
        {"count": count, "ackmode": "ack_requeue_false", "encoding": "auto"},
    )
    taken: list[dict[str, Any]] = []
    for message in messages:
        properties: dict[str, Any] = dict(message["properties"])
        stamp = properties.get("timestamp")
        if isinstance(stamp, int) and abs(stamp - time.time()) < 60:
            properties["timestamp"] = "<now>"
        taken.append(
            normalize(
                {
                    "payload": message["payload"],
                    "payload_encoding": message["payload_encoding"],
                    "exchange": message["exchange"],
                    "routing_key": message["routing_key"],
                    "redelivered": message["redelivered"],
                    "properties": properties,
                }
            )
        )
    return taken


async def until(predicate: Callable[[], bool], what: str) -> None:
    """Wait until ``predicate`` holds.

    Args:
        predicate (Callable[[], bool]): The condition.
        what (str): What is awaited, for the error.

    Raises:
        AssertionError: When the deadline passes first.
    """
    deadline: float = time.monotonic() + DEADLINE_SECONDS
    while time.monotonic() < deadline:
        if predicate():
            return
        await asyncio.sleep(0.02)
    raise AssertionError(f"timed out waiting for {what}")


def depth(vhost: str, queue: str) -> int:
    """Count the messages in ``queue`` with a fresh passive look through the API.

    Args:
        vhost (str): The vhost.
        queue (str): The queue.

    Returns:
        int: Ready plus unacknowledged messages, from a ``get`` that requeues.
    """
    messages = api(
        "POST",
        f"/queues/{vhost_path(vhost)}/{urllib.parse.quote(queue, safe='')}/get",
        {"count": 1000, "ackmode": "reject_requeue_true", "encoding": "auto"},
    )
    return len(messages)


class Order(BaseModel):
    """A payload model."""

    order_id: str
    total: float = 1.5
    name: str = "café"


def in_vhost(vhost: str, body: Callable[[str], Awaitable[Any]]) -> Any:
    """Run ``body`` against a fresh vhost and drop it after.

    Args:
        vhost (str): The vhost.
        body (Callable[[str], Awaitable[Any]]): Receives the AMQP URL.

    Returns:
        Any: What ``body`` returned.
    """
    url: str = create_vhost(vhost)
    try:
        return asyncio.run(body(url))
    finally:
        drop_vhost(vhost)


PUBLISH_CASES: list[dict[str, Any]] = [
    {"name": "json_object", "message": {"a": 1, "é": "ã", "nested": [1, 2.5, None, True]}},
    {"name": "text", "message": "plain text ação"},
    {"name": "bytes", "message": {"bytes_b64": base64.b64encode(b"\x00raw\xff").decode()}},
    {"name": "model", "message": {"model": {"order_id": "o-1"}}},
    {"name": "json_list", "message": [1, "two", {"three": 3}]},
    {"name": "message_id", "message": "x", "message_id": "mid-1"},
    {"name": "headers", "message": "x", "headers": {"h": "v", "n": 7}},
    {"name": "header_message_id_kept", "message": "x", "headers": {"message_id": "from-header"}},
    {"name": "request_id", "message": "x", "request_id": "req-42"},
    {"name": "request_id_header_wins", "message": "x", "request_id": "req-42", "headers": {"x-request-id": "mine"}},
    {"name": "trace", "message": "x", "trace": True},
    {
        "name": "properties",
        "message": "x",
        "correlation_id": "corr-1",
        "persist": True,
        "priority": 5,
        "reply_to": "replies",
        "content_type": "application/x-custom",
        "content_encoding": "gzip",
        "message_type": "order.paid",
        "expiration": 60000,
    },
    {"name": "exchange_spec", "message": "x", "exchange": {"name": "events", "kind": "topic"}, "channel": "order.paid"},
    {"name": "exchange_name", "message": "x", "exchange": "amq.topic", "channel": "order.paid"},
    {
        "name": "exchange_spec_binding_key",
        "message": "x",
        "exchange": {"name": "events", "kind": "topic"},
        "channel_spec": "billing",
    },
]
"""Calls of ``publish``; the payload markers build bytes and models."""

TRACE_ID: int = 0x4BF92F3577B34DA6A3CE929D0E0E4736
"""The trace id of the span the ``trace`` case publishes under."""

SPAN_ID: int = 0x00F067AA0BA902B7
"""The span id of that span."""


def payload(message: Any) -> Any:
    """Build the object a case publishes.

    Args:
        message (Any): The case's message, maybe a marker.

    Returns:
        Any: Bytes, a model or the value as is.
    """
    if isinstance(message, dict) and "bytes_b64" in message:
        return base64.b64decode(message["bytes_b64"])
    if isinstance(message, dict) and "model" in message:
        return Order(**message["model"])
    return message


def record_publish() -> list[dict[str, Any]]:
    """Publish every case into its own queue and read the message back.

    Returns:
        list[dict[str, Any]]: Case and message.
    """
    from opentelemetry import trace
    from opentelemetry.trace import NonRecordingSpan, SpanContext, TraceFlags

    async def body(url: str) -> list[dict[str, Any]]:
        mq = MessageBroker.rabbitmq(url, logger=None)
        recorded: list[dict[str, Any]] = []
        await mq.connect()
        try:
            for case in PUBLISH_CASES:
                queue: str = f"publish.{case['name']}"
                await mq.broker.declare_queue(_rabbit_queue(queue))
                options: dict[str, Any] = {
                    key: case[key]
                    for key in (
                        "message_id",
                        "headers",
                        "correlation_id",
                        "persist",
                        "priority",
                        "reply_to",
                        "content_type",
                        "content_encoding",
                        "message_type",
                        "expiration",
                    )
                    if key in case
                }
                channel: Any = queue
                exchange: Any = None
                if "exchange" in case:
                    exchange = case["exchange"]
                    routing: str = case.get("channel", "billing")
                    if isinstance(exchange, dict):
                        exchange = ExchangeSpec(exchange["name"], ExchangeKindEnum(exchange["kind"]))
                        await mq.broker.declare_exchange(_rabbit_exchange(exchange))
                    await _bind(mq, queue, exchange if isinstance(exchange, str) else exchange.name, routing)
                    channel = case.get("channel")
                    if "channel_spec" in case:
                        channel = QueueSpec.consumer(case["channel_spec"], "order.paid", exchange="events")
                        await _bind(mq, queue, "events", "order.paid")
                token = set_request_id(case["request_id"]) if "request_id" in case else None
                try:
                    if case.get("trace"):
                        context = SpanContext(TRACE_ID, SPAN_ID, is_remote=False, trace_flags=TraceFlags(1))
                        with trace.use_span(NonRecordingSpan(context)):
                            await mq.publish(channel, payload(case["message"]), exchange=exchange, **options)
                    else:
                        await mq.publish(channel, payload(case["message"]), exchange=exchange, **options)
                finally:
                    if token is not None:
                        clear_request_id(token)
                await until(lambda queue=queue: depth("publish", queue) >= 1, f"the message in {queue}")
                recorded.append({"case": case, "messages": take("publish", queue)})
        finally:
            await mq.disconnect()
        return recorded

    return in_vhost("publish", body)


def _rabbit_queue(name: str) -> Any:
    """Build a durable classic ``RabbitQueue``.

    Args:
        name (str): The queue.

    Returns:
        Any: The FastStream queue.
    """
    from faststream.rabbit import RabbitQueue

    return RabbitQueue(name, durable=True)


def _rabbit_exchange(exchange: ExchangeSpec) -> Any:
    """Translate an ``ExchangeSpec`` the way the SDK does.

    Args:
        exchange (ExchangeSpec): The exchange.

    Returns:
        Any: The FastStream exchange.
    """
    from tempest_fastapi_sdk.queue.topology import to_rabbit_exchange

    return to_rabbit_exchange(exchange)


async def _bind(mq: MessageBroker, queue: str, exchange: str, routing_key: str) -> None:
    """Bind ``queue`` to ``exchange`` under ``routing_key``.

    Args:
        mq (MessageBroker): The connected broker.
        queue (str): The queue.
        exchange (str): The exchange.
        routing_key (str): The key.
    """
    declared = await mq.broker.declare_queue(_rabbit_queue(queue))
    await declared.bind(exchange, routing_key=routing_key)


async def noop(body: Any) -> None:
    """A handler that accepts everything.

    Args:
        body (Any): The message.
    """


def record_topology() -> list[dict[str, Any]]:
    """Declare each topology scenario and read the broker back.

    Returns:
        list[dict[str, Any]]: Scenario, ``declare_topology`` answer and state.
    """
    events = ExchangeSpec("events")

    def bare(mq: MessageBroker) -> None:
        mq.on("bare.q")(noop)

    def full(mq: MessageBroker) -> None:
        spec = QueueSpec(
            "full.q",
            dead_letter=DeadLetterSpec("dlx", routing_key="full.dead", queue="full.dlq"),
            message_ttl_ms=30_000,
            max_priority=10,
            max_length=1000,
        )
        mq.on(spec)(noop)

    def fanout(mq: MessageBroker) -> None:
        mq.on(QueueSpec.consumer("gamification", "task.completed", exchange=events, dead_letter_exchange="dlx"))(noop)
        mq.on(
            QueueSpec.consumer(
                "rules",
                "task.created",
                exchange=ExchangeSpec("events.fan", ExchangeKindEnum.FANOUT, durable=False),
                queue_type=QueueTypeEnum.QUORUM,
            )
        )(noop)
        mq.on(QueueSpec("plain.dl", dead_letter=DeadLetterSpec("dlx2")))(noop)

    scenarios: list[tuple[str, Callable[[MessageBroker], None], bool, bool]] = [
        ("bare", bare, True, False),
        ("full", full, True, False),
        ("fanout", fanout, True, False),
        ("fanout_undeclared", fanout, False, False),
        ("retry", lambda mq: mq.on(_retry_topology().main)(noop), True, True),
    ]
    recorded: list[dict[str, Any]] = []
    for name, setup, declare, retry in scenarios:

        async def body(url: str, setup: Callable[[MessageBroker], None] = setup, declare: bool = declare, retry: bool = retry) -> dict[str, Any]:
            mq = MessageBroker.rabbitmq(url, logger=None, declare_topology=declare)
            setup(mq)
            await mq.connect()
            try:
                if retry:
                    await mq.declare_retry_topology(_retry_topology())
                declared = await mq.declare_topology() if declare else None
                return {"declared": declared}
            finally:
                await mq.disconnect()

        vhost: str = f"topology.{name}"
        url: str = create_vhost(vhost)
        try:
            answer = asyncio.run(body(url))
            recorded.append({"name": name, **answer, "broker": broker_state(vhost)})
        finally:
            drop_vhost(vhost)
    return recorded


def _retry_topology() -> Any:
    """The retry chain the ``retry`` scenarios use.

    Returns:
        Any: ``retry_queues("orders", ...)`` with three attempts and 200 ms.
    """
    return retry_queues(
        "orders",
        ConsumerRetryPolicy(max_attempts=3, delay_ms=200),
        retry_exchange="rx",
        main_exchange="mx",
        dead_exchange="dx",
    )


CONSUME_CASES: list[tuple[str, str, Any]] = [
    ("dict", "json", {"a": 1, "b": [True, None]}),
    ("dict", "text", "not json"),
    ("str", "text", "ação"),
    ("str", "json", {"a": 1}),
    ("str", "bytes", "raw"),
    ("str", "bytes_json", '"quoted"'),
    ("model", "json", {"order_id": "o-9", "total": 2}),
    ("model", "json", {"total": 2}),
    ("model", "text", "o-9"),
]
"""``(annotation, encoding, value)``: what each handler is sent."""


def record_consume() -> list[dict[str, Any]]:
    """Send each case to a handler of the annotation and record what it got.

    A handler that cannot decode the message rejects it into the dead-letter
    queue, so a message found there is a refused one.

    Returns:
        list[dict[str, Any]]: Case, the value received (or ``None``) and the
        dead-lettered payloads.
    """
    received: dict[str, list[Any]] = {"dict": [], "str": [], "model": []}

    async def body(url: str) -> list[dict[str, Any]]:
        mq = MessageBroker.rabbitmq(url, logger=None)

        def spec(kind: str) -> QueueSpec:
            return QueueSpec(f"consume.{kind}", dead_letter=DeadLetterSpec("dlx", routing_key=kind, queue=f"consume.{kind}.dlq"))

        @mq.on(spec("dict"))
        async def on_dict(message: dict[str, Any]) -> None:
            received["dict"].append(message)

        @mq.on(spec("str"))
        async def on_str(message: str) -> None:
            received["str"].append(message)

        @mq.on(spec("model"))
        async def on_model(message: Order) -> None:
            received["model"].append(message.model_dump())

        recorded: list[dict[str, Any]] = []
        await mq.connect()
        try:
            for kind, encoding, value in CONSUME_CASES:
                before: int = len(received[kind])
                message: Any = value
                if encoding == "bytes":
                    message = value.encode()
                elif encoding == "bytes_json":
                    message = value.encode()
                await mq.publish(f"consume.{kind}", message)
                await until(
                    lambda kind=kind, before=before: len(received[kind]) > before or depth("consume", f"consume.{kind}.dlq") > 0,
                    f"{kind} handling {encoding}",
                )
                got: Any = received[kind][before] if len(received[kind]) > before else None
                dead = take("consume", f"consume.{kind}.dlq")
                recorded.append(
                    {"handler": kind, "encoding": encoding, "value": value, "received": got, "dead": [m["payload"] for m in dead]}
                )
        finally:
            await mq.disconnect()
        return recorded

    return in_vhost("consume", body)


def record_dedup() -> dict[str, Any]:
    """Publish one message id three times and another once; count the runs.

    Returns:
        dict[str, Any]: The bodies the handler ran for.
    """
    ran: list[str] = []

    async def body(url: str) -> dict[str, Any]:
        mq = MessageBroker.rabbitmq(url, logger=None)
        mq.deduplicate(MemoryDedupStore())

        @mq.on("dedup.q")
        async def handle(message: str) -> None:
            ran.append(message)

        await mq.connect()
        try:
            for text, message_id in (("first", "dup"), ("second", "dup"), ("other", "solo"), ("third", "dup")):
                await mq.publish("dedup.q", text, message_id=message_id)
            await mq.publish("dedup.q", "last", message_id="end")
            await until(lambda: "last" in ran, "the last message")
        finally:
            await mq.disconnect()
        return {"ran": ran}

    return in_vhost("dedup", body)


def record_dead_letter() -> dict[str, Any]:
    """Fail a consumer with a dead-letter queue and ``max_attempts=1``.

    Returns:
        dict[str, Any]: The sink records and the dead-lettered message.
    """
    sunk: list[dict[str, Any]] = []

    async def sink(letter: Any) -> None:
        sunk.append(
            {
                "task_name": letter.task_name,
                "task_id": letter.task_id,
                "retries": letter.retries,
                "args": letter.args,
                "body": letter.kwargs["body"].decode(),
                "exception": str(letter.exception),
            }
        )

    async def body(url: str) -> dict[str, Any]:
        mq = MessageBroker.rabbitmq(url, logger=None)
        mq.dead_letter(sink, max_attempts=1)
        spec = QueueSpec.consumer("billing", "order.paid", exchange="events", dead_letter_exchange="dlx")

        @mq.on(spec)
        async def handle(message: str) -> None:
            raise RuntimeError(f"cannot bill {message}")

        await mq.connect()
        try:
            await mq.publish(spec, "o-1", exchange=ExchangeSpec("events"), message_id="m-1")
            await until(lambda: depth("dead_letter", "billing.order.paid.dlq") == 1, "the dead-lettered message")
            dead = take("dead_letter", "billing.order.paid.dlq")
        finally:
            await mq.disconnect()
        return {"sunk": normalize(sunk), "dead": dead}

    return in_vhost("dead_letter", body)


def record_retry() -> dict[str, Any]:
    """Fail a consumer on a retry chain and watch the first five deliveries.

    Returns:
        dict[str, Any]: Per delivery the attempt and the ``x-death`` headers,
        and the sink calls made by then.
    """
    deliveries: list[dict[str, Any]] = []
    sunk: list[dict[str, Any]] = []

    class Record(BaseMiddleware):
        """Write down each delivery before the handler runs."""

        async def consume_scope(self, call_next: Any, msg: Any) -> Any:
            """Record the delivery, then run the handler.

            Args:
                call_next (Any): The next middleware.
                msg (Any): The message.

            Returns:
                Any: The handler's result.
            """
            headers = {key: value for key, value in (msg.headers or {}).items() if key.startswith("x-")}
            deliveries.append({"attempt": delivery_attempt(msg), "headers": normalize(json.loads(json.dumps(headers, default=str)))})
            return await call_next(msg)

    async def sink(letter: Any) -> None:
        sunk.append({"task_name": letter.task_name, "retries": letter.retries, "at_delivery": len(deliveries)})

    async def body(url: str) -> dict[str, Any]:
        topology = _retry_topology()
        mq = MessageBroker.rabbitmq(url, logger=None)
        mq.dead_letter(sink, max_attempts=3)
        mq.broker.add_middleware(Record)

        @mq.on(topology.main)
        async def handle(message: str) -> None:
            raise RuntimeError("boom")

        await mq.connect()
        try:
            await mq.declare_retry_topology(topology)
            await mq.publish("orders", "o-1", exchange="mx")
            await until(
                lambda: len(deliveries) >= 3 and len(sunk) >= 1 and depth("retry", topology.dead.name) == 1,
                "three deliveries and dead-letter routing",
            )
            dead = take("retry", topology.dead.name)
        finally:
            await mq.disconnect()
        return {"deliveries": deliveries, "sunk": sunk, "dead": dead}

    return in_vhost("retry", body)


def record_replay() -> dict[str, Any]:
    """Replay dead letters placed by hand, two of three, then the rest.

    Returns:
        dict[str, Any]: The counts, the messages that reached the origin and
        what was left behind.
    """

    async def body(url: str) -> dict[str, Any]:
        for queue in ("origin", "origin.dlq"):
            api("PUT", f"/queues/replay/{queue}", {"durable": True, "arguments": {"x-queue-type": "classic"}})
        for index in range(3):
            api(
                "POST",
                "/exchanges/replay/amq.default/publish",
                {
                    "routing_key": "origin.dlq",
                    "payload": f"m-{index}",
                    "payload_encoding": "string",
                    "properties": {
                        "message_id": f"id-{index}",
                        "correlation_id": f"corr-{index}",
                        "content_type": "text/plain",
                        "content_encoding": "utf-8",
                        "priority": 3,
                        "timestamp": 1700000000 + index,
                        "type": "order.paid",
                        "reply_to": "replies",
                        "expiration": "600000",
                        "app_id": "billing",
                        "user_id": env("TEMPEST_TEST_RABBITMQ_USER"),
                        "delivery_mode": 1,
                        "headers": {
                            "x-death": [{"count": 2, "reason": "rejected", "queue": "origin", "exchange": "", "routing-keys": ["origin"]}],
                            "x-first-death-queue": "origin",
                            "x-first-death-reason": "rejected",
                            "x-first-death-exchange": "",
                            "x-last-death-queue": "origin",
                            "x-last-death-reason": "rejected",
                            "x-last-death-exchange": "",
                            "x-request-id": f"req-{index}",
                            "message_id": f"id-{index}",
                        },
                    },
                },
            )
        mq = MessageBroker.rabbitmq(url, logger=None)
        await mq.connect()
        try:
            first: int = await mq.replay_dead_letters("origin.dlq", into="origin", limit=2)
            moved = take("replay", "origin")
            left = take("replay", "origin.dlq", 100)
            for message in left:
                api(
                    "POST",
                    "/exchanges/replay/amq.default/publish",
                    {"routing_key": "origin.dlq", "payload": message["payload"], "payload_encoding": "string", "properties": {}},
                )
            second: int = await mq.replay_dead_letters("origin.dlq", into="origin")
            third: int = await mq.replay_dead_letters("origin.dlq", into="origin")
            moved_after = take("replay", "origin")
        finally:
            await mq.disconnect()
        return {"first": first, "moved": moved, "left": left, "second": second, "third": third, "moved_after": moved_after}

    return in_vhost("replay", body)


def record_queue_rabbitmq() -> dict[str, Any]:
    """Record every broker scenario.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "publish": record_publish(),
        "topology": record_topology(),
        "consume": record_consume(),
        "dedup": record_dedup(),
        "dead_letter": record_dead_letter(),
        "retry": record_retry(),
        "replay": record_replay(),
    }
