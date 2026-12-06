"""Record the Python audit trail and transactional outbox for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/events.json``; the event store
lives in ``scripts/python_eventsourcing_fixtures.py``.

- ``entries``: ``new_entry`` / ``for_event`` on two audit tables (with and
  without ``AuditRequestMixin`` plus an ``actor_id`` / ``subject_id``),
  each entry's columns or its ``ValueError``;
- ``audit``: ``add_audited`` / ``update_audited`` / ``record_event`` /
  ``delete_audited`` on SQLite, with the rows after every step;
- ``outbox``: ``save_with_outbox`` and ``OutboxRelay.drain_once`` under a
  scripted ``publish`` and a scripted clock, with the rows after every step.

Marked on both sides: the audit row ids (``<id>``) and every
``created_at`` / ``updated_at`` the database fills (``<ts>``). Python
iterates a ``set`` to build the ``update`` diff, so its keys are sorted in
the dump. JSON columns are recorded as the text SQLite holds
(``json.dumps``) next to the parsed value.
"""

from __future__ import annotations

import asyncio
import datetime
import json
import uuid
from typing import Any, ClassVar
from unittest import mock

from sqlalchemy import String, Uuid, text
from sqlalchemy.ext.asyncio import async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.db.outbox as outbox_module
from tempest_fastapi_sdk import AppException, BaseModel
from tempest_fastapi_sdk.db.audit import (
    AuditActionEnum,
    AuditRequestContext,
    AuditRequestMixin,
    BaseAuditLogModel,
)
from tempest_fastapi_sdk.db.connection import AsyncDatabaseManager
from tempest_fastapi_sdk.db.outbox import BaseOutboxModel, OutboxRelay
from tempest_fastapi_sdk.db.repository import BaseRepository

T0: datetime.datetime = datetime.datetime(2026, 1, 2, 3, 4, 5, 123456, tzinfo=datetime.UTC)
"""The instant a :class:`Clock` starts at."""


class EvThing(BaseModel):
    """The audited business table."""

    __tablename__ = "ev_things"
    __audit_redact__: ClassVar[frozenset[str]] = frozenset({"secret"})

    name: Mapped[str] = mapped_column(String(50))
    secret: Mapped[str | None] = mapped_column(String(50), nullable=True)
    hashed_password: Mapped[str | None] = mapped_column(String(100), nullable=True)
    count: Mapped[int] = mapped_column(default=0)


EvThing.__name__ = "ThingModel"


class EvAuditLog(BaseAuditLogModel):
    """An audit table without the request mixin."""

    __tablename__ = "ev_audit_log"


EvAuditLog.__name__ = "AuditLogModel"


class EvRequestAuditLog(AuditRequestMixin, BaseAuditLogModel):
    """An audit table with the request mixin, an actor FK and a domain column."""

    __tablename__ = "ev_request_audit_log"

    actor_id: Mapped[uuid.UUID | None] = mapped_column(Uuid(), nullable=True)
    subject_id: Mapped[str | None] = mapped_column(String(64), nullable=True)


EvRequestAuditLog.__name__ = "RequestAuditLogModel"


class EvOutbox(BaseOutboxModel):
    """The outbox table."""

    __tablename__ = "ev_outbox"


def _iso(value: Any) -> Any:
    """A datetime as ``isoformat()`` in UTC; a UUID as text."""
    if isinstance(value, datetime.datetime):
        if value.tzinfo is None:
            value = value.replace(tzinfo=datetime.UTC)
        return value.astimezone(datetime.UTC).isoformat()
    if isinstance(value, uuid.UUID):
        return str(value)
    return value


AUDIT_ENTRY_COLUMNS: dict[str, list[str]] = {
    "plain": ["entity", "entity_id", "action", "actor", "changes", "context"],
    "request": [
        "event",
        "ip",
        "user_agent",
        "entity",
        "entity_id",
        "action",
        "actor",
        "changes",
        "context",
        "actor_id",
        "subject_id",
    ],
}
"""The columns a built entry is recorded by, per audit table."""

AUDIT_TABLES: dict[str, type[BaseAuditLogModel]] = {"plain": EvAuditLog, "request": EvRequestAuditLog}
"""Audit tables by the name a step uses."""


