"""Record the Python idempotency, signed-URL and cookie behavior for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes three files under
``crates/tempest-rust-sdk/tests/fixtures/``:

- ``idempotency.json``: scenarios of requests against a FastAPI app wrapped by
  ``IdempotencyMiddleware`` over a ``MemoryIdempotencyStore`` whose clock is
  frozen (``time.monotonic`` is replaced), with status, headers, body and the
  handler call count after every request; plus two concurrent requests that
  share a key, and the ``ValueError`` of an empty credential list.
- ``signed_url.json``: ``sign_path`` and ``verify_path`` at fixed instants,
  and the answers of routes gated by ``make_signed_path_dependency``.
- ``cookies.json``: the ``Set-Cookie`` header ``set_cookie`` and
  ``clear_cookie`` write, or the error they raise, with ``time.time`` frozen
  for the ``expires`` of the deletion.
"""

import asyncio
import datetime
import types
from typing import Any
from unittest import mock

import httpx
from fastapi import APIRouter, Depends, FastAPI, Request
from fastapi.responses import JSONResponse, Response, StreamingResponse
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.api import (
    IdempotencyMiddleware,
    MemoryIdempotencyStore,
    clear_cookie,
    make_signed_path_dependency,
    set_cookie,
)
from tempest_fastapi_sdk.exceptions import ExpiredSignedURLException, InvalidSignedURLException
from tempest_fastapi_sdk.utils import sign_path, verify_path
from tempest_fastapi_sdk.api.middlewares import idempotency as idempotency_module

RECORDED_HEADERS: tuple[str, ...] = ("content-type", "set-cookie", "link", "x-call")
"""Response headers compared by the Rust idempotency tests, every value kept."""

AUTH_A: dict[str, str] = {"Authorization": "Bearer token-a"}
AUTH_B: dict[str, str] = {"Authorization": "Bearer token-b"}


def _post(path: str, key: str | None = "k1", body: str = "", headers: dict[str, str] | None = None) -> dict[str, Any]:
    """A POST with ``Authorization: Bearer token-a`` and the key, unless overridden.

    Args:
        path (str): Path and query.
        key (str | None): ``Idempotency-Key`` value; ``None`` leaves it out.
        body (str): Raw body.
        headers (dict[str, str] | None): Headers replacing the defaults.

    Returns:
        dict[str, Any]: The request description.
    """
    sent: dict[str, str] = dict(AUTH_A if headers is None else headers)
    if key is not None:
        sent["Idempotency-Key"] = key
    return {"method": "POST", "path": path, "headers": sent, "body": body}


def _request(method: str, path: str, headers: dict[str, str], body: str = "") -> dict[str, Any]:
    """Any request.

    Args:
        method (str): HTTP method.
        path (str): Path and query.
        headers (dict[str, str]): Headers.
        body (str): Raw body.

    Returns:
        dict[str, Any]: The request description.
    """
    return {"method": method, "path": path, "headers": headers, "body": body}


