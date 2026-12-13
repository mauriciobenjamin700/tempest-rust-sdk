"""Record the Python HTTP guards for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/guards.json``. Three middlewares:

- ``CSRFMiddleware`` and ``make_csrf_token_dependency``: every request of
  :data:`CSRF_REQUESTS` against each configuration, and the cookie the
  dependency issues. The token generator is replaced by a constant so the
  ``Set-Cookie`` header is deterministic.
- ``HoneypotBanMiddleware``: ``matches`` over :data:`HONEYPOT_TARGETS`, a
  request scenario per configuration with the bans the store received, the
  ``MemoryBanStore`` expiry under a frozen clock and a store that fails.
- ``GracefulShutdownMiddleware``: one drain scenario, with a request held in
  flight by an event so the order of events is fixed.
"""

import asyncio
from typing import Any
from unittest import mock

import httpx
from fastapi import Depends, FastAPI, Request
from fastapi.responses import PlainTextResponse
from fastapi.testclient import TestClient
from starlette.middleware.base import BaseHTTPMiddleware

from tempest_fastapi_sdk.api import (
    CSRFMiddleware,
    GracefulShutdownMiddleware,
    HoneypotBanMiddleware,
    MemoryBanStore,
    generate_csrf_token,
    make_csrf_token_dependency,
)
from tempest_fastapi_sdk.api.middlewares import csrf as csrf_module
from tempest_fastapi_sdk.api.middlewares import honeypot as honeypot_module

MINTED_TOKEN: str = "minted-token"
"""What the patched ``generate_csrf_token`` returns."""

CSRF_METHODS: tuple[str, ...] = ("GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE")
"""Methods the CSRF app routes."""

CSRF_CONFIGURATIONS: dict[str, dict[str, Any]] = {
    "defaults": {},
    "custom names": {"cookie_name": "xsrf", "header_name": "X-XSRF-Token"},
    "excluded": {"exclude_paths": ("/api/", "/webhooks")},
}
"""``CSRFMiddleware`` keyword arguments per configuration."""

CSRF_REQUESTS: list[dict[str, Any]] = [
    {"method": "GET", "path": "/form", "headers": []},
    {"method": "HEAD", "path": "/form", "headers": []},
    {"method": "OPTIONS", "path": "/form", "headers": []},
    {"method": "POST", "path": "/form", "headers": []},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"]]},
    {"method": "POST", "path": "/form", "headers": [["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["X-CSRF-TOKEN", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "abd"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "abcd"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", ""]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token="], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token="], ["x-csrf-token", ""]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", 'csrf_token="abc"'], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", 'csrf_token="a\\142c"'], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", " abc "]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", " csrf_token = abc ; other=1"], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=old; csrf_token=abc"], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["cookie", "csrf_token=new"], ["x-csrf-token", "new"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "abc"], ["x-csrf-token", "zzz"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "zzz"], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "xsrf=abc"], ["x-xsrf-token", "abc"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "xsrf=abc"], ["x-csrf-token", "abc"]]},
    {"method": "PUT", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "abc"]]},
    {"method": "PUT", "path": "/form", "headers": []},
    {"method": "PATCH", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "xyz"]]},
    {"method": "DELETE", "path": "/form", "headers": []},
    {"method": "DELETE", "path": "/form", "headers": [["cookie", "csrf_token=abc"], ["x-csrf-token", "abc"]]},
    {"method": "POST", "path": "/api/items", "headers": []},
    {"method": "POST", "path": "/api", "headers": []},
    {"method": "POST", "path": "/webhooks/stripe", "headers": []},
    {"method": "POST", "path": "/webhooks-legacy", "headers": []},
    {"method": "POST", "path": "/%61pi/items", "headers": []},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=b"], ["x-csrf-token", "é"]]},
    {"method": "POST", "path": "/form", "headers": [["cookie", "csrf_token=é"], ["x-csrf-token", "é"]]},
]
"""Requests sent to every CSRF configuration; header values are Latin-1."""

CSRF_DEPENDENCY_OPTIONS: dict[str, dict[str, Any]] = {
    "defaults": {},
    "dev cookie": {"secure": False, "samesite": "strict", "max_age": 3600},
    "cross site": {"samesite": "none", "max_age": 0},
    "custom name": {"cookie_name": "xsrf"},
}
"""``make_csrf_token_dependency`` keyword arguments per configuration."""

