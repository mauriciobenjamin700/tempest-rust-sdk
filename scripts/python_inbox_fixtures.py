"""Record the Python webhook inbox and integrity-error parser.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/inbox.json``:

- ``inbox``: :data:`INBOX_STEPS`, in order, over a SQLite file with a
  ``wh_events`` table, a ``WebhookInbox`` of ``max_attempts=2`` and
  ``backoff_base_seconds=0``. Each step records its result (event ids
  replaced by their ``external_id``) and the table afterwards: per row
  ``[provider, external_id, event_type, payload, status, attempts,
  max_attempts, last_error, started_at is set, processed_at is set]``,
  ordered by ``external_id``. A ``ValueError`` is ``{"error":
  "ValueError"}``.
- ``messages``: ``parse_integrity_error`` over the driver messages that
  ``tests/db/test_integrity.py`` captured from Postgres 16 and SQLite.
- ``merged``: ``parse_integrity_error`` over a stand-in Postgres error
  carrying structured fields (``sqlstate``, ``detail``,
  ``constraint_name``, ``table_name``, ``column_name``).
- ``sqlite``: real SQLite violations of :data:`SQLITE_SCHEMA`, each with
  its ``parse_integrity_error`` and ``describe_database_error``.

A failure is ``{kind, constraint, table, columns, column, message}``.
"""

from __future__ import annotations

import asyncio
import tempfile
from datetime import timedelta
from pathlib import Path
from typing import Any
from uuid import UUID, uuid4

from sqlalchemy import select, text, update
from sqlalchemy.exc import IntegrityError
from sqlalchemy.ext.asyncio import AsyncSession, create_async_engine

from tempest_fastapi_sdk.db.connection import AsyncDatabaseManager
from tempest_fastapi_sdk.db.integrity import (
    IntegrityFailure,
    describe_database_error,
    parse_integrity_error,
)
from tempest_fastapi_sdk.db.webhook_inbox import (
    BaseWebhookEventModel,
    WebhookInbox,
    make_webhook_event_model,
)
from tempest_fastapi_sdk.utils.datetime import utcnow

WhEventModel: type[BaseWebhookEventModel] = make_webhook_event_model(
    tablename="wh_events", class_name="WhEventModel"
)

MESSAGES: dict[str, str] = {
    "pg_unique": (
        "<class 'asyncpg.exceptions.UniqueViolationError'>: duplicate key "
        'value violates unique constraint "users_email_key"\n'
        "DETAIL:  Key (email)=(a@x.com) already exists."
    ),
    "pg_unique_composite": (
        "<class 'asyncpg.exceptions.UniqueViolationError'>: duplicate key "
        'value violates unique constraint "users_name_pair_key"\n'
        "DETAIL:  Key (nickname, age)=(ann, 30) already exists."
    ),
    "pg_not_null": (
        "<class 'asyncpg.exceptions.NotNullViolationError'>: null value in "
        'column "email" of relation "users" violates not-null constraint\n'
        "DETAIL:  Failing row contains (4, null, dan, 20)."
    ),
    "pg_check": (
        "<class 'asyncpg.exceptions.CheckViolationError'>: new row for "
        'relation "users" violates check constraint "users_age_check"\n'
        "DETAIL:  Failing row contains (5, e@x.com, eve, 5)."
    ),
    "pg_foreign_key": (
        "<class 'asyncpg.exceptions.ForeignKeyViolationError'>: insert or "
        'update on table "orders" violates foreign key constraint '
        '"orders_user_id_fkey"\n'
        'DETAIL:  Key (user_id)=(9999) is not present in table "users".'
    ),
    "sqlite_unique": "UNIQUE constraint failed: users.email",
    "sqlite_unique_composite": "UNIQUE constraint failed: users.nickname, users.age",
    "sqlite_not_null": "NOT NULL constraint failed: users.email",
    "sqlite_check": "CHECK constraint failed: age >= 18",
    "sqlite_foreign_key": "FOREIGN KEY constraint failed",
    "unknown": "database is locked",
    "empty": "",
}
"""Driver messages, copied from ``tests/db/test_integrity.py`` of the SDK."""

