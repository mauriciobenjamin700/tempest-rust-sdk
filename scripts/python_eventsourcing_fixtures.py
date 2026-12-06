"""Record the Python SQL event store for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/eventsourcing.json``.

``steps`` runs ``SqlEventStore`` appends (every expected-version case),
reads, snapshots and the outbox rows it writes, then an
``AggregateRepository`` with ``snapshot_every=2`` and a ``ProjectionRunner``
on ``SqlCheckpointStore``, recording each outcome, the stream, snapshot
and checkpoint tables after it and, once at the end, the event log and the
outbox in full. ``uuid4`` of the store, outbox and projection modules draws
``UUID(int=n)`` from one counter and ``utcnow`` is pinned, so ids and
timestamps are compared as they are. Each recorded event keeps
``to_payload()`` and its ``json.dumps`` text, compared byte for byte.
``crc32`` / ``lock_keys`` pin the Postgres advisory lock key.
"""

from __future__ import annotations

import asyncio
import datetime
import json
import uuid
import zlib
from typing import Any, ClassVar
from unittest import mock

from sqlalchemy.ext.asyncio import async_sessionmaker
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.db.outbox as outbox_module
import tempest_fastapi_sdk.eventsourcing.projection as projection_module
import tempest_fastapi_sdk.eventsourcing.sql as sql_module
from tempest_fastapi_sdk import AppException, BaseModel
from tempest_fastapi_sdk.db.connection import AsyncDatabaseManager
from tempest_fastapi_sdk.eventsourcing import (
    Aggregate,
    AggregateRepository,
    BaseEventModel,
    BaseEventSnapshotModel,
    BaseEventStreamModel,
    BaseProjectionCheckpointModel,
    DomainEvent,
    EventMetadata,
    EventRegistry,
    ProjectionRunner,
    SqlCheckpointStore,
    SqlEventStore,
    StreamStateEnum,
)

from python_events_fixtures import Clock, Counter, EvOutbox, _dump, _iso, _json_rows, _outbox_rows

class EvEvent(BaseEventModel):
    """The event log."""

    __tablename__ = "ev_events"


class EvStream(BaseEventStreamModel):
    """The stream table."""

    __tablename__ = "ev_event_streams"


class EvSnapshot(BaseEventSnapshotModel):
    """The snapshot table."""

    __tablename__ = "ev_event_snapshots"


class EvCheckpoint(BaseProjectionCheckpointModel):
    """The checkpoint table."""

    __tablename__ = "ev_checkpoints"


class OrderPlaced(DomainEvent):
    """An order was placed."""

    event_type: ClassVar[str] = "order.placed"
    order_id: str
    total_cents: int
    items: list[str]
    note: str | None = None


class OrderShipped(DomainEvent):
    """An order was shipped."""

    event_type: ClassVar[str] = "order.shipped"
    order_id: str
    carrier: str


class OrderCancelled(DomainEvent):
    """An order was cancelled; only the writer registry knows it."""

    event_type: ClassVar[str] = "order.cancelled"
    order_id: str
    reason: str


EVENT_CLASSES: dict[str, type[DomainEvent]] = {
    "placed": OrderPlaced,
    "shipped": OrderShipped,
    "cancelled": OrderCancelled,
}
"""Event kinds a step names, to their class."""


class Order(Aggregate):
    """The aggregate the repository steps load and save."""

    def __init__(self, aggregate_id: str) -> None:
        """Create an empty order."""
        super().__init__(aggregate_id)
        self.status: str = "new"
        self.total_cents: int = 0
        self.shipments: int = 0

    def apply(self, event: DomainEvent) -> None:
        """Fold one event."""
        if isinstance(event, OrderPlaced):
            self.status = "placed"
            self.total_cents = event.total_cents
        elif isinstance(event, OrderShipped):
            self.status = "shipped"
            self.shipments += 1

    def snapshot(self) -> dict[str, Any]:
        """The state as JSON."""
        return {"status": self.status, "total_cents": self.total_cents, "shipments": self.shipments}

    def restore(self, state: dict[str, Any]) -> None:
        """Restore from :meth:`snapshot`."""
        self.status = state["status"]
        self.total_cents = state["total_cents"]
        self.shipments = state["shipments"]

    def view(self) -> dict[str, Any]:
        """What the fixture records of an order."""
        return {"version": self.version, **self.snapshot(), "pending": len(self.pending_events)}


