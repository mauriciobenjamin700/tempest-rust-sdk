"""Record the Python enum sync (``tempest_fastapi_sdk.db.enum_migrations``).

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/enum_sync.json``:

- ``statements``: :func:`postgresql_replace_statements` for each case of
  :data:`STATEMENT_CASES`, quoted by the PostgreSQL dialect.
- ``scenarios``: per case of :data:`SCENARIOS`, run against the disposable
  PostgreSQL of ``scripts/with_postgres.sh`` (``TEMPEST_TEST_POSTGRES_URL``)
  in a fresh database: the ``setup`` SQL, then autogenerate with
  :func:`sync_enum_types` and the ``ReplaceEnumOp`` / ``RenameEnumTypeOp``
  it appends invoked in one transaction. Recorded: the declared enum types,
  the operations, whether the transaction failed, and the state after it
  (every enum type's labels, each declared column's type and default, and
  each table's values).
"""

from __future__ import annotations

import asyncio
import os
from typing import Any

import sqlalchemy as sa
from alembic.autogenerate import produce_migrations
from alembic.operations import Operations
from alembic.runtime.migration import MigrationContext
from sqlalchemy.dialects import postgresql
from sqlalchemy.engine import make_url
from sqlalchemy.ext.asyncio import create_async_engine

from tempest_fastapi_sdk.db.enum_migrations import (
    EnumColumnRef,
    RenameEnumTypeOp,
    ReplaceEnumOp,
    _declared_enum_types,
    postgresql_replace_statements,
    sync_enum_types,
)

DATABASE: str = "trs_enum_sync_fixture"
"""The database the scenarios run in, recreated for each one."""

STATEMENT_CASES: list[dict[str, Any]] = [
    {
        "name": "order_status_enum",
        "new_values": ["open", "in_progress", "done"],
        "columns": [["order", "status"]],
        "value_map": {},
        "defaults": {},
    },
    {
        "name": "order_status_enum",
        "new_values": ["new", "done"],
        "columns": [["order", "status"]],
        "value_map": {"open": "new"},
        "defaults": {"order.status": "'open'::order_status_enum"},
    },
    {
        "name": "Status",
        "new_values": ["it's", "ok"],
        "columns": [["user", "Order"], ["ticket", "state"]],
        "value_map": {"it": "it's"},
        "defaults": {"ticket.state": "'ok'::\"Status\""},
    },
    {
        "name": "level_enum",
        "new_values": ["low", "mid", "high"],
        "columns": [["alert", "level"], ["task", "level"]],
        "value_map": {},
        "defaults": {"task.level": "nextval('x')"},
    },
]
"""Inputs of ``postgresql_replace_statements``; ``defaults`` keys read
``table.column``."""

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "add_member",
        "setup": [
            "CREATE TYPE order_status_enum AS ENUM ('open', 'done')",
            "CREATE TABLE \"order\" (id integer PRIMARY KEY, status order_status_enum NOT NULL DEFAULT 'open')",
            "INSERT INTO \"order\" VALUES (1, 'open'), (2, 'done')",
        ],
        "tables": {"order": {"status": ("order_status_enum", ["open", "in_progress", "done"])}},
    },
    {
        "name": "drop_unused_and_reorder",
        "setup": [
            "CREATE TYPE grade_enum AS ENUM ('a', 'b', 'c')",
            "CREATE TABLE exam (id integer PRIMARY KEY, grade grade_enum)",
            "INSERT INTO exam VALUES (1, 'a'), (2, 'c'), (3, NULL)",
        ],
        "tables": {"exam": {"grade": ("grade_enum", ["c", "a"])}},
    },
    {
        "name": "rename_type",
        "setup": [
            "CREATE TYPE status_enum AS ENUM ('x', 'y')",
            "CREATE TABLE ticket (id integer PRIMARY KEY, state status_enum)",
            "INSERT INTO ticket VALUES (1, 'y')",
        ],
        "tables": {"ticket": {"state": ("ticket_status_enum", ["x", "y"])}},
    },
    {
        "name": "rename_and_add",
        "setup": [
            "CREATE TYPE status_enum AS ENUM ('x', 'y')",
            "CREATE TABLE ticket (id integer PRIMARY KEY, state status_enum DEFAULT 'x')",
            "INSERT INTO ticket VALUES (1, 'y')",
        ],
        "tables": {"ticket": {"state": ("ticket_status_enum", ["x", "y", "z"])}},
    },
    {
        "name": "unchanged",
        "setup": [
            "CREATE TYPE pq_enum AS ENUM ('p', 'q')",
            "CREATE TABLE pair (id integer PRIMARY KEY, side pq_enum)",
        ],
        "tables": {"pair": {"side": ("pq_enum", ["p", "q"])}},
    },
    {
        "name": "shared_type",
        "setup": [
            "CREATE TYPE level_enum AS ENUM ('low', 'high')",
            "CREATE TABLE alert (id integer PRIMARY KEY, level level_enum)",
            "CREATE TABLE task (id integer PRIMARY KEY, level level_enum NOT NULL DEFAULT 'low')",
            "INSERT INTO alert VALUES (1, 'high')",
            "INSERT INTO task VALUES (1, 'low'), (2, 'high')",
        ],
        "tables": {
            "alert": {"level": ("level_enum", ["low", "mid", "high"])},
            "task": {"level": ("level_enum", ["low", "mid", "high"])},
        },
    },
    {
        "name": "type_not_in_database",
        "setup": ["CREATE TABLE note (id integer PRIMARY KEY)"],
        "tables": {"note": {"kind": ("note_kind_enum", ["a", "b"])}},
    },
    {
        "name": "reorder_only",
        "setup": [
            "CREATE TYPE size_enum AS ENUM ('s', 'm', 'l')",
            "CREATE TABLE shirt (id integer PRIMARY KEY, size size_enum)",
            "INSERT INTO shirt VALUES (1, 'm')",
        ],
        "tables": {"shirt": {"size": ("size_enum", ["l", "m", "s"])}},
    },
    {
        "name": "old_name_still_declared",
        "setup": [
            "CREATE TYPE status_enum AS ENUM ('x', 'y')",
            "CREATE TABLE ticket (id integer PRIMARY KEY, state status_enum)",
            "CREATE TABLE job (id integer PRIMARY KEY, state status_enum)",
        ],
        "tables": {
            "ticket": {"state": ("ticket_status_enum", ["x", "y"])},
            "job": {"state": ("status_enum", ["x", "y"])},
        },
    },
    {
        "name": "columns_on_different_types",
        "setup": [
            "CREATE TYPE a_enum AS ENUM ('x')",
            "CREATE TYPE b_enum AS ENUM ('x')",
            "CREATE TABLE t1 (id integer PRIMARY KEY, c a_enum)",
            "CREATE TABLE t2 (id integer PRIMARY KEY, c b_enum)",
        ],
        "tables": {"t1": {"c": ("joint_enum", ["x"])}, "t2": {"c": ("joint_enum", ["x"])}},
    },
    {
        "name": "removed_value_in_use",
        "setup": [
            "CREATE TYPE ab_enum AS ENUM ('a', 'b')",
            "CREATE TABLE item (id integer PRIMARY KEY, mark ab_enum)",
            "INSERT INTO item VALUES (1, 'b')",
        ],
        "tables": {"item": {"mark": ("ab_enum", ["a"])}},
    },
]
"""Scenarios: the database before (``setup``) and the declared models."""