SCENARIOS: list[dict[str, Any]] = [
    {"name": "no key passes through", "options": {}, "steps": [_post("/items", None), _post("/items", None)]},
    {"name": "same key and body replays", "options": {}, "steps": [_post("/items", body="a"), _post("/items", body="a")]},
    {
        "name": "query and body are part of the request",
        "options": {},
        "steps": [_post("/items?page=1&q=a%20b", body='{"x":1}'), _post("/items?page=1&q=a%20b", body='{"x":1}')],
    },
    {"name": "another body is a reused key", "options": {}, "steps": [_post("/items", body="a"), _post("/items", body="b"), _post("/items", body="a")]},
    {"name": "another query is a reused key", "options": {}, "steps": [_post("/items?page=1"), _post("/items?page=2")]},
    {"name": "another path is another entry", "options": {}, "steps": [_post("/items"), _post("/items/other"), _post("/items/other")]},
    {
        "name": "another method is another entry",
        "options": {},
        "steps": [
            _post("/items"),
            _request("PUT", "/items", {**AUTH_A, "Idempotency-Key": "k1"}),
            _request("PUT", "/items", {**AUTH_A, "Idempotency-Key": "k1"}),
        ],
    },
    {
        "name": "patch and delete are cached",
        "options": {},
        "steps": [
            _request("PATCH", "/items", {**AUTH_A, "Idempotency-Key": "k1"}, "p"),
            _request("PATCH", "/items", {**AUTH_A, "Idempotency-Key": "k1"}, "p"),
            _request("DELETE", "/items", {**AUTH_A, "Idempotency-Key": "k1"}),
            _request("DELETE", "/items", {**AUTH_A, "Idempotency-Key": "k1"}),
        ],
    },
    {
        "name": "reads are not cached",
        "options": {},
        "steps": [
            _request("GET", "/items", {**AUTH_A, "Idempotency-Key": "k1"}),
            _request("GET", "/items", {**AUTH_A, "Idempotency-Key": "k1"}),
        ],
    },
    {"name": "an empty key passes through", "options": {}, "steps": [_post("/items", ""), _post("/items", "")]},
    {"name": "another key is another entry", "options": {}, "steps": [_post("/items", "k1"), _post("/items", "k2"), _post("/items", "k1")]},
    {"name": "anonymous requests are not cached", "options": {}, "steps": [_post("/items", headers={}), _post("/items", headers={})]},
    {
        "name": "anonymous requests share a scope when allowed",
        "options": {"allow_anonymous": True},
        "steps": [_post("/items", headers={}), _post("/items", headers={}), _post("/items")],
    },
    {"name": "callers do not share keys", "options": {}, "steps": [_post("/items"), _post("/items", headers=AUTH_B), _post("/items")]},
    {
        "name": "a cookie is a credential",
        "options": {},
        "steps": [
            _post("/items", headers={"Cookie": "session=a"}),
            _post("/items", headers={"Cookie": "session=b"}),
            _post("/items", headers={"Cookie": "session=a"}),
        ],
    },
    {
        "name": "x-token and x-api-key are credentials",
        "options": {},
        "steps": [
            _post("/items", headers={"X-Token": "t"}),
            _post("/items", headers={"X-API-Key": "t"}),
            _post("/items", headers={"X-Token": "t"}),
        ],
    },
    {
        "name": "every credential header is in the scope",
        "options": {},
        "steps": [
            _post("/items", headers={"Authorization": "Bearer token-a", "Cookie": "session=a"}),
            _post("/items", headers={"Authorization": "Bearer token-a", "Cookie": "session=b"}),
            _post("/items", headers={"Authorization": "Bearer token-a"}),
        ],
    },
    {
        "name": "custom credential headers replace the defaults",
        "options": {"credential_headers": [" X-Tenant-Key ", "x-tenant-key", ""]},
        "steps": [
            _post("/items"),
            _post("/items"),
            _post("/items", headers={"X-Tenant-Key": "t1"}),
            _post("/items", headers={"X-Tenant-Key": "t1"}),
            _post("/items", headers={"X-Tenant-Key": "t2"}),
        ],
    },
    {
        "name": "a principal resolver scopes the key",
        "options": {"principal_resolver": "x-user"},
        "steps": [
            _post("/items", headers={"X-User": "u1"}),
            _post("/items", headers={"X-User": "u1", "Authorization": "Bearer other"}),
            _post("/items", headers={"X-User": "u2"}),
            _post("/items"),
            _post("/items"),
        ],
    },
    {"name": "server errors are not cached", "options": {}, "steps": [_post("/error"), _post("/error")]},
    {"name": "server errors are cached when asked", "options": {"cache_server_errors": True}, "steps": [_post("/error"), _post("/error")]},
    {"name": "client errors are cached", "options": {}, "steps": [_post("/bad"), _post("/bad")]},
    {"name": "set-cookie is not replayed", "options": {}, "steps": [_post("/cookie"), _post("/cookie")]},
    {"name": "duplicate headers", "options": {}, "steps": [_post("/dup"), _post("/dup")]},
    {"name": "a streamed body is not cached", "options": {}, "steps": [_post("/stream"), _post("/stream")]},
    {"name": "an event stream is not cached", "options": {}, "steps": [_post("/sse"), _post("/sse")]},
    {
        "name": "a custom header name",
        "options": {"header_name": "X-Request-Key"},
        "steps": [
            _post("/items"),
            _post("/items"),
            _post("/items", headers={**AUTH_A, "X-Request-Key": "r1"}, key=None),
            _post("/items", headers={**AUTH_A, "X-Request-Key": "r1"}, key=None),
            _post("/items", headers={**AUTH_A, "X-Request-Key": "r1"}, key=None, body="changed"),
        ],
    },
    {
        "name": "entries expire after the ttl",
        "options": {"ttl_seconds": 10},
        "steps": [
            {**_post("/items"), "advance": 0},
            {**_post("/items"), "advance": 10},
            {**_post("/items"), "advance": 1},
            {**_post("/items"), "advance": 5},
        ],
    },
]
"""Each scenario runs its steps, in order, against a fresh app; ``advance``
moves the frozen monotonic clock forward before the step, in seconds."""


