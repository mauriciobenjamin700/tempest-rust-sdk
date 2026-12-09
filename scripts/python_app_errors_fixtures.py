"""Record the Python app_errors module for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/app_errors.json``:

- ``requests``: every request of :data:`STEPS` to ``make_app_error_router``
  mounted on a FastAPI app with the SDK exception handlers, over SQLite,
  with its status and raw body. The caller is the ``X-User`` header (an
  invalid one is anonymous); the listing is gated by ``X-Admin: yes``;
- ``ungated``: the same router built without ``admin_dependency``, whose
  ``GET`` is not mounted;
- ``truncate``: ``AppErrorService.truncate`` on edge values;
- ``alerts``: ``app_error_alert`` for hand-built reports, ``occurred_at``
  left out;
- ``columns``: the columns of the concrete table, in declaration order,
  with type, nullability, index flag, server default and foreign keys,
  and its indexes.

Marked on both sides: an id the database generated becomes ``<id:N>``,
numbered by first appearance, and a timestamp ``<ts:SHAPE>``, its digits
replaced by ``9`` so the format is still compared.
"""

from __future__ import annotations

import asyncio
import json
import re
import uuid
from collections.abc import AsyncIterator
from datetime import UTC, datetime
from typing import Any

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import BaseModel, ForbiddenException, register_exception_handlers
from tempest_fastapi_sdk.alerts import app_error_alert
from tempest_fastapi_sdk.app_errors import (
    AppErrorResponseSchema,
    AppErrorService,
    make_app_error_model,
    make_app_error_router,
)
from tempest_fastapi_sdk.db.repository import BaseRepository


class AeUser(BaseModel):
    """The user table the ``user_id`` FK points at."""

    __tablename__ = "ae_users"


AppErrorModel = make_app_error_model(user_table="ae_users", tablename="ae_app_errors")

ANA: str = "00000000-0000-4000-8000-0000000000a1"
"""The authenticated caller."""

BIA: str = "00000000-0000-4000-8000-0000000000b2"
"""A user id a client tries to put in the body."""

KNOWN: frozenset[str] = frozenset({ANA, BIA})
"""Ids the steps choose; every other id is generated and marked."""

UUID_PATTERN: re.Pattern[str] = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
"""A UUID in its canonical text form."""