def statements() -> list[list[str]]:
    """Run every statement case.

    Returns:
        list[list[str]]: The statements per case.
    """
    quote = postgresql.dialect().identifier_preparer.quote
    found: list[list[str]] = []
    for case in STATEMENT_CASES:
        columns = [EnumColumnRef(table=table, column=column) for table, column in case["columns"]]
        operation = ReplaceEnumOp(
            case["name"],
            new_values=case["new_values"],
            old_values=[],
            columns=columns,
            value_map=case["value_map"],
        )
        defaults = {ref: case["defaults"].get(f"{ref.table}.{ref.column}") for ref in columns}
        found.append(postgresql_replace_statements(operation, defaults, quote))
    return found


def _metadata(tables: dict[str, dict[str, tuple[str, list[str]]]]) -> sa.MetaData:
    """The declared models of a scenario.

    Args:
        tables (dict[str, dict[str, tuple[str, list[str]]]]): Table to
            column to ``(type name, values)``.

    Returns:
        sa.MetaData: One table per entry, with an integer ``id``.
    """
    metadata = sa.MetaData()
    types: dict[str, sa.Enum] = {}
    for table, columns in tables.items():
        enum_columns = []
        for column, (name, values) in columns.items():
            enum_type = types.setdefault(name, sa.Enum(*values, name=name))
            enum_columns.append(sa.Column(column, enum_type))
        sa.Table(table, metadata, sa.Column("id", sa.Integer, primary_key=True), *enum_columns)
    return metadata


def _describe(operation: Any) -> dict[str, Any]:
    """An operation as plain data.

    Args:
        operation (Any): A ``ReplaceEnumOp`` or ``RenameEnumTypeOp``.

    Returns:
        dict[str, Any]: Its fields.
    """
    columns = [[ref.table, ref.column] for ref in operation.columns]
    if isinstance(operation, RenameEnumTypeOp):
        return {"op": "rename_enum_type", "old_name": operation.old_name, "new_name": operation.new_name, "columns": columns}
    return {
        "op": "replace_enum",
        "name": operation.name,
        "new_values": list(operation.new_values),
        "old_values": list(operation.old_values),
        "columns": columns,
    }


