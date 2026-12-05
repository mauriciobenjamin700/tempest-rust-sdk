"""Record the Python rate limit and attempt throttle for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/rate_limit.json``. Five sections:

- ``keys``: what every ``key_by_*`` factory answers for a request.
- ``body_keys``: what ``key_by_body_field`` answers for a body.
- ``middleware``: scenarios against an app wrapped by
  ``RateLimitMiddleware``, each a list of requests and clock advances.
- ``dependency``: the same against routes guarded by
  ``make_rate_limit_dependency``.
- ``throttle``: operations on ``AttemptThrottle`` over
  ``InMemoryThrottleBackend``, plus ``login_throttle_key``.

Time is a fake clock, so the windows are deterministic:
``time.monotonic`` is swapped only inside the rate limit module (asyncio
keeps the real one) and the throttle backend takes the clock as argument.
"""

import asyncio
import json
from types import SimpleNamespace
from typing import Any
from unittest import mock

import jwt as pyjwt
from fastapi import Depends, FastAPI, Request
from fastapi.responses import JSONResponse, PlainTextResponse
from fastapi.testclient import TestClient

import tempest_fastapi_sdk.api.middlewares.rate_limit as rate_limit_module
from tempest_fastapi_sdk import (
    AttemptThrottle,
    BaseSchema,
    FailOpenRateLimitStore,
    InMemoryThrottleBackend,
    JWTUtils,
    MemoryRateLimitStore,
    RateLimitMiddleware,
    RateLimitResult,
    TooManyRequestsException,
    key_by_body_field,
    key_by_header,
    key_by_ip,
    key_by_jwt_claim,
    key_by_jwt_subject,
    login_throttle_key,
    make_rate_limit_dependency,
    register_exception_handlers,
)

SECRET: str = "s3cret-key-with-at-least-32-bytes!!"
"""The signing secret of every token."""

FAR: int = 10**10
"""An ``exp`` in 2286."""

START: float = 1000.0
"""The fake clock's first reading."""

RECORDED_HEADERS: tuple[str, ...] = (
    "content-type",
    "ratelimit-limit",
    "ratelimit-remaining",
    "ratelimit-reset",
    "retry-after",
)
"""Response headers compared by the Rust tests."""

KNOWN_API_KEYS: tuple[str, ...] = ("key-a", "key-b")
"""The API keys ``is_known`` accepts in the header key cases."""


def token(claims: dict[str, Any]) -> str:
    """Sign ``claims`` plus a far ``exp`` with :data:`SECRET`.

    Args:
        claims (dict[str, Any]): The claims.

    Returns:
        str: The compact token.
    """
    return pyjwt.encode({**claims, "exp": FAR}, SECRET, algorithm="HS256")


TOKENS: dict[str, str] = {
    "user-1": token({"sub": "1", "tenant_id": "acme"}),
    "user-2": token({"sub": "2", "tenant_id": "acme"}),
    "int-tenant": token({"sub": "3", "tenant_id": 7}),
    "bool-tenant": token({"sub": "4", "tenant_id": True}),
    "float-tenant": token({"sub": "5", "tenant_id": 1.5}),
    "list-tenant": token({"sub": "6", "tenant_id": ["a", 1]}),
    "dict-tenant": token({"sub": "7", "tenant_id": {"x": None}}),
    "null-tenant": token({"sub": "8", "tenant_id": None}),
    "no-sub": token({"tenant_id": "acme"}),
    "bad-signature": pyjwt.encode({"sub": "9", "exp": FAR}, "another-secret-of-32-bytes-or-more!", algorithm="HS256"),
}
"""Named tokens; requests refer to them as ``{"bearer": name}``."""


def key_func(spec: dict[str, Any]) -> Any:
    """Build a ``key_by_*`` key function from its description.

    Args:
        spec (dict[str, Any]): ``kind`` plus the factory's arguments.

    Returns:
        Any: The key function.
    """
    kind: str = spec["kind"]
    jwt: JWTUtils = JWTUtils(SECRET)
    if kind == "ip":
        return key_by_ip(trusted_header=spec.get("trusted_header"))
    if kind == "header":
        return key_by_header(
            spec["header_name"],
            is_known=lambda value: value in KNOWN_API_KEYS,
            scope=spec.get("scope", "key"),
            fallback_to_ip=spec.get("fallback_to_ip", True),
            trusted_ip_header=spec.get("trusted_ip_header"),
        )
    if kind == "jwt_claim":
        return key_by_jwt_claim(
            jwt,
            spec["claim"],
            scope=spec.get("scope"),
            fallback_to_ip=spec.get("fallback_to_ip", True),
            trusted_ip_header=spec.get("trusted_ip_header"),
        )
    if kind == "jwt_subject":
        return key_by_jwt_subject(
            jwt,
            fallback_to_ip=spec.get("fallback_to_ip", True),
            trusted_ip_header=spec.get("trusted_ip_header"),
        )
    if kind == "body_field":
        return key_by_body_field(
            spec["field"],
            scope=spec.get("scope"),
            normalize=spec.get("normalize", True),
            hash_value=spec.get("hash_value", True),
        )
    raise ValueError(kind)


