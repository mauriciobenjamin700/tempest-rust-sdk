"""Record the Python admin panel for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin.json``.

Each scenario builds a real FastAPI app with ``make_admin_router`` over an
``AdminSite`` on SQLite in memory, seeds the same rows the Rust test seeds,
and replays a list of requests. Every step records the request as sent
(cookies and tokens already substituted), the clock it ran at, the status,
the headers the panel sets and the raw body; each scenario ends with the
rows of its tables.

What would change between runs is pinned: one clock per step drives
``utcnow`` (column defaults included), the router's ``datetime.now``, the
``itsdangerous`` timestamp, the throttles and the TOTP check; ids come from
a counter (``UUID(int=n)``) through a ``before_insert`` listener; and
``secrets.token_urlsafe`` returns ``t<n>x<nbytes>``. The backend's
throwaway hash for unknown accounts is built before the tokens are pinned,
since Rust's draws no token. What cannot be pinned
is replaced by a marker on both sides: the ``expires=`` of a deleted cookie
(``<now>``). The static files are compared by SHA-256.

The bundled templates, the stylesheet, the HTMX bundle and the message
catalog are copied next to the Rust module, so the Rust renderer reads the
same bytes Jinja2 does.
"""

from __future__ import annotations

import asyncio
import base64
import datetime
import decimal
import hashlib
import json
import pathlib
import re
import secrets
import shutil
import types
import urllib.parse
import uuid
from collections.abc import Callable
from typing import Any
from unittest import mock

import bcrypt
import httpx
import itsdangerous.timed as itsdangerous_timed
import pyotp
from fastapi import FastAPI
from sqlalchemy import JSON, Date, Float, String, Text, event, select
from sqlalchemy.orm import Mapped, mapped_column

import tempest_fastapi_sdk.admin._router_scope as admin_router_scope_module
import tempest_fastapi_sdk.admin._routes_auth as admin_routes_auth_module
import tempest_fastapi_sdk.admin._routes_pages as admin_routes_pages_module
import tempest_fastapi_sdk.admin.auth as admin_auth_module
import tempest_fastapi_sdk.admin.router as admin_router_module
import tempest_fastapi_sdk.utils.datetime as datetime_module
import tempest_fastapi_sdk.utils.totp as totp_module
from tempest_fastapi_sdk import AsyncDatabaseManager, BaseModel
from tempest_fastapi_sdk.db import BaseUserModel, MFAMixin
from tempest_fastapi_sdk.utils import AttemptThrottle, InMemoryThrottleBackend, PasswordUtils
from tempest_fastapi_sdk.admin import (
    ADMIN_MESSAGES,
    AdminModel,
    AdminPermissionEnum,
    AdminSite,
    AdminTheme,
    UserModelAuthBackend,
    make_admin_router,
)
from tempest_fastapi_sdk.admin.spreadsheet_io import XLSX_MEDIA_TYPE

from python_spreadsheet_fixtures import dump as dump_workbook

ADMIN_SOURCE: pathlib.Path = pathlib.Path(admin_router_module.__file__).resolve().parent
"""The Python admin package the assets are copied from."""

CRATE: pathlib.Path = pathlib.Path(__file__).resolve().parents[1] / "crates" / "tempest-rust-sdk"
"""The Rust crate the assets are copied into."""

TEMPLATES: tuple[str, ...] = (
    "_macros.html",
    "action_secrets.html",
    "autocomplete.html",
    "base.html",
    "dashboard.html",
    "detail.html",
    "form.html",
    "list.html",
    "login.html",
    "mfa.html",
    "search.html",
)
"""The templates the ported routes render."""

FIXED_NOW: datetime.datetime = datetime.datetime(2026, 1, 1, 12, 0, tzinfo=datetime.UTC)
"""The clock of the first step; each step runs one minute later."""

SECRET_KEY: str = "contract-admin-secret-with-at-least-32-bytes"
"""The admin signing key."""

PASSWORD: str = "Str0ng-pass!"
"""The password of every seeded account."""

BCRYPT_SALT: bytes = b"$2b$04$abcdefghijklmnopqrstuu"
"""A fixed salt, so the seeded hash is the same on every recording."""

MFA_SECRET: str = "JBSWY3DPEHPK3PXP"
"""The TOTP secret of the MFA-enrolled admin."""


class ContractUser(BaseUserModel, MFAMixin):
    """The user table: ``BaseUserModel`` with ``MFAMixin`` and ``name``."""

    __tablename__ = "admin_users"

    name: Mapped[str | None] = mapped_column(String(80), nullable=True, default=None)


