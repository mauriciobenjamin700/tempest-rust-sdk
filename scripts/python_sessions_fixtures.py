"""Record the Python server-side session module for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/sessions.json``:

* ``static_credential``: ``STATIC_CREDENTIAL_NAMESPACE``, the ``user_id``
  ``StaticCredentialAuthenticator`` derives and its answer to each pair.
* ``redirects``: the ``ValueError`` of ``redirect_to`` /
  ``redirect_to_login`` on a non-``3xx`` status.
* ``scenarios``: a FastAPI app with ``SessionMiddleware``,
  ``make_session_router`` and routes on ``make_session_dependency`` /
  ``make_session_user_dependency``, driven step by step. Each step records
  the status, ``Set-Cookie`` (the ``expires`` of a deletion is the current
  instant, so it is replaced by ``<now>``), ``Location``, ``Content-Type``
  and the raw body, plus, for the Redis store, the dump of database 0 after
  the step.

``utcnow`` of ``service.py`` and ``store.py`` reads a scripted clock and
``generate_opaque_token`` returns the scripted ids, so two runs write the
same bytes. Requests come from ``203.0.113.10:50000`` through
``httpx.ASGITransport``, in the event loop the Redis client lives in.
"""

import asyncio
import datetime
import re
from collections.abc import AsyncIterator
from typing import Any
from unittest import mock
from uuid import UUID

import httpx
from fastapi import Depends, FastAPI
from sqlalchemy.ext.asyncio import AsyncSession

from python_cache_fixtures import dump, flush, redis_url
from tempest_fastapi_sdk import AsyncDatabaseManager, register_exception_handlers
from tempest_fastapi_sdk.db import BaseUserModel
from tempest_fastapi_sdk.cache import AsyncRedisManager
from tempest_fastapi_sdk.exceptions import AppException
from tempest_fastapi_sdk.sessions import (
    STATIC_CREDENTIAL_NAMESPACE,
    MemorySessionStore,
    RedisSessionStore,
    Session,
    SessionAuth,
    SessionMiddleware,
    StaticCredentialAuthenticator,
    make_session_dependency,
    make_session_router,
    make_session_user_dependency,
    redirect_to,
    redirect_to_login,
)
from tempest_fastapi_sdk.settings.mixins import SessionSettings
from tempest_fastapi_sdk.utils.opaque_token import hash_opaque_token

START: datetime.datetime = datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=datetime.UTC)
"""The scripted clock's first reading."""

PEER: tuple[str, int] = ("203.0.113.10", 50000)
"""The transport peer of every request."""

PASSWORD_HASH: str = "$2b$04$abcdefghijklmnopqrstuujydOTSfIH/d5oUHpsygqV5X9xJLQc6e"
"""``bcrypt.hashpw(b"correct horse", b"$2b$04$abcdefghijklmnopqrstuu")``."""

USERS: list[dict[str, Any]] = [
    {"id": "0193e9ea-7c4b-7c8e-bc05-2a3a8d9f7e10", "email": "ana@example.com", "is_active": True},
    {"id": "0193e9ea-7c4b-7c8e-bc05-2a3a8d9f7e11", "email": "bob@example.com", "is_active": False},
]
"""The user table; every password is ``correct horse``."""

RECORDED_HEADERS: tuple[str, ...] = ("content-type", "location", "www-authenticate")
"""Single-valued response headers compared by the Rust tests."""


class SessionFixtureUserModel(BaseUserModel):
    """The user table of the scenarios."""

    __tablename__ = "session_fixture_users"


class ScriptedClock:
    """``utcnow`` replacement: a fixed instant moved only by the scenario."""

    def __init__(self) -> None:
        """Start at :data:`START`."""
        self.now: datetime.datetime = START

    def __call__(self) -> datetime.datetime:
        """Return the current scripted instant.

        Returns:
            datetime.datetime: The instant.
        """
        return self.now