def request_headers(request: dict[str, Any]) -> dict[str, str]:
    """The headers of a described request, with its bearer token.

    Args:
        request (dict[str, Any]): ``headers`` and an optional ``bearer``.

    Returns:
        dict[str, str]: The headers to send.
    """
    headers: dict[str, str] = dict(request.get("headers", {}))
    if "bearer" in request:
        headers["Authorization"] = f"Bearer {TOKENS[request['bearer']]}"
    return headers


KEY_REQUESTS: list[dict[str, Any]] = [
    {"peer": "10.0.0.1", "headers": {}},
    {"peer": "10.0.0.1", "headers": {"X-Real-IP": "203.0.113.9"}},
    {"peer": "10.0.0.1", "headers": {"X-Real-IP": "not-an-ip"}},
    {"peer": "10.0.0.1", "headers": {"X-Real-IP": " 2001:0db8::1 "}},
    {"peer": "10.0.0.1", "headers": {"X-API-Key": "key-a"}},
    {"peer": "10.0.0.1", "headers": {"X-API-Key": "  key-b\t"}},
    {"peer": "10.0.0.1", "headers": {"X-API-Key": "made-up"}},
    {"peer": "10.0.0.1", "headers": {"X-API-Key": ""}},
    {"peer": "10.0.0.1", "headers": {"X-API-Key": "made-up", "X-Real-IP": "198.51.100.7"}},
    {"peer": "10.0.0.2", "bearer": "user-1"},
    {"peer": "10.0.0.2", "bearer": "no-sub"},
    {"peer": "10.0.0.2", "bearer": "bad-signature"},
    {"peer": "10.0.0.2", "bearer": "int-tenant"},
    {"peer": "10.0.0.2", "bearer": "bool-tenant"},
    {"peer": "10.0.0.2", "bearer": "float-tenant"},
    {"peer": "10.0.0.2", "bearer": "list-tenant"},
    {"peer": "10.0.0.2", "bearer": "dict-tenant"},
    {"peer": "10.0.0.2", "bearer": "null-tenant"},
    {"peer": "10.0.0.2", "headers": {"Authorization": "bearer   " + TOKENS["user-2"] + "  "}},
    {"peer": "10.0.0.2", "headers": {"Authorization": "Basic " + TOKENS["user-2"]}},
    {"peer": "10.0.0.2", "headers": {"Authorization": "Bearer"}},
    {"peer": "10.0.0.2", "headers": {"Authorization": "Bearer garbage"}},
]
"""The requests every key function is asked about."""

KEY_SPECS: list[dict[str, Any]] = [
    {"kind": "ip"},
    {"kind": "ip", "trusted_header": "x-real-ip"},
    {"kind": "header", "header_name": "x-api-key", "scope": "apikey"},
    {"kind": "header", "header_name": "X-API-Key", "fallback_to_ip": False},
    {"kind": "header", "header_name": "x-api-key", "trusted_ip_header": "X-Real-IP"},
    {"kind": "jwt_subject"},
    {"kind": "jwt_subject", "fallback_to_ip": False},
    {"kind": "jwt_claim", "claim": "tenant_id"},
    {"kind": "jwt_claim", "claim": "tenant_id", "scope": "tenant", "trusted_ip_header": "x-real-ip"},
    {"kind": "jwt_claim", "claim": "tenant_id", "fallback_to_ip": False},
]
"""Every key function, asked about every request of :data:`KEY_REQUESTS`."""


def scope_request(request: dict[str, Any], body: bytes = b"") -> Request:
    """A Starlette request from a described request.

    Args:
        request (dict[str, Any]): ``peer``, ``headers`` and ``bearer``.
        body (bytes): The body ``receive`` hands out.

    Returns:
        Request: The request.
    """
    headers: list[tuple[bytes, bytes]] = [
        (name.lower().encode("latin-1"), value.encode("latin-1")) for name, value in request_headers(request).items()
    ]

    async def receive() -> dict[str, Any]:
        """Hand out the whole body at once."""
        return {"type": "http.request", "body": body, "more_body": False}

    scope: dict[str, Any] = {
        "type": "http",
        "method": "POST",
        "path": "/",
        "headers": headers,
        "client": (request.get("peer", "10.0.0.1"), 5000),
    }
    return Request(scope, receive)


def record_keys() -> list[dict[str, Any]]:
    """Ask every key function about every request.

    Returns:
        list[dict[str, Any]]: One case per pair, with the key.
    """
    cases: list[dict[str, Any]] = []
    for spec in KEY_SPECS:
        func = key_func(spec)
        for request in KEY_REQUESTS:
            cases.append({"key": spec, "request": request, "expected": func(scope_request(request))})
    return cases