class ContractProduct(BaseModel):
    """A catalog row with one column of each widget the slice renders."""

    __tablename__ = "products"

    name: Mapped[str] = mapped_column(String(120))
    sku: Mapped[str] = mapped_column(String(32), unique=True)
    description: Mapped[str | None] = mapped_column(Text, nullable=True, default=None)
    price: Mapped[float] = mapped_column(Float, default=0.0)
    quantity: Mapped[int] = mapped_column(default=0)
    in_stock: Mapped[bool] = mapped_column(default=True)
    released_on: Mapped[datetime.date | None] = mapped_column(Date, nullable=True, default=None)
    attributes: Mapped[dict[str, Any] | None] = mapped_column(JSON, nullable=True, default=None)


class ContractCategory(BaseModel):
    """A small table counted with ``count_strategy="none"``."""

    __tablename__ = "categories"

    title: Mapped[str] = mapped_column(String(60))
    position: Mapped[int | None] = mapped_column(nullable=True, default=None)


USER_COLUMNS: tuple[str, ...] = (
    "id",
    "email",
    "name",
    "is_active",
    "is_admin",
    "hashed_password",
    "last_login_at",
    "email_verified_at",
    "totp_secret",
    "totp_enabled_at",
    "totp_last_step",
    "created_at",
    "updated_at",
)
PRODUCT_COLUMNS: tuple[str, ...] = (
    "id",
    "name",
    "sku",
    "description",
    "price",
    "quantity",
    "in_stock",
    "released_on",
    "attributes",
    "is_active",
    "created_at",
    "updated_at",
)
CATEGORY_COLUMNS: tuple[str, ...] = ("id", "title", "position", "is_active", "created_at", "updated_at")
TABLES: tuple[tuple[str, type[BaseModel], tuple[str, ...]], ...] = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("products", ContractProduct, PRODUCT_COLUMNS),
    ("categories", ContractCategory, CATEGORY_COLUMNS),
)
HEADERS: tuple[str, ...] = (
    "content-type",
    "location",
    "retry-after",
    "cache-control",
    "pragma",
    "referrer-policy",
    "content-disposition",
)
"""Response headers the contract compares, besides ``Set-Cookie``."""


def _hours_before(hours: int) -> datetime.datetime:
    """Return ``FIXED_NOW`` minus ``hours``."""
    return FIXED_NOW - datetime.timedelta(hours=hours)


