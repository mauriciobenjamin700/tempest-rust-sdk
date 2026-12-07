"""Record the Python SDK's server-side auth pages for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_pages.json``.

Each scenario builds a real FastAPI app with ``make_auth_router`` (JSON,
under ``/auth``) and ``make_auth_pages_router`` (HTML) over one
``UserAuthService`` on SQLite in memory, with a user table that composes
``MFAMixin`` and a ``SessionAuth`` over a ``MemorySessionStore``, and
replays its steps. ``GET /whoami`` resolves the session cookie and answers
``{"user_id", "amr"}``, or ``401``: it is how a step proves which session a
page opened.

Everything that varies is pinned: the clock (service, sessions, JWT and
TOTP) is ``FIXED_NOW`` moved by a step's ``advance``; the ids, the opaque
tokens and the TOTP secrets come from the counters of the MFA recorder; the
form CSRF token is ``csrf-<nnnn>`` (``secrets.token_urlsafe`` of
``form_csrf`` patched) and the session id is ``session-<nnnn>``. A form body
is recorded already encoded, so the Rust side posts the very same bytes.
Each step records the status, ``Location``, ``Retry-After``, the
``Set-Cookie`` headers and the raw body (the HTML byte for byte); each
scenario ends with the e-mails sent (recipient and subject) and the rows of
the user and token tables.
"""

from __future__ import annotations

import asyncio
import datetime
import os
import types
import urllib.parse
from collections.abc import AsyncIterator, Callable
from typing import Any
from unittest import mock

import httpx
import jwt.api_jwt as pyjwt_module
import pyotp
from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse
from sqlalchemy import event, select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.auth.form_csrf as form_csrf_module
import tempest_fastapi_sdk.auth.service as service_module
import tempest_fastapi_sdk.sessions.service as sessions_service_module
import tempest_fastapi_sdk.sessions.store as sessions_store_module
import tempest_fastapi_sdk.utils.jwt as jwt_module
import tempest_fastapi_sdk.utils.totp as totp_module
from tempest_fastapi_sdk import (
    AttemptThrottle,
    BaseModel,
    InMemoryThrottleBackend,
    MemorySessionStore,
    PasswordUtils,
    SessionAuth,
    UserAuthService,
    hash_opaque_token,
    make_auth_router,
    register_exception_handlers,
)
from tempest_fastapi_sdk.auth.pages import make_auth_pages_router
from tempest_fastapi_sdk.settings.mixins import AuthSettings, JWTSettings, SessionSettings

from python_auth_flows_fixtures import (
    FIXED_NOW,
    JWT_ENV,
    PASSWORD,
    Counter,
    FakeMailer,
    _canonical,
    _canonical_cookie,
    _dig,
    _link_token,
    _set_cookie_value,
    _substitute,
)
from python_auth_mfa_fixtures import (
    SECRETS,
    Clock,
    MfaContractUser,
    MfaRecoveryCode,
    MfaUserToken,
    _fill_codes,
)

CSRF: str = "tempest_auth_csrf"
"""The form CSRF cookie over plain HTTP."""

USER_COLUMNS: tuple[str, ...] = (
    "id",
    "email",
    "name",
    "is_active",
    "hashed_password",
    "last_login_at",
    "email_verified_at",
    "totp_enabled_at",
)
TOKEN_COLUMNS: tuple[str, ...] = ("id", "user_id", "purpose", "expires_at", "used_at", "payload")


class Sequence:
    """``<prefix>-<nnnn>``, drawn in order."""

    def __init__(self, prefix: str) -> None:
        """Start at 1."""
        self.prefix: str = prefix
        self.count: int = 0

    def next(self) -> str:
        """Return the next value."""
        self.count += 1
        return f"{self.prefix}-{self.count:04d}"