BODIES: list[str] = [
    '{"email": "Ana@Example.com"}',
    '{"email": "  ana@example.COM\\t"}',
    '{"email": "   "}',
    '{"email": ""}',
    '{"email": null}',
    '{"email": true}',
    '{"email": 42}',
    '{"email": -7}',
    '{"email": 1.5}',
    '{"email": 1.0}',
    '{"email": 1e20}',
    '{"email": ["a"]}',
    '{"email": {"a": 1}}',
    '{"other": "x"}',
    '["ana@example.com"]',
    '"ana@example.com"',
    "not json",
    "",
    '{"email": "first", "email": "Second"}',
    '{"email": "ÁNA@EXAMPLE.COM"}',
]
"""Bodies every body-field key function reads."""

BODY_SPECS: list[dict[str, Any]] = [
    {"kind": "body_field", "field": "email"},
    {"kind": "body_field", "field": "email", "scope": "invite", "hash_value": False},
    {"kind": "body_field", "field": "email", "normalize": False, "hash_value": False},
    {"kind": "body_field", "field": "email", "normalize": False},
]
"""Every ``key_by_body_field`` configuration."""


def record_body_keys() -> list[dict[str, Any]]:
    """Ask every body-field key function about every body.

    Returns:
        list[dict[str, Any]]: One case per pair, with the keys.
    """
    cases: list[dict[str, Any]] = []
    for spec in BODY_SPECS:
        func = key_func(spec)
        for body in BODIES:
            keys: list[str] = asyncio.run(func(scope_request({}, body.encode("utf-8"))))
            cases.append({"key": spec, "body": body, "expected": keys})
    return cases


class FakeClock:
    """A clock that only moves when told to."""

    def __init__(self) -> None:
        """Start at :data:`START`."""
        self.now: float = START

    def __call__(self) -> float:
        """The current reading."""
        return self.now


class FailingStore:
    """A rate limit store whose backend is down."""

    async def hit(self, key: str, max_requests: int, window_seconds: float) -> RateLimitResult:
        """Fail every hit."""
        raise ConnectionError("store down")


MIDDLEWARE_SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "sliding window",
        "options": {"max_requests": 3, "window_seconds": 10},
        "steps": [
            {"path": "/items"},
            {"advance": 1.0},
            {"path": "/items"},
            {"advance": 1.0},
            {"path": "/items"},
            {"path": "/items"},
            {"advance": 5.0},
            {"path": "/items"},
            {"advance": 2.5},
            {"path": "/items"},
            {"advance": 0.5},
            {"path": "/items"},
            {"advance": 0.25},
            {"path": "/items"},
            {"path": "/items"},
            {"advance": 0.75},
            {"path": "/items"},
        ],
    },
    {
        "name": "fractional window",
        "options": {"max_requests": 1, "window_seconds": 0.5},
        "steps": [
            {"path": "/items"},
            {"path": "/items"},
            {"advance": 0.75},
            {"path": "/items"},
        ],
    },
    {
        "name": "keys by transport peer",
        "options": {"max_requests": 1},
        "steps": [
            {"path": "/items", "peer": "10.0.0.1"},
            {"path": "/items", "peer": "10.0.0.2"},
            {"path": "/items", "peer": "10.0.0.1", "headers": {"X-Real-IP": "1.1.1.1"}},
        ],
    },
    {
        "name": "trusted ip header",
        "options": {"max_requests": 1, "trusted_ip_header": "x-real-ip"},
        "steps": [
            {"path": "/items", "headers": {"X-Real-IP": "1.1.1.1"}},
            {"path": "/items", "headers": {"X-Real-IP": "2.2.2.2"}},
            {"path": "/items", "headers": {"X-Real-IP": "1.1.1.1"}},
            {"path": "/items", "headers": {"X-Real-IP": "garbage"}},
            {"path": "/items"},
        ],
    },
    {
        "name": "exempt paths and prefixes",
        "options": {"max_requests": 1, "exempt_paths": ["/health"], "exempt_prefixes": ["/api/sse"]},
        "steps": [
            {"path": "/health"},
            {"path": "/health"},
            {"path": "/api/sse/stream"},
            {"path": "/api/sse-legacy"},
            {"path": "/items"},
            {"path": "/health/deep"},
            {"path": "/health"},
        ],
    },
    {
        "name": "no headers",
        "options": {"max_requests": 1, "retry_after_header": False, "limit_headers": False},
        "steps": [{"path": "/items"}, {"path": "/items"}],
    },
    {
        "name": "no retry-after",
        "options": {"max_requests": 1, "retry_after_header": False},
        "steps": [{"path": "/items"}, {"path": "/items"}],
    },
    {
        "name": "custom envelope",
        "options": {"max_requests": 1, "error_message": "Calma aí", "error_code": "SLOW_DOWN"},
        "steps": [{"path": "/items"}, {"path": "/items"}],
    },
    {
        "name": "api key",
        "options": {"max_requests": 1, "key": {"kind": "header", "header_name": "x-api-key", "scope": "apikey"}},
        "steps": [
            {"path": "/items", "headers": {"X-API-Key": "key-a"}},
            {"path": "/items", "headers": {"X-API-Key": "key-b"}},
            {"path": "/items", "headers": {"X-API-Key": "key-a"}},
            {"path": "/items", "headers": {"X-API-Key": "made-up"}},
            {"path": "/items"},
            {"path": "/items", "headers": {"X-API-Key": " key-b "}},
        ],
    },
    {
        "name": "jwt subject",
        "options": {"max_requests": 1, "key": {"kind": "jwt_subject"}},
        "steps": [
            {"path": "/items", "bearer": "user-1"},
            {"path": "/items", "bearer": "user-2"},
            {"path": "/items", "bearer": "user-1"},
            {"path": "/items", "bearer": "bad-signature"},
            {"path": "/items"},
        ],
    },
    {
        "name": "jwt claim without fallback",
        "options": {"max_requests": 2, "key": {"kind": "jwt_claim", "claim": "tenant_id", "fallback_to_ip": False}},
        "steps": [
            {"path": "/items", "bearer": "user-1"},
            {"path": "/items", "bearer": "user-2"},
            {"path": "/items", "bearer": "user-1"},
            {"path": "/items", "peer": "10.0.0.3"},
            {"path": "/items", "peer": "10.0.0.4"},
            {"path": "/items", "peer": "10.0.0.5"},
        ],
    },
    {
        "name": "store down",
        "options": {"max_requests": 1, "store": "failing"},
        "steps": [{"path": "/items"}],
    },
    {
        "name": "store down, fail open",
        "options": {"max_requests": 5, "store": "fail_open"},
        "steps": [{"path": "/items"}, {"path": "/items"}],
    },
    {
        "name": "unknown route still counts",
        "options": {"max_requests": 1},
        "steps": [{"path": "/missing"}, {"path": "/items"}],
    },
]
"""Every middleware scenario; a step is a request or a clock advance."""