def build_app(options: dict[str, Any], counter: list[int]) -> FastAPI:
    """An app whose handlers count their calls, wrapped by the middleware.

    Args:
        options (dict[str, Any]): ``IdempotencyMiddleware`` keyword arguments,
            ``principal_resolver`` naming the header the resolver returns.
        counter (list[int]): The shared call count.

    Returns:
        FastAPI: The wrapped app.
    """
    app: FastAPI = FastAPI()

    def count() -> int:
        """Bump and return the call count."""
        counter[0] += 1
        return counter[0]

    async def items(request: Request) -> JSONResponse:
        """Echo the call, the body and the query."""
        call: int = count()
        return JSONResponse(
            {"call": call, "body": (await request.body()).decode(), "query": request.url.query},
            status_code=201,
            headers={"X-Call": str(call)},
        )

    async def error() -> JSONResponse:
        """A server error."""
        return JSONResponse({"call": count()}, status_code=500)

    async def bad() -> JSONResponse:
        """A client error."""
        return JSONResponse({"call": count()}, status_code=400)

    async def cookie() -> JSONResponse:
        """A response that sets a session cookie."""
        response: JSONResponse = JSONResponse({"call": count()})
        response.set_cookie("session", "abc")
        return response

    async def dup() -> JSONResponse:
        """A response with two cookies and two links."""
        response: JSONResponse = JSONResponse({"call": count()})
        response.set_cookie("access", "a")
        response.set_cookie("refresh", "r")
        response.headers.append("Link", "</a>; rel=a")
        response.headers.append("Link", "</b>; rel=b")
        return response

    async def stream() -> StreamingResponse:
        """A body without a length."""
        call: int = count()

        async def chunks() -> Any:
            yield f"call {call}"

        return StreamingResponse(chunks(), media_type="text/plain")

    async def sse() -> Response:
        """An event stream with a length."""
        return Response(f"data: {count()}\n\n", media_type="text/event-stream")

    for method in ("GET", "POST", "PUT", "PATCH", "DELETE"):
        app.add_api_route("/items", items, methods=[method], name=f"items_{method}")
    app.add_api_route("/items/other", items, methods=["POST"], name="other")
    app.add_api_route("/error", error, methods=["POST"])
    app.add_api_route("/bad", bad, methods=["POST"])
    app.add_api_route("/cookie", cookie, methods=["POST"])
    app.add_api_route("/dup", dup, methods=["POST"])
    app.add_api_route("/stream", stream, methods=["POST"])
    app.add_api_route("/sse", sse, methods=["POST"])

    kwargs: dict[str, Any] = dict(options)
    if "credential_headers" in kwargs:
        kwargs["credential_headers"] = tuple(kwargs["credential_headers"])
    resolver_header: str | None = kwargs.pop("principal_resolver", None)
    if resolver_header is not None:
        kwargs["principal_resolver"] = lambda request: request.headers.get(resolver_header, "")
    app.add_middleware(IdempotencyMiddleware, store=MemoryIdempotencyStore(), **kwargs)
    return app


def _outcome(response: httpx.Response, calls: int) -> dict[str, Any]:
    """What the Rust test compares for one answer.

    Args:
        response (httpx.Response): The answer.
        calls (int): Handler calls so far.

    Returns:
        dict[str, Any]: Status, recorded headers, body and calls.
    """
    headers: list[list[str]] = [
        [name, value] for name, value in response.headers.multi_items() if name in RECORDED_HEADERS
    ]
    return {"status": response.status_code, "headers": headers, "body": response.text, "calls": calls}


