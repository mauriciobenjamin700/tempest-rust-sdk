"""Record the Python SDK's social login for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/auth_oauth.json``.

Each scenario builds a real FastAPI app with ``make_auth_router`` over a
``UserAuthService`` with ``oauth_account_model`` on SQLite in memory, with
``AUTH_OAUTH_ENABLED`` and Google, GitHub and two OIDC providers registered.
The providers are one in-process HTTP server (``FakeHttp`` of
``python_http_fixtures.py``, which the Rust test reimplements): each step
lists the replies its provider calls get, and records the requests the
server received during the step. The Google and GitHub clients are the
SDK's own, unmodified; their ``HTTPClient`` rewrites the public origins
(``https://oauth2.googleapis.com`` …) onto the fake server, which is what
the Rust clients' ``with_endpoints`` points at.

A step is an HTTP request (status, ``Location``, ``Set-Cookie`` and body
recorded), a ``login_with_oauth`` service call (the result or the error),
or a direct write to the database (``verify_email``, ``deactivate``,
``enroll_mfa``). The ``state`` of a login redirect is random on both sides:
the step that draws it saves it under a name, writes ``{name}`` in its place
in what it records, and later requests use ``{name}``. Requests are recorded
as written, before substitution. Each scenario ends with the rows of the
user, linked-identity and refresh-token tables.
"""

from __future__ import annotations

import asyncio
import json
import os
import urllib.parse
from collections.abc import AsyncIterator
from typing import Any
from unittest import mock

import httpx
from fastapi import FastAPI
from sqlalchemy import event, select, update
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.auth.service as service_module
import tempest_fastapi_sdk.utils.jwt as jwt_module
from tempest_fastapi_sdk import (
    BaseModel,
    BaseUserModel,
    GitHubOAuthClient,
    GoogleOAuthClient,
    HTTPClient,
    MFAMixin,
    OAuthUser,
    OIDCProvider,
    PasswordUtils,
    UserAuthService,
    make_auth_router,
    make_user_oauth_account_model,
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
    FixedDatetime,
    _canonical,
    _canonical_cookie,
    _dig,
    _post,
    _set_cookie_value,
    _substitute,
)
from python_http_fixtures import FakeHttp

REDIRECT_BASE: str = "http://testserver/auth/oauth"
"""Where the providers send the browser back: ``<base>/<key>/callback``."""

ORIGINS: tuple[tuple[str, str], ...] = (
    ("https://oauth2.googleapis.com", "/google-oauth2"),
    ("https://openidconnect.googleapis.com", "/google-oidc"),
    ("https://github.com", "/github-web"),
    ("https://api.github.com", "/github-api"),
)
"""The public origins the SDK's Google and GitHub clients call, and the
prefix each one gets on the fake server."""

USER_COLUMNS: tuple[str, ...] = (
    "id",
    "email",
    "name",
    "is_active",
    "hashed_password",
    "email_verified_at",
    "last_login_at",
    "totp_enabled_at",
    "created_at",
    "updated_at",
)
ACCOUNT_COLUMNS: tuple[str, ...] = (
    "id",
    "user_id",
    "provider",
    "subject",
    "email",
    "email_verified",
    "name",
    "picture",
    "last_login_at",
    "is_active",
    "created_at",
    "updated_at",
)


class OAuthContractUser(MFAMixin, BaseUserModel):
    """The user table: ``BaseUserModel``, ``MFAMixin`` and a ``name``."""

    __tablename__ = "oauth_users"

    name: Mapped[str | None] = mapped_column(nullable=True, default=None)


OAuthUserToken = make_user_token_model(
    user_table="oauth_users", tablename="oauth_user_tokens", class_name="OAuthUserToken"
)
OAuthRefreshToken = make_user_refresh_token_model(
    user_table="oauth_users", tablename="oauth_refresh_tokens", class_name="OAuthRefreshToken"
)
OAuthRecoveryCode = make_user_recovery_code_model(
    user_table="oauth_users", tablename="oauth_recovery_codes", class_name="OAuthRecoveryCode"
)
OAuthAccount = make_user_oauth_account_model(
    user_table="oauth_users", tablename="oauth_user_accounts", class_name="OAuthAccount"
)