def _entry_options(options: dict[str, Any]) -> dict[str, Any]:
    """Turn the JSON options of a step into Python keyword arguments."""
    kwargs: dict[str, Any] = dict(options)
    if "request_context" in kwargs:
        kwargs["request_context"] = AuditRequestContext(**kwargs["request_context"])
    if kwargs.get("actor_id") is not None:
        kwargs["actor_id"] = uuid.UUID(kwargs["actor_id"])
    return kwargs


AUDIT_ENTRIES: list[dict[str, Any]] = [
    {
        "name": "plain_entry",
        "table": "plain",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "update",
        "changes": {"name": {"before": "a", "after": "b"}},
        "options": {"actor": "alice", "context": {"request_id": "r-1", "reason": "fix"}},
    },
    {
        "name": "plain_refuses_event",
        "table": "plain",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "create",
        "changes": {},
        "options": {"event": "x.y", "user_agent": "ua"},
    },
    {
        "name": "plain_refuses_actor_id",
        "table": "plain",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "create",
        "changes": {},
        "options": {"actor_id": "00000000-0000-0000-0000-000000000007"},
    },
    {
        "name": "context_and_ip",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "create",
        "changes": {},
        "options": {"ip": "1.2.3.4", "request_context": {"ip": "5.6.7.8", "user_agent": None}},
    },
    {
        "name": "event_too_long",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "event",
        "changes": {},
        "options": {"event": "é" * 129},
    },
    {
        "name": "event_at_the_limit",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "event",
        "changes": {},
        "options": {"event": "é" * 128},
    },
    {
        "name": "ip_too_long",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "create",
        "changes": {},
        "options": {"ip": "9" * 65},
    },
    {
        "name": "user_agent_truncated",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "create",
        "changes": {},
        "options": {"user_agent": "ç" * 600},
    },
    {
        "name": "request_entry",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "00000000-0000-0000-0000-000000000001",
        "action": "delete",
        "changes": {"before": {"n": 1.5, "tags": ["a", "ã"], "none": None}},
        "options": {
            "actor": "bob",
            "event": "thing.removed",
            "request_context": {"ip": "2001:db8::1", "user_agent": "Mozilla/5.0"},
            "actor_id": "00000000-0000-0000-0000-000000000007",
            "columns": {"subject_id": "s-1"},
        },
    },
    {
        "name": "reserved_columns",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "create",
        "changes": {},
        "options": {"columns": {"updated_at": "x", "actor": "x", "subject_id": "ok"}},
    },
    {
        "name": "unknown_columns",
        "table": "request",
        "call": "new_entry",
        "entity": "ThingModel",
        "entity_id": "1",
        "action": "create",
        "changes": {},
        "options": {"columns": {"zeta": 1, "tenant_id": "t"}},
    },
    {
        "name": "plain_event_refused",
        "table": "plain",
        "call": "for_event",
        "event": "export.requested",
        "entity": "ThingModel",
        "entity_id": "",
        "changes": None,
        "options": {},
    },
    {
        "name": "request_event",
        "table": "request",
        "call": "for_event",
        "event": "export.requested",
        "entity": "ThingModel",
        "entity_id": "",
        "changes": None,
        "options": {"actor": "carol", "ip": "10.0.0.1"},
    },
]
"""Audit entries built without a database."""


def _record_entries() -> list[dict[str, Any]]:
    """Build every entry of :data:`AUDIT_ENTRIES` and record it or its error."""
    recorded: list[dict[str, Any]] = []
    for case in AUDIT_ENTRIES:
        model: type[BaseAuditLogModel] = AUDIT_TABLES[case["table"]]
        try:
            if case["call"] == "new_entry":
                entry = model.new_entry(
                    entity=case["entity"],
                    entity_id=case["entity_id"],
                    action=AuditActionEnum(case["action"]),
                    changes=case["changes"],
                    **_entry_options(case["options"]),
                )
            else:
                entry = model.for_event(
                    case["event"],
                    entity=case["entity"],
                    entity_id=case["entity_id"],
                    changes=case["changes"],
                    **_entry_options(case["options"]),
                )
        except ValueError as exc:
            recorded.append({**case, "error": str(exc)})
            continue
        columns: dict[str, Any] = {
            column: _iso(getattr(entry, column)) for column in AUDIT_ENTRY_COLUMNS[case["table"]]
        }
        recorded.append({**case, "columns": columns})
    return recorded