CSRF_DEPENDENCY_COOKIES: list[str | None] = [
    None,
    "csrf_token=existing",
    'csrf_token="quo\\164ed"',
    "csrf_token=",
    "xsrf=other",
]
"""``Cookie`` header sent to the token route, ``None`` for none."""

HONEYPOT_TARGETS: list[str] = [
    "/.env",
    "/.env.local",
    "/.env~",
    "/.env-prod",
    "/.env_prod",
    "/.envrc",
    "/.env1",
    "/.envé",
    "/.env́",
    "/.env²",
    "/.envⅠ",
    "/.ENV",
    "/static/.env",
    "/.git",
    "/.git/config",
    "/.git\n",
    "/.github/workflows",
    "/.svn/entries",
    "/.hg/store",
    "/.aws/credentials",
    "/.ssh/id_rsa",
    "/.htaccess",
    "/.htpasswd",
    "/.DS_Store",
    "/.config/app",
    "/.configuration",
    "/wp-admin/",
    "/wp-admin",
    "/WP-ADMIN/",
    "/wp-login.php",
    "/wp-content/plugins",
    "/wp-includes/x.js",
    "/wp-adminx",
    "/xmlrpc.php",
    "/wlwmanifest.xml",
    "/blog/wlwmanifest.xml",
    "/phpmyadmin/",
    "/phpMyAdmin/index.php",
    "/pma",
    "/mysql",
    "/mysqladmin/",
    "/mysql-admin",
    "/mysqlx",
    "/administrator/",
    "/joomla",
    "/drupal/",
    "/magento",
    "/prestashop/",
    "/cgi-bin/",
    "/cgi-bin/php?-d+allow_url_include%3d1",
    "/index.php?%ADd+allow_url_include%3d1",
    "/index.php?%2dd%20x",
    "/index.php?-dx",
    "/index.php?a=1&-d+x",
    "/info.php",
    "/phpinfo",
    "/phpinfo.php",
    "/php-info",
    "/php_info.php/",
    "/_profiler/phpinfo",
    "/phpversion.php",
    "/server-status",
    "/server-info/",
    "/ſerver-status",
    "/İnfo.php",
    "/backup/db.sql",
    "/backups/site.zip",
    "/db.sql",
    "/db.sql.gz",
    "/dump.tar.gz",
    "/dump.tar",
    "/site.7z",
    "/index.php.bak",
    "/x.sql\n",
    "/app.py~",
    "/nested/app.py~",
    "/config.json",
    "/config.yaml",
    "/app/config.php",
    "/configuration",
    "/credentials",
    "/credentials.json",
    "/secrets.yml",
    "/secret/",
    "/secrets",
    "/enhancecp",
    "/psnlink",
    "/exapi",
    "/",
    "/api/users",
    "/api/users?page=2",
    "/health/liveness",
    "/.well-known/security.txt",
    "/.well-known/acme-challenge/tokenvalue",
    "/docs",
    "/openapi.json",
    "/static/app.css",
    "/api/events/2026-08-30",
    "/storage/uploads/report.zip?expires=1&signature=abc",
    "/storage/uploads/export.sql?expires=1&signature=abc",
    "/api/search?q=phpinfo",
    "/api/search?q=server-status",
    "/api/search?q=photos.zip",
    "/api/search?q=abc~",
    "/api/search?q=-d+flag",
    "/api/search?-d+flag",
    "/auth/webauthn/credentials",
    "/api/files/notes.txt~",
    "/api/env",
    "/environment",
    "/a?/.env",
    "/a?b?-d+x",
]
"""Request targets (``path?query``, already decoded) for ``matches``."""

HONEYPOT_CONFIGURATIONS: dict[str, dict[str, Any]] = {
    "defaults": {"trusted_ip_header": "x-real-ip"},
    "options": {
        "trusted_ip_header": "x-real-ip",
        "ban_seconds": 600,
        "status_code": 404,
        "exempt_paths": ("/wp-admin/",),
        "exempt_prefixes": ("/legacy",),
    },
    "peer only": {},
}
"""``HoneypotBanMiddleware`` keyword arguments per scenario."""

