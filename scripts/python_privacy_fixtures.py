"""Record the Python data-subject graph and storage for the Rust ``privacy`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/privacy.json``. Four parts:

- ``schema`` / ``seed``: the tables of the subject schema as ``MetaData``
  declares them (columns, primary key, foreign keys with ``ON DELETE``)
  and the rows every scenario starts from. The Rust test declares the same
  tables as ``SeaORM`` entities, checks ``TableMetadata::of`` against
  ``schema`` and inserts ``seed``;
- ``graphs``: ``SubjectGraph`` over that schema under several options, with
  ``tables``, ``violations``, ``exported_columns`` and every ``export`` /
  ``count`` / ``erase`` on SQLite, plus the integer columns of every table
  after each erase (the rows the database kept);
- ``violations`` / ``errors``: schemas that break erasure, by hand, and the
  constructor and lookup errors;
- ``storage``: ``SubjectObjectStorage`` over ``LocalObjectStorageClient``
  in a temporary directory, at a frozen instant: keys, uploads, reads,
  presigned links, deletes and the files left on disk, plus the erasure
  error a refusing store produces.

Nothing depends on the clock or on randomness: rows are literal, links are
signed at :data:`NOW`, and the stat's ``last_modified`` is left out.
"""

from __future__ import annotations

import asyncio
import datetime
import decimal
import hashlib
import pathlib
import tempfile
import uuid
from collections.abc import Callable
from typing import Any
from unittest import mock

from sqlalchemy import (
    JSON,
    Boolean,
    Column,
    Date,
    DateTime,
    Float,
    ForeignKey,
    ForeignKeyConstraint,
    Integer,
    LargeBinary,
    MetaData,
    Numeric,
    String,
    Table,
    Time,
    Uuid,
    event,
    select,
)
from sqlalchemy.ext.asyncio import AsyncSession, create_async_engine
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk.privacy import SubjectErasureError, SubjectGraph, SubjectObjectStorage
from tempest_fastapi_sdk.storage import LocalObjectStorageClient
from tempest_fastapi_sdk.storage.s3_client import ObjectDeleteError

NOW: datetime.datetime = datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=datetime.UTC)
"""Instant every storage link is signed at."""


def subject_metadata() -> MetaData:
    """Declare the subject schema.

    Returns:
        MetaData: ``users`` (every column type the export converts), the
        cascade chain ``orders`` → ``order_lines`` → ``line_notes`` (a
        composite key), a self-referencing ``comments``, the retained
        ``invoices``, the by-value ``invites`` → ``invite_notes``, a
        ``NO ACTION`` key inside the closure (``comments.edited_by``, which
        the subject's condition must not follow) and two tables outside the
        closure.
    """
    metadata = MetaData()
    Table(
        "users",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("email", String(120), nullable=False),
        Column("name", String(60), nullable=True),
        Column("password_hash", String(100), nullable=True),
        Column("api_token", String(64), nullable=True, info={"secret": True}),
        Column("ssn", String(20), nullable=True),
        Column("avatar", LargeBinary, nullable=True),
        Column("born_on", Date, nullable=True),
        Column("joined_at", DateTime(timezone=True), nullable=True),
        Column("last_seen", DateTime(), nullable=True),
        Column("wake_at", Time(), nullable=True),
        Column("public_id", Uuid(), nullable=True),
        Column("prefs", JSON, nullable=True),
        Column("is_admin", Boolean, nullable=True),
        Column("balance", Numeric(10, 2), nullable=True),
        Column("score", Float, nullable=True),
    )
    Table(
        "addresses",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("user_id", Integer, ForeignKey("users.id", ondelete="CASCADE"), nullable=False),
        Column("street", String(80), nullable=False),
    )
    Table(
        "orders",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("user_id", Integer, ForeignKey("users.id", ondelete="CASCADE"), nullable=False),
        Column("total", Numeric(10, 2), nullable=False),
        Column("placed_at", DateTime(), nullable=False),
    )
    Table(
        "order_lines",
        metadata,
        Column("order_id", Integer, ForeignKey("orders.id", ondelete="CASCADE"), primary_key=True),
        Column("line_no", Integer, primary_key=True, autoincrement=False),
        Column("sku", String(40), nullable=False),
    )
    Table(
        "line_notes",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("order_id", Integer, nullable=False),
        Column("line_no", Integer, nullable=False),
        Column("body", String(80), nullable=False),
        ForeignKeyConstraint(
            ["order_id", "line_no"],
            ["order_lines.order_id", "order_lines.line_no"],
            ondelete="CASCADE",
        ),
    )
    Table(
        "comments",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("user_id", Integer, ForeignKey("users.id", ondelete="CASCADE"), nullable=False),
        Column("parent_id", Integer, ForeignKey("comments.id", ondelete="CASCADE"), nullable=True),
        Column("edited_by", Integer, ForeignKey("users.id"), nullable=True),
        Column("body", String(80), nullable=False),
    )
    Table(
        "invoices",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("user_id", Integer, ForeignKey("users.id", ondelete="SET NULL"), nullable=True),
        Column("amount", Numeric(10, 2), nullable=False),
    )
    Table(
        "invites",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("sender_id", Integer, ForeignKey("users.id", ondelete="CASCADE"), nullable=False),
        Column("to_email", String(120), nullable=False),
    )
    Table(
        "invite_notes",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("invite_id", Integer, ForeignKey("invites.id", ondelete="CASCADE"), nullable=False),
        Column("body", String(80), nullable=False),
    )
    Table(
        "audit",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("user_id", Integer, nullable=True),
        Column("event", String(40), nullable=False),
    )
    Table(
        "tags",
        metadata,
        Column("id", Integer, primary_key=True, autoincrement=False),
        Column("label", String(40), nullable=False),
    )
    return metadata


