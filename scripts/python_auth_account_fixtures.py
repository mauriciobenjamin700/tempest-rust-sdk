"""Record the Python SDK's password and e-mail flows for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_account.json``.

The routes are ``/password-reset/*``, ``/password-change``,
``/email-change/*``, ``/email-verify/*`` and ``/email-recovery/request`` of
``make_auth_router``. Each scenario builds a real FastAPI app over a
``UserAuthService`` on SQLite in memory, as
``scripts/python_auth_flows_fixtures.py`` does (same tables, same pinned
clock, ids and markers), and replays its requests. A step may move the
clock forward first (``advance``, in seconds), so a later stamp differs from
an earlier one. Each step records the status, ``Set-Cookie``, the raw body,
the e-mails sent (recipient, subject, plain body, rendered HTML) and the
revocations the step triggered: every call of a registered session revoker
and of ``revoke_user_passkeys``. Each scenario ends with the rows of the
three account tables.

Two things differ from the account-flow recorder: the opaque tokens are
``account-token-<nnnn>`` (the confirm schemas want 16 characters), and a
mail to an address starting with ``unreachable`` is refused with
``EmailDeliveryException``, as an SMTP server that does not take it.
"""

from __future__ import annotations

import asyncio
import datetime
import os
import urllib.parse
import uuid
from collections.abc import AsyncIterator, Callable
from typing import Any
from unittest import mock

import httpx
from fastapi import FastAPI
from sqlalchemy import event
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.auth.service as service_module
import tempest_fastapi_sdk.utils.jwt as jwt_module
from tempest_fastapi_sdk import (
    AttemptThrottle,
    BaseModel,
    InMemoryThrottleBackend,
    PasswordUtils,
    UserAuthService,
    hash_opaque_token,
    make_auth_router,
    register_exception_handlers,
)
from tempest_fastapi_sdk.exceptions import EmailDeliveryException
from tempest_fastapi_sdk.settings.mixins import AuthSettings, JWTSettings

from python_auth_flows_fixtures import (
    FIXED_NOW,
    JWT_ENV,
    PASSWORD,
    ContractRefreshToken,
    ContractUser,
    ContractUserToken,
    FakeMailer,
    _canonical_body,
    _canonical_cookie,
    _dig,
    _link_token,
    _login,
    _post,
    _rows,
    _set_cookie_value,
    _signup,
    _substitute,
)

NEW_PASSWORD: str = "N3w-passw0rd!"
"""The password a reset or change moves to."""

TOKEN_PREFIX: str = "account-token-"
"""The plaintext of every opaque token, followed by a 4-digit counter."""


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
        """Return the next ``(account-token-<nnnn>, sha256)`` pair."""
        self.tokens += 1
        plain = f"{TOKEN_PREFIX}{self.tokens:04d}"
        return plain, hash_opaque_token(plain)


class Clock:
    """The service and JWT clock of one scenario: ``FIXED_NOW``, moved only
    by a step's ``advance`` (seconds)."""

    now: datetime.datetime = FIXED_NOW


class ScenarioDatetime(datetime.datetime):
    """``datetime`` whose ``now`` is :class:`Clock`'s, for the JWT clock."""

    @classmethod
    def now(cls, tz: datetime.tzinfo | None = None) -> ScenarioDatetime:  # type: ignore[override]
        """Return the scenario's current instant."""
        return cls.fromtimestamp(Clock.now.timestamp(), tz)


class RefusingMailer(FakeMailer):
    """``FakeMailer`` that refuses every address starting with ``unreachable``."""

    async def send(self, to: str, *, subject: str, body: str, html: str) -> None:
        """Record the message, or refuse it as the SMTP server would."""
        if to.startswith("unreachable"):
            raise EmailDeliveryException()
        await super().send(to, subject=subject, body=body, html=html)


def _url_token(url: str) -> str:
    """Read the ``token`` query parameter of a surfaced link."""
    return urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)["token"][0]