def _seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Return the rows every scenario starts from, in JSON form."""
    user = {
        "is_active": True,
        "is_admin": True,
        "hashed_password": hashed,
        "last_login_at": None,
        "email_verified_at": None,
        "totp_secret": None,
        "totp_enabled_at": None,
        "totp_last_step": None,
        "name": None,
    }
    return {
        "admin_users": [
            {**user, "id": str(uuid.UUID(int=0xA1)), "email": "ana@example.com", "name": "Ana", "created_at": _hours_before(9)},
            {**user, "id": str(uuid.UUID(int=0xA2)), "email": "bob@example.com", "is_admin": False, "created_at": _hours_before(8)},
            {**user, "id": str(uuid.UUID(int=0xA3)), "email": "ina@example.com", "is_active": False, "created_at": _hours_before(7)},
            {
                **user,
                "id": str(uuid.UUID(int=0xA4)),
                "email": "mia@example.com",
                "totp_secret": MFA_SECRET,
                "totp_enabled_at": _hours_before(20),
                "created_at": _hours_before(6),
            },
        ],
        "products": [
            {
                "id": str(uuid.UUID(int=0xB1)),
                "name": "Blue widget",
                "sku": "W-1",
                "description": "A <b>blue</b> widget & more",
                "price": 9.5,
                "quantity": 3,
                "in_stock": True,
                "released_on": datetime.date(2025, 3, 1),
                "attributes": {"size": "M", "colors": ["blue", "azul é"], "n": 2},
                "is_active": True,
                "created_at": _hours_before(5),
            },
            {
                "id": str(uuid.UUID(int=0xB2)),
                "name": "Red widget",
                "sku": "W-2",
                "description": None,
                "price": 10.0,
                "quantity": 0,
                "in_stock": False,
                "released_on": None,
                "attributes": None,
                "is_active": True,
                "created_at": _hours_before(4),
            },
            {
                "id": str(uuid.UUID(int=0xB3)),
                "name": "Gadget",
                "sku": "G-1",
                "description": "Pocket gadget",
                "price": 1234.25,
                "quantity": 12,
                "in_stock": True,
                "released_on": datetime.date(2024, 12, 31),
                "attributes": [],
                "is_active": False,
                "created_at": _hours_before(3),
            },
        ],
        "categories": [
            {"id": str(uuid.UUID(int=0xC1)), "title": "Tools", "position": 1, "is_active": True, "created_at": _hours_before(2)},
            {"id": str(uuid.UUID(int=0xC2)), "title": "Toys", "position": None, "is_active": True, "created_at": _hours_before(1)},
        ],
    }


def _json_value(value: Any) -> Any:
    """Return a column value as both sides write it."""
    if isinstance(value, uuid.UUID):
        return str(value)
    if isinstance(value, datetime.datetime):
        aware = value if value.tzinfo is not None else value.replace(tzinfo=datetime.UTC)
        return aware.isoformat()
    if isinstance(value, datetime.date):
        return value.isoformat()
    if isinstance(value, decimal.Decimal):
        return float(value)
    return value


def _json_rows(rows: dict[str, list[dict[str, Any]]]) -> dict[str, list[dict[str, Any]]]:
    """Return ``rows`` with every value in its JSON form."""
    return {
        table: [{key: _json_value(value) for key, value in row.items()} for row in table_rows]
        for table, table_rows in rows.items()
    }


class Clock:
    """The scenario clock, moved by the step loop."""

    def __init__(self) -> None:
        """Start at ``FIXED_NOW``."""
        self.now: datetime.datetime = FIXED_NOW

    def datetime_class(self) -> type[datetime.datetime]:
        """Return a ``datetime`` whose ``now`` reads this clock."""
        clock = self

        class Real(type):
            """Keep ``isinstance(value, datetime)`` true for real datetimes."""

            def __instancecheck__(cls, instance: Any) -> bool:
                """Answer as the real ``datetime`` class does."""
                return isinstance(instance, datetime.datetime)

        class MovingDatetime(datetime.datetime, metaclass=Real):
            """``datetime`` whose ``now`` is the scenario clock."""

            @classmethod
            def now(cls, tz: datetime.tzinfo | None = None) -> MovingDatetime:  # type: ignore[override]
                """Return the scenario clock in ``tz``."""
                return cls.fromtimestamp(clock.now.timestamp(), tz)

        return MovingDatetime

    def timestamp(self) -> float:
        """Return the clock as Unix seconds."""
        return self.now.timestamp()


class Counter:
    """The ids and random tokens of one scenario, drawn in order."""

    def __init__(self) -> None:
        """Start both sequences at 1."""
        self.ids: int = 0
        self.tokens: int = 0

    def uuid(self) -> uuid.UUID:
        """Return the next id, ``UUID(int=n)``."""
        self.ids += 1
        return uuid.UUID(int=self.ids)

    def token(self, nbytes: int | None = None) -> str:
        """Return the next token, ``t<n>x<nbytes>``."""
        self.tokens += 1
        return f"t{self.tokens}x{nbytes}"


def _canonical_cookie(header: str) -> str:
    """Mark the ``expires=`` of a deleted cookie."""
    return "; ".join(
        "expires=<now>" if part.lower().startswith("expires=") else part for part in header.split("; ")
    )


def _set_cookie_value(headers: list[str], name: str) -> str:
    """Read the raw value of cookie ``name`` out of ``Set-Cookie`` headers."""
    for header in headers:
        first = header.split("; ", 1)[0]
        cookie_name, _, value = first.partition("=")
        if cookie_name == name:
            return value
    raise KeyError(name)


def _form_value(body: str, name: str) -> str:
    """Read the ``value`` of the first input named ``name`` in a page."""
    match = re.search(rf'name="{re.escape(name)}" value="([^"]*)"', body)
    if match is None:
        raise KeyError(name)
    return match.group(1)


def _substitute(value: Any, saved: dict[str, str], now: datetime.datetime) -> Any:
    """Replace ``{name}`` with a saved value and ``{totp}`` with the code now."""
    if isinstance(value, str):
        value = value.replace("{totp}", pyotp.TOTP(MFA_SECRET).at(now))
        for name, saved_value in saved.items():
            value = value.replace("{" + name + "}", saved_value)
        return value
    if isinstance(value, list):
        return [_substitute(item, saved, now) for item in value]
    if isinstance(value, dict):
        return {key: _substitute(item, saved, now) for key, item in value.items()}
    return value


def _cookie_header(cookies: dict[str, str]) -> str:
    """Join ``cookies`` into one ``Cookie`` header."""
    return "; ".join(f"{name}={value}" for name, value in cookies.items())


Tables = tuple[tuple[str, type[BaseModel], tuple[str, ...]], ...]
"""A scenario's tables: name, model and the columns its rows record."""


async def _seed_rows(db: AsyncDatabaseManager, rows: dict[str, list[dict[str, Any]]], tables: Tables) -> None:
    """Insert the seed rows with their own ids and timestamps."""
    async with db.engine.begin() as connection:
        for table, model, _columns in tables:
            for row in rows[table]:
                values = dict(row)
                if "id" in values:
                    values["id"] = uuid.UUID(values["id"])
                if "created_at" in values:
                    values.setdefault("updated_at", values["created_at"])
                await connection.execute(model.__table__.insert().values(**values))


async def _rows(db: AsyncDatabaseManager, tables_read: Tables) -> dict[str, list[dict[str, Any]]]:
    """Return the rows of every table, in primary-key order."""
    tables: dict[str, list[dict[str, Any]]] = {}
    async with db.engine.connect() as connection:
        for name, model, columns in tables_read:
            table = model.__table__
            result = await connection.execute(select(table).order_by(*table.primary_key.columns))
            tables[name] = [
                {column: _json_value(getattr(row, column)) for column in columns} for row in result.fetchall()
            ]
    return tables