def _record_scenarios() -> list[dict[str, Any]]:
    """Run every scenario against a fresh app with a frozen clock.

    Returns:
        list[dict[str, Any]]: Each scenario with an outcome per step.
    """
    recorded: list[dict[str, Any]] = []
    for scenario in SCENARIOS:
        clock: list[float] = [1000.0]
        fake_time = types.SimpleNamespace(monotonic=lambda: clock[0])
        counter: list[int] = [0]
        outcomes: list[dict[str, Any]] = []
        with mock.patch.object(idempotency_module, "time", fake_time):
            client: TestClient = TestClient(build_app(scenario["options"], counter))
            for step in scenario["steps"]:
                clock[0] += step.get("advance", 0)
                client.cookies.clear()
                response: httpx.Response = client.request(
                    step["method"], step["path"], headers=step["headers"], content=step["body"].encode()
                )
                outcomes.append(_outcome(response, counter[0]))
        recorded.append({**scenario, "outcomes": outcomes})
    return recorded


async def _concurrent(same_key: bool) -> dict[str, Any]:
    """Send two requests at once to a handler that yields before answering.

    Args:
        same_key (bool): Whether both carry the same key.

    Returns:
        dict[str, Any]: Both outcomes and the handler call count.
    """
    counter: list[int] = [0]
    app: FastAPI = FastAPI()

    async def slow() -> JSONResponse:
        """Count, then wait so the second request arrives meanwhile."""
        counter[0] += 1
        call: int = counter[0]
        await asyncio.sleep(0.05)
        return JSONResponse({"call": call}, status_code=201)

    app.add_api_route("/slow", slow, methods=["POST"])
    app.add_middleware(IdempotencyMiddleware, store=MemoryIdempotencyStore())
    transport: httpx.ASGITransport = httpx.ASGITransport(app=app)
    async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
        first, second = await asyncio.gather(
            client.post("/slow", headers={**AUTH_A, "Idempotency-Key": "k1"}),
            client.post("/slow", headers={**AUTH_A, "Idempotency-Key": "k1" if same_key else "k2"}),
        )
    return {
        "same_key": same_key,
        "statuses": sorted([first.status_code, second.status_code]),
        "bodies": sorted([first.text, second.text]),
        "calls": counter[0],
    }


def _config_errors() -> list[dict[str, Any]]:
    """The ``ValueError`` an unusable credential list raises.

    Returns:
        list[dict[str, Any]]: The list and the error message.
    """
    cases: list[dict[str, Any]] = []
    for headers in ([], ["", "  "]):
        try:
            IdempotencyMiddleware(FastAPI(), store=MemoryIdempotencyStore(), credential_headers=tuple(headers))
            error: str | None = None
        except ValueError as exception:
            error = str(exception)
        cases.append({"credential_headers": headers, "error": error})
    return cases


def record_idempotency() -> dict[str, Any]:
    """Record the idempotency fixtures.

    Returns:
        dict[str, Any]: Scenarios, concurrent requests and config errors.
    """
    return {
        "scenarios": _record_scenarios(),
        "concurrent": [asyncio.run(_concurrent(True)), asyncio.run(_concurrent(False))],
        "config_errors": _config_errors(),
    }