def middleware_app(options: dict[str, Any]) -> FastAPI:
    """An app wrapped by ``RateLimitMiddleware`` configured by ``options``.

    Args:
        options (dict[str, Any]): Middleware arguments; ``key`` is a key
            function description and ``store`` names a store.

    Returns:
        FastAPI: The app.
    """
    app: FastAPI = FastAPI()

    @app.get("/{path:path}")
    async def anything(path: str) -> PlainTextResponse:
        """Answer every path but ``/missing``."""
        if path == "missing":
            return PlainTextResponse("missing", status_code=404)
        return PlainTextResponse("ok")

    arguments: dict[str, Any] = {key: value for key, value in options.items() if key not in ("key", "store")}
    for name in ("exempt_paths", "exempt_prefixes"):
        if name in arguments:
            arguments[name] = tuple(arguments[name])
    if "key" in options:
        arguments["key_func"] = key_func(options["key"])
    if options.get("store") == "failing":
        arguments["store"] = FailingStore()
    elif options.get("store") == "fail_open":
        arguments["store"] = FailOpenRateLimitStore(FailingStore())
    app.add_middleware(RateLimitMiddleware, **arguments)
    register_exception_handlers(app)
    return app


def answer(response: Any) -> dict[str, Any]:
    """The compared parts of a response.

    Args:
        response (Any): The test client's response.

    Returns:
        dict[str, Any]: Status, body and the recorded headers.
    """
    return {
        "status": response.status_code,
        "body": response.text,
        "headers": {name: response.headers[name] for name in RECORDED_HEADERS if name in response.headers},
    }


def run_steps(app: FastAPI, steps: list[dict[str, Any]], clock: FakeClock) -> list[dict[str, Any]]:
    """Send every request step, moving the clock on advance steps.

    Args:
        app (FastAPI): The app.
        steps (list[dict[str, Any]]): The scenario.
        clock (FakeClock): The clock the store reads.

    Returns:
        list[dict[str, Any]]: One answer per request step.
    """
    answers: list[dict[str, Any]] = []
    clients: dict[str, TestClient] = {}
    for step in steps:
        if "advance" in step:
            clock.now += step["advance"]
            continue
        peer: str = step.get("peer", "10.0.0.1")
        if peer not in clients:
            clients[peer] = TestClient(app, client=(peer, 5000), raise_server_exceptions=False)
        response = clients[peer].request(
            step.get("method", "GET"),
            step["path"],
            headers=request_headers(step),
            content=step.get("body"),
        )
        answers.append(answer(response))
    return answers


def record_middleware() -> list[dict[str, Any]]:
    """Run every middleware scenario on its own app and clock.

    Returns:
        list[dict[str, Any]]: The scenarios with their answers.
    """
    scenarios: list[dict[str, Any]] = []
    for scenario in MIDDLEWARE_SCENARIOS:
        clock: FakeClock = FakeClock()
        with mock.patch.object(rate_limit_module, "time", SimpleNamespace(monotonic=clock)):
            answers = run_steps(middleware_app(scenario["options"]), scenario["steps"], clock)
        scenarios.append({**scenario, "answers": answers})
    return scenarios


class InviteSchema(BaseSchema):
    """The body of the invite routes."""

    email: str