SEED: dict[str, list[dict[str, Any]]] = {
    "users": [
        {
            "id": 1,
            "email": "ana@example.com",
            "name": "Ana",
            "password_hash": "$2b$12$abc",
            "api_token": "tok-1",
            "ssn": "123",
            "avatar": b"\x89PNG\x00\xff",
            "born_on": datetime.date(1990, 5, 17),
            "joined_at": datetime.datetime(2026, 1, 2, 3, 4, 5, 123456, tzinfo=datetime.UTC),
            "last_seen": datetime.datetime(2026, 2, 3, 4, 5, 6),
            "wake_at": datetime.time(7, 30),
            "public_id": uuid.UUID("12345678-1234-5678-1234-567812345678"),
            "prefs": {"theme": "dark", "langs": ["pt", "en"], "n": 3},
            "is_admin": False,
            "balance": decimal.Decimal("19.90"),
            "score": 4.5,
        },
        {
            "id": 2,
            "email": "bia@example.com",
            "name": None,
            "password_hash": None,
            "api_token": None,
            "ssn": None,
            "avatar": None,
            "born_on": None,
            "joined_at": None,
            "last_seen": None,
            "wake_at": None,
            "public_id": None,
            "prefs": None,
            "is_admin": True,
            "balance": decimal.Decimal("0.00"),
            "score": None,
        },
        {
            "id": 10,
            "email": "caio@example.com",
            "name": "Caio",
            "password_hash": None,
            "api_token": None,
            "ssn": None,
            "avatar": None,
            "born_on": datetime.date(2001, 12, 31),
            "joined_at": datetime.datetime(2026, 3, 4, 5, 6, 7, tzinfo=datetime.UTC),
            "last_seen": datetime.datetime(2026, 3, 4, 5, 6, 7, 500),
            "wake_at": datetime.time(6, 0, 1, 2500),
            "public_id": uuid.UUID("00000000-0000-0000-0000-00000000000a"),
            "prefs": [1, 2],
            "is_admin": None,
            "balance": None,
            "score": -0.25,
        },
    ],
    "addresses": [
        {"id": 1, "user_id": 1, "street": "Rua A, 1"},
        {"id": 2, "user_id": 1, "street": "Rua B, 2"},
        {"id": 3, "user_id": 2, "street": "Rua C, 3"},
    ],
    "orders": [
        {"id": 1, "user_id": 1, "total": decimal.Decimal("10.50"), "placed_at": datetime.datetime(2026, 1, 5, 9, 0)},
        {"id": 2, "user_id": 2, "total": decimal.Decimal("3.00"), "placed_at": datetime.datetime(2026, 1, 6, 9, 0)},
        {"id": 3, "user_id": 1, "total": decimal.Decimal("7.25"), "placed_at": datetime.datetime(2026, 1, 7, 9, 0)},
    ],
    "order_lines": [
        {"order_id": 1, "line_no": 1, "sku": "A-1"},
        {"order_id": 1, "line_no": 2, "sku": "A-2"},
        {"order_id": 2, "line_no": 1, "sku": "B-1"},
        {"order_id": 3, "line_no": 1, "sku": "C-1"},
    ],
    "line_notes": [
        {"id": 1, "order_id": 1, "line_no": 2, "body": "gift"},
        {"id": 2, "order_id": 2, "line_no": 1, "body": "fragile"},
    ],
    "comments": [
        {"id": 1, "user_id": 1, "parent_id": None, "edited_by": 10, "body": "first"},
        {"id": 2, "user_id": 2, "parent_id": 1, "edited_by": None, "body": "reply by bia"},
        {"id": 3, "user_id": 1, "parent_id": 2, "edited_by": None, "body": "reply by ana"},
        {"id": 4, "user_id": 10, "parent_id": None, "edited_by": None, "body": "caio"},
    ],
    "invoices": [
        {"id": 1, "user_id": 1, "amount": decimal.Decimal("10.50")},
        {"id": 2, "user_id": 2, "amount": decimal.Decimal("3.00")},
    ],
    "invites": [
        {"id": 1, "sender_id": 1, "to_email": "bia@example.com"},
        {"id": 2, "sender_id": 10, "to_email": "bia@example.com"},
        {"id": 3, "sender_id": 10, "to_email": "dora@example.com"},
    ],
    "invite_notes": [
        {"id": 1, "invite_id": 2, "body": "welcome bia"},
        {"id": 2, "invite_id": 3, "body": "welcome dora"},
    ],
    "audit": [{"id": 1, "user_id": 1, "event": "login"}],
    "tags": [{"id": 1, "label": "x"}],
}
"""The rows every scenario starts from."""


