"""Record the Python SDK's account flow for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_flows.json``.

Each scenario builds a real FastAPI app with ``make_auth_router`` over a
``UserAuthService`` on SQLite in memory and replays a list of requests.
Every step records the request as sent (tokens and cookies already
substituted), the status, the ``Set-Cookie`` and ``Retry-After`` headers,
the raw body and the e-mails the fake mailer received; each scenario ends
with the rows of the three account tables.

What would change between runs is pinned: the service clock
(``utcnow``), the JWT clock, the ids (``uuid4`` and a ``before_insert``
listener draw from one counter), the opaque tokens (``token-<n>``), the
throttle clock. What cannot be pinned is replaced by a marker on both
sides: ``created_at`` / ``updated_at`` (``<ts>``), the bcrypt hash
(``<bcrypt>``) and the ``expires=`` of a deleted cookie (``<now>``).

The bundled templates (e-mails and pages) are copied next to the Rust module, so the
Rust renderer reads the same bytes Jinja2 does.
"""

from __future__ import annotations

import asyncio
import datetime
import os
import pathlib
import shutil
import uuid
from collections.abc import AsyncIterator, Callable
from typing import Any
from unittest import mock

import httpx
from fastapi import FastAPI
from sqlalchemy import event, select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.auth._service_accounts as _auth_accounts
import tempest_fastapi_sdk.auth._service_core as _auth_core
import tempest_fastapi_sdk.auth._service_mail as _auth_mail
import tempest_fastapi_sdk.auth._service_mfa as _auth_mfa
import tempest_fastapi_sdk.auth._service_oauth as _auth_oauth
import tempest_fastapi_sdk.auth._service_recovery as _auth_recovery
import tempest_fastapi_sdk.auth._service_sessions as _auth_sessions
import tempest_fastapi_sdk.auth.service as service_module
import tempest_fastapi_sdk.auth.webauthn as _auth_webauthn


def auth_service_patches(now: Any, token: Any, new_uuid: Any) -> list[Any]:
    """Patches pinning clock, opaque tokens and UUIDs across split auth modules."""
    return [
        mock.patch.object(_auth_core, "utcnow", now),
        mock.patch.object(_auth_mfa, "utcnow", now),
        mock.patch.object(_auth_sessions, "utcnow", now),
        mock.patch.object(_auth_mail, "utcnow", now),
        mock.patch.object(_auth_accounts, "utcnow", now),
        mock.patch.object(_auth_oauth, "utcnow", now),
        mock.patch.object(_auth_recovery, "utcnow", now),
        mock.patch.object(_auth_webauthn, "utcnow", now),
        mock.patch.object(_auth_mfa, "generate_opaque_token", token),
        mock.patch.object(_auth_sessions, "generate_opaque_token", token),
        mock.patch.object(_auth_mail, "generate_opaque_token", token),
        mock.patch.object(_auth_sessions, "uuid4", new_uuid),
    ]
import tempest_fastapi_sdk.utils.jwt as jwt_module
from tempest_fastapi_sdk import BaseModel, register_exception_handlers
from tempest_fastapi_sdk.auth import UserAuthService, make_auth_router
from tempest_fastapi_sdk.db import (
    BaseUserModel,
    make_user_refresh_token_model,
    make_user_token_model,
)
from tempest_fastapi_sdk.utils import (
    AttemptThrottle,
    EmailUtils,
    InMemoryThrottleBackend,
    PasswordUtils,
    hash_opaque_token,
)
from tempest_fastapi_sdk.settings.mixins import AuthSettings, JWTSettings

FIXED_NOW: datetime.datetime = datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC)
"""The service and JWT clock of every scenario."""

CRATE: pathlib.Path = pathlib.Path(__file__).resolve().parents[1] / "crates" / "tempest-rust-sdk"
"""The Rust crate the templates are copied into."""

PASSWORD: str = "Str0ng-pass!"
"""The password every account signs up with."""