class ScriptedIds:
    """``generate_opaque_token`` replacement: ``sid-1``, ``sid-2``…"""

    def __init__(self) -> None:
        """Start the sequence."""
        self.count: int = 0

    def __call__(self, nbytes: int = 32) -> tuple[str, str]:
        """Return the next plaintext and its hash.

        Args:
            nbytes (int): Ignored.

        Returns:
            tuple[str, str]: ``(plaintext, sha256 hex)``.
        """
        self.count += 1
        plaintext: str = f"sid-{self.count}"
        return plaintext, hash_opaque_token(plaintext)


def _settings(sliding: bool) -> SessionSettings:
    """Build the scenario settings.

    Args:
        sliding (bool): ``SESSION_SLIDING``.

    Returns:
        SessionSettings: TTL one hour, the rest default.
    """
    return SessionSettings(SESSION_TTL_SECONDS=3600, SESSION_SLIDING=sliding)


STEPS: list[dict[str, Any]] = [
    {"name": "anonymous me", "method": "GET", "path": "/auth/session/me"},
    {"name": "anonymous list", "method": "GET", "path": "/auth/session/list"},
    {"name": "optional without cookie", "method": "GET", "path": "/optional"},
    {"name": "page redirects to login", "method": "GET", "path": "/page?tab=a b&x=é/1"},
    {"name": "go redirects", "method": "POST", "path": "/go"},
    {"name": "account without session", "method": "GET", "path": "/account"},
    {"name": "unknown cookie", "method": "GET", "path": "/auth/session/me", "cookie": "nope"},
    {"name": "login body missing", "method": "POST", "path": "/auth/session/login", "json": {}},
    {
        "name": "login bad email",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana", "password": "x"},
    },
    {
        "name": "login email without local part",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "@example.com", "password": "x"},
    },
    {
        "name": "login email without domain",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@", "password": "x"},
    },
    {
        "name": "login email without period",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@localhost", "password": "x"},
    },
    {
        "name": "login email not a string",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": 7, "password": ["x"]},
    },
    {
        "name": "login empty password",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": ""},
    },
    {
        "name": "login wrong password",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "wrong"},
    },
    {
        "name": "login unknown user",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "zed@example.com", "password": "correct horse"},
    },
    {
        "name": "login inactive user",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "bob@example.com", "password": "correct horse"},
    },
    {
        "name": "login",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "  Ana@Example.COM ", "password": "correct horse"},
        "user_agent": "Firefox/1.0 (café)",
    },
    {"advance": 60},
    {"name": "me", "method": "GET", "path": "/auth/session/me", "cookie": "sid-1"},
    {"name": "optional with cookie", "method": "GET", "path": "/optional", "cookie": "sid-1"},
    {"name": "page with cookie", "method": "GET", "path": "/page", "cookie": "sid-1"},
    {"name": "account", "method": "GET", "path": "/account", "cookie": "sid-1"},
    {"name": "account mfa", "method": "GET", "path": "/account/mfa", "cookie": "sid-1"},
    {"advance": 60},
    {
        "name": "login rotates",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "correct horse"},
        "cookie": "sid-1",
    },
    {"name": "rotated id is gone", "method": "GET", "path": "/auth/session/me", "cookie": "sid-1"},
    {"advance": 30},
    {
        "name": "second device",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "correct horse"},
        "user_agent": "Safari",
    },
    {
        "name": "failed login keeps the previous session",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "wrong"},
        "cookie": "sid-3",
    },
    {"advance": 30},
    {"name": "list", "method": "GET", "path": "/auth/session/list", "cookie": "sid-2"},
    {"name": "revoke unknown", "method": "DELETE", "path": "/auth/session/ffffffff", "cookie": "sid-2"},
    {"name": "revoke other", "method": "DELETE", "path": "/auth/session/{sid-3}", "cookie": "sid-2"},
    {"name": "list after revoke", "method": "GET", "path": "/auth/session/list", "cookie": "sid-2"},
    {"name": "revoke self", "method": "DELETE", "path": "/auth/session/{sid-2}", "cookie": "sid-2"},
    {"name": "self revoked", "method": "GET", "path": "/auth/session/me", "cookie": "sid-2"},
    {
        "name": "login again",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "correct horse"},
    },
    {"name": "logout", "method": "POST", "path": "/auth/session/logout", "cookie": "sid-4"},
    {"name": "logout is idempotent", "method": "POST", "path": "/auth/session/logout", "cookie": "sid-4"},
    {"name": "logout without cookie", "method": "POST", "path": "/auth/session/logout"},
    {
        "name": "device a",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "correct horse"},
    },
    {"advance": 10},
    {
        "name": "device b",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "correct horse"},
    },
    {"call": "revoke_all", "user_id": USERS[0]["id"]},
    {"call": "revoke_all", "user_id": USERS[0]["id"]},
    {"name": "revoked everywhere", "method": "GET", "path": "/auth/session/me", "cookie": "sid-6"},
    {
        "name": "device c",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "correct horse"},
    },
    {"advance": 1800},
    {
        "name": "device d",
        "method": "POST",
        "path": "/auth/session/login",
        "json": {"email": "ana@example.com", "password": "correct horse"},
    },
    {"advance": 1000},
    {"name": "both devices", "method": "GET", "path": "/auth/session/list", "cookie": "sid-8"},
    {"advance": 800},
    {"name": "at the expiry instant", "method": "GET", "path": "/auth/session/me", "cookie": "sid-7"},
    {"advance": 1},
    {"name": "one second later", "method": "GET", "path": "/auth/session/me", "cookie": "sid-7"},
    {"advance": 3601},
    {"name": "expired", "method": "GET", "path": "/auth/session/me", "cookie": "sid-7"},
    {"call": "list_sessions", "user_id": USERS[0]["id"]},
    {"call": "revoke_all", "user_id": USERS[0]["id"]},
]
"""The scenario: HTTP requests, clock moves and direct service calls.

``{sid-N}`` in a path is the public id (32 hex) of session ``sid-N``.
"""