def _event(spec: dict[str, Any]) -> DomainEvent:
    """Build the event a step names."""
    return EVENT_CLASSES[spec["kind"]](**spec["data"])


def _expected(value: Any) -> int | StreamStateEnum:
    """A step's expected version."""
    return StreamStateEnum(value) if isinstance(value, str) else value


def _recorded(event: Any) -> dict[str, Any]:
    """A recorded event as the fixture holds it."""
    payload: dict[str, Any] = event.to_payload()
    return {"payload": payload, "payload_text": json.dumps(payload)}


RECORDED_AT: datetime.datetime = datetime.datetime(2026, 1, 2, 3, 4, 5, 120000, tzinfo=datetime.UTC)
"""The pinned ``utcnow`` of the store: ``.120000`` tells ``isoformat`` from RFC 3339's ``.120``."""

ES_STEPS: list[dict[str, Any]] = [
    {
        "op": "append",
        "stream": "order-1",
        "events": [{"kind": "placed", "data": {"order_id": "1", "total_cents": 990, "items": ["pão", "café"]}}],
        "expected": "no_stream",
        "metadata": {"correlation_id": "c-1", "causation_id": "k-1", "extra": {"tenant": "t", "n": 1}},
    },
    {
        "op": "append",
        "stream": "order-1",
        "events": [{"kind": "shipped", "data": {"order_id": "1", "carrier": "dhl"}}],
        "expected": 0,
        "metadata": None,
    },
    {
        "op": "append",
        "stream": "order-1",
        "events": [{"kind": "shipped", "data": {"order_id": "1", "carrier": "ups"}}],
        "expected": 0,
        "metadata": None,
    },
    {
        "op": "append",
        "stream": "order-1",
        "events": [{"kind": "placed", "data": {"order_id": "1", "total_cents": 1, "items": []}}],
        "expected": "no_stream",
        "metadata": None,
    },
    {
        "op": "append",
        "stream": "order-2",
        "events": [
            {"kind": "placed", "data": {"order_id": "2", "total_cents": 5, "items": ["x"], "note": "gift"}},
            {"kind": "shipped", "data": {"order_id": "2", "carrier": "fedex"}},
        ],
        "expected": "any",
        "metadata": {"correlation_id": None, "causation_id": "k-2", "extra": {}},
    },
    {
        "op": "append",
        "stream": "order-2",
        "events": [{"kind": "shipped", "data": {"order_id": "2", "carrier": "dhl"}}],
        "expected": "any",
        "metadata": None,
    },
    {
        "op": "append",
        "stream": "order-3",
        "events": [{"kind": "placed", "data": {"order_id": "3", "total_cents": 7, "items": []}}],
        "expected": "exists",
        "metadata": None,
    },
    {"op": "append", "stream": "order-3", "events": [], "expected": "any", "metadata": None},
    {
        "op": "append",
        "stream": "order-3",
        "events": [{"kind": "placed", "data": {"order_id": "3", "total_cents": 7, "items": []}}],
        "expected": -1,
        "metadata": None,
    },
    {
        "op": "append",
        "stream": "order-4",
        "events": [{"kind": "cancelled", "data": {"order_id": "4", "reason": "late"}}],
        "expected": "no_stream",
        "metadata": None,
    },
    {
        "op": "append",
        "stream": "order-2",
        "events": [{"kind": "placed", "data": {"order_id": "2", "total_cents": 9, "items": []}}],
        "expected": 2,
        "metadata": None,
    },
    {"op": "read_stream", "stream": "order-2", "from_version": None, "backwards": False, "limit": None},
    {"op": "read_stream", "stream": "order-2", "from_version": None, "backwards": True, "limit": None},
    {"op": "read_stream", "stream": "order-2", "from_version": 1, "backwards": False, "limit": 2},
    {"op": "read_stream", "stream": "order-2", "from_version": 1, "backwards": True, "limit": 1},
    {"op": "read_stream", "stream": "order-2", "from_version": None, "backwards": False, "limit": 0},
    {"op": "read_stream", "stream": "missing", "from_version": None, "backwards": False, "limit": None},
    {"op": "read_stream", "stream": "order-4", "from_version": None, "backwards": False, "limit": None},
    {"op": "read_all", "after_position": None, "limit": 500},
    {"op": "read_all", "after_position": 2, "limit": 2},
    {"op": "read_all", "after_position": 99, "limit": 500},
    {"op": "stream_version", "stream": "order-2"},
    {"op": "stream_version", "stream": "missing"},
    {"op": "save_snapshot", "stream": "order-1", "version": 1, "state": {"status": "shipped", "n": [1, 2]}},
    {"op": "save_snapshot", "stream": "order-1", "version": 0, "state": {"status": "placed"}},
    {"op": "load_snapshot", "stream": "order-1"},
    {"op": "save_snapshot", "stream": "order-1", "version": 1, "state": {"status": "again"}},
    {"op": "load_snapshot", "stream": "order-1"},
    {"op": "load_snapshot", "stream": "missing"},
    {"op": "snapshot_unconfigured"},
    {"op": "aggregate_new", "id": "9", "commands": ["place", "ship"]},
    {"op": "aggregate_load", "id": "9"},
    {"op": "aggregate_command", "id": "9", "commands": ["ship"]},
    {"op": "aggregate_load", "id": "9"},
    {"op": "aggregate_command", "id": "9", "commands": ["ship", "ship"]},
    {"op": "aggregate_load", "id": "9"},
    {"op": "aggregate_load", "id": "404"},
    {"op": "aggregate_stale", "id": "9"},
    {"op": "project", "fail_at": None, "batch_size": 1},
    {"op": "project", "fail_at": 4, "batch_size": 3},
    {"op": "project", "fail_at": 4, "batch_size": 3},
    {"op": "project", "fail_at": None, "batch_size": 3},
    {"op": "project", "fail_at": None, "batch_size": 3},
    {"op": "project", "fail_at": None, "batch_size": 3},
]
"""The event store steps, in order."""