JWT_ENV: dict[str, str] = {
    "JWT_SECRET": "contract-secret-with-at-least-32-bytes",
    "JWT_ACCESS_TTL_SECONDS": "315360000",
    "JWT_REFRESH_TTL_SECONDS": "630720000",
}
"""JWT settings: ten years, so ``/me`` still accepts a token issued at
``FIXED_NOW`` when it is decoded on the real clock."""

USER_COLUMNS: tuple[str, ...] = (
    "id",
    "email",
    "name",
    "is_active",
    "is_admin",
    "hashed_password",
    "last_login_at",
    "email_verified_at",
    "created_at",
    "updated_at",
)
TOKEN_COLUMNS: tuple[str, ...] = (
    "id",
    "user_id",
    "token_hash",
    "purpose",
    "expires_at",
    "used_at",
    "payload",
    "created_at",
    "updated_at",
)
REFRESH_COLUMNS: tuple[str, ...] = (
    "id",
    "user_id",
    "token_hash",
    "family_id",
    "expires_at",
    "used_at",
    "revoked_at",
    "amr",
    "created_at",
    "updated_at",
)


class ContractUser(BaseUserModel):
    """The user table of the scenarios: ``BaseUserModel`` plus ``name``."""

    __tablename__ = "users"

    name: Mapped[str | None] = mapped_column(nullable=True, default=None)


ContractUserToken = make_user_token_model(
    user_table="users", tablename="user_tokens", class_name="ContractUserToken"
)
ContractRefreshToken = make_user_refresh_token_model(
    user_table="users", tablename="user_refresh_tokens", class_name="ContractRefreshToken"
)


class Counter:
    """The ids and tokens of one scenario, drawn in order."""

    def __init__(self) -> None:
        """Start both sequences at 1."""
        self.ids: int = 0
        self.tokens: int = 0

    def uuid(self) -> uuid.UUID:
        """Return the next id, ``UUID(int=n)``."""
        self.ids += 1
        return uuid.UUID(int=self.ids)

    def token(self, _nbytes: int = 48) -> tuple[str, str]:
        """Return the next ``(token-<n>, sha256)`` pair."""
        self.tokens += 1
        plain = f"token-{self.tokens}"
        return plain, hash_opaque_token(plain)


class FixedDatetime(datetime.datetime):
    """``datetime`` whose ``now`` is ``FIXED_NOW``, for the JWT clock."""

    @classmethod
    def now(cls, tz: datetime.tzinfo | None = None) -> FixedDatetime:  # type: ignore[override]
        """Return ``FIXED_NOW``."""
        return cls.fromtimestamp(FIXED_NOW.timestamp(), tz)


class FakeMailer:
    """Records every send and renders with a real ``EmailUtils``."""

    def __init__(self, *, enabled: bool = True) -> None:
        """Start with no message."""
        self.enabled: bool = enabled
        self.sent: list[dict[str, str]] = []
        self._renderer: EmailUtils = EmailUtils("localhost", 25, from_addr="noreply@example.com")

    async def send(self, to: str, *, subject: str, body: str, html: str) -> None:
        """Record the message."""
        self.sent.append({"to": to, "subject": subject, "body": body, "html": html})

    def render_template(self, template_name: str, context: dict[str, Any], *, locale: str | None = None) -> str:
        """Render with the bundled templates."""
        return self._renderer.render_template(template_name, context, locale=locale)


def _canonical(name: str, value: Any) -> Any:
    """Return a column value as both sides write it."""
    if name in ("created_at", "updated_at"):
        return "<ts>"
    if name == "hashed_password":
        return "<bcrypt>" if isinstance(value, str) and value.startswith("$2") else value
    if isinstance(value, uuid.UUID):
        return str(value)
    if isinstance(value, datetime.datetime):
        return value.replace(tzinfo=None).isoformat()
    return value


def _canonical_body(text: str) -> str:
    """Mark the two timestamps of a ``/me`` body."""
    for field in ("created_at", "updated_at"):
        marker = f'"{field}":"'
        start = text.find(marker)
        if start < 0:
            continue
        value_start = start + len(marker)
        end = text.index('"', value_start)
        text = text[:value_start] + "<ts>" + text[end:]
    return text