DEPENDENCIES: dict[str, dict[str, Any]] = {
    "invites": {
        "max_requests": 2,
        "window_seconds": 60,
        "key": [{"kind": "ip", "trusted_header": "x-real-ip"}, {"kind": "body_field", "field": "email"}],
    },
    "per-ip": {"max_requests": 1, "window_seconds": 60},
    "trusted": {"max_requests": 1, "window_seconds": 60, "trusted_ip_header": "x-real-ip"},
    "shared": {"max_requests": 1, "window_seconds": 60, "scope": "shared"},
    "custom": {
        "max_requests": 1,
        "window_seconds": 30,
        "limit_headers": False,
        "error_message": "Slow down",
        "error_code": "INVITE_LIMIT",
    },
    "no retry-after": {"max_requests": 1, "window_seconds": 30, "retry_after_header": False},
    "body only": {"max_requests": 1, "window_seconds": 60, "key": {"kind": "body_field", "field": "email"}},
}
"""Every ``make_rate_limit_dependency`` the dependency app declares."""

ROUTES: list[dict[str, str]] = [
    {"method": "POST", "path": "/api/invites", "dependency": "invites", "handler": "invite"},
    {"method": "POST", "path": "/api/reinvites", "dependency": "invites", "handler": "invite"},
    {"method": "GET", "path": "/users/{user_id}", "dependency": "per-ip", "handler": "plain"},
    {"method": "GET", "path": "/trusted", "dependency": "trusted", "handler": "plain"},
    {"method": "GET", "path": "/shared-a", "dependency": "shared", "handler": "plain"},
    {"method": "GET", "path": "/shared-b", "dependency": "shared", "handler": "plain"},
    {"method": "GET", "path": "/custom", "dependency": "custom", "handler": "plain"},
    {"method": "GET", "path": "/no-retry-after", "dependency": "no retry-after", "handler": "plain"},
    {"method": "POST", "path": "/body-only", "dependency": "body only", "handler": "raw"},
    {"method": "GET", "path": "/own-response", "dependency": "per-ip", "handler": "own"},
    {"method": "GET", "path": "/fails", "dependency": "per-ip", "handler": "fails"},
]
"""The routes of the dependency app; ``handler`` names its endpoint."""

JSON: dict[str, str] = {"Content-Type": "application/json"}
"""The header of a JSON body."""

DEPENDENCY_STEPS: list[dict[str, Any]] = [
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "1.1.1.1"}, "body": '{"email": "Ana@X.com"}'},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "2.2.2.2"}, "body": '{"email": " ana@x.com "}'},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "3.3.3.3"}, "body": '{"email": "ana@x.com"}'},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "1.1.1.1"}, "body": '{"email": "bob@x.com"}'},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "1.1.1.1"}, "body": '{"email": "carl@x.com"}'},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "4.4.4.4"}, "body": '{"email": "carl@x.com"}'},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "5.5.5.5"}, "body": '{"name": "no email"}'},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "5.5.5.5"}, "body": '{"email": "dan@x.com"}'},
    {"method": "POST", "path": "/api/reinvites", "headers": {**JSON, "X-Real-IP": "1.1.1.1"}, "body": '{"email": "ana@x.com"}'},
    {"advance": 30.0},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "6.6.6.6"}, "body": '{"email": "ana@x.com"}'},
    {"advance": 30.5},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "6.6.6.6"}, "body": '{"email": "ana@x.com"}'},
    {"method": "GET", "path": "/users/1"},
    {"method": "GET", "path": "/users/2"},
    {"method": "GET", "path": "/users/1", "peer": "10.0.0.9"},
    {"method": "GET", "path": "/trusted", "headers": {"X-Real-IP": "7.7.7.7"}},
    {"method": "GET", "path": "/trusted", "headers": {"X-Real-IP": "8.8.8.8"}},
    {"method": "GET", "path": "/trusted", "headers": {"X-Real-IP": "7.7.7.7"}},
    {"method": "GET", "path": "/shared-a"},
    {"method": "GET", "path": "/shared-b"},
    {"method": "GET", "path": "/custom"},
    {"method": "GET", "path": "/custom"},
    {"method": "GET", "path": "/no-retry-after"},
    {"method": "GET", "path": "/no-retry-after"},
    {"method": "POST", "path": "/body-only", "headers": JSON, "body": "[]"},
    {"method": "POST", "path": "/body-only", "headers": JSON, "body": "[]"},
    {"method": "POST", "path": "/body-only", "headers": JSON, "body": '{"email": "eve@x.com"}'},
    {"method": "POST", "path": "/body-only", "headers": JSON, "body": '{"email": "EVE@x.com"}'},
    {"method": "GET", "path": "/own-response", "peer": "10.0.0.20"},
    {"method": "GET", "path": "/fails", "peer": "10.0.0.21"},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "9.9.9.9"}, "body": "{not json"},
    {"method": "POST", "path": "/api/invites", "headers": {**JSON, "X-Real-IP": "9.9.9.9"}, "body": '{"email": "zed@x.com"}'},
]
"""The requests to the dependency app, in order, on one clock."""