def _build_site(scenario: dict[str, Any]) -> AdminSite:
    """Build the scenario's site with the three registered models."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(
            ContractProduct,
            search_fields=["name", "sku"],
            list_filter=["in_stock", "sku"],
            readonly_fields=["quantity"] if scenario["locale"] == "pt-BR" else (),
            ordering="name",
            page_size=2,
        )
    )
    site.register(
        AdminModel(
            ContractUser,
            list_display=["email", "name", "is_admin", "last_login_at"],
            search_fields=["email", "name"],
            can_create=False,
            can_delete=False,
            can_toggle_active=False,
        )
    )
    site.register(
        AdminModel(
            ContractCategory,
            verbose_name="Kind",
            readonly_fields=["position"],
            ordering="-title",
            count_strategy="none",
            can_delete=False,
            page_size=1,
        )
    )
    return site


def _deny_policy(_principal: Any, admin: AdminModel[Any], action: AdminPermissionEnum) -> bool:
    """Hide ``categories`` and refuse deleting a product."""
    if admin.get_slug() == "categories":
        return False
    return not (admin.get_slug() == "products" and action is AdminPermissionEnum.DELETE)


async def _run_scenario(
    scenario: dict[str, Any],
    hashed: str,
    *,
    tables: Tables = TABLES,
    seed_rows: Callable[[str], dict[str, list[dict[str, Any]]]] = _seed,
    build_site: Callable[[dict[str, Any]], AdminSite] = _build_site,
    policy: Callable[[Any, AdminModel[Any], AdminPermissionEnum], bool] = _deny_policy,
    router_extra: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Build the scenario's app, replay its steps and record everything.

    ``tables``, ``seed_rows``, ``build_site`` and ``policy`` default to this
    module's; the export recorder passes its own. ``export_max_rows`` goes to
    ``make_admin_router`` when the scenario sets it, and ``router_extra``
    (an ``action_policy``, say) always.
    """
    counter = Counter()
    clock = Clock()
    db = AsyncDatabaseManager("sqlite+aiosqlite://")
    await db.connect()
    async with db.engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all)
    seed = seed_rows(hashed)
    await _seed_rows(db, seed, tables)
    throttle_clock: Callable[[], float] = clock.timestamp
    backend = UserModelAuthBackend(ContractUser, mfa_issuer="Contract")
    backend._password_utils = PasswordUtils()
    backend._password_utils.dummy_verify(PASSWORD)
    extra: dict[str, Any] = {}
    if "export_max_rows" in scenario:
        extra["export_max_rows"] = scenario["export_max_rows"]
    app = FastAPI()
    app.include_router(
        make_admin_router(
            build_site(scenario),
            db=db,
            auth_backend=backend,
            secret_key=SECRET_KEY,
            cookie_secure=scenario["cookie_secure"],
            show_metrics=False,
            access_policy=policy if scenario["policy"] else None,
            login_throttle=AttemptThrottle(
                InMemoryThrottleBackend(clock=throttle_clock), max_attempts=3, window_seconds=900
            ),
            login_ip_throttle=(
                AttemptThrottle(InMemoryThrottleBackend(clock=throttle_clock), max_attempts=2, window_seconds=900)
                if scenario.get("ip_throttle")
                else False
            ),
            mfa_throttle=AttemptThrottle(
                InMemoryThrottleBackend(clock=throttle_clock), max_attempts=2, window_seconds=600
            ),
            **extra,
            **(router_extra or {}),
        )
    )

    @event.listens_for(BaseModel, "before_insert", propagate=True)
    def _pin_insert(_mapper: Any, _connection: Any, target: Any) -> None:
        target.id = counter.uuid()

    recorded: list[dict[str, Any]] = []
    saved: dict[str, str] = {}
    cookies: dict[str, str] = {}
    moving = clock.datetime_class()
    patches = [
        mock.patch.object(datetime_module, "datetime", moving),
        mock.patch.object(admin_routes_auth_module, "datetime", moving),
        mock.patch.object(admin_routes_pages_module, "datetime", moving),
        mock.patch.object(admin_router_scope_module, "datetime", moving),
        mock.patch.object(admin_auth_module, "utcnow", lambda: clock.now),
        mock.patch.object(itsdangerous_timed, "time", types.SimpleNamespace(time=clock.timestamp)),
        mock.patch.object(totp_module, "time", types.SimpleNamespace(time=clock.timestamp)),
        mock.patch.object(secrets, "token_urlsafe", counter.token),
    ]
    for patch in patches:
        patch.start()
    try:
        transport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for index, step in enumerate(scenario["steps"]):
                clock.now = FIXED_NOW + datetime.timedelta(minutes=index)
                for name in step.get("drop_cookies", []):
                    cookies.pop(name, None)
                request = _substitute(step["request"], saved, clock.now)
                sent_cookies = {**cookies, **request.get("cookies", {})}
                headers: dict[str, str] = {}
                content: str | bytes | None = None
                content_type: str | None = None
                if "files" in request:
                    content = _multipart(request.get("form", []), request["files"])
                    content_type = f"multipart/form-data; boundary={MULTIPART_BOUNDARY}"
                    headers["content-type"] = content_type
                elif "form" in request:
                    content = urllib.parse.urlencode([tuple(pair) for pair in request["form"]])
                    headers["content-type"] = "application/x-www-form-urlencoded"
                if sent_cookies:
                    headers["cookie"] = _cookie_header(sent_cookies)
                client.cookies.clear()
                response = await client.request(
                    request["method"],
                    request["path"],
                    content=content,
                    headers=headers,
                )
                set_cookie = response.headers.get_list("set-cookie")
                for header in set_cookie:
                    name, _, value = header.split("; ", 1)[0].partition("=")
                    if "max-age=0" in header.lower():
                        cookies.pop(name, None)
                    else:
                        cookies[name] = value
                body_bytes = response.content
                body: str | None = None
                digest: str | None = None
                workbook: list[dict[str, Any]] | None = None
                if response.headers.get("content-type") == XLSX_MEDIA_TYPE:
                    workbook = dump_workbook(body_bytes)
                elif step.get("digest"):
                    digest = hashlib.sha256(body_bytes).hexdigest()
                else:
                    body = response.text
                for name, field in step.get("save", {}).items():
                    saved[name] = _form_value(response.text, field)
                if "save_location" in step:
                    saved[step["save_location"]] = response.headers["location"].rsplit("/", 1)[-1]
                for name, cookie in step.get("save_cookie", {}).items():
                    saved[name] = _set_cookie_value(set_cookie, cookie)
                recorded.append(
                    {
                        "name": step["name"],
                        "now": clock.now.isoformat(),
                        "request": {
                            **request,
                            "cookie": headers.get("cookie"),
                            "body": content if not isinstance(content, bytes) else None,
                            **({"body_base64": base64.b64encode(content).decode()} if isinstance(content, bytes) else {}),
                            **({"content_type": content_type} if content_type else {}),
                        },
                        "status": response.status_code,
                        "headers": {name: response.headers.get(name) for name in HEADERS if name in response.headers},
                        "set_cookie": [_canonical_cookie(value) for value in set_cookie],
                        "body": body,
                        "sha256": digest,
                        "length": None if workbook is not None else len(body_bytes),
                        **({"xlsx": workbook} if workbook is not None else {}),
                    }
                )
        rows = await _rows(db, tables)
    finally:
        for patch in reversed(patches):
            patch.stop()
        event.remove(BaseModel, "before_insert", _pin_insert)
        await db.disconnect()
    return {
        "name": scenario["name"],
        "locale": scenario["locale"],
        "site": scenario["site"],
        "cookie_secure": scenario["cookie_secure"],
        "policy": scenario["policy"],
        "ip_throttle": scenario.get("ip_throttle", False),
        **extra,
        "seed": _json_rows(seed),
        "steps": recorded,
        "rows": rows,
    }