HONEYPOT_REQUESTS: list[dict[str, Any]] = [
    {"path": "/api/users", "ip": "203.0.113.1"},
    {"path": "/.env", "ip": "203.0.113.1"},
    {"path": "/api/users", "ip": "203.0.113.1"},
    {"path": "/api/users", "ip": "203.0.113.2"},
    {"path": "/api/users", "ip": " 0:0:0:0:0:ffff:cb00:7101 "},
    {"path": "/api/users", "ip": "not-an-ip"},
    {"path": "/.%65nv", "ip": "203.0.113.3"},
    {"path": "/api/users", "ip": "203.0.113.3"},
    {"path": "/WP-ADMIN/", "ip": "203.0.113.4"},
    {"path": "/wp-admin/", "ip": "203.0.113.5"},
    {"path": "/legacy/.git/config", "ip": "203.0.113.6"},
    {"path": "/legacyx/.git/config", "ip": "203.0.113.7"},
    {"path": "/cgi-bin/php?-d+allow_url_include%3d1", "ip": "203.0.113.8"},
    {"path": "/api/search?q=-d+flag", "ip": "203.0.113.9"},
    {"path": "/api/users", "ip": "2001:db8::1"},
    {"path": "/xmlrpc.php", "ip": "2001:0db8:0::1"},
    {"path": "/api/users", "ip": "2001:db8::1"},
    {"path": "/storage/uploads/report.zip?expires=1", "ip": "203.0.113.10"},
    {"path": "/.well-known/security.txt", "ip": "203.0.113.10"},
    {"path": "/api/users", "ip": None},
]
"""Requests, in order, against one app and store per configuration."""

HONEYPOT_DIVERGENT_REQUESTS: list[dict[str, Any]] = [
    {"path": "/a%3F/.env", "ip": "203.0.113.20"},
    {"path": "/foo%3F-d+x", "ip": "203.0.113.21"},
]
"""Paths whose decoded form holds a ``?``: Python splits the target there."""


class RecordingStore(MemoryBanStore):
    """A ``MemoryBanStore`` that also records every ``ban`` call."""

    def __init__(self) -> None:
        """Initialize with an empty call log."""
        super().__init__()
        self.calls: list[dict[str, Any]] = []

    async def ban(self, ip: str, *, ttl_seconds: int, reason: str) -> None:
        """Record the call, then ban.

        Args:
            ip (str): The resolved client IP.
            ttl_seconds (int): Ban duration.
            reason (str): The target that earned it.
        """
        self.calls.append({"ip": ip, "ttl_seconds": ttl_seconds, "reason": reason})
        await super().ban(ip, ttl_seconds=ttl_seconds, reason=reason)


class FailingStore:
    """A store whose every call raises."""

    async def is_banned(self, ip: str) -> bool:
        """Fail.

        Args:
            ip (str): Ignored.

        Raises:
            ConnectionError: Always.
        """
        raise ConnectionError(ip)

    async def ban(self, ip: str, *, ttl_seconds: int, reason: str) -> None:
        """Fail.

        Args:
            ip (str): Ignored.
            ttl_seconds (int): Ignored.
            reason (str): Ignored.

        Raises:
            ConnectionError: Always.
        """
        raise ConnectionError(ip)


def _answer(response: httpx.Response) -> dict[str, Any]:
    """The parts of a response the Rust tests compare.

    Args:
        response (httpx.Response): The answer.

    Returns:
        dict[str, Any]: Status, content type, length and body.
    """
    return {
        "status": response.status_code,
        "content_type": response.headers.get("content-type"),
        "content_length": response.headers.get("content-length"),
        "body": response.text,
    }


def record_csrf() -> dict[str, Any]:
    """Send every CSRF request and every token-route request.

    Returns:
        dict[str, Any]: Token lengths, middleware cases and dependency cases.
    """
    middleware: list[dict[str, Any]] = []
    for configuration, options in CSRF_CONFIGURATIONS.items():
        app: FastAPI = FastAPI()

        async def form() -> PlainTextResponse:
            """Answer when the guard lets the request through."""
            return PlainTextResponse("passed")

        for path in ("/form", "/api/items", "/api", "/webhooks/stripe", "/webhooks-legacy"):
            app.add_api_route(path, form, methods=list(CSRF_METHODS))
        app.add_middleware(CSRFMiddleware, **options)
        client: TestClient = TestClient(app, raise_server_exceptions=False)
        for request in CSRF_REQUESTS:
            headers: list[tuple[bytes, bytes]] = [
                (name.encode("latin-1"), value.encode("latin-1")) for name, value in request["headers"]
            ]
            response = client.request(request["method"], request["path"], headers=headers)
            answer: dict[str, Any] = _answer(response)
            if request["method"] == "HEAD":
                answer["body"] = ""
            middleware.append({"configuration": configuration, **request, **answer})

    dependency: list[dict[str, Any]] = []
    with mock.patch.object(csrf_module, "generate_csrf_token", return_value=MINTED_TOKEN):
        for configuration, options in CSRF_DEPENDENCY_OPTIONS.items():
            app = FastAPI()

            async def token(value: str = Depends(make_csrf_token_dependency(**options))) -> dict[str, str]:
                """Answer the token the dependency returned."""
                return {"token": value}

            app.add_api_route("/token", token, methods=["GET"])
            client = TestClient(app)
            for cookie in CSRF_DEPENDENCY_COOKIES:
                headers_sent: dict[str, str] = {} if cookie is None else {"cookie": cookie}
                response = client.get("/token", headers=headers_sent)
                dependency.append(
                    {
                        "configuration": configuration,
                        "options": options,
                        "cookie": cookie,
                        "status": response.status_code,
                        "set_cookie": response.headers.get_list("set-cookie"),
                        "body": response.json(),
                    }
                )

    return {
        "minted_token": MINTED_TOKEN,
        "token_lengths": {str(n): len(generate_csrf_token(n)) for n in (0, 1, 2, 3, 16, 32, 64)},
        "default_token_length": len(generate_csrf_token()),
        "middleware": middleware,
        "dependency": dependency,
    }