def seed_json(value: Any) -> Any:
    """Write a seed value the way ``serde`` reads it back into a model.

    Args:
        value (Any): A seed value.

    Returns:
        Any: Dates and times as ISO 8601 (``Z`` for UTC), a UUID as text,
        bytes as a list of integers, a ``Decimal`` as a float.
    """
    if isinstance(value, datetime.datetime):
        if value.tzinfo is not None:
            return value.astimezone(datetime.UTC).isoformat().replace("+00:00", "Z")
        return value.isoformat()
    if isinstance(value, datetime.date | datetime.time):
        return value.isoformat()
    if isinstance(value, uuid.UUID):
        return str(value)
    if isinstance(value, bytes):
        return list(value)
    if isinstance(value, decimal.Decimal):
        return float(value)
    return value


def describe(metadata: MetaData) -> list[dict[str, Any]]:
    """Describe every table the way the Rust ``TableMetadata`` holds it.

    Args:
        metadata (MetaData): The schema.

    Returns:
        list[dict[str, Any]]: Per table, in declaration order: columns with
        their SQL type name, nullability, primary-key flag and
        ``info["secret"]``; foreign keys sorted by local columns.
    """
    tables: list[dict[str, Any]] = []
    for table in metadata.tables.values():
        foreign_keys = [
            {
                "columns": [column.name for column in constraint.columns],
                "referred_table": constraint.referred_table.name,
                "referred_columns": [element.column.name for element in constraint.elements],
                "on_delete": constraint.ondelete,
            }
            for constraint in table.foreign_key_constraints
        ]
        tables.append(
            {
                "name": table.name,
                "columns": [
                    {
                        "name": column.name,
                        "type": type(column.type).__name__,
                        "nullable": bool(column.nullable),
                        "primary_key": bool(column.primary_key),
                        "secret": bool(column.info.get("secret")),
                    }
                    for column in table.columns
                ],
                "foreign_keys": sorted(foreign_keys, key=lambda fk: fk["columns"]),
            }
        )
    return tables


def int_columns(table: Table) -> list[str]:
    """Name the integer columns of a table, the ones the row dump keeps.

    Args:
        table (Table): The table.

    Returns:
        list[str]: Column names in declaration order.
    """
    return [column.name for column in table.columns if isinstance(column.type, Integer)]