def _registries() -> tuple[EventRegistry, EventRegistry]:
    """The writer registry (all three types) and the reader (no cancel)."""
    return (
        EventRegistry(OrderPlaced, OrderShipped, OrderCancelled),
        EventRegistry(OrderPlaced, OrderShipped),
    )


def _command(order: Order, command: str) -> None:
    """Record the event a command decides on."""
    if command == "place":
        order.record(OrderPlaced(order_id=order.aggregate_id, total_cents=4200, items=["a"]))
    else:
        order.record(OrderShipped(order_id=order.aggregate_id, carrier="post"))


async def _es_step(
    step: dict[str, Any],
    store: SqlEventStore,
    reader: SqlEventStore,
    bare: SqlEventStore,
    orders: AggregateRepository[Order],
    checkpoints: SqlCheckpointStore,
) -> dict[str, Any]:
    """Run one event store step and return its outcome."""
    op: str = step["op"]
    if op == "append":
        metadata = None if step["metadata"] is None else EventMetadata(**step["metadata"])
        result = await store.append(
            step["stream"],
            [_event(spec) for spec in step["events"]],
            expected_version=_expected(step["expected"]),
            metadata=metadata,
        )
        return {"version": result.version, "position": result.position, "event_ids": [str(i) for i in result.event_ids]}
    if op == "read_stream":
        events = await reader.read_stream(
            step["stream"], from_version=step["from_version"], backwards=step["backwards"], limit=step["limit"]
        )
        return {"events": [_recorded(event) for event in events]}
    if op == "read_all":
        events = await reader.read_all(after_position=step["after_position"], limit=step["limit"])
        return {"events": [_recorded(event) for event in events]}
    if op == "stream_version":
        return {"version": await store.stream_version(step["stream"])}
    if op == "save_snapshot":
        await store.save_snapshot(step["stream"], version=step["version"], state=step["state"])
        return {"ok": True}
    if op == "load_snapshot":
        snapshot = await store.load_snapshot(step["stream"])
        if snapshot is None:
            return {"snapshot": None}
        return {"snapshot": {"stream_id": snapshot.stream_id, "version": snapshot.version, "state": snapshot.state}}
    if op == "snapshot_unconfigured":
        try:
            await bare.load_snapshot("order-1")
        except RuntimeError as exc:
            return {"runtime_error": str(exc)}
        return {"ok": True}
    if op == "aggregate_new":
        order = Order(step["id"])
        for command in step["commands"]:
            _command(order, command)
        result = await orders.save(order)
        return {"saved": None if result is None else result.version, "order": order.view()}
    if op in ("aggregate_command", "aggregate_stale"):
        order = await orders.load(step["id"])
        assert order is not None
        if op == "aggregate_stale":
            order.version = 0
            _command(order, "ship")
            try:
                await orders.save(order)
            except AppException as exc:
                return {"status": exc.status_code, "code": exc.code, "message": exc.message, "details": exc.details, "order": order.view()}
            return {"ok": True}
        for command in step["commands"]:
            _command(order, command)
        result = await orders.save(order)
        return {"saved": None if result is None else result.version, "order": order.view()}
    if op == "aggregate_load":
        order = await orders.load(step["id"])
        return {"order": None if order is None else order.view()}
    handled: list[int] = []

    async def handler(event: Any, fail_at: int | None = step["fail_at"]) -> None:
        if event.position == fail_at:
            raise RuntimeError("projection failed")
        handled.append(event.position)

    runner = ProjectionRunner(
        reader, name="orders", handler=handler, checkpoints=checkpoints, batch_size=step["batch_size"]
    )
    try:
        processed: int | None = await runner.run_once()
        error: str | None = None
    except RuntimeError as exc:
        processed = None
        error = str(exc)
    return {"processed": processed, "error": error, "handled": handled, "checkpoint": await checkpoints.load("orders")}