class RewritingHTTPClient(HTTPClient):
    """``HTTPClient`` that sends the providers' public origins to the fake server."""

    def __init__(self, base: str) -> None:
        """Build the client the OAuth clients build for themselves.

        Args:
            base (str): The fake server's ``http://127.0.0.1:<port>``.
        """
        super().__init__(timeout=10.0, failure_threshold=0)
        self.base: str = base

    async def request(self, method: str, url: str, **kwargs: Any) -> httpx.Response:
        """Rewrite a known origin, then send.

        Args:
            method (str): The method.
            url (str): The URL the SDK built.
            **kwargs (Any): Forwarded.

        Returns:
            httpx.Response: The fake server's answer.
        """
        for origin, prefix in ORIGINS:
            if url.startswith(origin + "/"):
                url = self.base + prefix + url[len(origin) :]
                break
        return await super().request(method, url, **kwargs)


def _clients(base: str, keys: list[str]) -> dict[str, Any]:
    """Build the registered providers.

    Args:
        base (str): The fake server's origin.
        keys (list[str]): The providers of the scenario.

    Returns:
        dict[str, Any]: ``oauth_clients`` for ``make_auth_router``.
    """
    rewriting = RewritingHTTPClient(base)
    plain = HTTPClient(timeout=10.0, failure_threshold=0)
    every: dict[str, Any] = {
        "google": GoogleOAuthClient(
            client_id="google-web",
            client_secret="google-secret",
            redirect_uri=f"{REDIRECT_BASE}/google/callback",
            extra_audiences=["google-android"],
            http_client=rewriting,
        ),
        "github": GitHubOAuthClient(
            client_id="gh-app",
            client_secret="gh-secret",
            redirect_uri=f"{REDIRECT_BASE}/github/callback",
            http_client=rewriting,
        ),
        "corp": OIDCProvider(
            client_id="corp-client",
            client_secret="corp-secret",
            redirect_uri=f"{REDIRECT_BASE}/corp/callback",
            authorize_url="https://sso.corp.test/authorize",
            token_url=f"{base}/oidc/token",
            userinfo_url=f"{base}/oidc/userinfo",
            introspection_url=f"{base}/oidc/introspect",
            provider_name="oidc:corp",
            http_client=plain,
        ),
        "plain": OIDCProvider(
            client_id="plain-client",
            client_secret="plain-secret",
            redirect_uri=f"{REDIRECT_BASE}/plain/callback",
            authorize_url="https://plain.test/authorize",
            token_url=f"{base}/oidc/token",
            userinfo_url=f"{base}/oidc/userinfo",
            provider_name="oidc:plain",
            scopes=["openid"],
            http_client=plain,
        ),
    }
    return {key: every[key] for key in keys}


def _canonical_body(text: str) -> str:
    """Mark every ``created_at`` / ``updated_at`` of a body."""
    for field in ("created_at", "updated_at"):
        marker = f'"{field}":"'
        start = text.find(marker)
        while start >= 0:
            value_start = start + len(marker)
            end = text.index('"', value_start)
            text = text[:value_start] + "<ts>" + text[end:]
            start = text.find(marker, value_start)
    return text


async def _rows(engine: Any) -> dict[str, list[dict[str, Any]]]:
    """Return the rows of the three tables, in id order."""
    factory = async_sessionmaker(engine, expire_on_commit=False)
    tables: dict[str, list[dict[str, Any]]] = {}
    async with factory() as session:
        for name, model, columns in (
            ("users", OAuthContractUser, USER_COLUMNS),
            ("user_oauth_accounts", OAuthAccount, ACCOUNT_COLUMNS),
            ("user_refresh_tokens", OAuthRefreshToken, REFRESH_COLUMNS),
        ):
            result = await session.execute(select(model).order_by(model.id))
            tables[name] = [
                {column: _canonical(column, getattr(row, column)) for column in columns}
                for row in result.scalars().all()
            ]
    return tables


def _error(exc: AppException) -> dict[str, Any]:
    """Return what a service refusal carries."""
    return {"status": exc.status_code, "code": exc.code, "message": exc.message, "details": exc.details}