def _canonical_cookie(header: str) -> str:
    """Mark the ``expires=`` of a deleted cookie."""
    return "; ".join(
        "expires=<now>" if part.lower().startswith("expires=") else part for part in header.split("; ")
    )


async def _rows(engine: Any) -> dict[str, list[dict[str, Any]]]:
    """Return the rows of the three tables, in id order."""
    factory = async_sessionmaker(engine, expire_on_commit=False)
    tables: dict[str, list[dict[str, Any]]] = {}
    async with factory() as session:
        for name, model, columns in (
            ("users", ContractUser, USER_COLUMNS),
            ("user_tokens", ContractUserToken, TOKEN_COLUMNS),
            ("user_refresh_tokens", ContractRefreshToken, REFRESH_COLUMNS),
        ):
            result = await session.execute(select(model).order_by(model.id))
            tables[name] = [
                {column: _canonical(column, getattr(row, column)) for column in columns}
                for row in result.scalars().all()
            ]
    return tables


async def _run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Build the scenario's app, replay its steps and record everything."""
    counter = Counter()
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all)
    factory = async_sessionmaker(engine, expire_on_commit=False)

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session

    blocked: set[str] = set()
    mailer: FakeMailer | None = None
    if scenario["mailer"] == "fake":
        mailer = FakeMailer()
    elif scenario["mailer"] == "disabled":
        mailer = FakeMailer(enabled=False)
    service = UserAuthService(
        user_model=ContractUser,
        token_model=ContractUserToken,
        auth_settings=AuthSettings(**scenario["settings"]),
        jwt_settings=JWTSettings(**JWT_ENV),
        email=mailer,  # type: ignore[arg-type]
        passwords=PasswordUtils(rounds=4),
        refresh_token_model=ContractRefreshToken if scenario["refresh_tokens"] else None,
        refuses_email_link=lambda user: user.email in blocked,
    )
    throttle_clock: Callable[[], float] = lambda: 1000.0  # noqa: E731
    router_options: dict[str, Any] = {
        "login_throttle": AttemptThrottle(
            InMemoryThrottleBackend(clock=throttle_clock), max_attempts=5, window_seconds=900
        ),
    }
    if scenario.get("signup_throttle"):
        router_options["signup_throttle"] = AttemptThrottle(
            InMemoryThrottleBackend(clock=throttle_clock),
            max_attempts=scenario["signup_throttle"],
            window_seconds=60,
        )
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(make_auth_router(service, session_factory=session_factory, **router_options))

    @event.listens_for(BaseModel, "before_insert", propagate=True)
    def _pin_insert(_mapper: Any, _connection: Any, target: Any) -> None:
        target.id = counter.uuid()

    recorded: list[dict[str, Any]] = []
    saved: dict[str, str] = {}
    environment = scenario.get("environment")
    patches = [
        *auth_service_patches(lambda: FIXED_NOW, counter.token, counter.uuid),
        mock.patch.object(jwt_module, "datetime", FixedDatetime),
        mock.patch.dict(os.environ, {"ENV": environment} if environment else {}, clear=False),
    ]
    if not environment:
        os.environ.pop("ENV", None)
    for patch in patches:
        patch.start()
    try:
        transport = httpx.ASGITransport(app=app)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in scenario["steps"]:
                blocked.update(step.get("block", []))
                request = _substitute(step["request"], saved)
                before = len(mailer.sent) if mailer is not None else 0
                headers: dict[str, str] = {}
                if "bearer" in request:
                    headers["authorization"] = f"Bearer {request['bearer']}"
                if "cookie" in request:
                    headers["cookie"] = request["cookie"]
                client.cookies.clear()
                response = await client.request(
                    request["method"],
                    request["path"],
                    json=request.get("json"),
                    headers=headers,
                )
                body = response.text
                for name, path in step.get("save", {}).items():
                    saved[name] = _dig(response.json(), path)
                for name, cookie in step.get("save_cookie", {}).items():
                    saved[name] = _set_cookie_value(response.headers.get_list("set-cookie"), cookie)
                if "save_link" in step and mailer is not None:
                    saved[step["save_link"]] = _link_token(mailer.sent[-1]["body"])
                recorded.append(
                    {
                        "request": request,
                        "status": response.status_code,
                        "set_cookie": [_canonical_cookie(value) for value in response.headers.get_list("set-cookie")],
                        "retry_after": response.headers.get("retry-after"),
                        "body": _canonical_body(body),
                        "emails": mailer.sent[before:] if mailer is not None else [],
                    }
                )
        rows = await _rows(engine)
    finally:
        for patch in reversed(patches):
            patch.stop()
        event.remove(BaseModel, "before_insert", _pin_insert)
        await engine.dispose()
    return {
        "name": scenario["name"],
        "settings": scenario["settings"],
        "mailer": scenario["mailer"],
        "refresh_tokens": scenario["refresh_tokens"],
        "environment": environment,
        "signup_throttle": scenario.get("signup_throttle"),
        "steps": [
            {"block": step.get("block", []), **recorded_step}
            for step, recorded_step in zip(scenario["steps"], recorded, strict=True)
        ],
        "rows": rows,
    }