def dependency_app() -> FastAPI:
    """An app whose routes are guarded by the dependencies of :data:`DEPENDENCIES`.

    Returns:
        FastAPI: The app.
    """
    app: FastAPI = FastAPI()
    store: MemoryRateLimitStore = MemoryRateLimitStore()
    built: dict[str, Any] = {}
    for name, options in DEPENDENCIES.items():
        arguments: dict[str, Any] = dict(options)
        if "key" in arguments:
            spec = arguments["key"]
            arguments["key"] = [key_func(item) for item in spec] if isinstance(spec, list) else key_func(spec)
        built[name] = make_rate_limit_dependency(store, **arguments)

    async def invite(body: InviteSchema) -> dict[str, str]:
        """Echo the invited e-mail."""
        return {"email": body.email}

    async def plain() -> dict[str, bool]:
        """Answer a fixed body."""
        return {"ok": True}

    async def raw(request: Request) -> dict[str, int]:
        """Answer the body length, read by hand."""
        return {"length": len(await request.body())}

    async def own() -> JSONResponse:
        """Return a ``Response`` object directly."""
        return JSONResponse({"own": True})

    async def fails() -> None:
        """Raise an application error after the dependency accepted."""
        raise TooManyRequestsException("handler refused", retry_after_seconds=9)

    handlers: dict[str, Any] = {"invite": invite, "plain": plain, "raw": raw, "own": own, "fails": fails}
    for route in ROUTES:
        app.add_api_route(
            route["path"],
            handlers[route["handler"]],
            methods=[route["method"]],
            dependencies=[Depends(built[route["dependency"]])],
        )
    register_exception_handlers(app)
    return app


def record_dependency() -> dict[str, Any]:
    """Run :data:`DEPENDENCY_STEPS` against :func:`dependency_app`.

    Returns:
        dict[str, Any]: The configuration, the steps and the answers.
    """
    clock: FakeClock = FakeClock()
    with mock.patch.object(rate_limit_module, "time", SimpleNamespace(monotonic=clock)):
        answers = run_steps(dependency_app(), DEPENDENCY_STEPS, clock)
    return {"dependencies": DEPENDENCIES, "routes": ROUTES, "steps": DEPENDENCY_STEPS, "answers": answers}


def config_errors() -> list[dict[str, Any]]:
    """The ``ValueError`` of every invalid configuration.

    Returns:
        list[dict[str, Any]]: Target, arguments and message.
    """
    cases: list[tuple[str, dict[str, Any]]] = [
        ("middleware", {"max_requests": 0}),
        ("middleware", {"window_seconds": 0}),
        ("middleware", {"window_seconds": -1.5}),
        ("dependency", {"max_requests": 0, "window_seconds": 1}),
        ("dependency", {"max_requests": 1, "window_seconds": 0}),
        ("dependency", {"max_requests": 1, "window_seconds": 1, "key": "ip", "trusted_ip_header": "x-real-ip"}),
        ("throttle", {"max_attempts": 0, "window_seconds": 1}),
        ("throttle", {"max_attempts": 1, "window_seconds": 0}),
    ]
    recorded: list[dict[str, Any]] = []
    for target, arguments in cases:
        try:
            if target == "middleware":
                RateLimitMiddleware(FastAPI(), **arguments)
            elif target == "dependency":
                actual: dict[str, Any] = dict(arguments)
                if "key" in actual:
                    actual["key"] = key_by_ip()
                make_rate_limit_dependency(MemoryRateLimitStore(), **actual)
            else:
                AttemptThrottle(InMemoryThrottleBackend(), **arguments)
        except ValueError as error:
            recorded.append({"target": target, "arguments": arguments, "message": str(error)})
    return recorded


class FailingBackend:
    """A throttle backend whose every verb fails."""

    async def incr(self, name: str, /) -> int:
        """Fail."""
        raise ConnectionError("down")

    async def decr(self, name: str, /) -> int:
        """Fail."""
        raise ConnectionError("down")

    async def expire(self, name: str, seconds: int, /) -> None:
        """Fail."""
        raise ConnectionError("down")

    async def ttl(self, name: str, /) -> int:
        """Fail."""
        raise ConnectionError("down")

    async def get(self, name: str, /) -> None:
        """Fail."""
        raise ConnectionError("down")

    async def delete(self, name: str, /) -> None:
        """Fail."""
        raise ConnectionError("down")


class NoDecrBackend(InMemoryThrottleBackend):
    """An in-memory backend without ``decr``, like a minimal custom backend."""

    def __getattribute__(self, name: str) -> Any:
        """Hide ``decr``."""
        if name == "decr":
            raise AttributeError(name)
        return super().__getattribute__(name)


class SlowDownException(TooManyRequestsException):
    """A throttle refusal with its own code and message."""

    message: str = "slow down"
    code: str = "SLOW_DOWN"