TIMESTAMP_PATTERN: re.Pattern[str] = re.compile(r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?")
"""A timestamp as a response body writes it."""

ADMIN: dict[str, str] = {"X-Admin": "yes"}
"""The header the listing's admin dependency accepts."""

PREFIX: str = "/api/app-errors"
"""The router's default prefix."""

STEPS: list[dict[str, Any]] = [
    {"method": "POST", "json": {"code": "AUTH_TOKEN_EXPIRED", "message": "TypeError: null"}},
    {"method": "POST", "user": ANA, "json": {
        "code": "PLAN_FAILED", "message": "boom", "severity": "fatal", "platform": "ios",
        "os_version": "18.2", "app_version": "1.4.2+310", "device_model": "iPhone 15 Pro",
        "device_id": "dev-1",
    }},
    {"method": "POST", "user": ANA, "json": {
        "code": "PLAN_FAILED", "message": "again", "severity": "warning", "platform": "android",
        "app_version": "1.4.2+310", "user_id": BIA,
    }},
    {"method": "POST", "user": "not-a-uuid", "json": {"code": "WEB_CRASH", "message": "x", "platform": "web", "severity": "info"}},
    {"method": "POST", "json": {
        "code": "C" * 130, "message": "m" * 4010, "os_version": "o" * 201,
        "app_version": "a" * 200, "device_model": "é" * 250, "device_id": "d" * 300,
    }},
    {"method": "POST", "json": {"code": "", "message": ""}},
    {"method": "POST", "json": {}},
    {"method": "POST", "json": {"code": 5, "message": None, "platform": "windows", "severity": "panic"}},
    {"method": "POST", "json": {"code": "X", "message": "y", "os_version": 18}},
    {"method": "POST", "json": ["code"]},
    {"method": "POST", "raw": "not json"},
    {"method": "POST"},
    {"method": "GET"},
    {"method": "GET", "headers": {"X-Admin": "no"}},
    {"method": "GET", "headers": {"X-Admin": "no"}, "query": "?page=0&start_date=x"},
    {"method": "GET", "headers": ADMIN},
    {"method": "GET", "headers": ADMIN, "query": "?page=2&page_size=2"},
    {"method": "GET", "headers": ADMIN, "query": "?page=9"},
    {"method": "GET", "headers": ADMIN, "query": "?code=PLAN_FAILED"},
    {"method": "GET", "headers": ADMIN, "query": "?code=PLAN_FAILED&app_version=1.4.2%2B310&platform=ios"},
    {"method": "GET", "headers": ADMIN, "query": "?severity=info"},
    {"method": "GET", "headers": ADMIN, "query": f"?user_id={ANA}"},
    {"method": "GET", "headers": ADMIN, "query": f"?user_id={BIA}"},
    {"method": "GET", "headers": ADMIN, "query": "?code="},
    {"method": "GET", "headers": ADMIN, "query": "?start_date=2000-01-01&end_date=2999-12-31"},
    {"method": "GET", "headers": ADMIN, "query": "?start_date=2999-01-01"},
    {"method": "GET", "headers": ADMIN, "query": "?end_date=2000-01-01"},
    {"method": "GET", "headers": ADMIN, "query": "?start_date=2026-05-02&end_date=2026-05-01"},
    {"method": "GET", "headers": ADMIN, "query": "?start_date=2026-05-01&end_date=2026-05-01"},
    {"method": "GET", "headers": ADMIN, "query": "?start_date=2026-13-01&end_date=x"},
    {"method": "GET", "headers": ADMIN, "query": "?start_date=2026-05-01T00:00:00&end_date=2026-05-01T10:00:00"},
    {"method": "GET", "headers": ADMIN, "query": "?start_date=20260501&end_date=2026-5-1"},
    {"method": "GET", "headers": ADMIN, "query": "?platform=windows&severity=panic&user_id=x"},
    {"method": "GET", "headers": ADMIN, "query": "?page=0&page_size=201"},
    {"method": "GET", "headers": ADMIN, "query": "?page=x&page_size=1.5"},
    {"method": "GET", "headers": ADMIN, "query": "?page=0&start_date=x&code=A"},
    {"method": "GET", "headers": ADMIN, "query": "?page_size=200"},
    {"method": "PUT"},
    {"method": "DELETE", "headers": ADMIN},
]
"""The requests, in order, against :data:`PREFIX`."""

TRUNCATE_CASES: list[dict[str, Any]] = [
    {"value": None, "limit": 10},
    {"value": "", "limit": 0},
    {"value": "abc", "limit": 3},
    {"value": "abcd", "limit": 3},
    {"value": "abcdefghijklmnop", "limit": 5},
    {"value": "abcdefghijklmnop", "limit": 11},
    {"value": "abcdefghijklmnop", "limit": 12},
    {"value": "x" * 130, "limit": 120},
    {"value": "é" * 30, "limit": 20},
    {"value": "🚀" * 20, "limit": 15},
]
"""``(value, limit)`` pairs for ``AppErrorService.truncate``."""

REPORT_ID: str = "00000000-0000-4000-8000-0000000000f1"
"""The id of the hand-built reports the alert cases use."""

ALERT_CASES: list[dict[str, Any]] = [
    {
        "code": "PLAN_FAILED", "message": "boom at checkout", "severity": "fatal", "platform": "ios",
        "os_version": "18.2", "app_version": "1.4.2+310", "device_model": "iPhone 15 Pro",
        "device_id": "dev-1", "user_id": ANA,
    },
    {"code": "WEB_CRASH", "message": "x", "platform": "web"},
    {"code": "TOKEN", "message": "Authorization: Bearer abc.def.ghi token=s3cr3t ana@example.com", "severity": "error", "platform": "android"},
    {"code": "TRACE", "message": "frame\n" * 500, "severity": "warning", "platform": "unknown", "os_version": "", "device_model": ""},
]
"""Reports, without ``id`` and ``created_at``, for ``app_error_alert``."""


class Marker:
    """Replace generated ids and timestamps with stable markers."""

    def __init__(self) -> None:
        """Start with no id seen."""
        self.ids: dict[str, str] = {}

    def mark(self, text: str) -> str:
        """Mark every generated id and timestamp in ``text``.

        Args:
            text (str): A response body.

        Returns:
            str: The body with markers.
        """

        def replace_id(match: re.Match[str]) -> str:
            value = match.group()
            if value in KNOWN:
                return value
            return self.ids.setdefault(value, f"<id:{len(self.ids) + 1}>")

        marked = UUID_PATTERN.sub(replace_id, text)
        return TIMESTAMP_PATTERN.sub(lambda match: "<ts:" + re.sub(r"\d", "9", match.group()) + ">", marked)


def _app(sessions: async_sessionmaker[AsyncSession], *, gated: bool) -> FastAPI:
    """Mount the router as a service would.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.
        gated (bool): Pass an ``admin_dependency``, mounting the listing.

    Returns:
        FastAPI: The app.
    """

    async def get_session() -> AsyncIterator[AsyncSession]:
        """Yield one session per request."""
        async with sessions() as session:
            yield session

    def current_user_id_optional(x_user: str | None = Header(default=None)) -> uuid.UUID | None:
        """Read the caller from ``X-User``; a missing or invalid one is anonymous."""
        try:
            return uuid.UUID(x_user) if x_user is not None else None
        except ValueError:
            return None

    def require_admin(x_admin: str | None = Header(default=None)) -> None:
        """Let only ``X-Admin: yes`` through.

        Raises:
            ForbiddenException: Otherwise.
        """
        if x_admin != "yes":
            raise ForbiddenException()

    def service_factory(session: AsyncSession) -> AppErrorService:
        """Build the request's service."""
        return AppErrorService(BaseRepository(session, model=AppErrorModel))

    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_app_error_router(
            service_factory=service_factory,
            session_factory=get_session,
            current_user_id_optional=current_user_id_optional,
            admin_dependency=require_admin if gated else None,
        )
    )
    return app