async def _call(service: UserAuthService, factory: Any, args: dict[str, Any]) -> tuple[Any, Any]:
    """Run ``login_with_oauth`` on a fresh session, committing on success."""
    profile = OAuthUser(**args["profile"])
    async with factory() as session:
        try:
            user, access, refresh = await service.login_with_oauth(
                session,
                profile,
                locale=args["locale"],
                link_by_verified_email=args.get("link_by_verified_email"),
                allow_account_creation=args.get("allow_account_creation"),
            )
        except AppException as exc:
            return None, _error(exc)
        await session.commit()
        return {"user_id": str(user.id), "access_token": access, "refresh_token": refresh}, None


async def _write(factory: Any, step: dict[str, Any]) -> None:
    """Apply a direct database write to the user ``step["email"]``."""
    values: dict[str, Any] = {
        "verify_email": {"email_verified_at": FIXED_NOW},
        "deactivate": {"is_active": False},
        "enroll_mfa": {"totp_secret": "JBSWY3DPEHPK3PXP", "totp_enabled_at": FIXED_NOW},
    }[step["db"]]
    async with factory() as session:
        await session.execute(
            update(OAuthContractUser).where(OAuthContractUser.email == step["email"]).values(**values)
        )
        await session.commit()


def _received(server: FakeHttp, before: dict[str, int]) -> dict[str, list[dict[str, Any]]]:
    """Return the requests the provider server got since ``before``."""
    return {
        path: requests[before.get(path, 0) :]
        for path, requests in sorted(server.requests.items())
        if len(requests) > before.get(path, 0)
    }


def _mark(value: str | None, saved: dict[str, str], names: list[str]) -> str | None:
    """Write ``{name}`` where a saved random ``state`` appears."""
    if value is None:
        return None
    for name in names:
        value = value.replace(saved[name], "{" + name + "}")
    return value


async def _run_scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Build the scenario's app, replay its steps and record everything."""
    counter = Counter()
    server = FakeHttp({})
    port = await server.start()
    base = f"http://127.0.0.1:{port}"
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all)
    factory = async_sessionmaker(engine, expire_on_commit=False)

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session

    service = UserAuthService(
        user_model=OAuthContractUser,
        token_model=OAuthUserToken,
        auth_settings=AuthSettings(**scenario["settings"]),
        jwt_settings=JWTSettings(**JWT_ENV),
        passwords=PasswordUtils(rounds=4),
        refresh_token_model=OAuthRefreshToken if scenario["refresh_tokens"] else None,
        oauth_account_model=OAuthAccount,
    )
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_auth_router(
            service,
            session_factory=session_factory,
            login_throttle=False,
            recovery_code_model=OAuthRecoveryCode,
            oauth_clients=_clients(base, scenario["providers"]),
        )
    )

    @event.listens_for(BaseModel, "before_insert", propagate=True)
    def _pin_insert(_mapper: Any, _connection: Any, target: Any) -> None:
        target.id = counter.uuid()

    recorded: list[dict[str, Any]] = []
    saved: dict[str, str] = {}
    states: list[str] = []
    patches = [
        mock.patch.object(service_module, "utcnow", lambda: FIXED_NOW),
        mock.patch.object(service_module, "generate_opaque_token", counter.token),
        mock.patch.object(service_module, "uuid4", counter.uuid),
        mock.patch.object(jwt_module, "datetime", FixedDatetime),
        mock.patch.dict(os.environ, {"ENV": "test"}, clear=False),
    ]
    for patch in patches:
        patch.start()
    try:
        transport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in scenario["steps"]:
                if "db" in step:
                    await _write(factory, step)
                    recorded.append(dict(step))
                    continue
                if "call" in step:
                    value, error = await _call(service, factory, step["args"])
                    for name, path in step.get("save", {}).items():
                        saved[name] = _dig(value, path)
                    recorded.append({"call": step["call"], "args": step["args"], "result": value, "error": error})
                    continue
                for path, replies in step.get("provider", {}).items():
                    server.script.setdefault(path, []).extend(replies)
                before = {path: len(requests) for path, requests in server.requests.items()}
                request = _substitute(step["request"], saved)
                headers: dict[str, str] = dict(request.get("headers", {}))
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
                location = response.headers.get("location")
                if "save_state" in step:
                    query = urllib.parse.urlsplit(location or "").query
                    saved[step["save_state"]] = urllib.parse.parse_qs(query)["state"][0]
                    states.append(step["save_state"])
                for name, path in step.get("save", {}).items():
                    saved[name] = _dig(response.json(), path)
                for name, cookie in step.get("save_cookie", {}).items():
                    saved[name] = _set_cookie_value(response.headers.get_list("set-cookie"), cookie)
                leftover = {path: replies for path, replies in server.script.items() if replies}
                assert not leftover, (step, leftover)
                recorded.append(
                    {
                        **{key: step[key] for key in ("save_state", "save", "save_cookie") if key in step},
                        "request": step["request"],
                        "provider": step.get("provider", {}),
                        "status": response.status_code,
                        "location": _mark(location, saved, states),
                        "set_cookie": [
                            _mark(_canonical_cookie(value), saved, states)
                            for value in response.headers.get_list("set-cookie")
                        ],
                        "body": _canonical_body(response.text),
                        "received": _received(server, before),
                    }
                )
        rows = await _rows(engine)
    finally:
        for patch in reversed(patches):
            patch.stop()
        event.remove(BaseModel, "before_insert", _pin_insert)
        await server.stop()
        await engine.dispose()
    return {
        "name": scenario["name"],
        "settings": scenario["settings"],
        "refresh_tokens": scenario["refresh_tokens"],
        "providers": scenario["providers"],
        "steps": recorded,
        "rows": rows,
    }