THROTTLES: dict[str, dict[str, Any]] = {
    "login": {"backend": "memory", "max_attempts": 3, "window_seconds": 60},
    "otp": {"backend": "memory", "max_attempts": 1, "window_seconds": 5, "namespace": "otp"},
    "no decr": {"backend": "no_decr", "max_attempts": 2, "window_seconds": 60},
    "down": {"backend": "failing", "max_attempts": 1, "window_seconds": 60},
    "down, fail closed": {"backend": "failing", "max_attempts": 1, "window_seconds": 60, "fail_open": False},
}
"""Every throttle of the throttle scenario; ``backend`` names its backend."""

THROTTLE_STEPS: list[dict[str, Any]] = [
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "hit", "key": "k"},
    {"throttle": "login", "op": "hit", "key": "k"},
    {"throttle": "login", "op": "raise_if_blocked", "key": "k"},
    {"throttle": "login", "op": "hit", "key": "k"},
    {"advance": 10.0},
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "raise_if_blocked", "key": "k"},
    {"throttle": "login", "op": "raise_if_blocked", "key": "k", "message": "Tente mais tarde"},
    {"throttle": "login", "op": "reserve", "key": "k"},
    {"throttle": "login", "op": "reserve", "key": "k", "exception": "slow_down"},
    {"throttle": "login", "op": "status", "key": "k"},
    {"advance": 0.5},
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "reset", "key": "k"},
    {"throttle": "login", "op": "status", "key": "k"},
    {"throttle": "login", "op": "reserve", "key": "j"},
    {"throttle": "login", "op": "reserve", "key": "j"},
    {"throttle": "login", "op": "reserve", "key": "j"},
    {"throttle": "login", "op": "release", "key": "j"},
    {"throttle": "login", "op": "status", "key": "j"},
    {"throttle": "login", "op": "peek", "key": "j"},
    {"throttle": "login", "op": "release", "key": "j"},
    {"throttle": "login", "op": "release", "key": "j"},
    {"throttle": "login", "op": "status", "key": "j"},
    {"throttle": "login", "op": "peek", "key": "j"},
    {"throttle": "otp", "op": "peek", "key": "j"},
    {"throttle": "login", "op": "release", "key": "absent"},
    {"throttle": "login", "op": "status", "key": "absent"},
    {"throttle": "login", "op": "hit", "key": "w"},
    {"advance": 59.75},
    {"throttle": "login", "op": "status", "key": "w"},
    {"throttle": "login", "op": "hit", "key": "w"},
    {"advance": 0.25},
    {"throttle": "login", "op": "status", "key": "w"},
    {"throttle": "login", "op": "hit", "key": "w"},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"advance": 5.0},
    {"throttle": "otp", "op": "reserve", "key": "u"},
    {"throttle": "no decr", "op": "reserve", "key": "n"},
    {"throttle": "no decr", "op": "release", "key": "n"},
    {"throttle": "no decr", "op": "status", "key": "n"},
    {"throttle": "down", "op": "status", "key": "d"},
    {"throttle": "down", "op": "hit", "key": "d"},
    {"throttle": "down", "op": "reserve", "key": "d"},
    {"throttle": "down", "op": "raise_if_blocked", "key": "d"},
    {"throttle": "down", "op": "reset", "key": "d"},
    {"throttle": "down", "op": "release", "key": "d"},
    {"throttle": "down, fail closed", "op": "status", "key": "d"},
    {"throttle": "down, fail closed", "op": "hit", "key": "d"},
    {"throttle": "down, fail closed", "op": "reserve", "key": "d"},
    {"throttle": "down, fail closed", "op": "reset", "key": "d"},
    {"throttle": "down, fail closed", "op": "release", "key": "d"},
]
"""Throttle operations in order, on one clock shared by every throttle."""

BACKEND_STEPS: list[dict[str, Any]] = [
    {"op": "ttl", "name": "a"},
    {"op": "get", "name": "a"},
    {"op": "incr", "name": "a"},
    {"op": "ttl", "name": "a"},
    {"op": "expire", "name": "a", "seconds": 2},
    {"op": "ttl", "name": "a"},
    {"op": "get", "name": "a"},
    {"advance": 1.5},
    {"op": "ttl", "name": "a"},
    {"op": "incr", "name": "a"},
    {"op": "ttl", "name": "a"},
    {"advance": 0.5},
    {"op": "get", "name": "a"},
    {"op": "ttl", "name": "a"},
    {"op": "expire", "name": "a", "seconds": 9},
    {"op": "ttl", "name": "a"},
    {"op": "decr", "name": "b"},
    {"op": "get", "name": "b"},
    {"op": "ttl", "name": "b"},
    {"op": "decr", "name": "b"},
    {"op": "delete", "name": "b"},
    {"op": "get", "name": "b"},
    {"op": "delete", "name": "never"},
]
"""Raw ``InMemoryThrottleBackend`` verbs, in order, on one clock."""

LOGIN_IDENTIFIERS: list[str] = ["root@example.com", "  Root@Example.COM\n", "", "ÁNA@EXAMPLE.COM", "user\x1c"]
"""Identifiers fed to ``login_throttle_key``."""