def _columns() -> list[dict[str, Any]]:
    """Describe the columns of the concrete table.

    Returns:
        list[dict[str, Any]]: Name, SQL type, nullability, index, server
        default and foreign keys.
    """
    return [
        {
            "name": column.name,
            "type": str(column.type),
            "nullable": column.nullable,
            "index": bool(column.index),
            "server_default": str(column.server_default.arg) if column.server_default is not None else None,
            "foreign_keys": sorted(
                f"{key.target_fullname} ON DELETE {key.ondelete}" for key in column.foreign_keys
            ),
        }
        for column in AppErrorModel.__table__.columns
    ]


async def _setup() -> tuple[Any, async_sessionmaker[AsyncSession]]:
    """Create the tables on a fresh in-memory SQLite.

    Returns:
        tuple[Any, async_sessionmaker[AsyncSession]]: Engine and sessions.
    """
    engine = create_async_engine(
        "sqlite+aiosqlite://", poolclass=StaticPool, connect_args={"check_same_thread": False}
    )
    async with engine.begin() as connection:
        await connection.run_sync(
            BaseModel.metadata.create_all, tables=[AeUser.__table__, AppErrorModel.__table__]
        )
    return engine, async_sessionmaker(engine, expire_on_commit=False)


def _replay(client: TestClient, steps: list[dict[str, Any]], marker: Marker) -> list[dict[str, Any]]:
    """Send every step and record its status and marked body.

    Args:
        client (TestClient): The app's client.
        steps (list[dict[str, Any]]): The requests.
        marker (Marker): The id marker.

    Returns:
        list[dict[str, Any]]: Each step with ``status`` and ``body``.
    """
    recorded: list[dict[str, Any]] = []
    for step in steps:
        headers: dict[str, str] = dict(step.get("headers", {}))
        if "user" in step:
            headers["X-User"] = step["user"]
        kwargs: dict[str, Any] = {"headers": headers}
        if "json" in step:
            kwargs["json"] = step["json"]
        if "raw" in step:
            kwargs["content"] = step["raw"]
            headers["Content-Type"] = "application/json"
        response = client.request(step["method"], PREFIX + step.get("query", ""), **kwargs)
        recorded.append({**step, "status": response.status_code, "body": marker.mark(response.text)})
    return recorded


def _alerts() -> list[dict[str, Any]]:
    """Build the alert of every :data:`ALERT_CASES` report.

    Returns:
        list[dict[str, Any]]: The report and its alert, without
        ``occurred_at``.
    """
    created: datetime = datetime(2026, 5, 1, 12, 0, tzinfo=UTC)
    cases: list[dict[str, Any]] = []
    for case in ALERT_CASES:
        report = AppErrorResponseSchema(id=uuid.UUID(REPORT_ID), created_at=created, **case)
        alert = json.loads(app_error_alert(report).model_dump_json())
        alert.pop("occurred_at")
        cases.append({"report": json.loads(report.model_dump_json()), "alert": alert})
    return cases


def record_app_errors() -> dict[str, Any]:
    """Replay every step and record the pure functions.

    Returns:
        dict[str, Any]: The fixture document.
    """
    loop = asyncio.new_event_loop()
    try:
        engine, sessions = loop.run_until_complete(_setup())
        marker = Marker()
        with TestClient(_app(sessions, gated=True), raise_server_exceptions=False) as client:
            requests = _replay(client, STEPS, marker)
        with TestClient(_app(sessions, gated=False), raise_server_exceptions=False) as client:
            ungated = _replay(client, [{"method": "GET", "headers": ADMIN}], marker)
        loop.run_until_complete(engine.dispose())
    finally:
        loop.close()
    return {
        "requests": requests,
        "ungated": ungated,
        "truncate": [
            {**case, "result": AppErrorService.truncate(case["value"], case["limit"])}
            for case in TRUNCATE_CASES
        ],
        "alerts": _alerts(),
        "columns": _columns(),
        "indexes": sorted(
            f"{index.name}:{','.join(column.name for column in index.columns)}"
            for index in AppErrorModel.__table__.indexes
        ),
    }