async def _es_rows(session: Any) -> dict[str, Any]:
    """The event store tables."""
    events: list[dict[str, Any]] = []
    for row in _json_rows(await _dump(session, "ev_events", "position"), "data", "extra"):
        events.append(
            {
                "id": str(uuid.UUID(hex=row["id"])),
                "position": row["position"],
                "stream_id": row["stream_id"],
                "version": row["version"],
                "event_type": row["event_type"],
                "data": row["data"],
                "data_text": row["data_text"],
                "correlation_id": row["correlation_id"],
                "causation_id": row["causation_id"],
                "extra": row["extra"],
                "recorded_at": _iso(datetime.datetime.fromisoformat(row["recorded_at"])),
            }
        )
    streams = [
        {"id": str(uuid.UUID(hex=row["id"])), "stream_id": row["stream_id"], "version": row["version"]}
        for row in await _dump(session, "ev_event_streams", "stream_id")
    ]
    snapshots = [
        {
            "id": str(uuid.UUID(hex=row["id"])),
            "stream_id": row["stream_id"],
            "version": row["version"],
            "state": json.loads(row["state"]),
        }
        for row in await _dump(session, "ev_event_snapshots", "stream_id")
    ]
    checkpoints = [
        {"id": str(uuid.UUID(hex=row["id"])), "name": row["name"], "position": row["position"]}
        for row in await _dump(session, "ev_checkpoints", "name")
    ]
    return {
        "events": events,
        "streams": streams,
        "snapshots": snapshots,
        "outbox": await _outbox_rows(session),
        "checkpoints": checkpoints,
    }