async def open_session(metadata: MetaData) -> tuple[Any, AsyncSession]:
    """Create the schema on a fresh SQLite database with foreign keys on.

    Args:
        metadata (MetaData): The schema.

    Returns:
        tuple[Any, AsyncSession]: The engine and an open session on it,
        seeded with :data:`SEED`.
    """
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)

    @event.listens_for(engine.sync_engine, "connect")
    def _foreign_keys(connection: Any, _record: Any) -> None:
        cursor = connection.cursor()
        cursor.execute("PRAGMA foreign_keys=ON")
        cursor.close()

    async with engine.begin() as connection:
        await connection.run_sync(metadata.create_all)
        for name, rows in SEED.items():
            await connection.execute(metadata.tables[name].insert(), rows)
    return engine, AsyncSession(engine)


async def dump(session: AsyncSession, metadata: MetaData) -> dict[str, list[list[Any]]]:
    """Read the integer columns of every table, ordered by them.

    Args:
        session (AsyncSession): The session.
        metadata (MetaData): The schema.

    Returns:
        dict[str, list[list[Any]]]: Table name to its rows.
    """
    rows: dict[str, list[list[Any]]] = {}
    for table in metadata.tables.values():
        columns = [table.columns[name] for name in int_columns(table)]
        result = await session.execute(select(*columns).order_by(*columns))
        rows[table.name] = [list(row) for row in result.all()]
    return rows


GRAPHS: list[dict[str, Any]] = [
    {
        "name": "default",
        "options": {
            "retained": {"invoices.user_id": "tax law keeps invoices for 5 years"},
            "secret_columns": {"users": ["ssn"]},
            "value_matches": {"invites.to_email": "email"},
        },
        "scenarios": [
            {"op": "export", "subject": 1, "values": {}},
            {"op": "export", "subject": 2, "values": {"email": "bia@example.com"}},
            {"op": "export", "subject": 2, "values": {}},
            {"op": "export", "subject": 10, "values": {"email": None}},
            {"op": "export", "subject": 99, "values": {"email": "nobody@example.com"}},
            {"op": "count", "subject": 1, "values": {}},
            {"op": "count", "subject": 2, "values": {"email": "bia@example.com"}},
            {"op": "erase", "subject": 1, "values": {}},
            {"op": "erase", "subject": 2, "values": {"email": "bia@example.com"}},
            {"op": "erase", "subject": 2, "values": {}},
            {"op": "erase", "subject": 99, "values": {"email": "dora@example.com"}},
        ],
    },
    {
        "name": "binary_kept",
        "options": {
            "exclude_binary": False,
            "secret_markers": ["token"],
        },
        "scenarios": [
            {"op": "export", "subject": 1, "values": {}},
            {"op": "export", "subject": 10, "values": {}},
        ],
    },
]
"""``SubjectGraph`` options over the subject schema, and what to run."""


def build_graph(metadata: MetaData, options: dict[str, Any]) -> SubjectGraph:
    """Build a graph over ``users`` with the recorded options.

    Args:
        metadata (MetaData): The schema.
        options (dict[str, Any]): Keyword arguments of ``SubjectGraph``.

    Returns:
        SubjectGraph: The graph.
    """
    return SubjectGraph(metadata, root="users", **options)


async def run_graph(case: dict[str, Any]) -> dict[str, Any]:
    """Record one graph: shape, export, count and erase.

    Args:
        case (dict[str, Any]): An entry of :data:`GRAPHS`.

    Returns:
        dict[str, Any]: The case with its results.
    """
    metadata = subject_metadata()
    graph = build_graph(metadata, case["options"])
    results: list[dict[str, Any]] = []
    for scenario in case["scenarios"]:
        engine, session = await open_session(metadata)
        values = scenario["values"]
        subject = scenario["subject"]
        entry: dict[str, Any] = dict(scenario)
        if scenario["op"] == "export":
            entry["result"] = await graph.export(session, subject, values=values)
        elif scenario["op"] == "count":
            entry["result"] = await graph.count(session, subject, values=values)
        else:
            entry["result"] = await graph.erase(session, subject, values=values)
            await session.commit()
            entry["rows_after"] = await dump(session, metadata)
        await session.close()
        await engine.dispose()
        results.append(entry)
    return {
        "name": case["name"],
        "options": case["options"],
        "tables": graph.tables(),
        "violations": graph.violations(),
        "exported_columns": {name: graph.exported_columns(name) for name in graph.tables()},
        "scenarios": results,
    }