async def _run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Build the scenario's app, replay its steps and record everything."""
    counter = Counter()
    Clock.now = FIXED_NOW
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all)
    factory = async_sessionmaker(engine, expire_on_commit=False)

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session

    blocked: set[str] = set()
    mailer: RefusingMailer | None = None
    if scenario["mailer"] == "fake":
        mailer = RefusingMailer()
    elif scenario["mailer"] == "disabled":
        mailer = RefusingMailer(enabled=False)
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
    revocations: list[list[str]] = []

    async def session_revoker(user_id: uuid.UUID) -> int:
        revocations.append(["sessions", str(user_id)])
        return 1

    service.add_session_revoker(session_revoker)
    original_passkeys = service.revoke_user_passkeys

    async def passkey_revoker(session: AsyncSession, *, user_id: uuid.UUID) -> int:
        revocations.append(["passkeys", str(user_id)])
        return await original_passkeys(session, user_id=user_id)

    service.revoke_user_passkeys = passkey_revoker  # type: ignore[method-assign]
    throttle_clock: Callable[[], float] = lambda: 1000.0  # noqa: E731
    router_options: dict[str, Any] = {
        "login_throttle": AttemptThrottle(
            InMemoryThrottleBackend(clock=throttle_clock), max_attempts=5, window_seconds=900
        ),
    }
    if scenario.get("login_ip_throttle"):
        router_options["login_ip_throttle"] = AttemptThrottle(
            InMemoryThrottleBackend(clock=throttle_clock),
            max_attempts=scenario["login_ip_throttle"],
            window_seconds=900,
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
        mock.patch.object(service_module, "utcnow", lambda: Clock.now),
        mock.patch.object(service_module, "generate_opaque_token", counter.token),
        mock.patch.object(service_module, "uuid4", counter.uuid),
        mock.patch.object(jwt_module, "datetime", ScenarioDatetime),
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
                Clock.now += datetime.timedelta(seconds=step.get("advance", 0))
                request = _substitute(step["request"], saved)
                before = len(mailer.sent) if mailer is not None else 0
                revoked_before = len(revocations)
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
                for name, path in step.get("save", {}).items():
                    saved[name] = _dig(response.json(), path)
                for name, path in step.get("save_url_token", {}).items():
                    saved[name] = _url_token(_dig(response.json(), path))
                for name, cookie in step.get("save_cookie", {}).items():
                    saved[name] = _set_cookie_value(response.headers.get_list("set-cookie"), cookie)
                if "save_link" in step and mailer is not None:
                    saved[step["save_link"]] = _link_token(mailer.sent[-1]["body"])
                recorded.append(
                    {
                        "request": request,
                        "status": response.status_code,
                        "set_cookie": [_canonical_cookie(value) for value in response.headers.get_list("set-cookie")],
                        "body": _canonical_body(response.text),
                        "emails": mailer.sent[before:] if mailer is not None else [],
                        "revocations": revocations[revoked_before:],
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
        "login_ip_throttle": scenario.get("login_ip_throttle"),
        "steps": [
            {"block": step.get("block", []), "advance": step.get("advance", 0), **recorded_step}
            for step, recorded_step in zip(scenario["steps"], recorded, strict=True)
        ],
        "rows": rows,
    }


def _bearer(method: str, path: str, token: str, json: Any = None) -> dict[str, Any]:
    """A request authenticated with ``Authorization: Bearer``."""
    request: dict[str, Any] = {"method": method, "path": path, "bearer": token}
    if json is not None:
        request["json"] = json
    return request


def _reset_confirm(token: str, new_password: str = NEW_PASSWORD) -> dict[str, Any]:
    """A ``POST /auth/password-reset/confirm`` step."""
    return _post("/auth/password-reset/confirm", {"token": token, "new_password": new_password})


def _change(token: str, current: str, new: str, **extra: Any) -> dict[str, Any]:
    """A bearer ``POST /auth/password-change`` step."""
    return _bearer(
        "POST", "/auth/password-change", token, {"current_password": current, "new_password": new, **extra}
    )


def _email_change(token: str, new_email: str, current: str = PASSWORD) -> dict[str, Any]:
    """A bearer ``POST /auth/email-change/request`` step."""
    return _bearer(
        "POST", "/auth/email-change/request", token, {"new_email": new_email, "current_password": current}
    )


def _recovery(email: str, new_email: str, current: str = PASSWORD, **extra: Any) -> dict[str, Any]:
    """A ``POST /auth/email-recovery/request`` step."""
    return _post(
        "/auth/email-recovery/request",
        {"email": email, "new_email": new_email, "current_password": current, **extra},
    )


def _token(path: str, token: str) -> dict[str, Any]:
    """A ``POST`` of ``{"token": ...}``."""
    return _post(path, {"token": token})


LINK_SETTINGS: dict[str, Any] = {
    "AUTH_ACTIVATION_URL_TEMPLATE": "https://app.example.com/activate?token={token}",
    "AUTH_PASSWORD_RESET_URL_TEMPLATE": "https://app.example.com/reset?token={token}",
    "AUTH_EMAIL_CHANGE_URL_TEMPLATE": "https://app.example.com/email/confirm?token={token}",
    "AUTH_EMAIL_VERIFICATION_URL_TEMPLATE": "https://app.example.com/email/verify?token={token}",
}
"""Link templates of the production scenarios."""

MAILED: dict[str, Any] = {
    "name": "mailed_links_db_refresh",
    "mailer": "fake",
    "refresh_tokens": True,
    "environment": "production",
    "settings": {"AUTH_AUTO_ACTIVATE": False, "AUTH_EMAIL_RECOVERY_ENABLED": True, **LINK_SETTINGS},
    "steps": [
        {"request": _signup("Ana@Example.com", name="Ana"), "save_link": "activation"},
        {"request": _post("/auth/activate/{activation}"), "save": {"refresh": "refresh_token"}},
        {"request": _post("/auth/password-reset/request", {"email": "ANA@example.com"}), "save_link": "reset"},
        {"request": _post("/auth/password-reset/request", {"email": "ghost@example.com"})},
        {"request": _post("/auth/password-reset/request", {"email": "not-an-email"})},
        {"request": _reset_confirm("short", "")},
        {"request": _reset_confirm("{reset}", "short")},
        {"request": _reset_confirm("account-token-9999")},
        {"request": _reset_confirm("{reset}"), "save": {"access": "access_token"}},
        {"request": _reset_confirm("{reset}")},
        {"request": _post("/auth/refresh", {"refresh_token": "{refresh}"})},
        {"request": _login("ana@example.com")},
        {"request": _login("ana@example.com", NEW_PASSWORD), "save": {"access": "access_token", "refresh": "refresh_token"}},
        {"request": _post("/auth/password-change", {"current_password": NEW_PASSWORD, "new_password": PASSWORD})},
        {"request": _change("garbage", NEW_PASSWORD, PASSWORD)},
        {"request": _change("{access}", "wrong-password", PASSWORD)},
        {"request": _change("{access}", NEW_PASSWORD, "short")},
        {"request": _bearer("POST", "/auth/password-change", "{access}", {"current_password": ""})},
        {"request": _change("{access}", NEW_PASSWORD, PASSWORD, code="123456"), "save": {"access": "access_token"}},
        {"request": _post("/auth/refresh", {"refresh_token": "{refresh}"})},
        {"request": _email_change("{access}", "nova@example.com", "wrong-password")},
        {"request": _email_change("{access}", " ANA@example.com ")},
        {"request": _signup("bob@example.com")},
        {"request": _email_change("{access}", "bob@example.com")},
        {"request": _email_change("{access}", "unreachable@example.com")},
        {"request": _email_change("{access}", "Ana.New@Example.com"), "save_link": "change", "advance": 60},
        {"request": _token("/auth/email-change/confirm", "short")},
        {"request": _token("/auth/email-change/confirm", "{change}")},
        {"request": _token("/auth/email-change/confirm", "{change}")},
        {"request": {"method": "GET", "path": "/auth/me", "bearer": "{access}"}},
        {"request": _bearer("POST", "/auth/email-verify/request", "{access}"), "save_link": "verify"},
        {"request": _post("/auth/email-verify/request")},
        {"request": _token("/auth/email-verify/confirm", "{verify}")},
        {"request": _token("/auth/email-verify/confirm", "{verify}")},
        {"request": _recovery("ana.new@example.com", "rec@example.com", "wrong-password")},
        {"request": _recovery("ghost@example.com", "rec@example.com")},
        {"request": _recovery("ana.new@example.com", "ana.new@example.com")},
        {"request": _recovery("ana.new@example.com", "bob@example.com")},
        {"request": _recovery("ana.new@example.com", "Rec@Example.com", mfa_code="123456"), "save_link": "recovery"},
        {"request": _token("/auth/email-change/confirm", "{recovery}"), "advance": 60},
        *[{"request": _recovery("rec@example.com", "again1@example.com", "wrong-password")} for _ in range(3)],
        {"request": _recovery("rec@example.com", "again1@example.com")},
        *[{"request": _recovery("rec@example.com", "again2@example.com", "wrong-password")} for _ in range(3)],
        {"request": _recovery("rec@example.com", "again2@example.com")},
        *[{"request": _recovery("rec@example.com", "again@example.com", "wrong-password")} for _ in range(5)],
        {"request": _recovery("rec@example.com", "again@example.com")},
        {"request": _signup("carol@example.com"), "save_link": "carol"},
        {"request": _post("/auth/activate/{carol}"), "save": {"carol": "access_token"}},
        {"request": _email_change("{carol}", "late@example.com"), "save_link": "late"},
        {"request": _signup("late@example.com")},
        {"request": _token("/auth/email-change/confirm", "{late}")},
        {"request": _post("/auth/password-reset/request", {"email": "carol@example.com"}), "save_link": "carol_reset"},
        {"request": _reset_confirm("{carol_reset}"), "block": ["carol@example.com"]},
        {"request": _reset_confirm("{carol_reset}")},
        {"request": _post("/auth/password-reset/request", {"email": "carol@example.com"})},
    ],
}

SURFACED: dict[str, Any] = {
    "name": "surfaced_links_stateless",
    "mailer": "none",
    "refresh_tokens": False,
    "environment": "test",
    "settings": {"AUTH_AUTO_ACTIVATE": True, "AUTH_EMAIL_RECOVERY_ENABLED": True},
    "steps": [
        {"request": _signup("eve@example.com", name="Eve")},
        {"request": _post("/auth/password-reset/request", {"email": "eve@example.com"}), "save_url_token": {"reset": "reset_url"}},
        {"request": _reset_confirm("{reset}"), "save": {"access": "access_token", "refresh": "refresh_token"}},
        {"request": _post("/auth/refresh", {"refresh_token": "{refresh}"})},
        {"request": _change("{access}", NEW_PASSWORD, PASSWORD), "save": {"access": "access_token"}},
        {"request": _email_change("{access}", "eve.new@example.com"), "save_url_token": {"change": "confirm_url"}},
        {"request": _token("/auth/email-change/confirm", "{change}")},
        {"request": _bearer("POST", "/auth/email-verify/request", "{access}"), "save_url_token": {"verify": "confirm_url"}},
        {"request": _token("/auth/email-verify/confirm", "{verify}")},
        {"request": _recovery("eve.new@example.com", "eve.rec@example.com"), "save_url_token": {"recovery": "confirm_url"}},
        {"request": _token("/auth/email-change/confirm", "{recovery}")},
    ],
}

PRODUCTION_NO_MAILER: dict[str, Any] = {
    "name": "production_without_mailer",
    "mailer": "none",
    "refresh_tokens": False,
    "environment": "production",
    "settings": {"AUTH_AUTO_ACTIVATE": True, "AUTH_EMAIL_RECOVERY_ENABLED": True},
    "steps": [
        {"request": _signup("frank@example.com"), "save": {"access": "access_token"}},
        {"request": _post("/auth/password-reset/request", {"email": "frank@example.com"})},
        {"request": _email_change("{access}", "frank.new@example.com")},
        {"request": _bearer("POST", "/auth/email-verify/request", "{access}")},
        {"request": _recovery("frank@example.com", "frank.new@example.com")},
        {"request": _token("/auth/email-change/confirm", "account-token-0001")},
        {"request": _change("{access}", PASSWORD, NEW_PASSWORD)},
    ],
}

DISABLED_MAILER: dict[str, Any] = {
    "name": "disabled_mailer_returning_links",
    "mailer": "disabled",
    "refresh_tokens": False,
    "environment": "test",
    "settings": {"AUTH_AUTO_ACTIVATE": True, "AUTH_RETURN_TOKEN_IN_RESPONSE": True},
    "steps": [
        {"request": _signup("gina@example.com"), "save": {"access": "access_token"}},
        {"request": _email_change("{access}", "gina.new@example.com"), "save_url_token": {"change": "confirm_url"}},
        {"request": _token("/auth/email-change/confirm", "{change}")},
        {"request": _post("/auth/password-reset/request", {"email": "gina@example.com"})},
    ],
}

COOKIE: dict[str, Any] = {
    "name": "cookie_delivery_db_refresh",
    "mailer": "fake",
    "refresh_tokens": True,
    "environment": "production",
    "settings": {"AUTH_AUTO_ACTIVATE": True, "AUTH_TOKEN_DELIVERY": "cookie", "AUTH_COOKIE_SECURE": False},
    "steps": [
        {"request": _signup("hank@example.com")},
        {"request": _login("hank@example.com"), "save_cookie": {"access": "access_token"}},
        {
            "request": _post(
                "/auth/password-change",
                {"current_password": PASSWORD, "new_password": NEW_PASSWORD},
                cookie="access_token={access}",
            ),
            "save_cookie": {"access": "access_token"},
        },
        {"request": _change("{access}", NEW_PASSWORD, PASSWORD)},
        {"request": _signup("unreachable@example.com")},
        {"request": _post("/auth/password-reset/request", {"email": "unreachable@example.com"})},
        {"request": _post("/auth/password-reset/request", {"email": "hank@example.com"}), "save_link": "reset"},
        {"request": _reset_confirm("{reset}")},
    ],
}

BACKGROUND_EN: dict[str, Any] = {
    "name": "background_mail_en_us",
    "mailer": "fake",
    "refresh_tokens": False,
    "environment": "production",
    "settings": {
        "AUTH_AUTO_ACTIVATE": True,
        "AUTH_SEND_EMAILS_IN_BACKGROUND": True,
        "AUTH_DEFAULT_LOCALE": "en-US",
        "AUTH_EMAIL_BRAND_COLOR": "#fde047",
        "AUTH_EMAIL_BRAND_NAME": "Acme <Labs>",
        "AUTH_EMAIL_FOOTER_TEXT": "Sent by Acme & Co.",
        **LINK_SETTINGS,
    },
    "steps": [
        {"request": _signup("lena@example.com", name="Lena O'Brien"), "save": {"access": "access_token"}},
        {"request": _post("/auth/password-reset/request", {"email": "lena@example.com"})},
        {"request": _email_change("{access}", "lena.new@example.com"), "save_link": "change"},
        {"request": _token("/auth/email-change/confirm", "{change}")},
        {"request": _bearer("POST", "/auth/email-verify/request", "{access}")},
        {"request": _email_change("{access}", "unreachable@example.com")},
    ],
}


RECOVERY_IP_BUDGET: dict[str, Any] = {
    "name": "recovery_spends_the_ip_budget",
    "mailer": "fake",
    "refresh_tokens": False,
    "environment": "production",
    "login_ip_throttle": 2,
    "settings": {"AUTH_AUTO_ACTIVATE": True, "AUTH_EMAIL_RECOVERY_ENABLED": True, **LINK_SETTINGS},
    "steps": [
        {"request": _signup("ivy@example.com")},
        *[{"request": _recovery("ivy@example.com", f"ivy{n}@example.com")} for n in (1, 2, 3)],
        *[{"request": _recovery("ivy@example.com", "ivy4@example.com", "wrong-password")} for _ in range(2)],
        {"request": _recovery("ivy@example.com", "ivy4@example.com")},
    ],
}


async def _record_all() -> list[dict[str, Any]]:
    """Run every scenario."""
    return [
        await _run_scenario(scenario)
        for scenario in (
            MAILED,
            SURFACED,
            PRODUCTION_NO_MAILER,
            DISABLED_MAILER,
            COOKIE,
            BACKGROUND_EN,
            RECOVERY_IP_BUDGET,
        )
    ]


def record_auth_account() -> dict[str, Any]:
    """Record every scenario.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "password": PASSWORD,
        "new_password": NEW_PASSWORD,
        "token_prefix": TOKEN_PREFIX,
        "fixed_now": FIXED_NOW.isoformat(),
        "jwt": JWT_ENV,
        "scenarios": asyncio.run(_record_all()),
    }