THING_CREATED: str = "2026-01-02T03:04:05.123456+00:00"
"""``created_at`` / ``updated_at`` of every business row."""

THING_UPDATED: str = "2026-02-03T04:05:06+00:00"
"""``updated_at`` an audited update sets."""

AUDIT_STEPS: list[dict[str, Any]] = [
    {
        "op": "add_audited",
        "table": "request",
        "thing": {"id": 1001, "name": "café", "secret": "s1", "hashed_password": "h1", "count": 1},
        "options": {
            "actor": "alice",
            "event": "thing.created",
            "request_context": {"ip": "203.0.113.9", "user_agent": "curl/8"},
            "actor_id": "00000000-0000-0000-0000-000000000007",
            "columns": {"subject_id": "s-1001"},
        },
    },
    {
        "op": "update_audited",
        "table": "request",
        "id": 1001,
        "set": {"name": "chá", "secret": "s2", "count": 2, "updated_at": THING_UPDATED},
        "options": {"actor": "alice", "context": {"reason": "rename"}},
    },
    {
        "op": "update_audited",
        "table": "plain",
        "id": 1001,
        "set": {"hashed_password": None, "updated_at": "2026-03-04T05:06:07+00:00"},
        "options": {},
    },
    {
        "op": "record_event",
        "table": "request",
        "event": "export.requested",
        "subject": 1001,
        "changes": {"format": "csv"},
        "options": {"actor": "bob"},
    },
    {"op": "record_event", "table": "plain", "event": "x", "subject": None, "changes": None, "options": {}},
    {
        "op": "add_audited",
        "table": "plain",
        "thing": {"id": 1002, "name": "b", "secret": None, "hashed_password": None, "count": 0},
        "options": {"event": "nope"},
    },
    {
        "op": "add_audited",
        "table": "plain",
        "thing": {"id": 1001, "name": "dup", "secret": None, "hashed_password": None, "count": 0},
        "options": {"actor": "x"},
    },
    {"op": "delete_audited", "table": "plain", "id": 1001, "options": {"actor": "root"}},
]
"""The audited writes, in order."""


def _thing(values: dict[str, Any]) -> EvThing:
    """A business row with the pinned timestamps."""
    created: datetime.datetime = datetime.datetime.fromisoformat(THING_CREATED)
    return EvThing(
        id=uuid.UUID(int=values["id"]),
        name=values["name"],
        secret=values["secret"],
        hashed_password=values["hashed_password"],
        count=values["count"],
        created_at=created,
        updated_at=created,
    )


def _json_rows(rows: list[dict[str, Any]], *columns: str) -> list[dict[str, Any]]:
    """Return rows with their JSON columns parsed (text kept under ``<col>_text``)."""
    for row in rows:
        for column in columns:
            raw: Any = row[column]
            row[f"{column}_text"] = raw
            row[column] = None if raw is None else json.loads(raw)
    return rows


async def _dump(session: Any, table: str, order: str) -> list[dict[str, Any]]:
    """Every row of ``table`` as SQLite holds it."""
    result = await session.execute(text(f"SELECT * FROM {table} ORDER BY {order}"))  # noqa: S608
    return [dict(row._mapping) for row in result]


