"""Record the Python admin SQL console for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_sql_shell.json``.

The site registers no model: the console reads its own in-memory
database, seeded with ``CONSOLE_SEED`` (recorded in the scenario). The console runs under a
read-only policy capped at three rows, with ``admin_users`` denied, and a
``surface_policy`` that grants the ``SQL`` surface to ``ana`` only. The
steps cover the sidebar link, the page, a ``SELECT`` (integer, float,
``NULL`` and escaped text cells), a truncated result, an empty one, a
write refused by the policy, two statements, a denied table, a blank
submission, a parse error and a database error (both marked
``error_varies``: the message is ``sqlglot``'s and SQLAlchemy's, so the
Rust test compares those pages with the message masked), a forged and a
missing CSRF token, and ``eva``, whose surface is denied: no link, ``403``
on both routes. ``sql_shell_default`` has the ``access_policy`` and no
``surface_policy``, so the console is denied to everyone.

``time.monotonic`` is pinned so every result prints ``0.000s``.

The ``analyze`` list is ``analyze_sql(sql, dialect="sqlite")`` plus
``check_policy`` under the default policy over a corpus of statements.
"""

from __future__ import annotations

import asyncio
import types
import uuid
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any
from unittest import mock

import bcrypt
from sqlalchemy import text
from sqlalchemy.ext.asyncio import AsyncSession

import tempest_fastapi_sdk.admin.sql_shell as sql_shell_module
from python_admin_fixtures import (
    BCRYPT_SALT,
    MFA_SECRET,
    PASSWORD,
    SECRET_KEY,
    USER_COLUMNS,
    ContractUser,
    Tables,
    _get,
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, AdminSurfaceEnum
from tempest_fastapi_sdk.admin.sql_shell import (
    SqlShellError,
    SqlShellPolicy,
    SqlShellService,
    analyze_sql,
    check_policy,
)
from tempest_fastapi_sdk.db import AsyncDatabaseManager


CONSOLE_SEED: list[str] = [
    "CREATE TABLE sq_items (id INTEGER PRIMARY KEY, title VARCHAR(40) NOT NULL, "
    "qty INTEGER NOT NULL, price FLOAT NOT NULL, note VARCHAR(80))",
    "INSERT INTO sq_items (title, qty, price, note) VALUES "
    "('Anvil', 2, 9.5, NULL), ('Bolt <M4>', 7, 2.0, 'a & b'), "
    "('Clamp', 1, 12.25, 'steel'), ('Drill', 5, 89.0, NULL)",
]
"""The console's own database, as a restricted connection would be.

The console cannot share the admin's in-memory SQLite: the request's
session already holds the one connection in a transaction, and the
console's ``BEGIN`` fails with ``cannot start a transaction within a
transaction``.
"""

SQ_TABLES: Tables = (("admin_users", ContractUser, USER_COLUMNS),)


def _sq_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users plus ``eva``, an admin whose surface is denied."""
    users = _seed(hashed)["admin_users"]
    eva = {**users[0], "id": str(uuid.UUID(int=0xA5)), "email": "eva@example.com", "name": "Eva"}
    return {"admin_users": [*users, eva]}


def _build_sq_site(scenario: dict[str, Any]) -> AdminSite:
    """A site with no model: the console reads its own database."""
    return AdminSite(**scenario["site"])


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


def _surfaces(principal: Any, surface: AdminSurfaceEnum) -> bool:
    """Grant the SQL console to ``ana`` only."""
    return surface is AdminSurfaceEnum.SQL and principal.email == "ana@example.com"


class _ConsoleDb(AsyncDatabaseManager):
    """The console's in-memory database, seeded on first use."""

    seeded: bool = False

    @asynccontextmanager
    async def get_session_context(self) -> AsyncIterator[AsyncSession]:
        """Seed once, then yield a session."""
        if not self.seeded:
            self.seeded = True
            async with super().get_session_context() as session:
                for statement in CONSOLE_SEED:
                    await session.execute(text(statement))
        async with super().get_session_context() as session:
            yield session


SQL: str = "/admin/sql"
CSRF: list[str] = ["csrf_token", "{csrf}"]


def _run(name: str, sql: str, **extra: Any) -> dict[str, Any]:
    """Submit ``sql`` to the console."""
    return _post(name, SQL, [["sql", sql], CSRF], **extra)


SQ_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("console", SQL, save={"csrf": "csrf_token"}),
    _run("select", "SELECT title, qty, price, note FROM sq_items WHERE qty > 1 ORDER BY title"),
    _run("truncated", "select title from sq_items order by qty"),
    _run("empty", "SELECT title AS name, qty FROM sq_items WHERE qty < 0"),
    _run("write_refused", "DELETE FROM sq_items WHERE qty = 1"),
    _run("two_statements", "SELECT 1; DROP TABLE sq_items"),
    _run("denied_table", "SELECT email FROM admin_users"),
    _run("blank", "   "),
    _run("parse_error", "SELEC title FROM sq_items", error_varies=True),
    _run("database_error", "SELECT * FROM missing_table", error_varies=True),
    _post("csrf_forged", SQL, [["sql", "SELECT 1"], ["csrf_token", "forged"]]),
    _post("csrf_missing", SQL, [["sql", "SELECT 1"]]),
    _get("eva_login_form", "/admin/login", save={"login_csrf": "csrf_token"}, drop_cookies=["tempest_admin"]),
    _login("eva_login_ok", "eva@example.com"),
    _get("eva_dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("eva_console", SQL),
    _run("eva_run", "SELECT 1"),
]

SQ_SCENARIO: dict[str, Any] = {
    "name": "sql_shell",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": SQ_STEPS,
}

SQ_POLICY: SqlShellPolicy = SqlShellPolicy(max_rows=3, denied_tables={"admin_users"})

CORPUS: list[str] = [
    "SELECT 1",
    "SELECT 1;",
    "SELECT 1; SELECT 2",
    "select count(*) as n from t",
    "SELECT * FROM a JOIN main.b ON a.id = b.id WHERE a.x IN (SELECT y FROM c)",
    'SELECT "Weird"."Name" FROM "Weird"',
    "SELECT 1 UNION SELECT 2",
    "WITH r AS (SELECT * FROM t) SELECT * FROM r",
    "WITH g AS (DELETE FROM t RETURNING *) SELECT * FROM g",
    "INSERT INTO t (a) VALUES (1)",
    "INSERT INTO t SELECT * FROM u",
    "UPDATE t SET a = 1",
    "UPDATE t SET a = 1 WHERE id = 2",
    "DELETE FROM t",
    "DELETE FROM t WHERE id = 1",
    "CREATE TABLE x (a INT)",
    "ALTER TABLE t ADD COLUMN b INT",
    "DROP TABLE t",
    "PRAGMA table_info(t)",
    "PRAGMA journal_mode",
    "PRAGMA journal_mode = WAL",
    "PRAGMA optimize",
    "EXPLAIN QUERY PLAN SELECT 1",
    "BEGIN",
    "COMMIT",
    "VACUUM",
    "VALUES (1)",
    "SELECT * FROM",
    "SELECT (1",
    "",
    ";",
]


def _analysis() -> list[dict[str, Any]]:
    """Analyse every corpus statement as ``sqlite`` under the default policy."""
    out: list[dict[str, Any]] = []
    for sql in CORPUS:
        try:
            statements = analyze_sql(sql, dialect="sqlite")
        except SqlShellError as exc:
            message = str(exc)
            out.append({"sql": sql, "error": message if message == "no statement given" else "parse"})
            continue
        out.append(
            {
                "sql": sql,
                "statements": [
                    {
                        "capability": str(statement.capability),
                        "tables": statement.tables,
                        "has_where": statement.has_where,
                    }
                    for statement in statements
                ],
                "refusal": check_policy(statements, SqlShellPolicy()),
            }
        )
    return out


DEFAULT_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("console", SQL),
]