def _honeypot_app(store: Any, options: dict[str, Any]) -> FastAPI:
    """An app with a catch-all route behind the honeypot.

    Args:
        store (Any): The ban store.
        options (dict[str, Any]): Middleware keyword arguments.

    Returns:
        FastAPI: The guarded app.
    """
    app: FastAPI = FastAPI()

    async def catch_all(request: Request) -> PlainTextResponse:
        """Answer the path the app saw."""
        return PlainTextResponse(f"served {request.url.path}")

    app.add_api_route("/{rest:path}", catch_all, methods=["GET"])
    app.add_middleware(HoneypotBanMiddleware, store=store, **options)
    return app


def _honeypot_requests(store: Any, options: dict[str, Any], requests: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Send ``requests`` in order to one app.

    Args:
        store (Any): The ban store.
        options (dict[str, Any]): Middleware keyword arguments.
        requests (list[dict[str, Any]]): Paths and IPs.

    Returns:
        list[dict[str, Any]]: Each request with its answer.
    """
    client: TestClient = TestClient(_honeypot_app(store, options), raise_server_exceptions=False)
    recorded: list[dict[str, Any]] = []
    for request in requests:
        headers: dict[str, str] = {} if request["ip"] is None else {"x-real-ip": request["ip"]}
        response = client.get(request["path"], headers=headers)
        recorded.append({**request, **_answer(response)})
    return recorded


async def _memory_store_expiry() -> list[dict[str, Any]]:
    """Read and write a ``MemoryBanStore`` under a frozen clock.

    Returns:
        list[dict[str, Any]]: Each step with the clock and the answer.
    """
    store: MemoryBanStore = MemoryBanStore()
    steps: list[dict[str, Any]] = []
    plan: list[tuple[float, str, str, int]] = [
        (1000.0, "ban", "1.1.1.1", 10),
        (1000.0, "is_banned", "1.1.1.1", 0),
        (1000.0, "is_banned", "2.2.2.2", 0),
        (1009.5, "is_banned", "1.1.1.1", 0),
        (1010.0, "is_banned", "1.1.1.1", 0),
        (1010.0, "ban", "1.1.1.1", 0),
        (1010.0, "is_banned", "1.1.1.1", 0),
        (1010.0, "ban", "1.1.1.1", 5),
        (1012.0, "ban", "1.1.1.1", 1),
        (1013.5, "is_banned", "1.1.1.1", 0),
    ]
    for now, action, ip, ttl in plan:
        with mock.patch.object(honeypot_module.time, "time", return_value=now):
            if action == "ban":
                await store.ban(ip, ttl_seconds=ttl, reason="/.env")
                steps.append({"at": now, "action": action, "ip": ip, "ttl_seconds": ttl})
            else:
                banned: bool = await store.is_banned(ip)
                steps.append({"at": now, "action": action, "ip": ip, "banned": banned})
    return steps


def record_honeypot() -> dict[str, Any]:
    """Run every honeypot case.

    Returns:
        dict[str, Any]: Sources, matches, scenarios, expiry and failure cases.
    """
    middleware: HoneypotBanMiddleware = HoneypotBanMiddleware(FastAPI(), store=MemoryBanStore())
    scenarios: list[dict[str, Any]] = []
    for configuration, options in HONEYPOT_CONFIGURATIONS.items():
        store: RecordingStore = RecordingStore()
        requests: list[dict[str, Any]] = _honeypot_requests(store, options, HONEYPOT_REQUESTS)
        scenarios.append(
            {"configuration": configuration, "options": {**options}, "requests": requests, "bans": store.calls}
        )
    divergent_store: RecordingStore = RecordingStore()
    divergent: list[dict[str, Any]] = _honeypot_requests(
        divergent_store, HONEYPOT_CONFIGURATIONS["defaults"], HONEYPOT_DIVERGENT_REQUESTS
    )
    failing: list[dict[str, Any]] = _honeypot_requests(
        FailingStore(),
        HONEYPOT_CONFIGURATIONS["defaults"],
        [{"path": "/api/users", "ip": "203.0.113.1"}, {"path": "/.env", "ip": "203.0.113.1"}, {"path": "/api/users", "ip": "203.0.113.1"}],
    )
    return {
        "path_sources": list(honeypot_module._HONEYPOT_SOURCES),
        "query_sources": list(honeypot_module._HONEYPOT_QUERY_SOURCES),
        "matches": [{"target": target, "matches": middleware.matches(target)} for target in HONEYPOT_TARGETS],
        "scenarios": scenarios,
        "divergent": {"requests": divergent, "bans": divergent_store.calls},
        "failing_store": failing,
        "memory_store": asyncio.run(_memory_store_expiry()),
    }


async def _graceful_scenario() -> list[dict[str, Any]]:
    """Drain with one request held in flight.

    Returns:
        list[dict[str, Any]]: Each step with what it observed.
    """
    shutdown: GracefulShutdownMiddleware = GracefulShutdownMiddleware(
        drain_timeout=0.05,
        retry_after=7,
        exempt_paths=("/health",),
        exempt_prefixes=("/api/sse",),
    )
    release: asyncio.Event = asyncio.Event()
    app: FastAPI = FastAPI()

    async def work() -> PlainTextResponse:
        """Answer at once."""
        return PlainTextResponse("done")

    async def slow() -> PlainTextResponse:
        """Answer once released."""
        await release.wait()
        return PlainTextResponse("slow done")

    for path in ("/work", "/health", "/health/deep", "/api/sse/stream"):
        app.add_api_route(path, work, methods=["GET"])
    app.add_api_route("/slow", slow, methods=["GET"])
    app.add_middleware(BaseHTTPMiddleware, dispatch=shutdown.dispatch)

    steps: list[dict[str, Any]] = []

    def state(step: str, **extra: Any) -> None:
        """Append the helper's state after ``step``."""
        steps.append(
            {"step": step, "in_flight": shutdown.in_flight, "is_draining": shutdown.is_draining, **extra}
        )

    def answer(response: httpx.Response) -> dict[str, Any]:
        """The compared parts of a response, with the drain headers."""
        return {
            **_answer(response),
            "retry_after": response.headers.get("retry-after"),
            "connection": response.headers.get("connection"),
        }

    transport: httpx.ASGITransport = httpx.ASGITransport(app=app)
    async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
        state("start")
        state("request", path="/work", response=answer(await client.get("/work")))
        state("wait idle", drained=await shutdown.wait_drained())
        held: asyncio.Task[httpx.Response] = asyncio.create_task(client.get("/slow"))
        while shutdown.in_flight == 0:
            await asyncio.sleep(0)
        state("held /slow")
        shutdown.begin_drain()
        state("begin_drain")
        shutdown.begin_drain()
        state("begin_drain again")
        for path in ("/work", "/health", "/health/deep", "/api/sse/stream", "/missing"):
            state("request", path=path, response=answer(await client.get(path)))
        state("wait with /slow held", drained=await shutdown.wait_drained())
        release.set()
        state("released /slow", path="/slow", response=answer(await held))
        state("wait after release", drained=await shutdown.wait_drained())
    return steps


def record_graceful() -> dict[str, Any]:
    """Run the drain scenario and record the defaults.

    Returns:
        dict[str, Any]: Defaults and steps.
    """
    defaults: GracefulShutdownMiddleware = GracefulShutdownMiddleware()
    return {
        "defaults": {"drain_timeout": defaults.drain_timeout, "retry_after": defaults.retry_after},
        "steps": asyncio.run(_graceful_scenario()),
    }


def record_guards() -> dict[str, Any]:
    """Record the three guards.

    Returns:
        dict[str, Any]: ``csrf``, ``honeypot`` and ``graceful``.
    """
    return {"csrf": record_csrf(), "honeypot": record_honeypot(), "graceful": record_graceful()}