def _canonical_audit(rows: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Mark ids and timestamps, sort the keys of an ``update`` diff."""
    out: list[dict[str, Any]] = []
    for row in _json_rows(rows, "changes", "context"):
        row.pop("changes_text")
        row.pop("context_text")
        row["id"] = "<id>"
        row["created_at"] = "<ts>"
        row["updated_at"] = "<ts>"
        row["is_active"] = bool(row["is_active"])
        if row.get("actor_id") is not None:
            row["actor_id"] = str(uuid.UUID(hex=row["actor_id"]))
        if row["action"] == "update":
            row["changes"] = dict(sorted(row["changes"].items()))
        out.append(row)
    return out


async def _audit_rows(session: Any) -> dict[str, Any]:
    """The business and audit rows."""
    things: list[dict[str, Any]] = []
    for row in await _dump(session, "ev_things", "id"):
        things.append(
            {
                "id": str(uuid.UUID(hex=row["id"])),
                "name": row["name"],
                "secret": row["secret"],
                "hashed_password": row["hashed_password"],
                "count": row["count"],
                "is_active": bool(row["is_active"]),
            }
        )
    return {
        "things": things,
        "plain": _canonical_audit(await _dump(session, "ev_audit_log", "created_at, entity_id, action")),
        "request": _canonical_audit(
            await _dump(session, "ev_request_audit_log", "created_at, entity_id, action")
        ),
    }


async def _record_audit_steps(factory: Any) -> list[dict[str, Any]]:
    """Run :data:`AUDIT_STEPS` and record each result and the rows after it."""
    recorded: list[dict[str, Any]] = []
    for step in AUDIT_STEPS:
        async with factory() as session:
            repo = BaseRepository(session, model=EvThing, audit_model=AUDIT_TABLES[step["table"]])
            outcome: dict[str, Any]
            try:
                if step["op"] == "add_audited":
                    await repo.add_audited(_thing(step["thing"]), **_entry_options(step["options"]))
                elif step["op"] == "update_audited":
                    thing = await session.get(EvThing, uuid.UUID(int=step["id"]))
                    before = repo.snapshot(thing)
                    for key, value in step["set"].items():
                        if key == "updated_at":
                            value = datetime.datetime.fromisoformat(value)
                        setattr(thing, key, value)
                    await repo.update_audited(thing, before, **_entry_options(step["options"]))
                elif step["op"] == "record_event":
                    subject = (
                        None
                        if step["subject"] is None
                        else await session.get(EvThing, uuid.UUID(int=step["subject"]))
                    )
                    await repo.record_event(
                        step["event"],
                        subject=subject,
                        changes=step["changes"],
                        **_entry_options(step["options"]),
                    )
                else:
                    thing = await session.get(EvThing, uuid.UUID(int=step["id"]))
                    await repo.delete_audited(thing, **_entry_options(step["options"]))
                outcome = {"ok": True}
            except AppException as exc:
                outcome = {"status": exc.status_code, "code": exc.code, "message": exc.message}
            except ValueError as exc:
                outcome = {"value_error": str(exc)}
        async with factory() as session:
            recorded.append({**step, "outcome": outcome, "rows": await _audit_rows(session)})
    return recorded


class Clock:
    """A settable ``utcnow``."""

    def __init__(self) -> None:
        """Start at :data:`T0`."""
        self.now: datetime.datetime = T0

    def __call__(self) -> datetime.datetime:
        """The current instant."""
        return self.now


class Counter:
    """``uuid4`` drawing ``UUID(int=n)``, ``n`` from 1."""

    def __init__(self) -> None:
        """Start at 1."""
        self.n: int = 0

    def __call__(self) -> uuid.UUID:
        """The next id."""
        self.n += 1
        return uuid.UUID(int=self.n)


async def _outbox_rows(session: Any) -> list[dict[str, Any]]:
    """The outbox rows."""
    rows: list[dict[str, Any]] = []
    for row in _json_rows(await _dump(session, "ev_outbox", "id"), "payload"):
        rows.append(
            {
                "id": str(uuid.UUID(hex=row["id"])),
                "topic": row["topic"],
                "payload": row["payload"],
                "payload_text": row["payload_text"],
                "status": row["status"],
                "attempts": row["attempts"],
                "max_attempts": row["max_attempts"],
                "available_at": _iso(datetime.datetime.fromisoformat(row["available_at"])),
                "sent_at": None
                if row["sent_at"] is None
                else _iso(datetime.datetime.fromisoformat(row["sent_at"])),
                "last_error": row["last_error"],
            }
        )
    return rows


OUTBOX_STEPS: list[dict[str, Any]] = [
    {
        "op": "save",
        "thing": {"id": 2001, "name": "o1", "secret": None, "hashed_password": None, "count": 0},
        "event": {
            "id": 501,
            "topic": "things.created",
            "payload": {"id": 2001, "name": "é", "n": [1, 2.5], "nested": {"z": 1, "a": None}},
            "max_attempts": 3,
            "available_at": "2026-01-02T03:04:02+00:00",
        },
    },
    {
        "op": "save",
        "thing": {"id": 2002, "name": "o2", "secret": None, "hashed_password": None, "count": 0},
        "event": {
            "id": 502,
            "topic": "things.flaky",
            "payload": {"id": 2002},
            "max_attempts": 1,
            "available_at": "2026-01-02T03:04:03+00:00",
        },
    },
    {
        "op": "save",
        "thing": {"id": 2003, "name": "o3", "secret": None, "hashed_password": None, "count": 0},
        "event": {
            "id": 503,
            "topic": "things.ok",
            "payload": {},
            "max_attempts": 5,
            "available_at": "2026-01-02T03:04:04+00:00",
        },
    },
    {
        "op": "save",
        "thing": {"id": 2001, "name": "dup", "secret": None, "hashed_password": None, "count": 0},
        "event": {
            "id": 504,
            "topic": "things.created",
            "payload": {"dup": True},
            "max_attempts": 5,
            "available_at": "2026-01-02T03:04:04+00:00",
        },
    },
    {"op": "drain", "now": "2026-01-02T03:04:05+00:00", "fail": ["things.created", "things.flaky"], "batch_size": 100},
    {"op": "drain", "now": "2026-01-02T03:04:06+00:00", "fail": [], "batch_size": 100},
    {"op": "drain", "now": "2026-01-02T03:04:07.500000+00:00", "fail": ["things.created"], "batch_size": 100},
    {"op": "drain", "now": "2026-01-02T03:04:11.500000+00:00", "fail": [], "batch_size": 1},
    {"op": "drain", "now": "2026-01-02T03:05:00+00:00", "fail": [], "batch_size": 100},
]
"""The outbox writes and relay drains, in order."""


async def _record_outbox(db: AsyncDatabaseManager, factory: Any) -> list[dict[str, Any]]:
    """Run :data:`OUTBOX_STEPS`."""
    recorded: list[dict[str, Any]] = []
    clock = Clock()
    with mock.patch.object(outbox_module, "utcnow", clock):
        for step in OUTBOX_STEPS:
            outcome: dict[str, Any]
            if step["op"] == "save":
                spec = step["event"]
                event = EvOutbox.new_event(spec["topic"], spec["payload"], max_attempts=spec["max_attempts"])
                event.id = uuid.UUID(int=spec["id"])
                event.available_at = datetime.datetime.fromisoformat(spec["available_at"])
                async with factory() as session:
                    repo = BaseRepository(session, model=EvThing)
                    try:
                        await repo.save_with_outbox(_thing(step["thing"]), event)
                        outcome = {"ok": True}
                    except AppException as exc:
                        outcome = {"status": exc.status_code, "code": exc.code, "message": exc.message}
            else:
                clock.now = datetime.datetime.fromisoformat(step["now"])
                calls: list[dict[str, Any]] = []
                failing: list[str] = step["fail"]

                async def publish(event: EvOutbox, failing: list[str] = failing, calls: list[Any] = calls) -> None:
                    calls.append({"id": str(event.id), "topic": event.topic, "attempts": event.attempts})
                    if event.topic in failing:
                        raise RuntimeError(f"broker down for {event.topic}")

                relay = OutboxRelay(db, model=EvOutbox, publish=publish, batch_size=step["batch_size"])
                published = await relay.drain_once()
                outcome = {"published": published, "calls": calls}
            async with factory() as session:
                recorded.append({**step, "outcome": outcome, "rows": await _outbox_rows(session)})
    return recorded



async def _record() -> dict[str, Any]:
    """Record the audit and outbox parts on one SQLite database."""
    db = AsyncDatabaseManager("sqlite+aiosqlite://", poolclass=StaticPool)
    await db.connect()
    tables = [model.__table__ for model in (EvThing, EvAuditLog, EvRequestAuditLog, EvOutbox)]
    async with db.engine.begin() as connection:
        await connection.run_sync(lambda sync: BaseModel.metadata.create_all(sync, tables=tables))
    factory = async_sessionmaker(db.engine, expire_on_commit=False)
    try:
        return {
            "entries": _record_entries(),
            "audit": await _record_audit_steps(factory),
            "outbox": await _record_outbox(db, factory),
        }
    finally:
        await db.disconnect()


def record_events() -> dict[str, Any]:
    """Return the ``events.json`` fixture.

    Returns:
        dict[str, Any]: The audit entries and steps and the outbox steps.
    """
    return asyncio.run(_record())