def violation_metadata() -> MetaData:
    """Declare a schema whose foreign keys break erasure every way.

    Returns:
        MetaData: A root ``people`` and tables pointing into its closure
        with ``NO ACTION``, ``RESTRICT``, an unlisted and a ``NOT NULL``
        ``SET NULL``, a listed ``RESTRICT`` and a composite key.
    """
    metadata = MetaData()
    Table("people", metadata, Column("id", Integer, primary_key=True))
    Table(
        "posts",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("person_id", Integer, ForeignKey("people.id", ondelete="cascade")),
    )
    Table(
        "likes",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("post_id", Integer, ForeignKey("posts.id")),
    )
    Table(
        "flags",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("post_id", Integer, ForeignKey("posts.id", ondelete="RESTRICT")),
    )
    Table(
        "shares",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("person_id", Integer, ForeignKey("people.id", ondelete="SET NULL"), nullable=True),
    )
    Table(
        "receipts",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("person_id", Integer, ForeignKey("people.id", ondelete="SET NULL"), nullable=False),
    )
    Table(
        "tickets",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("person_id", Integer, ForeignKey("people.id", ondelete="RESTRICT")),
    )
    Table(
        "pairs",
        metadata,
        Column("a", Integer, primary_key=True),
        Column("b", Integer, primary_key=True),
        Column("person_id", Integer, ForeignKey("people.id", ondelete="CASCADE")),
    )
    Table(
        "pair_refs",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("a", Integer),
        Column("b", Integer),
        ForeignKeyConstraint(["a", "b"], ["pairs.a", "pairs.b"], ondelete="SET DEFAULT"),
    )
    Table(
        "outside",
        metadata,
        Column("id", Integer, primary_key=True),
        Column("tag_id", Integer, ForeignKey("tags.id")),
    )
    Table("tags", metadata, Column("id", Integer, primary_key=True))
    return metadata


VIOLATION_CASES: list[dict[str, Any]] = [
    {"name": "none_listed", "retained": {}, "value_matches": {}},
    {
        "name": "listed",
        "retained": {
            "shares.person_id": "kept",
            "receipts.person_id": "kept",
            "tickets.person_id": "kept",
            "posts.person_id": "cascade, so stale",
            "ghost.col": "stale",
        },
        "value_matches": {
            "posts.title": "title",
            "tags.id": "tag",
            "nowhere.x": "x",
            "posts.person_id": "person",
        },
    },
]
"""``retained`` / ``value_matches`` over :func:`violation_metadata`."""


def record_violations() -> list[dict[str, Any]]:
    """Record ``tables`` and ``violations`` of each violation case.

    Returns:
        list[dict[str, Any]]: The cases with their results.
    """
    metadata = violation_metadata()
    out: list[dict[str, Any]] = []
    for case in VIOLATION_CASES:
        graph = SubjectGraph(
            metadata, root="people", retained=case["retained"], value_matches=case["value_matches"]
        )
        out.append({**case, "tables": graph.tables(), "violations": graph.violations()})
    return out


def error_of(call: Callable[[], Any]) -> dict[str, Any]:
    """Run ``call`` and describe the exception it raises.

    Args:
        call (Callable[[], Any]): The call.

    Returns:
        dict[str, Any]: ``{"value": ...}`` or ``{"error", "message"}``.
    """
    try:
        return {"value": call()}
    except Exception as exc:
        return {"error": type(exc).__name__, "message": str(exc)}


def record_errors() -> dict[str, Any]:
    """Record the constructor and lookup errors.

    Returns:
        dict[str, Any]: Per case, the exception class and its text.
    """
    metadata = subject_metadata()
    graph = SubjectGraph(metadata, root="users")
    return {
        "missing_root": error_of(lambda: SubjectGraph(metadata, root="nope").tables()),
        "composite_root": error_of(lambda: SubjectGraph(metadata, root="order_lines").tables()),
        "value_match_on_root": error_of(
            lambda: SubjectGraph(metadata, root="users", value_matches={"users.id": "id"}).tables()
        ),
        "exported_columns_outside": error_of(lambda: graph.exported_columns("audit")),
        "exported_columns_unknown": error_of(lambda: graph.exported_columns("ghost")),
        "condition_outside": error_of(lambda: str(graph.condition("tags", 1))),
    }