def _json(status: int, body: Any) -> dict[str, Any]:
    """A provider reply with a JSON body."""
    return {"status": status, "headers": [["content-type", "application/json"]], "body": json.dumps(body)}


def _text(status: int, body: str) -> dict[str, Any]:
    """A provider reply with a plain-text body."""
    return {"status": status, "headers": [["content-type", "text/plain"]], "body": body}


def _get(path: str, **extra: Any) -> dict[str, Any]:
    """A GET step."""
    return {"method": "GET", "path": path, **extra}


def _callback(key: str, query: str, state: str | None, **extra: Any) -> dict[str, Any]:
    """A callback request carrying the state cookie of ``state``."""
    cookie_name: str = extra.pop("cookie_name", "oauth_state")
    request = _get(f"/auth/oauth/{key}/callback?{query}", **extra)
    if state is not None:
        request["cookie"] = f"{cookie_name}={key}:{{{state}}}"
    return request


GOOGLE_TOKEN: str = "/google-oauth2/token"
GOOGLE_USERINFO: str = "/google-oidc/v1/userinfo"
GOOGLE_TOKENINFO: str = "/google-oauth2/tokeninfo"
GITHUB_TOKEN: str = "/github-web/login/oauth/access_token"
GITHUB_USER: str = "/github-api/user"
GITHUB_EMAILS: str = "/github-api/user/emails"
GITHUB_CHECK: str = "/github-api/applications/gh-app/token"


def _google(code: str, profile: Any, token: dict[str, Any] | None = None) -> dict[str, list[dict[str, Any]]]:
    """The two Google replies of a callback."""
    reply = profile if isinstance(profile, dict) and "status" in profile else _json(200, profile)
    return {
        GOOGLE_TOKEN: [_json(200, token or {"access_token": f"g-at-{code}", "token_type": "Bearer"})],
        GOOGLE_USERINFO: [reply],
    }


ANA: dict[str, Any] = {
    "sub": "g-1",
    "email": "Ana@Example.com",
    "email_verified": True,
    "name": "Ana Souza",
    "picture": "https://img.test/ana.png",
}