def _public_id(plaintext: str) -> str:
    """Return the public id of a session.

    Args:
        plaintext (str): The cookie value.

    Returns:
        str: The first 32 hex characters of its hash.
    """
    return hash_opaque_token(plaintext)[:32]


def _path(path: str) -> str:
    """Replace ``{sid-N}`` with the session's public id.

    Args:
        path (str): The path template.

    Returns:
        str: The concrete path.
    """
    return re.sub(r"\{(sid-\d+)\}", lambda match: _public_id(match.group(1)), path)


def _set_cookies(response: httpx.Response) -> list[str]:
    """Return every ``Set-Cookie`` with a deletion's ``expires`` frozen.

    Args:
        response (httpx.Response): The response.

    Returns:
        list[str]: The headers, ``expires=<now>`` where Starlette wrote the
        current instant.
    """
    return [
        re.sub(r"expires=[A-Za-z]{3}, \d{2} [A-Za-z]{3} \d{4} \d{2}:\d{2}:\d{2} GMT", "expires=<now>", header)
        for header in response.headers.get_list("set-cookie")
    ]


def build_app(service: SessionAuth, settings: SessionSettings, database: AsyncDatabaseManager) -> FastAPI:
    """Build the app every scenario drives.

    Args:
        service (SessionAuth): The session service.
        settings (SessionSettings): The session settings.
        database (AsyncDatabaseManager): The user table's database.

    Returns:
        FastAPI: The app.
    """

    async def get_db() -> AsyncIterator[AsyncSession]:
        async with database.get_session_context() as session:
            yield session

    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    app.add_middleware(SessionMiddleware, session_auth=service, settings=settings)
    app.include_router(make_session_router(service, session_factory=get_db))
    page_session = make_session_dependency(on_missing=redirect_to_login("/login"))
    go_session = make_session_dependency(on_missing=redirect_to("/login", status_code=307))
    optional_session = make_session_dependency(required=False)
    account = make_session_user_dependency(SessionFixtureUserModel, get_db, session_auth=service)
    account_mfa = make_session_user_dependency(
        SessionFixtureUserModel,
        get_db,
        session_auth=service,
        require_mfa=True,
    )

    @app.get("/page")
    async def page(session: Session = Depends(page_session)) -> dict[str, Any]:
        return {"user_id": str(session.user_id)}

    @app.post("/go")
    async def go(session: Session = Depends(go_session)) -> dict[str, Any]:
        return {"user_id": str(session.user_id)}

    @app.get("/optional")
    async def optional(session: Session | None = Depends(optional_session)) -> dict[str, Any]:
        return {"user_id": None if session is None else str(session.user_id)}

    @app.get("/account")
    async def account_route(user: SessionFixtureUserModel = Depends(account)) -> dict[str, Any]:
        return {"email": user.email}

    @app.get("/account/mfa")
    async def account_mfa_route(user: SessionFixtureUserModel = Depends(account_mfa)) -> dict[str, Any]:
        return {"email": user.email}

    return app