class RefusingClient:
    """A store whose batch delete refuses some keys, as S3 may."""

    async def list_objects(self, prefix: str = "", *, bucket: str | None = None, recursive: bool = True) -> list[str]:
        """List seven keys under ``prefix``.

        Args:
            prefix (str): The prefix.
            bucket (str | None): Ignored.
            recursive (bool): Ignored.

        Returns:
            list[str]: The keys.
        """
        return [f"{prefix}f{index}" for index in range(7)]

    async def remove_objects(self, keys: list[str], *, bucket: str | None = None) -> list[ObjectDeleteError]:
        """Refuse six of the keys.

        Args:
            keys (list[str]): The keys.
            bucket (str | None): Ignored.

        Returns:
            list[ObjectDeleteError]: One error per refused key.
        """
        return [ObjectDeleteError(key=key, code="AccessDenied", message="denied") for key in keys[1:]]


def outcome(call: Callable[[], Any]) -> dict[str, Any]:
    """Run an awaitable factory and describe its result or exception.

    Args:
        call (Callable[[], Any]): Returns a coroutine.

    Returns:
        dict[str, Any]: ``{"value": ...}`` or ``{"error", "message"}``.
    """
    try:
        return {"value": asyncio.run(call())}
    except Exception as exc:
        return {"error": type(exc).__name__, "message": str(exc)}


def record_storage() -> dict[str, Any]:
    """Record ``SubjectObjectStorage`` over a local store.

    Returns:
        dict[str, Any]: ``prefixes``, ``keys``, ``steps`` (in order),
        ``files`` (left on disk) and ``erasure_error``.
    """
    prefixes: list[dict[str, Any]] = []
    for prefix in ["subjects", "/tenants/acme/users/", "a/b", "", "/", "a//b", "a/./b", "a/../b", "."]:
        result = error_of(lambda prefix=prefix: SubjectObjectStorage(object(), prefix=prefix).prefix)  # type: ignore[arg-type]
        prefixes.append({"prefix": prefix, **result})
    storage = SubjectObjectStorage(object(), prefix="users")  # type: ignore[arg-type]
    keys: list[dict[str, Any]] = []
    for subject, name in [
        ("1", "a.png"),
        ("42", "exports/2026.zip"),
        ("ana@x", "nested/deep/file.txt"),
        ("", "a"),
        (".", "a"),
        ("..", "a"),
        ("a/b", "x"),
        ("1", ""),
        ("1", "/a"),
        ("1", "a/"),
        ("1", "a//b"),
        ("1", "../x"),
        ("1", "a/./b"),
        ("1", "a/.."),
    ]:
        keys.append({"subject": subject, "name": name, **error_of(lambda s=subject, n=name: storage.key(s, n))})
    subject_prefixes = [
        {"subject": subject, **error_of(lambda s=subject: storage.subject_prefix(s))}
        for subject in ["1", "10", "", "..", "x/y"]
    ]
    with tempfile.TemporaryDirectory() as scratch:
        root = pathlib.Path(scratch)
        client = LocalObjectStorageClient(
            root / "store", public_url="https://api.example.com", signing_secret="s3cret"
        )
        store = SubjectObjectStorage(client, prefix="/tenants/acme/users/")
        big = bytes((index * 31 + 7) % 251 for index in range(300))
        calls: list[tuple[str, Callable[[], Any]]] = [
            ("put avatar", lambda: store.put(1, "avatar.png", b"PNGDATA", content_type="image/png", metadata={"k": "v"})),
            ("put export", lambda: store.put(1, "exports/2026.zip", big)),
            ("put ten", lambda: store.put(10, "a.txt", b"ten")),
            ("put two", lambda: store.put(2, "b.txt", b"two")),
            ("put bad name", lambda: store.put(1, "../x", b"x")),
            ("names 1", lambda: store.names(1)),
            ("names 10", lambda: store.names(10)),
            ("names 3", lambda: store.names(3)),
            ("names bad", lambda: store.names("a/b")),
            ("stat avatar", lambda: stat(store, 1, "avatar.png")),
            ("read export", lambda: digest(store.read(1, "exports/2026.zip"))),
            ("read 10", lambda: digest(store.read(1, "exports/2026.zip", max_bytes=10))),
            ("read 301", lambda: digest(store.read(1, "exports/2026.zip", max_bytes=301))),
            ("read 0", lambda: digest(store.read(1, "exports/2026.zip", max_bytes=0))),
            ("presign", lambda: store.presign(1, "avatar.png")),
            (
                "presign overrides",
                lambda: store.presign(
                    1,
                    "avatar.png",
                    expires=datetime.timedelta(minutes=5),
                    filename="me.png",
                    media_type="image/png",
                    as_attachment=True,
                ),
            ),
            ("presign inline", lambda: store.presign(1, "avatar.png", as_attachment=False)),
            ("presign bad media", lambda: store.presign(1, "avatar.png", media_type="image")),
            ("presign put", lambda: store.presign_put(1, "upload.jpg")),
            ("presign put 1h", lambda: store.presign_put(1, "upload.jpg", expires=datetime.timedelta(hours=1))),
            ("presign post", lambda: post(store.presign_post(1, "upload.jpg", max_bytes=1024))),
            (
                "presign post typed",
                lambda: post(
                    store.presign_post(
                        2,
                        "doc.pdf",
                        max_bytes=2048,
                        content_type="application/pdf",
                        min_bytes=1,
                        expires=datetime.timedelta(minutes=30),
                    )
                ),
            ),
            ("presign post inverted", lambda: post(store.presign_post(1, "x", max_bytes=1, min_bytes=5))),
            ("delete avatar", lambda: store.delete(1, "avatar.png")),
            ("delete missing", lambda: store.delete(1, "avatar.png")),
            ("names 1 after delete", lambda: store.names(1)),
            ("delete_all 1", lambda: store.delete_all(1)),
            ("delete_all 1 again", lambda: store.delete_all(1)),
            ("names 10 after", lambda: store.names(10)),
            ("delete_all 10", lambda: store.delete_all(10)),
        ]
        steps: list[dict[str, Any]] = []
        with mock.patch("tempest_fastapi_sdk.utils.signed_url.utcnow", return_value=NOW):
            for label, call in calls:
                steps.append({"step": label, **outcome(call)})
        files = sorted(str(path.relative_to(root / "store")) for path in (root / "store").rglob("*") if path.is_file())
    refusing = SubjectObjectStorage(RefusingClient(), prefix="users")  # type: ignore[arg-type]
    try:
        asyncio.run(refusing.delete_all(7))
        erasure: dict[str, Any] = {}
    except SubjectErasureError as exc:
        erasure = {
            "message": str(exc),
            "subject_id": exc.subject_id,
            "errors": [{"key": error.key, "code": error.code, "message": error.message} for error in exc.errors],
        }
    return {
        "prefixes": prefixes,
        "keys": keys,
        "subject_prefixes": subject_prefixes,
        "steps": steps,
        "files": files,
        "erasure_error": erasure,
    }