async def _rows(engine: Any) -> dict[str, list[dict[str, Any]]]:
    """Return the rows of the user and token tables, in id order."""
    factory = async_sessionmaker(engine, expire_on_commit=False)
    tables: dict[str, list[dict[str, Any]]] = {}
    async with factory() as session:
        for name, model, columns in (
            ("users", MfaContractUser, USER_COLUMNS),
            ("user_tokens", MfaUserToken, TOKEN_COLUMNS),
        ):
            result = await session.execute(select(model).order_by(model.id))
            tables[name] = [
                {column: _canonical(column, getattr(row, column)) for column in columns}
                for row in result.scalars().all()
            ]
    return tables


def _throttle(max_attempts: int) -> AttemptThrottle:
    """An in-memory throttle on a frozen clock, so ``Retry-After`` is fixed."""
    clock: Callable[[], float] = lambda: 1000.0  # noqa: E731
    return AttemptThrottle(InMemoryThrottleBackend(clock=clock), max_attempts=max_attempts, window_seconds=900)


async def _run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Build the scenario's app, replay its steps and record everything."""
    counter = Counter()
    clock = Clock()
    secrets_iter = iter(SECRETS)
    csrf_tokens = Sequence("csrf")
    session_ids = Sequence("session")
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all)
    factory = async_sessionmaker(engine, expire_on_commit=False)

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session

    blocked: set[str] = set()
    mailer = FakeMailer() if scenario["mailer"] else None
    service = UserAuthService(
        user_model=MfaContractUser,
        token_model=MfaUserToken,
        auth_settings=AuthSettings(**scenario["settings"]),
        jwt_settings=JWTSettings(**JWT_ENV),
        email=mailer,  # type: ignore[arg-type]
        passwords=PasswordUtils(rounds=4),
        refuses_email_link=lambda user: user.email in blocked,
    )
    session_auth = SessionAuth(
        user_model=MfaContractUser,
        store=MemorySessionStore(),
        settings=SessionSettings(**scenario["session"]),
        passwords=PasswordUtils(rounds=4),
    )
    throttles: dict[str, int] = scenario["throttles"]
    app = FastAPI()
    register_exception_handlers(app)
    mfa_enabled = bool(scenario["settings"].get("AUTH_MFA_ENABLED"))
    app.include_router(
        make_auth_router(
            service,
            session_factory=session_factory,
            recovery_code_model=MfaRecoveryCode if mfa_enabled else None,
            login_throttle=False,
        )
    )
    app.include_router(
        make_auth_pages_router(
            service,
            session_factory,
            session_auth=session_auth,
            recovery_code_model=MfaRecoveryCode if mfa_enabled else None,
            allow_signup=scenario.get("allow_signup"),
            login_throttle=_throttle(throttles["login"]),
            signup_throttle=_throttle(throttles["signup"]),
            mfa_throttle=_throttle(throttles["mfa"]),
            activation_throttle=_throttle(throttles["activation"]),
        )
    )

    @app.get("/whoami")
    async def whoami(request: Request) -> JSONResponse:
        """Resolve the session cookie."""
        cookie = request.cookies.get(session_auth.settings.SESSION_COOKIE_NAME)
        found = await session_auth.resolve(cookie) if cookie else None
        if found is None:
            return JSONResponse({"session": None}, status_code=401)
        return JSONResponse({"user_id": str(found.user_id), "amr": found.amr})

    @event.listens_for(BaseModel, "before_insert", propagate=True)
    def _pin_insert(_mapper: Any, _connection: Any, target: Any) -> None:
        target.id = counter.uuid()

    def _session_token(_nbytes: int = 32) -> tuple[str, str]:
        plain = session_ids.next()
        return plain, hash_opaque_token(plain)

    recorded: list[dict[str, Any]] = []
    saved: dict[str, str] = {}
    patches = [
        mock.patch.object(service_module, "utcnow", lambda: clock.now),
        mock.patch.object(service_module, "generate_opaque_token", counter.token),
        mock.patch.object(service_module, "uuid4", counter.uuid),
        mock.patch.object(sessions_service_module, "utcnow", lambda: clock.now),
        mock.patch.object(sessions_store_module, "utcnow", lambda: clock.now),
        mock.patch.object(sessions_service_module, "generate_opaque_token", _session_token),
        mock.patch.object(
            form_csrf_module,
            "secrets",
            types.SimpleNamespace(
                token_urlsafe=lambda _nbytes: csrf_tokens.next(),
                compare_digest=form_csrf_module.secrets.compare_digest,
            ),
        ),
        mock.patch.object(jwt_module, "datetime", clock.datetime_class()),
        mock.patch.object(pyjwt_module, "datetime", clock.datetime_class()),
        mock.patch.object(totp_module, "time", types.SimpleNamespace(time=lambda: clock.now.timestamp())),
        mock.patch.object(pyotp, "random_base32", lambda: next(secrets_iter)),
        mock.patch.dict(os.environ, {"ENV": "test"}, clear=False),
    ]
    for patch in patches:
        patch.start()
    try:
        transport = httpx.ASGITransport(app=app)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in scenario["steps"]:
                blocked.update(step.get("block", []))
                clock.now += datetime.timedelta(seconds=step.get("advance", 0))
                request = _substitute(_fill_codes(step["request"], saved, clock.now), saved)
                if "form" in request:
                    request["body"] = urllib.parse.urlencode(request.pop("form"))
                headers: dict[str, str] = dict(request.get("headers", {}))
                if "bearer" in request:
                    headers["authorization"] = f"Bearer {request['bearer']}"
                if "cookie" in request:
                    headers["cookie"] = request["cookie"]
                if "body" in request:
                    headers["content-type"] = "application/x-www-form-urlencoded"
                client.cookies.clear()
                response = await client.request(
                    request["method"],
                    request["path"],
                    json=request.get("json"),
                    content=request.get("body"),
                    headers=headers,
                )
                set_cookie = response.headers.get_list("set-cookie")
                for name, path in step.get("save", {}).items():
                    saved[name] = _dig(response.json(), path)
                for name, cookie in step.get("save_cookie", {}).items():
                    saved[name] = _set_cookie_value(set_cookie, cookie)
                if "save_link" in step and mailer is not None:
                    saved[step["save_link"]] = _link_token(mailer.sent[-1]["body"])
                recorded.append(
                    {
                        "request": request,
                        "status": response.status_code,
                        "location": response.headers.get("location"),
                        "retry_after": response.headers.get("retry-after"),
                        "set_cookie": [_canonical_cookie(value) for value in set_cookie],
                        "body": response.text,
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
        "session": scenario["session"],
        "mailer": scenario["mailer"],
        "allow_signup": scenario.get("allow_signup"),
        "throttles": throttles,
        "steps": [
            {"block": step.get("block", []), "advance": step.get("advance", 0), **recorded_step}
            for step, recorded_step in zip(scenario["steps"], recorded, strict=True)
        ],
        "emails": [{"to": sent["to"], "subject": sent["subject"]} for sent in (mailer.sent if mailer else [])],
        "rows": rows,
    }


def _get(path: str, cookie: str | None = None, **extra: Any) -> dict[str, Any]:
    """A GET step."""
    request: dict[str, Any] = {"method": "GET", "path": path}
    if cookie is not None:
        request["cookie"] = cookie
    request.update(extra)
    return request


def _form(path: str, form: dict[str, str], cookie: str | None = None, **extra: Any) -> dict[str, Any]:
    """A form POST step."""
    request: dict[str, Any] = {"method": "POST", "path": path, "form": form}
    if cookie is not None:
        request["cookie"] = cookie
    request.update(extra)
    return request


def _json(path: str, body: Any = None, **extra: Any) -> dict[str, Any]:
    """A JSON POST step."""
    request: dict[str, Any] = {"method": "POST", "path": path}
    if body is not None:
        request["json"] = body
    request.update(extra)
    return request


def _csrf(token: str = "csrf-0001", prefix: str = "") -> str:
    """The form cookie of a page rendered earlier."""
    return f"{prefix}{CSRF}={token}"


def _login(email: str, password: str = PASSWORD, *, cookie: str | None = None, path: str = "/login", **form: str) -> dict[str, Any]:
    """A login form submit carrying the CSRF field."""
    return _form(
        path,
        {"csrf_token": "csrf-0001", "email": email, "password": password, **form},
        cookie or _csrf(),
    )


def _signup(email: str, password: str = PASSWORD, *, path: str = "/signup", cookie: str | None = None, **form: str) -> dict[str, Any]:
    """A signup form submit carrying the CSRF field."""
    return _form(path, {"csrf_token": "csrf-0001", "email": email, "password": password, **form}, cookie or _csrf())


def _resend(email: str) -> dict[str, Any]:
    """A resend-activation form submit."""
    return _form("/activation/request", {"csrf_token": "csrf-0001", "email": email}, _csrf())


def _mfa(code: str, *, next_value: str = "", csrf: str = "csrf-0001") -> dict[str, Any]:
    """A second-factor form submit over the held step."""
    return _form(
        "/login/mfa",
        {"csrf_token": csrf, "code": code, "next": next_value},
        f"{_csrf()}; tempest_auth_mfa={{mfa}}",
    )


def _whoami(session: str) -> dict[str, Any]:
    """Resolve a session cookie."""
    return _get("/whoami", f"tempest_session={session}")


PAGES: dict[str, Any] = {
    "name": "pages_signup_login_mfa",
    "mailer": True,
    "settings": {
        "AUTH_AUTO_ACTIVATE": False,
        "AUTH_MFA_ENABLED": True,
        "AUTH_MFA_ISSUER": "Tempest Contract",
        "AUTH_MFA_RECOVERY_CODES_COUNT": 2,
        "AUTH_PAGES_LOGIN_REDIRECT": "/home",
    },
    "session": {"SESSION_COOKIE_SECURE": False},
    "throttles": {"login": 3, "signup": 6, "mfa": 3, "activation": 3},
    "steps": [
        {"request": _get("/login")},
        {"request": _get("/login?next=/dash&lang=en-US")},
        {"request": _get("/login?next=//evil.example&lang=fr")},
        {"request": _get("/login?next=/x", _csrf("kept-token"), headers={"accept-language": "en-US,en;q=0.9"})},
        {"request": _form("/login", {"email": "ana@example.com", "password": PASSWORD, "next": "/dash"})},
        {"request": _form("/login", {"csrf_token": "wrong", "email": "ana@example.com"}, _csrf())},
        {"request": _get("/signup")},
        {"request": _get("/signup?lang=en-US")},
        {"request": _signup("not-an-email", "")},
        {"request": _signup("not-an-email", "", path="/signup?lang=en-US", name="<Ana>")},
        {"request": _signup("ana@example.com", "short", name="Ana")},
        {"request": _form("/signup", {"email": "ana@example.com", "password": PASSWORD}, _csrf())},
        {"request": _signup("Ana@Example.com", name="Ana"), "save_link": "activation"},
        {"request": _signup("ana@example.com")},
        {"request": _get("/activate/bogus-token")},
        {"request": _get("/activate/{activation}"), "save_cookie": {"s1": "tempest_session"}},
        {"request": _whoami("{s1}")},
        {"request": _get("/activate/{activation}?lang=en-US")},
        {"request": _login("ana@example.com", "wrong-password", next="/dash")},
        {"request": _login("ana@example.com", next="/dash", cookie=f"{_csrf()}; tempest_session={{s1}}"), "save_cookie": {"s2": "tempest_session"}},
        {"request": _whoami("{s1}")},
        {"request": _whoami("{s2}")},
        {"request": _form("/logout", {}, f"tempest_session={{s2}}")},
        {"request": _form("/logout", {"csrf_token": "csrf-0001"}, f"{_csrf()}; tempest_session={{s2}}")},
        {"request": _whoami("{s2}")},
        {"request": _login("ghost@example.com", "wrong")},
        {"request": _login("ghost@example.com", "wrong")},
        {"request": _login("ghost@example.com", "wrong")},
        {"request": _login("ghost@example.com", "wrong")},
        {"request": _signup("bob@example.com", name="Bob")},
        {"request": _signup("carol@example.com")},
        {"request": _get("/activation/request?lang=en-US")},
        {"request": _form("/activation/request", {"email": "bob@example.com"}, _csrf())},
        {"request": _resend("bob@example.com"), "save_link": "bob"},
        {"request": _resend("ghost@example.com")},
        {"request": _resend("")},
        {"request": _resend("bob@example.com")},
        {"request": _json("/auth/login", {"email": "ana@example.com", "password": PASSWORD}), "save": {"access": "access_token"}},
        {"request": _json("/auth/mfa/enroll", bearer="{access}"), "save": {"secret": "secret"}},
        {"request": _json("/auth/mfa/confirm", {"code": "{totp:secret}"}, bearer="{access}")},
        {"request": _login("ana@example.com", next="/a b?x=1"), "save_cookie": {"mfa": "tempest_auth_mfa"}},
        {"request": _get("/login/mfa?next=/a%20b")},
        {"request": _get("/login/mfa?next=/a%20b", f"{_csrf()}; tempest_auth_mfa={{mfa}}")},
        {"request": _mfa("000000", csrf="wrong")},
        {"request": _mfa("000000", next_value="/a b?x=1")},
        {"request": _mfa("{totp:secret}", next_value="https://evil.example/"), "advance": 30, "save_cookie": {"s3": "tempest_session"}},
        {"request": _whoami("{s3}")},
        {"request": _login("ana@example.com"), "save_cookie": {"mfa": "tempest_auth_mfa"}},
        {"request": _mfa("000000")},
        {"request": _mfa("000000")},
        {"request": _mfa("000000")},
        {"request": _mfa("{totp:secret}"), "advance": 30},
        {"request": _mfa("{totp:secret}"), "advance": 600},
        {"request": _form("/login/mfa", {"csrf_token": "csrf-0001", "code": "123456"}, _csrf())},
        {"request": _get("/activate/{bob}"), "block": ["bob@example.com"]},
    ],
}

AUTO_ACTIVATE: dict[str, Any] = {
    "name": "pages_auto_activate_secure_en_us",
    "mailer": False,
    "settings": {
        "AUTH_AUTO_ACTIVATE": True,
        "AUTH_DEFAULT_LOCALE": "en-US",
        "AUTH_PAGES_PREFIX": "/account",
        "AUTH_PAGES_LOGOUT_REDIRECT": "/bye",
        "AUTH_REVEAL_INACTIVE_ACCOUNT": True,
    },
    "session": {"SESSION_COOKIE_SECURE": True, "SESSION_COOKIE_SAMESITE": "strict"},
    "throttles": {"login": 5, "signup": 5, "mfa": 5, "activation": 5},
    "steps": [
        {"request": _get("/account/login")},
        {"request": _get("/account/signup", headers={"accept-language": "pt-BR"})},
        {
            "request": _signup("dan@example.com", name="Dan", path="/account/signup", cookie=_csrf(prefix="__Host-")),
            "save_cookie": {"s1": "tempest_session"},
        },
        {"request": _whoami("{s1}")},
        {"request": _signup("dan@example.com", path="/account/signup", cookie=_csrf(prefix="__Host-"))},
        {"request": _signup("erin@example.com", "ab", path="/account/signup", cookie=_csrf(prefix="__Host-"))},
        {"request": _login("dan@example.com", path="/account/login", cookie=_csrf()), "save_cookie": {}},
        {
            "request": _login("dan@example.com", path="/account/login", cookie=_csrf(prefix="__Host-")),
            "save_cookie": {"s2": "tempest_session"},
        },
        {"request": _form("/account/logout", {"csrf_token": "csrf-0001"}, f"{_csrf(prefix='__Host-')}; tempest_session={{s2}}")},
        {"request": _get("/account/activation/request")},
        {"request": _form("/account/activation/request", {"csrf_token": "csrf-0001", "email": "dan@example.com"}, _csrf(prefix="__Host-"))},
    ],
}

BACKEND_LINKS: dict[str, Any] = {
    "name": "backend_links",
    "mailer": True,
    "allow_signup": False,
    "settings": {
        "AUTH_AUTO_ACTIVATE": False,
        "AUTH_BACKEND_LINKS": True,
        "AUTH_LOGIN_URL": "/login",
    },
    "session": {"SESSION_COOKIE_SECURE": False},
    "throttles": {"login": 5, "signup": 5, "mfa": 5, "activation": 5},
    "steps": [
        {"request": _get("/login")},
        {"request": _json("/auth/signup", {"email": "fay@example.com", "password": PASSWORD, "name": "Fay <F>"}), "save_link": "activation"},
        {"request": _get("/auth/activate/bogus-token")},
        {"request": _get("/auth/activate/{activation}?lang=en-US")},
        {"request": _get("/auth/activate/{activation}")},
        {"request": _json("/auth/password-reset/request", {"email": "fay@example.com"}), "save_link": "reset"},
        {"request": _get("/auth/password-reset/bogus-token")},
        {"request": _get("/auth/password-reset/{reset}")},
        {"request": _get("/auth/password-reset/{reset}?lang=en-US")},
        {"request": _form("/auth/password-reset/{reset}", {"new_password": "N3w-passw0rd!", "confirm_password": "other"})},
        {"request": _form("/auth/password-reset/bogus-token", {"new_password": "a", "confirm_password": "b"})},
        {"request": _form("/auth/password-reset/{reset}?lang=en-US", {"new_password": "short", "confirm_password": "short"})},
        {"request": _form("/auth/password-reset/{reset}", {"new_password": "N3w-passw0rd!", "confirm_password": "N3w-passw0rd!"})},
        {"request": _form("/auth/password-reset/{reset}", {"new_password": "N3w-passw0rd!", "confirm_password": "N3w-passw0rd!"})},
        {"request": _json("/auth/login", {"email": "fay@example.com", "password": "N3w-passw0rd!"}), "save": {"access": "access_token"}},
        {
            "request": _json("/auth/email-change/request", {"new_email": "fay.new@example.com", "current_password": "N3w-passw0rd!"}, bearer="{access}"),
            "save_link": "change",
        },
        {"request": _get("/auth/email-change/bogus-token")},
        {"request": _get("/auth/email-change/{change}")},
        {"request": _get("/auth/email-change/{change}")},
        {"request": _json("/auth/email-verify/request", bearer="{access}"), "save_link": "verify"},
        {"request": _get("/auth/email-verify/{verify}?lang=en-US")},
        {"request": _get("/auth/email-verify/{verify}")},
        {"request": _json("/auth/signup", {"email": "gil@example.com", "password": PASSWORD}), "save_link": "gil"},
        {"request": _get("/auth/activate/{gil}"), "block": ["gil@example.com"]},
        {"request": _json("/auth/activation/request", {"email": "gil@example.com"})},
        {"request": _json("/auth/password-reset/request", {"email": "fay.new@example.com"}), "save_link": "reset2"},
        {"request": _get("/auth/password-reset/{reset2}"), "block": ["fay.new@example.com"]},
        {"request": _form("/auth/password-reset/{reset2}", {"new_password": "N3w-passw0rd!", "confirm_password": "N3w-passw0rd!"})},
    ],
}


async def _record_all() -> list[dict[str, Any]]:
    """Run every scenario."""
    return [await _run_scenario(scenario) for scenario in (PAGES, AUTO_ACTIVATE, BACKEND_LINKS)]


def record_auth_pages() -> dict[str, Any]:
    """Record every scenario.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "password": PASSWORD,
        "fixed_now": FIXED_NOW.isoformat(),
        "jwt": JWT_ENV,
        "secrets": list(SECRETS),
        "scenarios": asyncio.run(_record_all()),
    }


__all__: list[str] = ["record_auth_pages"]