BEARER: dict[str, Any] = {
    "name": "oauth_bearer_db_refresh",
    "refresh_tokens": True,
    "providers": ["google", "github", "corp", "plain"],
    "settings": {
        "AUTH_AUTO_ACTIVATE": True,
        "AUTH_OAUTH_ENABLED": True,
        "AUTH_OAUTH_LINK_BY_VERIFIED_EMAIL": True,
    },
    "steps": [
        {"request": _get("/auth/oauth/google/login"), "save_state": "gs"},
        {"request": _get("/auth/oauth/nope/login")},
        {"request": _callback("google", "error=access_denied&state={gs}", "gs")},
        {"request": _get("/auth/oauth/google/callback?code=c1&state={gs}")},
        {"request": _callback("google", "code=c1&state=forged", "gs")},
        {"request": _callback("google", "state={gs}&code=", "gs")},
        {
            "request": _callback("google", "code=bad&state={gs}", "gs"),
            "provider": {GOOGLE_TOKEN: [_json(400, {"error": "invalid_grant"})]},
        },
        {
            "request": _callback("google", "code=c1&state={gs}", "gs"),
            "provider": _google(
                "c1",
                ANA,
                {
                    "access_token": "g-at-c1",
                    "token_type": "Bearer",
                    "expires_in": 3599,
                    "scope": "openid email profile",
                    "id_token": "header.payload.signature",
                },
            ),
            "save": {"ana": "access_token"},
        },
        {
            "request": _callback("google", "code=c2&state={gs}", "gs"),
            "provider": _google(
                "c2",
                {"sub": "g-1", "email": "ana@example.com", "email_verified": "true", "name": "Ana S.", "picture": None},
                {"access_token": "g-at-c2"},
            ),
        },
        {
            "request": _callback("google", "code=c3&state={gs}&lang=en-US", "gs"),
            "provider": _google("c3", {"sub": "g-2", "email": "nobody@example.com", "email_verified": "false"}),
        },
        {
            "request": _callback("google", "code=c4&state={gs}", "gs", headers={"accept-language": "pt-BR"}),
            "provider": _google("c4", {"sub": "g-3"}),
        },
        {
            "request": _callback("google", "code=c5&state={gs}", "gs"),
            "provider": _google("c5", _text(401, "bad token")),
        },
        {"request": _post("/auth/signup", {"email": "bob@example.com", "password": PASSWORD})},
        {
            "request": _callback("google", "code=c6&state={gs}", "gs"),
            "provider": _google("c6", {"sub": "g-4", "email": "bob@example.com", "email_verified": True}),
        },
        {"db": "verify_email", "email": "bob@example.com"},
        {
            "request": _callback("google", "code=c7&state={gs}", "gs"),
            "provider": _google("c7", {"sub": "g-4", "email": "bob@example.com"}),
        },
        {
            "request": _callback("google", "code=c8&state={gs}", "gs"),
            "provider": _google("c8", {"sub": "g-4", "email": "BOB@example.com ", "email_verified": True, "name": "Bob"}),
        },
        {
            "request": _callback("google", "code=c9&state={gs}", "gs"),
            "provider": _google("c9", {"sub": "g-5", "email": "bob@example.com", "email_verified": True}),
        },
        {"request": _get("/auth/oauth/accounts", bearer="{ana}")},
        {"request": _get("/auth/oauth/accounts")},
        {"request": _post("/auth/oauth/accounts/unlink", {"provider": "github"}, bearer="{ana}")},
        {"request": _post("/auth/oauth/accounts/unlink", {}, bearer="{ana}")},
        {"request": _post("/auth/oauth/accounts/unlink", {"provider": ""}, bearer="{ana}")},
        {"request": _post("/auth/oauth/accounts/unlink", {"provider": "google"})},
        {"request": _post("/auth/oauth/accounts/unlink", {"provider": "google"}, bearer="{ana}")},
        {"request": _get("/auth/oauth/accounts", bearer="{ana}")},
        {
            "request": _post("/auth/oauth/google/token", {"access_token": "m-1"}),
            "provider": {GOOGLE_TOKENINFO: [_json(200, {"aud": "someone-else", "azp": "someone-else"})]},
        },
        {
            "request": _post("/auth/oauth/google/token", {"access_token": "m-2"}),
            "provider": {
                GOOGLE_TOKENINFO: [_json(200, {"aud": "google-android", "email": "ana@example.com"})],
                GOOGLE_USERINFO: [_json(200, ANA)],
            },
        },
        {
            "request": _post("/auth/oauth/google/token", {"access_token": "m-3", "token_type": "MAC"}),
            "provider": {GOOGLE_TOKENINFO: [_json(400, {"error": "invalid_token"})]},
        },
        {
            "request": _post("/auth/oauth/google/token", {"access_token": "m-4"}),
            "provider": {GOOGLE_TOKENINFO: [_json(200, {"active": False, "aud": "google-web"})]},
        },
        {
            "request": _post("/auth/oauth/google/token", {"access_token": "m-5"}),
            "provider": {GOOGLE_TOKENINFO: [_text(200, "not json")]},
        },
        {"request": _post("/auth/oauth/google/token", {"access_token": ""})},
        {"request": _post("/auth/oauth/nope/token", {"access_token": "x"})},
        {"request": _get("/auth/oauth/github/login"), "save_state": "hs"},
        {
            "request": _callback("github", "code=h1&state={hs}", "hs"),
            "provider": {
                GITHUB_TOKEN: [_json(200, {"access_token": "gh-at-1", "token_type": "bearer", "scope": "read:user"})],
                GITHUB_USER: [
                    _json(200, {"id": 4242, "login": "carol", "name": None, "email": None, "avatar_url": "https://av.test/c"})
                ],
                GITHUB_EMAILS: [
                    _json(
                        200,
                        [
                            {"email": "c2@example.com", "primary": False, "verified": False},
                            {"email": "carol@example.com", "primary": True, "verified": True},
                        ],
                    )
                ],
            },
        },
        {
            "request": _callback("github", "code=h2&state={hs}", "hs"),
            "provider": {
                GITHUB_TOKEN: [_json(200, {"access_token": "gh-at-2"})],
                GITHUB_USER: [_json(200, {"id": 5151, "login": "dave", "email": "Dave@Example.com"})],
                GITHUB_EMAILS: [_json(403, {"message": "Resource not accessible"})],
            },
        },
        {
            "request": _post("/auth/oauth/github/token", {"access_token": "gh-m-1"}),
            "provider": {GITHUB_CHECK: [_json(404, {"message": "Not Found"})]},
        },
        {
            "request": _post("/auth/oauth/github/token", {"access_token": "gh-m-2"}),
            "provider": {
                GITHUB_CHECK: [_json(200, {"id": 1})],
                GITHUB_USER: [_json(200, {"id": 4242, "login": "carol", "name": "Carol"})],
                GITHUB_EMAILS: [_json(200, [])],
            },
        },
        {
            "request": _post("/auth/oauth/github/token", {"access_token": "gh-m-3"}),
            "provider": {GITHUB_CHECK: [_json(422, {"message": "Validation Failed"})]},
        },
        {"request": _get("/auth/oauth/corp/login"), "save_state": "cs"},
        {
            "request": _callback("corp", "code=o1&state={cs}", "cs"),
            "provider": {
                "/oidc/token": [_json(200, {"access_token": "o-at-1", "token_type": "Bearer"})],
                "/oidc/userinfo": [
                    _json(
                        200,
                        {"sub": "", "id": "emp-7", "email": "erin@corp.test", "email_verified": "yes", "preferred_username": "erin"},
                    )
                ],
            },
        },
        {
            "request": _post("/auth/oauth/corp/token", {"access_token": "o-m-1"}),
            "provider": {
                "/oidc/introspect": [_json(200, {"active": True, "aud": "account", "azp": "corp-client"})],
                "/oidc/userinfo": [_json(200, {"sub": "emp-7", "email": "erin@corp.test", "name": "Erin"})],
            },
        },
        {
            "request": _post("/auth/oauth/corp/token", {"access_token": "o-m-2"}),
            "provider": {"/oidc/introspect": [_json(200, {"active": False})]},
        },
        {
            "request": _post("/auth/oauth/corp/token", {"access_token": "o-m-3"}),
            "provider": {"/oidc/introspect": [_json(401, {"error": "invalid_client"})]},
        },
        {
            "request": _post("/auth/oauth/corp/token", {"access_token": "o-m-4"}),
            "provider": {"/oidc/introspect": [_text(503, "down"), _text(503, "down"), _text(503, "down")]},
        },
        {
            "request": _post("/auth/oauth/corp/token", {"access_token": "o-m-5"}),
            "provider": {"/oidc/introspect": [_json(200, [1])]},
        },
        {
            "request": _post("/auth/oauth/corp/token", {"access_token": "o-m-6"}),
            "provider": {"/oidc/introspect": [_text(200, "oops")]},
        },
        {
            "request": _post("/auth/oauth/corp/token", {"access_token": "o-m-7"}),
            "provider": {"/oidc/introspect": [_json(200, {"active": True, "aud": ["account", "other"]})]},
        },
        {"request": _get("/auth/oauth/plain/login"), "save_state": "ps"},
        {"request": _post("/auth/oauth/plain/token", {"access_token": "p-m-1"})},
        {
            "call": "login_with_oauth",
            "args": {
                "profile": {"provider": "oidc:corp", "subject": "svc-1", "email": "frank@example.com", "email_verified": True},
                "locale": "en-US",
                "allow_account_creation": False,
            },
        },
        {
            "call": "login_with_oauth",
            "args": {
                "profile": {"provider": "oidc:corp", "subject": "svc-1", "email": "frank@example.com", "email_verified": True},
                "locale": "en-US",
            },
        },
        {
            "call": "login_with_oauth",
            "args": {
                "profile": {"provider": "oidc:other", "subject": "svc-2", "email": "frank@example.com", "email_verified": True},
                "locale": "en-US",
                "link_by_verified_email": False,
            },
        },
        {
            "call": "login_with_oauth",
            "args": {
                "profile": {"provider": "oidc:other", "subject": "svc-3", "email": "  ", "email_verified": True},
                "locale": "pt-BR",
            },
        },
        {"db": "deactivate", "email": "ana@example.com"},
        {
            "request": _callback("google", "code=c10&state={gs}", "gs"),
            "provider": _google("c10", ANA),
        },
        {"db": "deactivate", "email": "frank@example.com"},
        {
            "call": "login_with_oauth",
            "args": {
                "profile": {"provider": "oidc:third", "subject": "svc-4", "email": "frank@example.com", "email_verified": True},
                "locale": "en-US",
            },
        },
    ],
}
"""Bearer delivery with refresh tokens in the database: the three bundled
clients, every refusal of the routes and of the service, and the second
identity of one provider with the same verified e-mail (``g-5``)."""