async def _database() -> AsyncDatabaseManager:
    """Create the in-memory user table with :data:`USERS`.

    Returns:
        AsyncDatabaseManager: The connected database.
    """
    database = AsyncDatabaseManager("sqlite+aiosqlite:///:memory:")
    await database.connect()
    async with database.engine.begin() as connection:
        await connection.run_sync(SessionFixtureUserModel.__table__.create)
    async with database.get_session_context() as session:
        for user in USERS:
            session.add(
                SessionFixtureUserModel(
                    id=UUID(user["id"]),
                    email=user["email"],
                    hashed_password=PASSWORD_HASH,
                    is_active=user["is_active"],
                )
            )
        await session.commit()
    return database


async def _run_scenario(store_kind: str, sliding: bool) -> list[dict[str, Any]]:
    """Drive :data:`STEPS` against one store.

    Args:
        store_kind (str): ``"redis"`` or ``"memory"``.
        sliding (bool): ``SESSION_SLIDING``.

    Returns:
        list[dict[str, Any]]: Every step with its outcome.
    """
    clock = ScriptedClock()
    ids = ScriptedIds()
    settings = _settings(sliding)
    manager: AsyncRedisManager | None = None
    if store_kind == "redis":
        flush()
        manager = AsyncRedisManager(redis_url())
        await manager.connect()
        store: Any = RedisSessionStore(manager.client_proxy)
    else:
        store = MemorySessionStore()
    database = await _database()
    service = SessionAuth(user_model=SessionFixtureUserModel, store=store, settings=settings)
    app = build_app(service, settings, database)
    recorded: list[dict[str, Any]] = []
    with (
        mock.patch("tempest_fastapi_sdk.sessions.service.utcnow", clock),
        mock.patch("tempest_fastapi_sdk.sessions.store.utcnow", clock),
        mock.patch("tempest_fastapi_sdk.sessions.service.generate_opaque_token", ids),
    ):
        transport = httpx.ASGITransport(app=app, client=PEER)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in STEPS:
                outcome: dict[str, Any] = dict(step)
                if "advance" in step:
                    clock.now += datetime.timedelta(seconds=step["advance"])
                    recorded.append(outcome)
                    continue
                if "call" in step:
                    user_id = UUID(step["user_id"])
                    if step["call"] == "revoke_all":
                        outcome["result"] = await service.revoke_all(user_id)
                    else:
                        outcome["result"] = [
                            summary.model_dump(mode="json") for summary in await service.list_sessions(user_id)
                        ]
                else:
                    headers: dict[str, bytes] = {"user-agent": step.get("user_agent", "contract-test").encode("latin-1")}
                    if "cookie" in step:
                        headers["cookie"] = f"tempest_session={step['cookie']}".encode()
                    response = await client.request(
                        step["method"],
                        _path(step["path"]),
                        headers=headers,
                        json=step.get("json"),
                    )
                    outcome["status"] = response.status_code
                    outcome["set_cookie"] = _set_cookies(response)
                    outcome["headers"] = {
                        name: response.headers[name] for name in RECORDED_HEADERS if name in response.headers
                    }
                    outcome["body"] = response.text
                if manager is not None:
                    outcome["redis"] = dump()
                recorded.append(outcome)
    if manager is not None:
        await manager.disconnect()
    await database.disconnect()
    return recorded