def _dig(body: Any, path: str) -> str:
    """Read ``a.b`` out of a JSON body."""
    for key in path.split("."):
        body = body[key]
    return str(body)


def _set_cookie_value(headers: list[str], name: str) -> str:
    """Read the value of cookie ``name`` out of ``Set-Cookie`` headers."""
    for header in headers:
        first = header.split(";", 1)[0]
        cookie_name, _, value = first.partition("=")
        if cookie_name == name:
            return value
    raise KeyError(name)


def _link_token(body: str) -> str:
    """Read the ``token=`` of the link in a plain-text e-mail body."""
    tail = body.split("token=", 1)[1]
    return tail.split("&", 1)[0].split()[0]


def _substitute(request: dict[str, Any], saved: dict[str, str]) -> dict[str, Any]:
    """Replace ``{name}`` with a value saved by an earlier step."""

    def fill(value: Any) -> Any:
        if isinstance(value, str):
            for name, saved_value in saved.items():
                value = value.replace("{" + name + "}", saved_value)
            return value
        if isinstance(value, dict):
            return {key: fill(item) for key, item in value.items()}
        return value

    return fill(request)


def _post(path: str, json: Any = None, **extra: Any) -> dict[str, Any]:
    """A POST step."""
    request: dict[str, Any] = {"method": "POST", "path": path}
    if json is not None:
        request["json"] = json
    request.update(extra)
    return request


def _signup(email: str, **extra: Any) -> dict[str, Any]:
    """A signup step."""
    return _post("/auth/signup", {"email": email, "password": PASSWORD, **extra})


def _login(email: str, password: str = PASSWORD, path: str = "/auth/login") -> dict[str, Any]:
    """A login step."""
    return _post(path, {"email": email, "password": password})