DEFAULT_SCENARIO: dict[str, Any] = {**SQ_SCENARIO, "name": "sql_shell_default", "steps": DEFAULT_STEPS}
"""An ``access_policy`` and no ``surface_policy``: every surface is denied."""


def _record(scenario: dict[str, Any], surface_policy: Any) -> dict[str, Any]:
    """Record one console scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**scenario, "site": _site_arguments(scenario["site"])}
    shell = SqlShellService(_ConsoleDb("sqlite+aiosqlite://"), policy=SQ_POLICY, dialect="sqlite")
    with mock.patch.object(sql_shell_module, "time", types.SimpleNamespace(monotonic=lambda: 0.0)):
        result = asyncio.run(
            _run_scenario(
                built,
                hashed,
                tables=SQ_TABLES,
                seed_rows=_sq_seed,
                build_site=_build_sq_site,
                policy=_policy,
                router_extra={"sql_shell": shell, "surface_policy": surface_policy},
            )
        )
    result["site"] = scenario["site"]
    result["console_seed"] = CONSOLE_SEED
    for step, declared in zip(result["steps"], scenario["steps"], strict=True):
        if declared.get("error_varies"):
            step["error_varies"] = True
    return result


def record_admin_sql_shell() -> dict[str, Any]:
    """Record the SQL console scenarios and the analyser corpus."""
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [_record(SQ_SCENARIO, _surfaces), _record(DEFAULT_SCENARIO, None)],
        "analyze": _analysis(),
    }