async def _static_credential() -> dict[str, Any]:
    """Record ``StaticCredentialAuthenticator``.

    Returns:
        dict[str, Any]: Namespace, derived ids and the answers.
    """
    authenticator = StaticCredentialAuthenticator("root", "s3cret")
    explicit = StaticCredentialAuthenticator("root", "s3cret", user_id=UUID(USERS[0]["id"]))
    answers: list[dict[str, Any]] = []
    for username, password in [
        ("root", "s3cret"),
        ("root", "wrong"),
        ("admin", "s3cret"),
        ("", ""),
        ("róot", "s3cret"),
    ]:
        try:
            answers.append(
                {"username": username, "password": password, "user_id": str(await authenticator.authenticate(username, password))}
            )
        except AppException as error:
            answers.append({"username": username, "password": password, "error": error.code, "message": error.message})
    refused: list[dict[str, Any]] = []
    for username, password in [("", "x"), ("x", "")]:
        try:
            StaticCredentialAuthenticator(username, password)
        except ValueError as error:
            refused.append({"username": username, "password": password, "error": str(error)})
    return {
        "namespace": str(STATIC_CREDENTIAL_NAMESPACE),
        "derived": {name: str(StaticCredentialAuthenticator(name, "x").user_id) for name in ["root", "admin", "Zoë"]},
        "explicit": str(explicit.user_id),
        "answers": answers,
        "refused": refused,
    }


EMAIL_CASES: list[str] = [
    "ana@example.com",
    "  Ana@Example.COM ",
    "ana",
    "@example.com",
    "ana@",
    "ana@localhost",
    "a b@example.com",
    "ana@exa_mple.com",
    "ana@@example.com",
    "ana@example..com",
]
"""E-mails validated by ``SessionLoginSchema`` with password ``x``."""


def _email_cases() -> list[dict[str, Any]]:
    """Validate every :data:`EMAIL_CASES` address.

    Returns:
        list[dict[str, Any]]: The address and the normalized value or the
        error items.
    """
    from pydantic import ValidationError

    from tempest_fastapi_sdk.sessions import SessionLoginSchema

    recorded: list[dict[str, Any]] = []
    for email in EMAIL_CASES:
        try:
            parsed = SessionLoginSchema.model_validate({"email": email, "password": "x"})
            recorded.append({"email": email, "value": parsed.email})
        except ValidationError as error:
            recorded.append({"email": email, "errors": error.errors(include_url=False)})
    return recorded


def _redirect_errors() -> list[dict[str, Any]]:
    """Record the ``ValueError`` of a non-``3xx`` redirect status.

    Returns:
        list[dict[str, Any]]: Function, status and message.
    """
    recorded: list[dict[str, Any]] = []
    for name, factory in [("redirect_to", redirect_to), ("redirect_to_login", redirect_to_login)]:
        for status in [200, 299, 300, 399, 400]:
            try:
                factory("/login", status_code=status)
                recorded.append({"function": name, "status": status, "error": None})
            except ValueError as error:
                recorded.append({"function": name, "status": status, "error": str(error)})
    return recorded


def record_sessions() -> dict[str, Any]:
    """Record every session fixture.

    Returns:
        dict[str, Any]: The content of ``sessions.json``.
    """
    return {
        "start": START.isoformat(),
        "peer": list(PEER),
        "password_hash": PASSWORD_HASH,
        "users": USERS,
        "static_credential": asyncio.run(_static_credential()),
        "redirects": _redirect_errors(),
        "emails": _email_cases(),
        "scenarios": [
            {"store": "redis", "sliding": True, "steps": asyncio.run(_run_scenario("redis", True))},
            {"store": "redis", "sliding": False, "steps": asyncio.run(_run_scenario("redis", False))},
            {"store": "memory", "sliding": True, "steps": asyncio.run(_run_scenario("memory", True))},
        ],
    }
