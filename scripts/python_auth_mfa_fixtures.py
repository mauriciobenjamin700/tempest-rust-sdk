"""Record the Python SDK's MFA flow for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_mfa.json``.

Each scenario builds a real FastAPI app with ``make_auth_router`` over a
``UserAuthService`` on SQLite in memory, with ``AUTH_MFA_ENABLED`` and a
user table that composes ``MFAMixin``, and replays a list of steps. A step
is an HTTP request (status, ``Set-Cookie``, ``Retry-After`` and raw body
recorded) or a direct service call (``reauthenticate``,
``change_password_with_mfa``, ``mfa_reset``, ``issue_mfa_token``: the
result, or the status, code and message of the error). Each scenario ends
with the rows of the user, refresh-token and recovery-code tables.

Time is one clock, moved by a step's ``advance``: the service ``utcnow``,
the JWT clock (the SDK's and PyJWT's, which checks ``exp``) and the
``time.time`` of ``TOTPHelper`` all read it, so a
TOTP code is computed for the instant the request runs. The TOTP secrets
come from a fixed list (``pyotp.random_base32`` patched), the ids, the
opaque tokens and the recovery codes from the counter of the account-flow
recorder (``token-<n>``). A code is written into the request as
``{totp:<saved secret>}`` or ``{totp:<saved secret>:<offset seconds>}`` and
recorded as the six digits it resolved to, so the Rust side replays the
very same request.
"""

from __future__ import annotations

import asyncio
import datetime
import os
import types
from collections.abc import AsyncIterator, Callable
from typing import Any
from unittest import mock

import httpx
import jwt.api_jwt as pyjwt_module
import pyotp
from fastapi import FastAPI
from sqlalchemy import event, select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.auth.service as service_module
import tempest_fastapi_sdk.utils.jwt as jwt_module
import tempest_fastapi_sdk.utils.totp as totp_module
from tempest_fastapi_sdk import (
    AttemptThrottle,
    BaseModel,
    BaseUserModel,
    InMemoryThrottleBackend,
    MFAMixin,
    PasswordUtils,
    UserAuthService,
    make_auth_router,
    make_user_recovery_code_model,
    make_user_refresh_token_model,
    make_user_token_model,
    register_exception_handlers,
)
from tempest_fastapi_sdk.exceptions import AppException
from tempest_fastapi_sdk.settings.mixins import AuthSettings, JWTSettings

from python_auth_flows_fixtures import (
    FIXED_NOW,
    JWT_ENV,
    PASSWORD,
    REFRESH_COLUMNS,
    Counter,
    _canonical,
    _canonical_body,
    _canonical_cookie,
    _dig,
    _post,
    _set_cookie_value,
    _substitute,
)

NEW_PASSWORD: str = "N3w-Str0ng-pass!"
"""The password ``change_password_with_mfa`` rotates to."""

SECRETS: tuple[str, ...] = (
    "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP",
    "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
    "MFRGGZDFMZTWQ2LKMFRGGZDFMZTWQ2LK",
    "ONSWG4TFOQYTEMZUONSWG4TFOQYTEMZU",
    "KRUGKIDROVUWG2ZAMJZG653OEBTG66BA",
    "NBSWY3DPFQQHO33SNRSCCZDBORQWCYLB",
)
"""What ``pyotp.random_base32`` returns, in order, in every scenario."""

WRONG_CODE: str = "000000"
"""A code the recorder checks is wrong for every secret at every step."""

USER_COLUMNS: tuple[str, ...] = (
    "id",
    "email",
    "is_active",
    "hashed_password",
    "last_login_at",
    "totp_secret",
    "totp_enabled_at",
    "totp_last_step",
    "created_at",
    "updated_at",
)
RECOVERY_COLUMNS: tuple[str, ...] = (
    "id",
    "user_id",
    "code_hash",
    "used_at",
    "is_active",
    "created_at",
    "updated_at",
)