MERGED: dict[str, dict[str, str]] = {
    "translated_unique": {
        "message": 'doppelter Schlüsselwert verletzt Unique-Constraint "users_email_key"',
        "sqlstate": "23505",
        "detail": "Schlüssel »(email)=(a@x.com)« existiert bereits.",
        "constraint_name": "users_email_key",
        "table_name": "users",
    },
    "unique_with_detail": {
        "message": 'duplicate key value violates unique constraint "users_email_key"',
        "sqlstate": "23505",
        "detail": "Key (email)=(a@x.com) already exists.",
        "constraint_name": "users_email_key",
        "table_name": "users",
    },
    "not_null_column": {
        "message": "something the parser cannot read",
        "sqlstate": "23502",
        "table_name": "users",
        "column_name": "email",
    },
    "unknown_sqlstate": {
        "message": 'new row for relation "users" violates check constraint "users_age_check"',
        "sqlstate": "99999",
    },
}
"""Stand-in Postgres errors: the sentence and the structured fields."""

SQLITE_SCHEMA: list[str] = [
    "CREATE TABLE it_users (id INTEGER PRIMARY KEY, email VARCHAR(60) NOT NULL UNIQUE, "
    "nickname VARCHAR(30), age INTEGER CHECK (age >= 18), "
    "score INTEGER CONSTRAINT score_positive CHECK (score > 0), UNIQUE (nickname, age))",
    "CREATE TABLE it_orders (id INTEGER PRIMARY KEY, "
    "user_id INTEGER NOT NULL REFERENCES it_users(id))",
    "INSERT INTO it_users (id, email, nickname, age, score) VALUES (1, 'a@x.com', 'ann', 30, 1)",
]
"""The SQLite tables the violations run against."""

SQLITE_VIOLATIONS: dict[str, str] = {
    "unique": "INSERT INTO it_users (email, nickname, age, score) VALUES ('a@x.com', 'bob', 20, 1)",
    "unique_composite": (
        "INSERT INTO it_users (email, nickname, age, score) VALUES ('b@x.com', 'ann', 30, 1)"
    ),
    "not_null": "INSERT INTO it_users (email, nickname, age, score) VALUES (NULL, 'cid', 20, 1)",
    "check_unnamed": (
        "INSERT INTO it_users (email, nickname, age, score) VALUES ('c@x.com', 'dan', 5, 1)"
    ),
    "check_named": (
        "INSERT INTO it_users (email, nickname, age, score) VALUES ('d@x.com', 'eve', 20, 0)"
    ),
    "foreign_key": "INSERT INTO it_orders (user_id) VALUES (9999)",
}
"""One statement per violation, run in order and each rejected."""

INBOX_STEPS: list[str] = [
    "record_a",
    "record_a_again",
    "record_empty_provider",
    "record_b_c",
    "claim_missing",
    "process_a_ok",
    "process_a_again",
    "process_b_fails",
    "process_b_fails_again",
    "fail_not_processing",
    "claim_c",
    "reclaim_c_readmitted",
    "claim_c_again",
    "reclaim_c_failed",
    "record_d_e",
    "drain",
    "backoff_hides_f",
    "due_limit",
]
"""The inbox steps, in order."""


def failure_json(failure: IntegrityFailure) -> dict[str, Any]:
    """A failure as recorded.

    Args:
        failure (IntegrityFailure): The parsed failure.

    Returns:
        dict[str, Any]: Its fields and ``column``.
    """
    return {
        "kind": failure.kind.value,
        "constraint": failure.constraint,
        "table": failure.table,
        "columns": list(failure.columns),
        "column": failure.column,
        "message": failure.message,
    }


class _StandInError(Exception):
    """An ``asyncpg``-shaped error: the attributes, not the import."""

    def __init__(self, message: str, fields: dict[str, str]) -> None:
        """Build the error.

        Args:
            message (str): The sentence.
            fields (dict[str, str]): The structured fields.
        """
        super().__init__(message)
        for name, value in fields.items():
            setattr(self, name, value)


def _record_merged() -> dict[str, Any]:
    """Parse every stand-in error.

    Returns:
        dict[str, Any]: Per case, its input and the failure.
    """
    recorded: dict[str, Any] = {}
    for name, case in MERGED.items():
        fields: dict[str, str] = {key: value for key, value in case.items() if key != "message"}
        error = IntegrityError("INSERT", {}, _StandInError(case["message"], fields))
        recorded[name] = {"input": case, "failure": failure_json(parse_integrity_error(error))}
    return recorded