def _get(name: str, path: str, **extra: Any) -> dict[str, Any]:
    """A GET step."""
    return {"name": name, "request": {"method": "GET", "path": path}, **extra}


MULTIPART_BOUNDARY: str = "tempest-contract-boundary"
"""The boundary of every multipart step, so both SDKs get the same bytes."""


def _multipart(form: list[list[str]], files: list[list[Any]]) -> str | bytes:
    """A ``multipart/form-data`` body: the text fields, then each file.

    A file's content is text, or ``{"base64": ...}`` for binary content
    (an ``.xlsx``); the step keeps the base64 so the fixture stays JSON.

    Args:
        form (list[list[str]]): ``[name, value]`` text fields.
        files (list[list[Any]]): ``[name, filename, content_type, content]``.

    Returns:
        str | bytes: The body, CRLF-delimited on :data:`MULTIPART_BOUNDARY`;
        ``bytes`` when a file is binary, ``str`` otherwise.
    """
    parts: list[str | bytes] = [
        f'--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'
        for name, value in form
    ]
    for name, filename, kind, content in files:
        head = (
            f'--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name="{name}"; '
            f'filename="{filename}"\r\nContent-Type: {kind}\r\n\r\n'
        )
        if isinstance(content, dict):
            parts.extend([head, base64.b64decode(content["base64"]), "\r\n"])
        else:
            parts.append(f"{head}{content}\r\n")
    parts.append(f"--{MULTIPART_BOUNDARY}--\r\n")
    if all(isinstance(part, str) for part in parts):
        return "".join(part for part in parts if isinstance(part, str))
    return b"".join(part.encode() if isinstance(part, str) else part for part in parts)


def _upload(
    name: str, path: str, form: list[list[str]], files: list[list[Any]], **extra: Any
) -> dict[str, Any]:
    """A POST step with a multipart body carrying ``files``."""
    return {
        "name": name,
        "request": {"method": "POST", "path": path, "form": form, "files": files},
        **extra,
    }