SIGN_CASES: list[dict[str, Any]] = [
    {"path": "/files/report.pdf", "secret": "s3cret", "purpose": "files", "expires_in": [300, 0], "now": "2026-01-02T03:04:05.678901+00:00"},
    {"path": "/api/files/relatório 2026.pdf", "secret": "s3cret", "purpose": "files", "expires_in": [3600, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/100%.txt", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/a?b#c&d=e+f", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/~user/a!b*(c)'$,;:@=", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/a//b/../c", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "email-link", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/x", "secret": "sénha €", "purpose": "pÜrpose", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T06:04:05+03:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [0, 500000], "now": "2026-01-02T03:04:05.600000+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [0, 1], "now": "2026-01-02T03:04:05.999999+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [1, 0], "now": "1969-12-31T23:59:58.500000+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [1, 0], "now": "1969-12-31T23:59:57.500000+00:00"},
    {"path": "files/x", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "", "secret": "s3cret", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [0, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [-1, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/x", "secret": "", "purpose": "files", "expires_in": [60, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "files/x", "secret": "s3cret", "purpose": "", "expires_in": [0, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "files/x", "secret": "s3cret", "purpose": "files", "expires_in": [0, 0], "now": "2026-01-02T03:04:05+00:00"},
    {"path": "/files/x", "secret": "s3cret", "purpose": "files", "expires_in": [86400, 0], "now": "9999-12-31T12:00:00+00:00"},
]
"""``sign_path`` inputs; ``expires_in`` is ``[seconds, microseconds]``."""


def _timedelta(parts: list[int]) -> datetime.timedelta:
    """Build the ``timedelta`` of ``[seconds, microseconds]``.

    Args:
        parts (list[int]): Seconds and microseconds.

    Returns:
        datetime.timedelta: The duration.
    """
    return datetime.timedelta(seconds=parts[0], microseconds=parts[1])


def _record_sign() -> list[dict[str, Any]]:
    """Sign every case of :data:`SIGN_CASES`.

    Returns:
        list[dict[str, Any]]: Each case with the URL or the error.
    """
    recorded: list[dict[str, Any]] = []
    for case in SIGN_CASES:
        try:
            outcome: dict[str, Any] = {
                "url": sign_path(
                    case["path"],
                    secret=case["secret"],
                    expires_in=_timedelta(case["expires_in"]),
                    purpose=case["purpose"],
                    now=datetime.datetime.fromisoformat(case["now"]),
                )
            }
        except (ValueError, OverflowError) as exception:
            outcome = {"error": type(exception).__name__, "message": str(exception)}
        recorded.append({**case, **outcome})
    return recorded


def _signature_of(url: str) -> tuple[int, str]:
    """Split ``expires`` and ``signature`` out of a signed URL.

    Args:
        url (str): A URL from ``sign_path``.

    Returns:
        tuple[int, str]: The expiry and the signature.
    """
    query: dict[str, str] = dict(pair.split("=", 1) for pair in url.split("?", 1)[1].split("&"))
    return int(query["expires"]), query["signature"]


def _record_verify() -> list[dict[str, Any]]:
    """Verify tampered and authentic signatures at fixed instants.

    Returns:
        list[dict[str, Any]]: Each case with ``ok`` or the error code.
    """
    base_now: datetime.datetime = datetime.datetime(2026, 1, 2, 3, 4, 5, tzinfo=datetime.UTC)
    url: str = sign_path("/files/x y", secret="s3cret", expires_in=datetime.timedelta(seconds=300), purpose="files", now=base_now)
    expires, signature = _signature_of(url)
    negative_url: str = sign_path(
        "/files/x",
        secret="s3cret",
        expires_in=datetime.timedelta(seconds=1),
        purpose="files",
        now=datetime.datetime(1969, 12, 31, 23, 59, 57, 500000, tzinfo=datetime.UTC),
    )
    negative_expires, negative_signature = _signature_of(negative_url)
    fresh: str = "2026-01-02T03:05:00+00:00"
    cases: list[dict[str, Any]] = [
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "s3cret", "purpose": "files", "now": "2026-01-02T03:09:04.999999+00:00"},
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "s3cret", "purpose": "files", "now": "2026-01-02T03:09:05+00:00"},
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "s3cret", "purpose": "files", "now": "2030-01-01T00:00:00+00:00"},
        {"path": "/files/x%20y", "expires": expires, "signature": signature, "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires + 1, "signature": signature, "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires - 3600, "signature": signature, "secret": "s3cret", "purpose": "files", "now": "2030-01-01T00:00:00+00:00"},
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "s3cret", "purpose": "email-link", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "other", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": signature + "=", "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": signature.swapcase(), "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": signature[:-1], "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": "", "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": "é" * 43, "secret": "s3cret", "purpose": "files", "now": fresh},
        {"path": "/files/x", "expires": negative_expires, "signature": negative_signature, "secret": "s3cret", "purpose": "files", "now": "1969-12-31T23:59:57+00:00"},
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "", "purpose": "files", "now": fresh},
        {"path": "/files/x y", "expires": expires, "signature": signature, "secret": "s3cret", "purpose": "", "now": fresh},
    ]
    recorded: list[dict[str, Any]] = []
    for case in cases:
        try:
            verify_path(
                case["path"],
                expires=case["expires"],
                signature=case["signature"],
                secret=case["secret"],
                purpose=case["purpose"],
                now=datetime.datetime.fromisoformat(case["now"]),
            )
            outcome: dict[str, Any] = {"result": "ok"}
        except InvalidSignedURLException:
            outcome = {"result": "SIGNED_URL_INVALID"}
        except ExpiredSignedURLException:
            outcome = {"result": "SIGNED_URL_EXPIRED"}
        except ValueError as exception:
            outcome = {"result": "ValueError", "message": str(exception)}
        recorded.append({**case, **outcome})
    return recorded


def _signed_app() -> FastAPI:
    """An app with routes gated by signed URLs, behind the SDK handlers.

    Returns:
        FastAPI: The app.
    """
    app: FastAPI = FastAPI()
    files = make_signed_path_dependency(secret="s3cret", purpose="files")
    email = make_signed_path_dependency(secret="s3cret", purpose="email-link")

    async def read(key: str) -> dict[str, str]:
        """Echo the key the route matched."""
        return {"key": key}

    app.add_api_route("/files/{key:path}", read, dependencies=[Depends(files)])
    app.add_api_route("/links/{key:path}", read, dependencies=[Depends(email)])
    router: APIRouter = APIRouter(prefix="/api")
    router.add_api_route("/docs/{key:path}", read, dependencies=[Depends(files)])
    app.include_router(router)
    register_exception_handlers(app)
    return app


def _record_http() -> list[dict[str, Any]]:
    """Send signed, tampered and malformed URLs to :func:`_signed_app`.

    Fresh URLs are signed at 2026-01-01 for a hundred years, expired ones in
    2000 for an hour, so the real clock the dependency reads never changes
    the answer.

    Returns:
        list[dict[str, Any]]: Each request with status, content type and body.
    """
    issued: datetime.datetime = datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC)
    century: datetime.timedelta = datetime.timedelta(days=36500)

    def signed(path: str, purpose: str = "files") -> str:
        return sign_path(path, secret="s3cret", expires_in=century, purpose=purpose, now=issued)

    good: str = signed("/files/report.pdf")
    expires, signature = _signature_of(good)
    expired: str = sign_path(
        "/files/report.pdf",
        secret="s3cret",
        expires_in=datetime.timedelta(hours=1),
        purpose="files",
        now=datetime.datetime(2000, 1, 1, tzinfo=datetime.UTC),
    )
    slashed_expires, slashed_signature = _signature_of(signed("/files/a/b"))
    requests: list[dict[str, Any]] = [
        {"url": good, "headers": {}},
        {"url": signed("/api/docs/report.pdf"), "headers": {}},
        {"url": signed("/files/relatório 2026.pdf"), "headers": {}},
        {"url": signed("/files/100%.txt"), "headers": {}},
        {"url": signed("/files/a/b"), "headers": {}},
        {"url": f"/files/a%2Fb?expires={slashed_expires}&signature={slashed_signature}", "headers": {}},
        {"url": signed("/links/welcome", "email-link"), "headers": {}},
        {"url": signed("/links/welcome"), "headers": {}},
        {"url": f"/files/other.pdf?expires={expires}&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires={expires + 1}&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires={expires}", "headers": {}},
        {"url": f"/files/report.pdf?signature={signature}", "headers": {}},
        {"url": "/files/report.pdf", "headers": {}},
        {"url": f"/files/report.pdf?expires=12a&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires=%2B{expires}&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires=%20{expires}&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires=%D9%A1%D9%A2&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires=000{expires}&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires={str(expires).zfill(4300)}&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires={str(expires).zfill(4301)}&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires=99999999999999999999999&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires={expires}&signature={signature}%3D", "headers": {}},
        {"url": f"/files/report.pdf?expires={expires}&signature=", "headers": {}},
        {"url": f"/files/report.pdf?expires=1&expires={expires}&signature=x&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?expires={expires}&expires=1&signature={signature}", "headers": {}},
        {"url": f"/files/report.pdf?signature={signature}&expires={expires}&extra=1", "headers": {}},
        {"url": expired, "headers": {}},
        {"url": expired, "headers": {"Accept-Language": "pt-BR"}},
        {"url": f"/files/other.pdf?expires={expires}&signature={signature}", "headers": {"Accept-Language": "pt-BR"}},
    ]
    client: TestClient = TestClient(_signed_app())
    recorded: list[dict[str, Any]] = []
    for request in requests:
        response: httpx.Response = client.get(request["url"], headers=request["headers"])
        recorded.append(
            {
                **request,
                "status": response.status_code,
                "content_type": response.headers.get("content-type"),
                "body": response.text,
            }
        )
    return recorded