async def _record_sqlite(directory: Path) -> dict[str, Any]:
    """Run every SQLite violation.

    Args:
        directory (Path): Where the database file goes.

    Returns:
        dict[str, Any]: The schema and, per violation, its statement,
        failure and description.
    """
    db = AsyncDatabaseManager(f"sqlite+aiosqlite:///{directory / 'integrity.db'}")
    await db.connect()
    async with db.get_session_context() as session:
        for statement in SQLITE_SCHEMA:
            await session.execute(text(statement))
    recorded: dict[str, Any] = {}
    for name, statement in SQLITE_VIOLATIONS.items():
        try:
            async with db.get_session_context() as session:
                await session.execute(text(statement))
        except IntegrityError as error:
            recorded[name] = {
                "statement": statement,
                "failure": failure_json(parse_integrity_error(error)),
                "describe": describe_database_error(error),
            }
    await db.disconnect()
    return recorded


async def _table(session: AsyncSession) -> list[list[Any]]:
    """The inbox table, ordered by ``external_id``.

    Args:
        session (AsyncSession): An open session.

    Returns:
        list[list[Any]]: One row per event.
    """
    rows = (
        await session.execute(select(WhEventModel).order_by(WhEventModel.external_id))
    ).scalars()
    return [
        [
            row.provider,
            row.external_id,
            row.event_type,
            row.payload,
            row.status,
            row.attempts,
            row.max_attempts,
            row.last_error,
            row.started_at is not None,
            row.processed_at is not None,
        ]
        for row in rows
    ]


async def _ok(_event: Any, _session: AsyncSession) -> None:
    """A handler that succeeds.

    Args:
        _event (Any): The event.
        _session (AsyncSession): The handler's session.
    """


async def _boom(_event: Any, _session: AsyncSession) -> None:
    """A handler that fails.

    Args:
        _event (Any): The event.
        _session (AsyncSession): The handler's session.

    Raises:
        RuntimeError: Always.
    """
    raise RuntimeError("boom")


async def _fails_on_e(event: Any, session: AsyncSession) -> None:
    """A handler that fails for ``evt-e`` only.

    Args:
        event (Any): The event.
        session (AsyncSession): The handler's session.

    Raises:
        RuntimeError: For ``evt-e``.
    """
    if event.external_id == "evt-e":
        raise RuntimeError("bad payload")


class _Ids:
    """Event ids by ``external_id``, and back."""

    def __init__(self) -> None:
        """Start empty."""
        self.by_external: dict[str, UUID] = {}

    def keep(self, external_id: str, event_id: UUID | None) -> str | None:
        """Remember an id and name it.

        Args:
            external_id (str): The event's external id.
            event_id (UUID | None): The id ``record`` returned.

        Returns:
            str | None: ``external_id`` when recorded, else ``None``.
        """
        if event_id is None:
            return None
        self.by_external[external_id] = event_id
        return external_id

    def name(self, event_id: UUID) -> str:
        """The external id of an event id.

        Args:
            event_id (UUID): The event id.

        Returns:
            str: Its external id.
        """
        return next(key for key, value in self.by_external.items() if value == event_id)


async def _age_claim(db: AsyncDatabaseManager, event_id: UUID) -> None:
    """Move a claim one hour into the past, so it is stale.

    Args:
        db (AsyncDatabaseManager): The database.
        event_id (UUID): The claimed event.
    """
    async with db.get_session_context() as session:
        await session.execute(
            update(WhEventModel)
            .where(WhEventModel.id == event_id)
            .values(started_at=utcnow() - timedelta(hours=1))
        )