MAILED: dict[str, Any] = {
    "name": "mailed_links_db_refresh",
    "mailer": "fake",
    "refresh_tokens": True,
    "environment": "production",
    "settings": {
        "AUTH_AUTO_ACTIVATE": False,
        "AUTH_ACTIVATION_URL_TEMPLATE": "https://app.example.com/activate?token={token}",
    },
    "steps": [
        {"request": _signup("Ana@Example.com", name="Ana")},
        {"request": _signup("ana@example.com")},
        {"request": _signup("other@example.com", password="short")},
        {"request": _post("/auth/signup", {"email": "not-an-email", "password": PASSWORD})},
        {"request": _post("/auth/signup", {"email": "x@localhost", "password": PASSWORD})},
        {"request": _post("/auth/signup", {"password": PASSWORD})},
        {"request": _login("ana@example.com")},
        {"request": _post("/auth/activate/nope")},
        {"request": _post("/auth/activate/token-1")},
        {"request": _post("/auth/activate/token-1")},
        {"request": _post("/auth/activation/request", {"email": "ana@example.com"})},
        {"request": _post("/auth/activation/request", {"email": "ghost@example.com"})},
        {"request": _login("ana@example.com", "wrong-password")},
        {"request": _login("ANA@example.com"), "save": {"access": "access_token", "refresh": "refresh_token"}},
        {"request": {"method": "GET", "path": "/auth/me", "bearer": "{access}"}},
        {"request": {"method": "GET", "path": "/auth/me"}},
        {"request": {"method": "GET", "path": "/auth/me", "bearer": "garbage"}},
        {"request": _post("/auth/refresh", {"refresh_token": "{refresh}"}), "save": {"rotated": "refresh_token"}},
        {"request": _post("/auth/refresh", {"refresh_token": "{refresh}"})},
        {"request": _post("/auth/refresh", {"refresh_token": "{rotated}"})},
        {"request": _post("/auth/refresh", {"refresh_token": "unknown"})},
        {"request": _login("ana@example.com"), "save": {"single": "refresh_token"}},
        {"request": _post("/auth/logout", {"refresh_token": "{single}"})},
        {"request": _post("/auth/refresh", {"refresh_token": "{single}"})},
        {"request": _login("ana@example.com"), "save": {"first": "refresh_token"}},
        {"request": _login("ana@example.com"), "save": {"second": "refresh_token"}},
        {"request": _post("/auth/logout", {"refresh_token": "{first}", "all_sessions": True})},
        {"request": _post("/auth/refresh", {"refresh_token": "{second}"})},
        {"request": _post("/auth/logout", {"refresh_token": "unknown"})},
        {"request": _signup("bob@example.com"), "save_link": "bob_first"},
        {"request": _post("/auth/activation/request", {"email": "bob@example.com"}), "save_link": "bob_second"},
        {"request": _post("/auth/activate/{bob_first}")},
        {"request": _post("/auth/activate/{bob_second}")},
        {"request": _signup("carol@example.com"), "block": ["carol@example.com"]},
        {"request": _post("/auth/activation/request", {"email": "carol@example.com"})},
        {"request": _signup("dave@example.com"), "save_link": "dave"},
        {"request": _post("/auth/activate/{dave}"), "block": ["dave@example.com"]},
        {"request": _post("/auth/activate/{dave}")},
        *[{"request": _login("ghost@example.com", "nope")} for _ in range(6)],
    ],
}

SURFACED: dict[str, Any] = {
    "name": "surfaced_links_stateless",
    "mailer": "none",
    "refresh_tokens": False,
    "environment": "test",
    "settings": {"AUTH_AUTO_ACTIVATE": False, "AUTH_REVEAL_INACTIVE_ACCOUNT": True},
    "steps": [
        {"request": _signup("eve@example.com", name="Eve")},
        {"request": _login("eve@example.com")},
        {"request": _post("/auth/activation/request", {"email": "eve@example.com"})},
        {"request": _post("/auth/activate/token-1")},
        {"request": _post("/auth/activate/token-2"), "save": {"access": "access_token", "refresh": "refresh_token"}},
        {"request": _post("/auth/refresh", {"refresh_token": "{refresh}"})},
        {"request": _post("/auth/refresh", {"refresh_token": "{access}"})},
        {"request": _post("/auth/refresh", {"refresh_token": "not.a.jwt"})},
        {"request": {"method": "GET", "path": "/auth/me", "bearer": "{access}"}},
    ],
}

PRODUCTION_NO_MAILER: dict[str, Any] = {
    "name": "production_without_mailer",
    "mailer": "none",
    "refresh_tokens": False,
    "environment": "production",
    "settings": {"AUTH_AUTO_ACTIVATE": False},
    "steps": [
        {"request": _signup("frank@example.com")},
        {"request": _post("/auth/activation/request", {"email": "frank@example.com"})},
    ],
}

DISABLED_MAILER: dict[str, Any] = {
    "name": "disabled_mailer",
    "mailer": "disabled",
    "refresh_tokens": False,
    "environment": "test",
    "settings": {"AUTH_AUTO_ACTIVATE": False},
    "steps": [
        {"request": _signup("gina@example.com")},
    ],
}