class MfaContractUser(MFAMixin, BaseUserModel):
    """The user table of the scenarios: ``BaseUserModel`` plus ``MFAMixin``."""

    __tablename__ = "mfa_users"

    name: Mapped[str | None] = mapped_column(nullable=True, default=None)


MfaUserToken = make_user_token_model(user_table="mfa_users", tablename="mfa_user_tokens", class_name="MfaUserToken")
MfaRefreshToken = make_user_refresh_token_model(
    user_table="mfa_users", tablename="mfa_refresh_tokens", class_name="MfaRefreshToken"
)
MfaRecoveryCode = make_user_recovery_code_model(
    user_table="mfa_users", tablename="mfa_recovery_codes", class_name="MfaRecoveryCode"
)


class Clock:
    """The one clock of a scenario, moved by ``advance``."""

    def __init__(self) -> None:
        """Start at ``FIXED_NOW``."""
        self.now: datetime.datetime = FIXED_NOW

    def datetime_class(self) -> type[datetime.datetime]:
        """Return a ``datetime`` whose ``now`` reads this clock, for the JWT module."""
        clock = self

        class MovingDatetime(datetime.datetime):
            """``datetime`` whose ``now`` is the scenario clock."""

            @classmethod
            def now(cls, tz: datetime.tzinfo | None = None) -> MovingDatetime:  # type: ignore[override]
                """Return the scenario clock."""
                return cls.fromtimestamp(clock.now.timestamp(), tz)

        return MovingDatetime


async def _rows(engine: Any) -> dict[str, list[dict[str, Any]]]:
    """Return the rows of the three tables, in id order."""
    factory = async_sessionmaker(engine, expire_on_commit=False)
    tables: dict[str, list[dict[str, Any]]] = {}
    async with factory() as session:
        for name, model, columns in (
            ("users", MfaContractUser, USER_COLUMNS),
            ("user_refresh_tokens", MfaRefreshToken, REFRESH_COLUMNS),
            ("user_recovery_codes", MfaRecoveryCode, RECOVERY_COLUMNS),
        ):
            result = await session.execute(select(model).order_by(model.id))
            tables[name] = [
                {column: _canonical(column, getattr(row, column)) for column in columns}
                for row in result.scalars().all()
            ]
    return tables


def _fill_codes(value: Any, saved: dict[str, str], now: datetime.datetime) -> Any:
    """Replace ``{totp:<name>[:<offset>]}`` with the code of that secret at ``now``."""
    if isinstance(value, dict):
        return {key: _fill_codes(item, saved, now) for key, item in value.items()}
    if not isinstance(value, str) or not value.startswith("{totp:"):
        return value
    _, name, *offset = value[1:-1].split(":")
    instant = now + datetime.timedelta(seconds=int(offset[0]) if offset else 0)
    return pyotp.TOTP(saved[name]).at(instant)


def _error(exc: AppException) -> dict[str, Any]:
    """Return what a service refusal carries."""
    return {"status": exc.status_code, "code": exc.code, "message": exc.message}


async def _call(
    service: UserAuthService,
    factory: Any,
    step: dict[str, Any],
    throttle: AttemptThrottle,
) -> tuple[Any, dict[str, Any] | None]:
    """Run one service call on a fresh session, committing on success."""
    args: dict[str, Any] = step["args"]
    async with factory() as session:
        result = await session.execute(select(MfaContractUser).where(MfaContractUser.email == step["email"]))
        user = result.scalar_one()
        recovery = MfaRecoveryCode if args.get("recovery") else None
        try:
            if step["call"] == "reauthenticate":
                value: Any = await service.reauthenticate(
                    session,
                    user=user,
                    current_password=args["current_password"],
                    code=args.get("code"),
                    recovery_code_model=recovery,
                    throttle=throttle if args.get("throttle") else None,
                )
                value = str(value.id)
            elif step["call"] == "change_password_with_mfa":
                value = await service.change_password_with_mfa(
                    session,
                    user=user,
                    code=args["code"],
                    new_password=args["new_password"],
                    recovery_code_model=recovery,
                )
                value = str(value.id)
            elif step["call"] == "mfa_reset":
                value = await service.mfa_reset(session, user=user, recovery_code_model=MfaRecoveryCode)
            elif step["call"] == "issue_mfa_token":
                value = service.issue_mfa_token(user, amr=args["amr"])
            else:
                raise ValueError(step["call"])
        except AppException as exc:
            return None, _error(exc)
        await session.commit()
        return value, None