async def _step(
    db: AsyncDatabaseManager, inbox: WebhookInbox[Any], step: str, ids: _Ids
) -> Any:
    """Run one inbox step.

    Args:
        db (AsyncDatabaseManager): The database.
        inbox (WebhookInbox[Any]): The inbox.
        step (str): The step name.
        ids (_Ids): The ids seen so far.

    Returns:
        Any: The step's result.
    """
    payload: dict[str, Any] = {"amount": 10, "tags": ["a"]}
    if step in {"record_a", "record_a_again"}:
        return ids.keep("evt-a", await inbox.record("stripe", "evt-a", "charge.paid", payload))
    if step == "record_empty_provider":
        return await inbox.record("", "evt-z", "charge.paid", payload)
    if step in {"record_b_c", "record_d_e"}:
        names: list[str] = ["evt-b", "evt-c"] if step == "record_b_c" else ["evt-d", "evt-e"]
        return [
            ids.keep(name, await inbox.record("stripe", name, "invoice.paid", {"n": name}))
            for name in names
        ]
    if step == "claim_missing":
        return await inbox.claim(uuid4())
    if step in {"process_a_ok", "process_a_again"}:
        return _status(await inbox.process(ids.by_external["evt-a"], _ok))
    if step in {"process_b_fails", "process_b_fails_again"}:
        return _status(await inbox.process(ids.by_external["evt-b"], _boom))
    if step == "fail_not_processing":
        return _status(await inbox.fail(ids.by_external["evt-c"], "nope"))
    if step in {"claim_c", "claim_c_again"}:
        claimed = await inbox.claim(ids.by_external["evt-c"])
        return None if claimed is None else claimed.external_id
    if step in {"reclaim_c_readmitted", "reclaim_c_failed"}:
        await _age_claim(db, ids.by_external["evt-c"])
        return _report(await inbox.reclaim_stale(), ids)
    if step == "drain":
        return _report(await inbox.drain_once(_fails_on_e), ids)
    if step == "backoff_hides_f":
        slow: WebhookInbox[Any] = WebhookInbox(db, model=WhEventModel, backoff_base_seconds=60)
        ids.keep("evt-f", await slow.record("stripe", "evt-f", "x", {}))
        outcome = _status(await slow.process(ids.by_external["evt-f"], _boom))
        due: list[str] = [ids.name(event_id) for event_id in await slow.due()]
        return {"outcome": outcome, "due": due}
    if step == "due_limit":
        ids.keep("evt-g", await inbox.record("stripe", "evt-g", "x", {}))
        ids.keep("evt-h", await inbox.record("stripe", "evt-h", "x", {}))
        return [ids.name(event_id) for event_id in await inbox.due(limit=1)]
    raise AssertionError(step)


def _status(status: Any) -> str | None:
    """A status as its value.

    Args:
        status (Any): A ``WebhookEventStatusEnum`` or ``None``.

    Returns:
        str | None: Its value.
    """
    return None if status is None else status.value


def _report(report: Any, ids: _Ids) -> dict[str, list[str]]:
    """A drain report by external id.

    Args:
        report (Any): The ``InboxDrainReport``.
        ids (_Ids): The ids seen so far.

    Returns:
        dict[str, list[str]]: Each list, named.
    """
    return {
        key: [ids.name(event_id) for event_id in getattr(report, key)]
        for key in ("processed", "retrying", "failed", "skipped")
    }


async def _record_inbox(directory: Path) -> list[dict[str, Any]]:
    """Run every inbox step.

    Args:
        directory (Path): Where the database file goes.

    Returns:
        list[dict[str, Any]]: Per step, its result and the table.
    """
    db = AsyncDatabaseManager(f"sqlite+aiosqlite:///{directory / 'inbox.db'}")
    await db.connect()
    engine = create_async_engine(f"sqlite+aiosqlite:///{directory / 'inbox.db'}")
    async with engine.begin() as connection:
        await connection.run_sync(
            WhEventModel.metadata.create_all, tables=[WhEventModel.__table__]
        )
    await engine.dispose()
    inbox: WebhookInbox[Any] = WebhookInbox(
        db, model=WhEventModel, max_attempts=2, backoff_base_seconds=0
    )
    ids = _Ids()
    recorded: list[dict[str, Any]] = []
    for step in INBOX_STEPS:
        try:
            result: dict[str, Any] = {"ok": await _step(db, inbox, step, ids)}
        except ValueError:
            result = {"error": "ValueError"}
        async with db.get_session_context() as session:
            table = await _table(session)
        recorded.append({"step": step, **result, "table": table})
    await db.disconnect()
    return recorded


async def _run() -> dict[str, Any]:
    """Record everything.

    Returns:
        dict[str, Any]: The fixture document.
    """
    with tempfile.TemporaryDirectory() as directory:
        return {
            "inbox": await _record_inbox(Path(directory)),
            "messages": {
                name: failure_json(parse_integrity_error(Exception(message)))
                for name, message in MESSAGES.items()
            },
            "merged": _record_merged(),
            "sqlite": await _record_sqlite(Path(directory)),
        }


def record_inbox() -> dict[str, Any]:
    """Run the recorder.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return asyncio.run(_run())