def status_dict(status: Any) -> dict[str, Any]:
    """A ``ThrottleStatus`` as a dictionary.

    Args:
        status (Any): The status.

    Returns:
        dict[str, Any]: Its three fields.
    """
    return {
        "attempts": status.attempts,
        "blocked": status.blocked,
        "retry_after_seconds": status.retry_after_seconds,
    }


def build_throttle(options: dict[str, Any], clock: FakeClock) -> AttemptThrottle:
    """An ``AttemptThrottle`` from its description.

    Args:
        options (dict[str, Any]): ``backend`` plus the throttle arguments.
        clock (FakeClock): The clock of the in-memory backends.

    Returns:
        AttemptThrottle: The throttle.
    """
    backend: Any
    if options["backend"] == "memory":
        backend = InMemoryThrottleBackend(clock=clock)
    elif options["backend"] == "no_decr":
        backend = NoDecrBackend(clock=clock)
    else:
        backend = FailingBackend()
    arguments: dict[str, Any] = {key: value for key, value in options.items() if key != "backend"}
    return AttemptThrottle(backend, **arguments)


async def run_throttle_step(throttle: AttemptThrottle, step: dict[str, Any]) -> dict[str, Any]:
    """Run one throttle operation and describe its outcome.

    Args:
        throttle (AttemptThrottle): The throttle.
        step (dict[str, Any]): ``op``, ``key`` and the operation's options.

    Returns:
        dict[str, Any]: ``status``, ``none``, ``refused`` (with the
        exception's fields) or ``backend_error``; ``peek`` reads the
        backend's raw value and TTL under the namespaced key.
    """
    op: str = step["op"]
    if op == "peek":
        name: str = f"{throttle._namespace}:{step['key']}"
        return {"raw": await throttle._backend.get(name), "ttl": await throttle._backend.ttl(name)}
    try:
        if op in ("reserve", "raise_if_blocked"):
            exception: type[TooManyRequestsException] = (
                SlowDownException if step.get("exception") == "slow_down" else TooManyRequestsException
            )
            method = throttle.reserve if op == "reserve" else throttle.raise_if_blocked
            return {"status": status_dict(await method(step["key"], message=step.get("message"), exception=exception))}
        if op in ("status", "hit"):
            return {"status": status_dict(await getattr(throttle, op)(step["key"]))}
        await getattr(throttle, op)(step["key"])
        return {"none": True}
    except TooManyRequestsException as error:
        return {
            "refused": {
                "status_code": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
                "headers": error.headers,
            }
        }
    except ConnectionError:
        return {"backend_error": True}


async def run_backend_steps(clock: FakeClock) -> list[dict[str, Any]]:
    """Run :data:`BACKEND_STEPS` on one backend.

    Args:
        clock (FakeClock): The backend's clock.

    Returns:
        list[dict[str, Any]]: What each verb answered.
    """
    backend: InMemoryThrottleBackend = InMemoryThrottleBackend(clock=clock)
    answers: list[dict[str, Any]] = []
    for step in BACKEND_STEPS:
        if "advance" in step:
            clock.now += step["advance"]
            continue
        if step["op"] == "expire":
            result: Any = await backend.expire(step["name"], step["seconds"])
        else:
            result = await getattr(backend, step["op"])(step["name"])
        answers.append({"result": result})
    return answers


def record_throttle() -> dict[str, Any]:
    """Run the throttle and backend scenarios and hash the login keys.

    Returns:
        dict[str, Any]: The scenarios with their outcomes.
    """
    clock: FakeClock = FakeClock()
    throttles: dict[str, AttemptThrottle] = {name: build_throttle(options, clock) for name, options in THROTTLES.items()}

    async def run() -> list[dict[str, Any]]:
        """Run every throttle step in order."""
        outcomes: list[dict[str, Any]] = []
        for step in THROTTLE_STEPS:
            if "advance" in step:
                clock.now += step["advance"]
                continue
            outcomes.append(await run_throttle_step(throttles[step["throttle"]], step))
        return outcomes

    outcomes: list[dict[str, Any]] = asyncio.run(run())
    backend_answers: list[dict[str, Any]] = asyncio.run(run_backend_steps(FakeClock()))
    return {
        "throttles": THROTTLES,
        "steps": THROTTLE_STEPS,
        "outcomes": outcomes,
        "backend_steps": BACKEND_STEPS,
        "backend_answers": backend_answers,
        "login_keys": [{"identifier": item, "expected": login_throttle_key(item)} for item in LOGIN_IDENTIFIERS],
    }


def record_rate_limit() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "start": START,
        "secret": SECRET,
        "tokens": TOKENS,
        "known_api_keys": list(KNOWN_API_KEYS),
        "keys": record_keys(),
        "body_keys": record_body_keys(),
        "middleware": record_middleware(),
        "dependency": record_dependency(),
        "config_errors": config_errors(),
        "throttle": record_throttle(),
    }


if __name__ == "__main__":
    print(json.dumps(record_rate_limit(), ensure_ascii=False, indent=2))