COOKIE: dict[str, Any] = {
    "name": "oauth_cookie_mfa",
    "refresh_tokens": False,
    "providers": ["google"],
    "settings": {
        "AUTH_OAUTH_ENABLED": True,
        "AUTH_SIGNUP_ENABLED": False,
        "AUTH_MFA_ENABLED": True,
        "AUTH_TOKEN_DELIVERY": "cookie",
        "AUTH_COOKIE_SECURE": False,
        "AUTH_COOKIE_DOMAIN": "example.com",
        "AUTH_OAUTH_STATE_COOKIE_NAME": "oauth_st",
        "AUTH_OAUTH_STATE_TTL_SECONDS": 120,
    },
    "steps": [
        {"request": _get("/auth/oauth/google/login"), "save_state": "gs"},
        {
            "request": _callback("google", "code=k1&state={gs}", "gs", cookie_name="oauth_st"),
            "provider": _google("k1", {"sub": "g-9", "email": "gina@example.com", "email_verified": True}),
        },
        {
            "call": "login_with_oauth",
            "args": {
                "profile": {
                    "provider": "google",
                    "subject": "g-9",
                    "email": "gina@example.com",
                    "email_verified": True,
                    "name": "  ",
                },
                "locale": "pt-BR",
                "allow_account_creation": True,
            },
        },
        {
            "request": _callback("google", "code=k2&state={gs}", "gs", cookie_name="oauth_st"),
            "provider": _google("k2", {"sub": "g-9", "email": "gina@example.com", "email_verified": True}),
            "save_cookie": {"gina": "access_token"},
        },
        {"request": _get("/auth/oauth/accounts", cookie="access_token={gina}")},
        {"db": "enroll_mfa", "email": "gina@example.com"},
        {
            "request": _callback("google", "code=k3&state={gs}", "gs", cookie_name="oauth_st"),
            "provider": _google("k3", {"sub": "g-9", "email": "gina@example.com", "email_verified": True}),
        },
        {
            "request": _post("/auth/oauth/google/token", {"access_token": "k-m-1"}),
            "provider": {
                GOOGLE_TOKENINFO: [_json(200, {"azp": "google-web"})],
                GOOGLE_USERINFO: [_json(200, {"sub": "g-9", "email": "gina@example.com", "email_verified": True})],
            },
        },
    ],
}
"""Cookie delivery, account creation closed by ``AUTH_SIGNUP_ENABLED=false``,
and the second factor asked of an enrolled account after the callback."""


async def _record_all() -> list[dict[str, Any]]:
    """Run every scenario."""
    return [await _run_scenario(scenario) for scenario in (BEARER, COOKIE)]


def record_auth_oauth() -> dict[str, Any]:
    """Record every scenario.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "password": PASSWORD,
        "fixed_now": FIXED_NOW.isoformat(),
        "jwt": JWT_ENV,
        "scenarios": asyncio.run(_record_all()),
    }