def _post(name: str, path: str, form: list[list[str]], **extra: Any) -> dict[str, Any]:
    """A POST step with an urlencoded form."""
    return {"name": name, "request": {"method": "POST", "path": path, "form": form}, **extra}


def _login(name: str, email: str, password: str = PASSWORD, csrf: str = "{login_csrf}", **extra: Any) -> dict[str, Any]:
    """A login submit."""
    return _post(
        name,
        "/admin/login",
        [["identifier", email], ["password", password], ["csrf_token", csrf]],
        **extra,
    )


PRODUCT_FORM: list[list[str]] = [
    ["name", "  Green widget "],
    ["sku", "W-3"],
    ["description", ""],
    ["price", "2.50"],
    ["quantity", "7"],
    ["in_stock", "on"],
    ["released_on", "2026-02-03"],
    ["attributes", '{"b": 1, "a": "ü"}'],
    ["is_active", "true"],
]

EN_STEPS: list[dict[str, Any]] = [
    _get("anonymous_dashboard", "/admin/"),
    _get("anonymous_list", "/admin/m/products/"),
    _post("anonymous_create", "/admin/m/products/new", [["name", "x"]]),
    _get("login_form", "/admin/login?next=/admin/m/products/", save={"login_csrf": "csrf_token"}),
    _login("login_without_csrf", "ana@example.com", csrf=""),
    _get("login_form_again", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_wrong_password", "ana@example.com", "wrong"),
    _login("login_unknown", "ghost@example.com"),
    _post("login_missing_password", "/admin/login", [["identifier", "ana@example.com"], ["csrf_token", "{login_csrf}"]]),
    _login("login_not_admin", "bob@example.com"),
    _login("login_inactive", "ina@example.com"),
    _login("login_ok", "ANA@example.com", save_cookie={"session": "tempest_admin"}),
    _get("login_form_signed_in", "/admin/login"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("list", "/admin/m/products/"),
    _get("list_page_2", "/admin/m/products/?page=2"),
    _get("list_page_past_end", "/admin/m/products/?page=9"),
    _get("list_page_zero", "/admin/m/products/?page=0"),
    _get("list_page_not_int", "/admin/m/products/?page=abc"),
    _get("list_sorted", "/admin/m/products/?sort=price&dir=desc&q=widget"),
    _get("list_sort_unknown", "/admin/m/products/?sort=attributes&dir=desc"),
    _get("list_filtered", "/admin/m/products/?filter_in_stock=false&filter_sku=W-2&flash=Saved+%26+done&flash_cat=warning"),
    _get("list_in_stock", "/admin/m/products/?filter_in_stock=TRUE"),
    _get("list_search_two_words", "/admin/m/products/?q=blue+WIDGET"),
    _get("list_search_nothing", "/admin/m/products/?q=nothing"),
    _get("list_unknown", "/admin/m/nope/"),
    _get("list_users", "/admin/m/admin_users/"),
    _get("list_categories", "/admin/m/categories/"),
    _get("list_categories_page_2", "/admin/m/categories/?page=2"),
    _get("detail", "/admin/m/products/00000000-0000-0000-0000-0000000000b1"),
    _get("detail_missing", "/admin/m/products/00000000-0000-0000-0000-0000000000ff"),
    _get("detail_not_uuid", "/admin/m/products/not-a-uuid"),
    _get("detail_user", "/admin/m/admin_users/00000000-0000-0000-0000-0000000000a1"),
    _get("create_form", "/admin/m/products/new?name=Pre&sku=P-1&unknown=1"),
    _get("create_form_users", "/admin/m/admin_users/new"),
    _post("create_missing_csrf", "/admin/m/products/new", [["name", "x"]]),
    _post("create_bad_csrf", "/admin/m/products/new", [["csrf_token", "nope"], ["name", "x"]]),
    _post(
        "create_invalid",
        "/admin/m/products/new",
        [["csrf_token", "{csrf}"], ["name", ""], ["sku", "W-9"], ["price", "cheap"], ["quantity", "1.5"], ["released_on", "2026-13-01"], ["attributes", "{oops"]],
    ),
    _post("create_conflict", "/admin/m/products/new", [["csrf_token", "{csrf}"], ["name", "Dup"], ["sku", "W-1"]]),
    _post("create_ok", "/admin/m/products/new", [["csrf_token", "{csrf}"], *PRODUCT_FORM], save_location="created"),
    _get("created_detail", "/admin/m/products/{created}"),
    _get("edit_form", "/admin/m/products/{created}/edit", save={"version": "_row_version"}),
    _get("edit_form_categories", "/admin/m/categories/00000000-0000-0000-0000-0000000000c1/edit"),
    _post(
        "edit_invalid",
        "/admin/m/products/{created}/edit",
        [["csrf_token", "{csrf}"], ["_row_version", "{version}"], ["name", "Green"], ["sku", "W-3"], ["price", "x"]],
    ),
    _post(
        "edit_ok",
        "/admin/m/products/{created}/edit",
        [["csrf_token", "{csrf}"], ["_row_version", "{version}"], ["name", "Green widget v2"], ["sku", "W-3"], ["price", "3"], ["description", "Now <i>green</i>"]],
    ),
    _post(
        "edit_stale",
        "/admin/m/products/{created}/edit",
        [["csrf_token", "{csrf}"], ["_row_version", "{version}"], ["name", "Lost"], ["sku", "W-3"]],
    ),
    _post(
        "edit_conflict",
        "/admin/m/products/{created}/edit",
        [["csrf_token", "{csrf}"], ["name", "Green"], ["sku", "W-2"]],
    ),
    _post("edit_category", "/admin/m/categories/00000000-0000-0000-0000-0000000000c2/edit", [["csrf_token", "{csrf}"], ["title", "Games"], ["position", "9"]]),
    _post("edit_user", "/admin/m/admin_users/00000000-0000-0000-0000-0000000000a2/edit", [["csrf_token", "{csrf}"], ["email", "bob@example.com"], ["name", "Bob"], ["is_active", "true"]]),
    _post("edit_unchanged", "/admin/m/categories/00000000-0000-0000-0000-0000000000c1/edit", [["csrf_token", "{csrf}"], ["title", "Tools"], ["is_active", "true"]]),
    _get("detail_after_edit", "/admin/m/products/{created}"),
    _post("delete_bad_csrf", "/admin/m/products/{created}/delete", [["csrf_token", "x"]]),
    _post("delete_users_disabled", "/admin/m/admin_users/00000000-0000-0000-0000-0000000000a2/delete", [["csrf_token", "{csrf}"]]),
    _post("delete_ok", "/admin/m/products/{created}/delete", [["csrf_token", "{csrf}"]]),
    _post("delete_again", "/admin/m/products/{created}/delete", [["csrf_token", "{csrf}"]]),
    _post(
        "bulk_deactivate",
        "/admin/m/products/bulk",
        [["csrf_token", "{csrf}"], ["action", "deactivate"], ["ids", "00000000-0000-0000-0000-0000000000b1"], ["ids", "00000000-0000-0000-0000-0000000000b2"]],
    ),
    _post("bulk_unknown", "/admin/m/products/bulk", [["csrf_token", "{csrf}"], ["action", "explode"], ["ids", "00000000-0000-0000-0000-0000000000b1"]]),
    _post("bulk_bad_csrf", "/admin/m/products/bulk", [["csrf_token", "nope"], ["action", "deactivate"], ["ids", "00000000-0000-0000-0000-0000000000b3"]]),
    _post("bulk_no_ids", "/admin/m/products/bulk", [["csrf_token", "{csrf}"], ["action", "explode"]]),
    _post("bulk_users_toggle", "/admin/m/admin_users/bulk", [["csrf_token", "{csrf}"], ["action", "activate"], ["ids", "00000000-0000-0000-0000-0000000000a3"]]),
    _post("bulk_delete", "/admin/m/products/bulk", [["csrf_token", "{csrf}"], ["action", "delete"], ["ids", "00000000-0000-0000-0000-0000000000b3"]]),
    _get("list_after_bulk", "/admin/m/products/"),
    _get("search_empty", "/admin/search"),
    _get("search", "/admin/search?q=widget"),
    _get("search_users", "/admin/search?q=example"),
    _get("search_nothing", "/admin/search?q=zzz"),
    _get("search_eight_words", "/admin/search?q=a+b+c+d+e+f+g+h"),
    _get("search_too_many_words", "/admin/search?q=a+b+c+d+e+f+g+h+i"),
    _get("static_css", "/admin/static/admin.css", digest=True),
    _get("static_missing", "/admin/static/nope.css"),
    _get("static_escape", "/admin/static/..%2F__init__.py"),
    _get("htmx", "/admin/_ssr/htmx.js", digest=True),
    _post("logout_bad_csrf", "/admin/logout", [["csrf_token", "nope"]]),
    _post("logout", "/admin/logout", [["csrf_token", "{csrf}"]]),
    {
        "name": "dashboard_after_logout",
        "request": {"method": "GET", "path": "/admin/", "cookies": {"tempest_admin": "{session}"}},
    },
    _get("login_form_mfa", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_mfa", "mia@example.com"),
    _get("dashboard_mfa_pending", "/admin/"),
    _get("mfa_form", "/admin/mfa", save={"mfa_csrf": "csrf_token"}),
    _post("mfa_bad_csrf", "/admin/mfa", [["code", "000000"], ["csrf_token", "x"]]),
    _post("mfa_wrong", "/admin/mfa", [["code", "000000"], ["csrf_token", "{mfa_csrf}"]]),
    _post("mfa_ok", "/admin/mfa", [["code", "{totp}"], ["csrf_token", "{mfa_csrf}"]]),
    _get("mfa_form_done", "/admin/mfa"),
    _get("dashboard_mfa", "/admin/"),
    _get("login_form_throttle", "/admin/login", drop_cookies=["tempest_admin"], save={"login_csrf": "csrf_token"}),
    _login("throttle_1", "ana@example.com", "bad-1"),
    _login("throttle_2", "ana@example.com", "bad-2"),
    _login("throttle_3", "ana@example.com", "bad-3"),
    _login("throttle_4", "ana@example.com"),
    _get("mfa_without_session", "/admin/mfa"),
    {
        "name": "tampered_session",
        "request": {"method": "GET", "path": "/admin/", "cookies": {"tempest_admin": "abc.def.ghi"}},
    },
]

PT_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_wrong_password", "ana@example.com", "wrong"),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("list", "/admin/m/products/?page=2"),
    _get("list_categories_denied", "/admin/m/categories/"),
    _get("detail", "/admin/m/products/00000000-0000-0000-0000-0000000000b1"),
    _get("edit_form", "/admin/m/products/00000000-0000-0000-0000-0000000000b2/edit"),
    _post("edit_invalid", "/admin/m/products/00000000-0000-0000-0000-0000000000b2/edit", [["csrf_token", "{csrf}"], ["name", ""], ["sku", "W-2"]]),
    _get("create_form", "/admin/m/products/new"),
    _post("delete_denied", "/admin/m/products/00000000-0000-0000-0000-0000000000b2/delete", [["csrf_token", "{csrf}"]]),
    _post("bulk_delete_denied", "/admin/m/products/bulk", [["csrf_token", "{csrf}"], ["action", "delete"], ["ids", "00000000-0000-0000-0000-0000000000b2"]]),
    _post("bulk_activate", "/admin/m/products/bulk", [["csrf_token", "{csrf}"], ["action", "activate"], ["ids", "00000000-0000-0000-0000-0000000000b3"]]),
    _get("search", "/admin/search?q=Gad"),
    _get("search_too_long", "/admin/search?q=" + "x" * 201),
]

IP_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("ip_1", "ghost-1@example.com"),
    _login("ip_2", "ghost-2@example.com"),
    _login("ip_3", "ghost-3@example.com"),
]
"""Three failed logins from one address, each with its own identifier: the
third goes past the per-IP limit of the scenario."""

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "en",
        "locale": "en",
        "cookie_secure": True,
        "policy": False,
        "site": {
            "title": "Contract Admin",
            "site_url": "https://example.com/",
            "locale": "en",
            "theme": None,
        },
        "steps": EN_STEPS,
    },
    {
        "name": "pt_br_policy",
        "locale": "pt-BR",
        "cookie_secure": False,
        "policy": True,
        "site": {
            "title": "Painel",
            "brand": "servus-admin",
            "index_subtitle": "Gestão & operação",
            "locale": "pt-BR",
            "theme": {"accent": "#0f766e", "dark_mode": True, "font_family": "Inter, sans-serif", "footer_text": "Feito com cuidado", "logo_url": "/logo.svg"},
        },
        "steps": PT_STEPS,
    },
    {
        "name": "ip_throttle",
        "locale": "en",
        "cookie_secure": False,
        "policy": False,
        "ip_throttle": True,
        "site": {"title": "Contract Admin", "locale": "en", "theme": None},
        "steps": IP_STEPS,
    },
]