async def _record_eventsourcing(
    db: AsyncDatabaseManager, factory: Any
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    """Run :data:`ES_STEPS` with pinned ids and clock.

    Every step keeps its outcome, the small tables and the row counts; the
    event log and the outbox, which only grow, are returned in full once,
    after the last step.
    """
    counter = Counter()
    clock = Clock()
    clock.now = RECORDED_AT
    writer, reading = _registries()
    patches = [
        mock.patch.object(sql_module, "uuid4", counter),
        mock.patch.object(sql_module, "utcnow", clock),
        mock.patch.object(outbox_module, "uuid4", counter),
        mock.patch.object(outbox_module, "utcnow", clock),
        mock.patch.object(projection_module, "uuid4", counter),
    ]
    for patch in patches:
        patch.start()
    try:
        store = SqlEventStore(
            db,
            registry=writer,
            event_model=EvEvent,
            stream_model=EvStream,
            snapshot_model=EvSnapshot,
            outbox_model=EvOutbox,
        )
        reader = SqlEventStore(db, registry=reading, event_model=EvEvent, stream_model=EvStream)
        bare = SqlEventStore(db, registry=reading, event_model=EvEvent, stream_model=EvStream)
        orders: AggregateRepository[Order] = AggregateRepository(
            store, Order, stream_prefix="agg-", snapshot_every=2
        )
        checkpoints = SqlCheckpointStore(db, model=EvCheckpoint)
        recorded: list[dict[str, Any]] = []
        for step in ES_STEPS:
            try:
                outcome = await _es_step(step, store, reader, bare, orders, checkpoints)
            except AppException as exc:
                outcome = {"status": exc.status_code, "code": exc.code, "message": exc.message, "details": exc.details}
            except ValueError as exc:
                outcome = {"value_error": str(exc)}
            except LookupError as exc:
                outcome = {"lookup_error": str(exc)}
            async with factory() as session:
                rows = await _es_rows(session)
            recorded.append(
                {
                    **step,
                    "outcome": outcome,
                    "streams": rows["streams"],
                    "snapshots": rows["snapshots"],
                    "checkpoints": rows["checkpoints"],
                    "event_count": len(rows["events"]),
                    "outbox_count": len(rows["outbox"]),
                }
            )
        return recorded, rows
    finally:
        for patch in patches:
            patch.stop()


def _lock_keys() -> dict[str, Any]:
    """The advisory lock keys and CRC-32 vectors."""
    samples: list[str] = ["", "a", "abc", "tempest", "çãé", "123456789"]
    return {
        "crc32": {sample: zlib.crc32(sample.encode()) for sample in samples},
        "lock_keys": {
            table: zlib.crc32(f"tempest_fastapi_sdk.eventsourcing:{table}".encode())
            for table in ("ev_events", "events", "event_log")
        },
    }


async def _record() -> dict[str, Any]:
    """Record the event store on its own SQLite database."""
    db = AsyncDatabaseManager("sqlite+aiosqlite://", poolclass=StaticPool)
    await db.connect()
    tables = [model.__table__ for model in (EvOutbox, EvEvent, EvStream, EvSnapshot, EvCheckpoint)]
    async with db.engine.begin() as connection:
        await connection.run_sync(lambda sync: BaseModel.metadata.create_all(sync, tables=tables))
    factory = async_sessionmaker(db.engine, expire_on_commit=False)
    try:
        steps, rows = await _record_eventsourcing(db, factory)
        return {"steps": steps, "rows": rows, **_lock_keys()}
    finally:
        await db.disconnect()


def record_eventsourcing() -> dict[str, Any]:
    """Return the ``eventsourcing.json`` fixture.

    Returns:
        dict[str, Any]: The event store steps, the final tables and the
        lock keys.
    """
    return asyncio.run(_record())