def _sync(connection: sa.Connection, metadata: sa.MetaData) -> list[dict[str, Any]]:
    """Autogenerate, keep the enum operations and invoke them.

    Args:
        connection (sa.Connection): The connection, inside a transaction.
        metadata (sa.MetaData): The declared models.

    Returns:
        list[dict[str, Any]]: The operations, described.
    """
    context = MigrationContext.configure(connection, opts={"target_metadata": metadata})
    script = produce_migrations(context, metadata)
    sync_enum_types(context, "head", [script])
    assert script.upgrade_ops is not None
    chosen = [op for op in script.upgrade_ops.ops if isinstance(op, (ReplaceEnumOp, RenameEnumTypeOp))]
    described = [_describe(op) for op in chosen]
    operations = Operations(context)
    for operation in chosen:
        operations.invoke(operation)
    return described


def _state(connection: sa.Connection, declared: list[dict[str, Any]]) -> dict[str, Any]:
    """The enum types, the declared columns and the table values.

    Args:
        connection (sa.Connection): The connection.
        declared (list[dict[str, Any]]): The declared types.

    Returns:
        dict[str, Any]: The state.
    """
    labels: dict[str, list[str]] = {}
    for name, label in connection.execute(
        sa.text(
            "SELECT t.typname, e.enumlabel FROM pg_type t JOIN pg_enum e ON e.enumtypid = t.oid "
            "ORDER BY t.typname, e.enumsortorder"
        )
    ):
        labels.setdefault(name, []).append(label)
    columns: dict[str, Any] = {}
    values: dict[str, Any] = {}
    for kind in declared:
        for table, column in kind["columns"]:
            row = connection.execute(
                sa.text(
                    "SELECT udt_name, column_default FROM information_schema.columns "
                    "WHERE table_name = :table AND column_name = :column"
                ),
                {"table": table, "column": column},
            ).first()
            columns[f"{table}.{column}"] = None if row is None else {"type": row[0], "default": row[1]}
            if row is not None:
                quoted = postgresql.dialect().identifier_preparer.quote
                values[f"{table}.{column}"] = [
                    value
                    for (value,) in connection.execute(
                        sa.text(f"SELECT {quoted(column)}::text FROM {quoted(table)} ORDER BY id")
                    )
                ]
    return {"types": labels, "columns": columns, "values": values}


async def _scenario(admin_url: str, scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one scenario in a fresh database.

    Args:
        admin_url (str): The server's URL, for ``CREATE DATABASE``.
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The recorded scenario.
    """
    admin = create_async_engine(admin_url, isolation_level="AUTOCOMMIT")
    async with admin.connect() as connection:
        await connection.execute(sa.text(f"DROP DATABASE IF EXISTS {DATABASE}"))
        await connection.execute(sa.text(f"CREATE DATABASE {DATABASE}"))
    await admin.dispose()
    engine = create_async_engine(make_url(admin_url).set(database=DATABASE))
    metadata = _metadata(scenario["tables"])
    declared = [
        {"name": state.name, "values": list(state.values), "columns": [[ref.table, ref.column] for ref in state.columns]}
        for state in _declared_enum_types(metadata).values()
    ]
    async with engine.begin() as connection:
        for statement in scenario["setup"]:
            await connection.execute(sa.text(statement))
    changes: list[dict[str, Any]] = []
    failed = False
    try:
        async with engine.begin() as connection:
            changes = await connection.run_sync(_sync, metadata)
    except sa.exc.DBAPIError:
        failed = True
    async with engine.connect() as connection:
        state = await connection.run_sync(_state, declared)
    await engine.dispose()
    return {
        "name": scenario["name"],
        "setup": scenario["setup"],
        "declared": declared,
        "changes": changes,
        "failed": failed,
        "state": state,
    }


async def _run() -> dict[str, Any]:
    """Run everything.

    Returns:
        dict[str, Any]: The fixture document.
    """
    raw = os.environ["TEMPEST_TEST_POSTGRES_URL"]
    admin_url = make_url(raw).set(drivername="postgresql+asyncpg").render_as_string(hide_password=False)
    scenarios = [await _scenario(admin_url, scenario) for scenario in SCENARIOS]
    admin = create_async_engine(admin_url, isolation_level="AUTOCOMMIT")
    async with admin.connect() as connection:
        await connection.execute(sa.text(f"DROP DATABASE IF EXISTS {DATABASE}"))
    await admin.dispose()
    return {
        "statement_cases": STATEMENT_CASES,
        "statements": statements(),
        "scenarios": scenarios,
    }


def record_enum_sync() -> dict[str, Any]:
    """Run the recorder.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return asyncio.run(_run())