async def _run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Build the scenario's app, replay its steps and record everything."""
    counter = Counter()
    clock = Clock()
    secrets = iter(SECRETS)
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all)
    factory = async_sessionmaker(engine, expire_on_commit=False)

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session

    service = UserAuthService(
        user_model=MfaContractUser,
        token_model=MfaUserToken,
        auth_settings=AuthSettings(**scenario["settings"]),
        jwt_settings=JWTSettings(**JWT_ENV),
        passwords=PasswordUtils(rounds=4),
        refresh_token_model=MfaRefreshToken if scenario["refresh_tokens"] else None,
    )
    throttle_clock: Callable[[], float] = lambda: 1000.0  # noqa: E731
    mfa_throttle = AttemptThrottle(InMemoryThrottleBackend(clock=throttle_clock), max_attempts=3, window_seconds=900)
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_auth_router(
            service,
            session_factory=session_factory,
            recovery_code_model=MfaRecoveryCode,
            login_throttle=False,
            mfa_throttle=mfa_throttle,
        )
    )

    @event.listens_for(BaseModel, "before_insert", propagate=True)
    def _pin_insert(_mapper: Any, _connection: Any, target: Any) -> None:
        target.id = counter.uuid()

    recorded: list[dict[str, Any]] = []
    saved: dict[str, str] = {}
    patches = [
        mock.patch.object(service_module, "utcnow", lambda: clock.now),
        mock.patch.object(service_module, "generate_opaque_token", counter.token),
        mock.patch.object(service_module, "uuid4", counter.uuid),
        mock.patch.object(jwt_module, "datetime", clock.datetime_class()),
        mock.patch.object(pyjwt_module, "datetime", clock.datetime_class()),
        mock.patch.object(totp_module, "time", types.SimpleNamespace(time=lambda: clock.now.timestamp())),
        mock.patch.object(pyotp, "random_base32", lambda: next(secrets)),
        mock.patch.dict(os.environ, {"ENV": "test"}, clear=False),
    ]
    for patch in patches:
        patch.start()
    try:
        transport = httpx.ASGITransport(app=app)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in scenario["steps"]:
                clock.now += datetime.timedelta(seconds=step.get("advance", 0))
                for name in saved:
                    if name.endswith("secret"):
                        assert pyotp.TOTP(saved[name]).at(clock.now) != WRONG_CODE, (name, clock.now)
                if "call" in step:
                    args = _substitute(_fill_codes(step["args"], saved, clock.now), saved)
                    value, error = await _call(service, factory, {**step, "args": args}, mfa_throttle)
                    if "save" in step and value is not None:
                        saved[step["save"]] = value
                    recorded.append(
                        {
                            "call": step["call"],
                            "email": step["email"],
                            "args": args,
                            "result": value,
                            "error": error,
                        }
                    )
                    continue
                request = _substitute(_fill_codes(step["request"], saved, clock.now), saved)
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
                for name, cookie in step.get("save_cookie", {}).items():
                    saved[name] = _set_cookie_value(response.headers.get_list("set-cookie"), cookie)
                recorded.append(
                    {
                        "request": request,
                        "status": response.status_code,
                        "set_cookie": [_canonical_cookie(value) for value in response.headers.get_list("set-cookie")],
                        "retry_after": response.headers.get("retry-after"),
                        "body": _canonical_body(response.text),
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
        "refresh_tokens": scenario["refresh_tokens"],
        "deviation": scenario.get("deviation"),
        "steps": [
            {"advance": step.get("advance", 0), **recorded_step}
            for step, recorded_step in zip(scenario["steps"], recorded, strict=True)
        ],
        "rows": rows,
    }


def _signup(email: str) -> dict[str, Any]:
    """A signup step."""
    return _post("/auth/signup", {"email": email, "password": PASSWORD})


def _login(email: str, password: str = PASSWORD) -> dict[str, Any]:
    """A login step."""
    return _post("/auth/login", {"email": email, "password": password})


def _bearer(path: str, token: str, json: Any = None) -> dict[str, Any]:
    """A POST with a bearer token."""
    return _post(path, json, bearer="{" + token + "}")


def _verify(mfa_token: str, code: str) -> dict[str, Any]:
    """A ``/auth/mfa/verify`` step."""
    return _post("/auth/mfa/verify", {"mfa_token": mfa_token, "code": code})


def _service(call: str, email: str, **args: Any) -> dict[str, Any]:
    """A service-call step."""
    return {"call": call, "email": email, "args": args}


MFA_SETTINGS: dict[str, Any] = {
    "AUTH_AUTO_ACTIVATE": True,
    "AUTH_MFA_ENABLED": True,
    "AUTH_MFA_ISSUER": "Tempest Contract",
    "AUTH_MFA_RECOVERY_CODES_COUNT": 3,
}

BEARER: dict[str, Any] = {
    "name": "mfa_bearer_db_refresh",
    "refresh_tokens": True,
    "settings": MFA_SETTINGS,
    "steps": [
        {"request": _signup("ana@example.com"), "save": {"a0": "access_token"}},
        {"request": _post("/auth/mfa/enroll")},
        {"request": _bearer("/auth/mfa/confirm", "a0", {"code": "123456"})},
        {"request": _post("/auth/mfa/confirm")},
        {"request": _bearer("/auth/mfa/confirm", "a0")},
        {"request": _bearer("/auth/mfa/enroll", "a0"), "save": {"secret": "secret"}},
        {"request": _bearer("/auth/mfa/enroll", "a0"), "save": {"secret": "secret"}},
        {"request": _bearer("/auth/mfa/confirm", "a0", {"code": "12"})},
        {"request": _bearer("/auth/mfa/confirm", "a0", {"code": "{totp:secret:-90}"})},
        {"request": _bearer("/auth/mfa/confirm", "a0", {"code": "{totp:secret}"}), "save": {"a1": "access_token"}},
        {"request": _bearer("/auth/mfa/confirm", "a0", {"code": "{totp:secret}"})},
        {"request": _bearer("/auth/mfa/enroll", "a0")},
        {"request": {"method": "GET", "path": "/auth/me", "bearer": "{a1}"}},
        {"request": _login("ana@example.com"), "save": {"mfa": "mfa_token"}},
        {"request": _verify("{mfa}", "{totp:secret}")},
        {"request": _verify("{mfa}", "{totp:secret:-30}")},
        {"request": _verify("{mfa}", "{totp:secret}"), "advance": 30, "save": {"r2": "refresh_token"}},
        {"request": _verify("garbage", "123456")},
        {"request": _verify("{a1}", "123456")},
        {"request": _verify("{mfa}", "12345")},
        {"request": _login("ana@example.com"), "save": {"mfa2": "mfa_token"}},
        {"request": _verify("{mfa2}", "token-5")},
        {"request": _verify("{mfa2}", "token-5")},
        {"request": _post("/auth/refresh", {"refresh_token": "{r2}"})},
        {"call": "issue_mfa_token", "email": "ana@example.com", "args": {"amr": ["ext"]}, "save": "mfa_ext"},
        {"request": _verify("{mfa_ext}", "{totp:secret}"), "advance": 30},
        {
            "call": "issue_mfa_token",
            "email": "ana@example.com",
            "args": {"amr": ["otp", "email"]},
            "save": "mfa_email",
        },
        {"request": _verify("{mfa_email}", "token-6")},
        {"call": "issue_mfa_token", "email": "ana@example.com", "args": {"amr": []}, "save": "mfa_bare"},
        {"request": _verify("{mfa_bare}", "{totp:secret}"), "advance": 30},
        _service("reauthenticate", "ana@example.com", current_password="wrong-password"),
        _service("reauthenticate", "ana@example.com", current_password=PASSWORD),
        _service("reauthenticate", "ana@example.com", current_password=PASSWORD, code="token-7"),
        _service("reauthenticate", "ana@example.com", current_password=PASSWORD, code="token-7", recovery=True),
        {**_service("reauthenticate", "ana@example.com", current_password=PASSWORD, code="{totp:secret}"), "advance": 30},
        _service("reauthenticate", "ana@example.com", current_password=PASSWORD, code="{totp:secret}", throttle=True),
        _service("change_password_with_mfa", "ana@example.com", code="{totp:secret}", new_password="short"),
        {
            **_service("change_password_with_mfa", "ana@example.com", code="{totp:secret}", new_password=NEW_PASSWORD),
            "advance": 30,
        },
        {"request": _login("ana@example.com")},
        {"request": _login("ana@example.com", NEW_PASSWORD), "save": {"mfa3": "mfa_token"}},
        {"request": _post("/auth/mfa/disable", {"password": PASSWORD, "code": "123456"}, bearer="{a1}")},
        {"request": _post("/auth/mfa/disable", {"password": NEW_PASSWORD, "code": WRONG_CODE}, bearer="{a1}")},
        {"request": _post("/auth/mfa/disable", {"password": NEW_PASSWORD, "code": "1"}, bearer="{a1}")},
        {
            "request": _post("/auth/mfa/disable", {"password": NEW_PASSWORD, "code": "{totp:secret}"}, bearer="{a1}"),
            "advance": 30,
        },
        {"request": _post("/auth/mfa/disable", {"password": NEW_PASSWORD, "code": "123456"}, bearer="{a1}")},
        {"request": _login("ana@example.com", NEW_PASSWORD)},
        {"request": _verify("{mfa3}", "123456")},
        _service("mfa_reset", "ana@example.com"),
        _service("change_password_with_mfa", "ana@example.com", code="123456", new_password=NEW_PASSWORD),
        {"request": _signup("bob@example.com"), "save": {"b0": "access_token"}},
        {"request": _bearer("/auth/mfa/enroll", "b0"), "save": {"bob_secret": "secret"}},
        {"request": _bearer("/auth/mfa/confirm", "b0", {"code": "{totp:bob_secret}"})},
        {"request": _login("bob@example.com"), "save": {"mfa_b": "mfa_token"}},
        {"request": _verify("{mfa_b}", WRONG_CODE)},
        {"request": _verify("{mfa_b}", WRONG_CODE)},
        {"request": _verify("{mfa_b}", WRONG_CODE)},
        {"request": _verify("{mfa_b}", "{totp:bob_secret}"), "advance": 30},
        _service("reauthenticate", "bob@example.com", current_password=PASSWORD, code=WRONG_CODE, throttle=True),
        _service("mfa_reset", "bob@example.com"),
        {"request": _login("bob@example.com")},
    ],
}

COOKIE: dict[str, Any] = {
    "name": "mfa_cookie_stateless",
    "refresh_tokens": False,
    "settings": {**MFA_SETTINGS, "AUTH_TOKEN_DELIVERY": "cookie", "AUTH_COOKIE_SECURE": False},
    "steps": [
        {"request": _signup("dora@example.com")},
        {"request": _login("dora@example.com"), "save_cookie": {"d0": "access_token"}},
        {"request": _post("/auth/mfa/enroll", cookie="access_token={d0}"), "save": {"secret": "secret"}},
        {"request": _post("/auth/mfa/confirm", {"code": "{totp:secret}"}, cookie="access_token={d0}")},
        {"request": _login("dora@example.com"), "save": {"mfa": "mfa_token"}},
        {"request": _verify("{mfa}", "{totp:secret}"), "advance": 30},
        {"request": _signup("erin@example.com")},
        {"request": _login("erin@example.com"), "save_cookie": {"e0": "access_token"}},
        {"request": _bearer("/auth/mfa/enroll", "e0"), "save": {"erin_secret": "secret"}},
        {"request": _bearer("/auth/mfa/confirm", "e0", {"code": "{totp:erin_secret}"})},
    ],
}

DISABLE_UNTHROTTLED: dict[str, Any] = {
    "name": "mfa_disable_unthrottled",
    "refresh_tokens": False,
    "deviation": "mfa_disable_throttle",
    "settings": MFA_SETTINGS,
    "steps": [
        {"request": _signup("carol@example.com"), "save": {"c0": "access_token"}},
        {"request": _bearer("/auth/mfa/enroll", "c0"), "save": {"secret": "secret"}},
        {"request": _bearer("/auth/mfa/confirm", "c0", {"code": "{totp:secret}"})},
        *[
            {"request": _post("/auth/mfa/disable", {"password": PASSWORD, "code": WRONG_CODE}, bearer="{c0}")}
            for _ in range(5)
        ],
        {"request": _post("/auth/mfa/disable", {"password": PASSWORD, "code": "{totp:secret}"}, bearer="{c0}"), "advance": 30},
    ],
}


def _password_change(token: str, current: str, new: str, code: str | None = None) -> dict[str, Any]:
    """A ``/auth/password-change`` step, with the second factor when given."""
    payload: dict[str, Any] = {"current_password": current, "new_password": new}
    if code is not None:
        payload["code"] = code
    return _bearer("/auth/password-change", token, payload)


PASSWORD_CHANGE: dict[str, Any] = {
    "name": "mfa_password_change",
    "refresh_tokens": True,
    "settings": MFA_SETTINGS,
    "steps": [
        {"request": _signup("frank@example.com"), "save": {"f0": "access_token"}},
        {"request": _bearer("/auth/mfa/enroll", "f0"), "save": {"secret": "secret"}},
        {"request": _bearer("/auth/mfa/confirm", "f0", {"code": "{totp:secret}"}), "save": {"f1": "access_token"}},
        {"request": _password_change("f1", PASSWORD, NEW_PASSWORD, WRONG_CODE)},
        {"request": _password_change("f1", "wrong-password", NEW_PASSWORD, "{totp:secret}"), "advance": 30},
        {"request": _password_change("f1", PASSWORD, "short", "{totp:secret}")},
        {"request": _password_change("f1", PASSWORD, NEW_PASSWORD, "{totp:secret}"), "save": {"f2": "access_token"}},
        {"request": _password_change("f2", NEW_PASSWORD, PASSWORD), "save": {"mfa": "mfa_token"}},
        {"request": _password_change("f2", PASSWORD, NEW_PASSWORD, "token-3")},
        {"request": _password_change("f2", NEW_PASSWORD, PASSWORD, "token-3")},
        {"request": _password_change("f2", NEW_PASSWORD, PASSWORD, WRONG_CODE)},
        {"request": _password_change("f2", NEW_PASSWORD, PASSWORD, WRONG_CODE)},
        {"request": _password_change("f2", NEW_PASSWORD, PASSWORD, "{totp:secret}"), "advance": 30},
        {"request": _verify("{mfa}", "{totp:secret}")},
        {"request": _login("frank@example.com", NEW_PASSWORD)},
    ],
}
"""Frank's ``/auth/password-change`` over an active factor: the code is checked
by the same ``mfa:<id>`` budget as ``/auth/mfa/verify``."""


async def _record_all() -> list[dict[str, Any]]:
    """Run every scenario."""
    return [await _run_scenario(scenario) for scenario in (BEARER, COOKIE, DISABLE_UNTHROTTLED, PASSWORD_CHANGE)]


def record_auth_mfa() -> dict[str, Any]:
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