def _site_arguments(site: dict[str, Any]) -> dict[str, Any]:
    """Return the ``AdminSite`` keyword arguments of a scenario."""
    arguments = {key: value for key, value in site.items() if key != "theme"}
    if site.get("theme") is not None:
        arguments["theme"] = AdminTheme(**site["theme"])
    return arguments


def copy_admin_assets() -> None:
    """Copy the templates, stylesheet, HTMX bundle and catalog next to the Rust module."""
    target = CRATE / "src" / "admin" / "assets"
    (target / "templates").mkdir(parents=True, exist_ok=True)
    for name in TEMPLATES:
        shutil.copyfile(ADMIN_SOURCE / "templates" / name, target / "templates" / name)
    shutil.copyfile(ADMIN_SOURCE / "static" / "admin.css", target / "admin.css")
    shutil.copyfile(ADMIN_SOURCE.parent / "ssr" / "_static" / "htmx.min.js", target / "htmx.min.js")
    (target / "messages.json").write_text(json.dumps(ADMIN_MESSAGES, ensure_ascii=False, indent=2, sort_keys=True) + "\n")


def record_admin() -> dict[str, Any]:
    """Record every scenario."""
    copy_admin_assets()
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    scenarios = []
    for scenario in SCENARIOS:
        built = {**scenario, "site": _site_arguments(scenario["site"])}
        result = asyncio.run(_run_scenario(built, hashed))
        result["site"] = scenario["site"]
        scenarios.append(result)
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": scenarios,
    }