COOKIE: dict[str, Any] = {
    "name": "cookie_delivery_db_refresh",
    "mailer": "fake",
    "refresh_tokens": True,
    "environment": "production",
    "settings": {
        "AUTH_AUTO_ACTIVATE": True,
        "AUTH_TOKEN_DELIVERY": "cookie",
        "AUTH_COOKIE_SECURE": False,
    },
    "signup_throttle": 2,
    "steps": [
        {"request": _signup("hank@example.com")},
        {
            "request": _login("hank@example.com"),
            "save_cookie": {"access": "access_token", "refresh": "refresh_token"},
        },
        {"request": _signup("ivy@example.com")},
        {"request": _signup("jack@example.com")},
        {"request": {"method": "GET", "path": "/auth/me", "cookie": "access_token={access}"}},
        {"request": {"method": "GET", "path": "/auth/me", "cookie": "access_token=garbage"}},
        {"request": _post("/auth/refresh")},
        {"request": _post("/auth/refresh", cookie="refresh_token={refresh}"), "save_cookie": {"rotated": "refresh_token"}},
        {"request": _post("/auth/logout", cookie="refresh_token={rotated}")},
        {"request": _post("/auth/refresh", cookie="refresh_token={rotated}")},
        {"request": _post("/auth/logout")},
    ],
}

BACKGROUND_EN: dict[str, Any] = {
    "name": "background_mail_en_us",
    "mailer": "fake",
    "refresh_tokens": False,
    "environment": "production",
    "settings": {
        "AUTH_AUTO_ACTIVATE": False,
        "AUTH_SEND_EMAILS_IN_BACKGROUND": True,
        "AUTH_DEFAULT_LOCALE": "en-US",
        "AUTH_EMAIL_BRAND_COLOR": "#fde047",
        "AUTH_EMAIL_BRAND_NAME": "Acme <Labs>",
        "AUTH_EMAIL_FOOTER_TEXT": "Sent by Acme & Co.",
    },
    "steps": [
        {"request": _signup("lena@example.com", name="Lena O'Brien"), "save_link": "lena"},
        {"request": _post("/auth/activation/request", {"email": "lena@example.com"})},
        {"request": _post("/auth/activate/{lena}")},
    ],
}

BOTH: dict[str, Any] = {
    "name": "both_delivery_stateless",
    "mailer": "none",
    "refresh_tokens": False,
    "environment": "test",
    "settings": {"AUTH_AUTO_ACTIVATE": True, "AUTH_TOKEN_DELIVERY": "both", "AUTH_COOKIE_SECURE": False},
    "steps": [
        {"request": _signup("kim@example.com")},
        {"request": _login("kim@example.com")},
        {
            "request": _login("kim@example.com", path="/auth/cookie/login"),
            "save_cookie": {"refresh": "refresh_token"},
        },
        {"request": _post("/auth/cookie/refresh", cookie="refresh_token={refresh}")},
        {"request": _post("/auth/cookie/refresh")},
        {"request": _post("/auth/cookie/logout", cookie="refresh_token={refresh}")},
    ],
}


async def _record_all() -> list[dict[str, Any]]:
    """Run every scenario."""
    return [
        await _run_scenario(scenario)
        for scenario in (MAILED, SURFACED, PRODUCTION_NO_MAILER, DISABLED_MAILER, COOKIE, BACKGROUND_EN, BOTH)
    ]


def _copy_templates() -> None:
    """Copy every bundled template (e-mails and pages) next to the Rust renderer."""
    source = pathlib.Path(service_module.__file__).parent / "templates"
    target = CRATE / "src" / "email" / "templates"
    for path in sorted(source.rglob("*.html")):
        destination = target / path.relative_to(source)
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, destination)


def record_auth_flows() -> dict[str, Any]:
    """Record every scenario and refresh the template copies.

    Returns:
        dict[str, Any]: The fixture.
    """
    _copy_templates()
    return {
        "password": PASSWORD,
        "fixed_now": FIXED_NOW.isoformat(),
        "jwt": JWT_ENV,
        "scenarios": asyncio.run(_record_all()),
    }