def record_signed_url() -> dict[str, Any]:
    """Record the signed-URL fixtures.

    Returns:
        dict[str, Any]: Signing, verification and HTTP cases.
    """
    return {"sign": _record_sign(), "verify": _record_verify(), "http": _record_http()}


COOKIE_CASES: list[dict[str, Any]] = [
    {"function": "set", "name": "access_token", "value": "abc", "options": {}},
    {"function": "set", "name": "access_token", "value": "abc", "options": {"max_age": 900}},
    {"function": "set", "name": "refresh_token", "value": "r.t-1", "options": {"max_age": 1209600, "path": "/api/auth"}},
    {"function": "set", "name": "n", "value": "v", "options": {"max_age": 0}},
    {"function": "set", "name": "n", "value": "v", "options": {"max_age": -5}},
    {"function": "set", "name": "n", "value": "v", "options": {"domain": "example.com", "path": "/api", "samesite": "none", "secure": True}},
    {"function": "set", "name": "n", "value": "v", "options": {"http_only": False, "secure": False, "samesite": "strict"}},
    {"function": "set", "name": "n", "value": "a b", "options": {}},
    {"function": "set", "name": "n", "value": 'a"b\\c', "options": {}},
    {"function": "set", "name": "n", "value": "a,b;c", "options": {}},
    {"function": "set", "name": "n", "value": "é\x7f\x01", "options": {}},
    {"function": "set", "name": "n", "value": "(){}[]<>@?/=", "options": {}},
    {"function": "set", "name": "n", "value": "!#$%&'*+-.^_`|~:", "options": {}},
    {"function": "set", "name": "n", "value": "", "options": {}},
    {"function": "set", "name": "n", "value": "€", "options": {}},
    {"function": "set", "name": "n", "value": "v", "options": {"path": "/a b;c"}},
    {"function": "set", "name": "n", "value": "v", "options": {"path": "/é"}},
    {"function": "set", "name": "n", "value": "v", "options": {"path": "/€"}},
    {"function": "set", "name": "n", "value": "v", "options": {"domain": ""}},
    {"function": "set", "name": "n", "value": "v", "options": {"path": ""}},
    {"function": "set", "name": "Name!#$", "value": "v", "options": {}},
    {"function": "set", "name": "a b", "value": "v", "options": {}},
    {"function": "set", "name": "", "value": "v", "options": {}},
    {"function": "set", "name": "é", "value": "v", "options": {}},
    {"function": "set", "name": "Path", "value": "v", "options": {}},
    {"function": "set", "name": "max-age", "value": "v", "options": {}},
    {"function": "clear", "name": "access_token", "options": {}},
    {"function": "clear", "name": "refresh_token", "options": {"path": "/api/auth", "domain": "example.com", "samesite": "none"}},
    {"function": "clear", "name": "n", "options": {"http_only": False, "secure": False, "samesite": "strict"}},
    {"function": "clear", "name": "a b", "options": {}},
]
"""``set_cookie`` / ``clear_cookie`` calls."""

FROZEN_TIME: float = 1767323045.0
"""``time.time()`` while recording: 2026-01-02T03:04:05Z."""


def record_cookies() -> list[dict[str, Any]]:
    """Call every case of :data:`COOKIE_CASES` on a fresh response.

    Returns:
        list[dict[str, Any]]: Each case with its ``Set-Cookie`` headers or
        the error.
    """
    recorded: list[dict[str, Any]] = []
    with mock.patch("time.time", return_value=FROZEN_TIME):
        for case in COOKIE_CASES:
            response: Response = Response()
            try:
                if case["function"] == "set":
                    set_cookie(response, case["name"], case["value"], **case["options"])
                else:
                    clear_cookie(response, case["name"], **case["options"])
                outcome: dict[str, Any] = {"headers": response.headers.getlist("set-cookie")}
            except Exception as exception:
                outcome = {"error": type(exception).__name__, "message": str(exception)}
            recorded.append({**case, **outcome})
    return recorded