async def stat(store: SubjectObjectStorage, subject: object, name: str) -> dict[str, Any]:
    """Stat an object, without the clock-dependent ``last_modified``.

    Args:
        store (SubjectObjectStorage): The store.
        subject (object): The subject.
        name (str): The object name.

    Returns:
        dict[str, Any]: Bucket, key, size, ETag, content type, metadata.
    """
    found = await store.stat(subject, name)
    return {
        "bucket": found.bucket,
        "key": found.key,
        "size": found.size,
        "etag": found.etag,
        "content_type": found.content_type,
        "metadata": dict(found.metadata),
    }


async def digest(read: Any) -> dict[str, Any]:
    """Describe the bytes a read returns.

    Args:
        read (Any): The pending read.

    Returns:
        dict[str, Any]: Length, SHA-256 and the first 16 bytes in hex.
    """
    data: bytes = await read
    return {"len": len(data), "sha256": hashlib.sha256(data).hexdigest(), "head": data[:16].hex()}


async def post(policy: Any) -> dict[str, Any]:
    """Describe a presigned ``POST``.

    Args:
        policy (Any): The pending policy.

    Returns:
        dict[str, Any]: URL, fields and cap.
    """
    found = await policy
    return {"url": found.url, "fields": dict(found.fields), "max_bytes": found.max_bytes}


def record_privacy() -> dict[str, Any]:
    """Record every part of the ``privacy`` fixture.

    Returns:
        dict[str, Any]: ``schema``, ``seed``, ``graphs``, ``violations``,
        ``errors`` and ``storage``.
    """
    metadata = subject_metadata()
    return {
        "schema": describe(metadata),
        "seed": {name: [{key: seed_json(value) for key, value in row.items()} for row in rows] for name, rows in SEED.items()},
        "graphs": [asyncio.run(run_graph(case)) for case in GRAPHS],
        "violations": record_violations(),
        "violation_schema": describe(violation_metadata()),
        "errors": record_errors(),
        "storage": record_storage(),
    }


__all__: list[str] = ["record_privacy"]
