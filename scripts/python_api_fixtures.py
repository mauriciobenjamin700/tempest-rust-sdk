"""Record the Python SDK's HTTP layer as fixtures for the Rust ``api`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/api.json``. Every case sends one
request to a real FastAPI app built with the SDK and records the status, the
headers the SDK owns and the raw body.
"""

from typing import Any

from fastapi import FastAPI, HTTPException
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import (
    ConflictException,
    NotFoundException,
    RequestIDMiddleware,
    default_message_catalog,
    make_health_router,
    make_locale_resolver,
    register_exception_handlers,
)

RECORDED_HEADERS: tuple[str, ...] = ("x-request-id", "allow", "content-type", "retry-after")
"""Response headers compared by the Rust tests."""

FIXED_ID: str = "req-42"
"""A valid inbound ``X-Request-ID``, so bodies that carry it are stable."""


async def _healthy() -> bool:
    """A check that always passes.

    Returns:
        bool: Always ``True``.
    """
    return True


async def _broken() -> bool:
    """A check that always fails by raising.

    Returns:
        bool: Never returns.

    Raises:
        RuntimeError: Always.
    """
    raise RuntimeError("cache down")


def build_app(*, localized: bool, failing: bool) -> FastAPI:
    """Build the app every case runs against.

    Args:
        localized (bool): Register the handlers with the built-in catalog,
            the query/state locale resolver and ``envelope_client_errors``.
        failing (bool): Make the ``cache`` readiness check fail.

    Returns:
        FastAPI: The configured app.
    """
    app: FastAPI = FastAPI()
    app.add_middleware(RequestIDMiddleware)
    if localized:
        register_exception_handlers(
            app,
            catalog=default_message_catalog(),
            locale_resolver=make_locale_resolver(),
            envelope_client_errors=True,
        )
    else:
        register_exception_handlers(app)
    app.include_router(
        make_health_router(checks={"cache": _broken if failing else _healthy}, version="1.2.3")
    )

    @app.get("/items/{item_id}")
    async def get_item(item_id: str) -> dict[str, str]:
        """Find an item, or raise ``NotFoundException``.

        Args:
            item_id (str): The item id; only ``"1"`` exists.

        Returns:
            dict[str, str]: The item.

        Raises:
            NotFoundException: Any other id.
        """
        if item_id != "1":
            raise NotFoundException("Item not found", details={"item_id": item_id})
        return {"id": item_id}

    @app.get("/conflict")
    async def conflict() -> None:
        """Raise a conflict with a field and headers.

        Raises:
            ConflictException: Always.
        """
        raise ConflictException(details={"sku": "A-1"}, field="sku")

    @app.get("/boom")
    async def boom() -> None:
        """Fail with an exception the SDK does not model.

        Raises:
            RuntimeError: Always.
        """
        raise RuntimeError("secret detail")

    @app.get("/bad-request")
    async def bad_request() -> None:
        """Raise a bare ``HTTPException`` without a detail.

        Raises:
            HTTPException: Always, 400.
        """
        raise HTTPException(status_code=400)

    @app.get("/down")
    async def down() -> None:
        """Raise a bare 5xx ``HTTPException``.

        Raises:
            HTTPException: Always, 503.
        """
        raise HTTPException(status_code=503)

    return app


API_CASES: list[dict[str, Any]] = [
    {"name": "found", "method": "GET", "path": "/items/1"},
    {"name": "app_exception", "method": "GET", "path": "/items/7"},
    {"name": "conflict_field", "method": "GET", "path": "/conflict"},
    {"name": "unhandled", "method": "GET", "path": "/boom"},
    {"name": "bare_status", "method": "GET", "path": "/bad-request"},
    {"name": "bare_server_status", "method": "GET", "path": "/down"},
    {"name": "no_route", "method": "GET", "path": "/missing"},
    {"name": "wrong_method", "method": "POST", "path": "/conflict"},
    {"name": "liveness", "method": "GET", "path": "/health/liveness"},
    {"name": "readiness", "method": "GET", "path": "/health/readiness"},
    {"name": "readiness_failing", "method": "GET", "path": "/health/readiness", "failing": True},
    {"name": "localized_app_exception", "method": "GET", "path": "/conflict", "localized": True,
     "headers": {"Accept-Language": "pt-BR,en;q=0.5"}},
    {"name": "localized_no_route", "method": "GET", "path": "/missing", "localized": True,
     "headers": {"Accept-Language": "pt-BR"}},
    {"name": "localized_by_query", "method": "GET", "path": "/missing?lang=en-US", "localized": True,
     "headers": {"Accept-Language": "pt-BR"}},
    {"name": "localized_wrong_method", "method": "POST", "path": "/conflict", "localized": True,
     "headers": {"Accept-Language": "pt-BR"}},
    {"name": "localized_bare_status", "method": "GET", "path": "/bad-request", "localized": True,
     "headers": {"Accept-Language": "pt-BR"}},
    {"name": "localized_bare_server_status", "method": "GET", "path": "/down", "localized": True,
     "headers": {"Accept-Language": "pt-BR"}},
    {"name": "localized_unhandled", "method": "GET", "path": "/boom", "localized": True,
     "headers": {"Accept-Language": "pt-BR"}},
    {"name": "localized_unsupported", "method": "GET", "path": "/items/7", "localized": True,
     "headers": {"Accept-Language": "fr"}},
    {"name": "localized_with_details", "method": "GET", "path": "/items/7", "localized": True,
     "headers": {"Accept-Language": "pt-BR"}},
    {"name": "invalid_request_id", "method": "GET", "path": "/items/1",
     "headers": {"X-Request-ID": "has space"}, "generated_id": True},
    {"name": "missing_request_id", "method": "GET", "path": "/items/1", "headers": {"X-Request-ID": None},
     "generated_id": True},
    {"name": "long_request_id", "method": "GET", "path": "/items/1", "headers": {"X-Request-ID": "a" * 129},
     "generated_id": True},
    {"name": "unhandled_generated_id", "method": "GET", "path": "/boom", "headers": {"X-Request-ID": None},
     "generated_id": True},
    {"name": "edge_request_id", "method": "GET", "path": "/items/1",
     "headers": {"X-Request-ID": "A-z_0.9:+/=" + "b" * 117}},
]
"""Every request recorded. ``X-Request-ID`` defaults to :data:`FIXED_ID`;
``None`` drops the header."""


def _send(client: TestClient, case: dict[str, Any]) -> dict[str, Any]:
    """Send one case and record what the SDK answered.

    Args:
        client (TestClient): Client of the case's app.
        case (dict[str, Any]): An entry of :data:`API_CASES`.

    Returns:
        dict[str, Any]: The case with ``status``, ``headers`` and ``body``.
    """
    headers: dict[str, str] = {"X-Request-ID": FIXED_ID}
    for name, value in case.get("headers", {}).items():
        if value is None:
            headers.pop(name, None)
        else:
            headers[name] = value
    response = client.request(case["method"], case["path"], headers=headers)
    recorded: dict[str, Any] = {
        key: value for key, value in case.items() if key not in {"headers"}
    }
    recorded["request_headers"] = headers
    recorded["status"] = response.status_code
    recorded["headers"] = {
        name: response.headers.get(name) for name in RECORDED_HEADERS
    }
    body: str = response.content.decode()
    if case.get("generated_id"):
        body = body.replace(response.headers["x-request-id"], "<uuid4>")
        recorded["headers"]["x-request-id"] = "<uuid4>"
    recorded["body"] = body
    return recorded


def record_api() -> dict[str, Any]:
    """Record every case of :data:`API_CASES`.

    Returns:
        dict[str, Any]: ``{"cases": [...]}``.
    """
    clients: dict[tuple[bool, bool], TestClient] = {}
    cases: list[dict[str, Any]] = []
    for case in API_CASES:
        key: tuple[bool, bool] = (bool(case.get("localized")), bool(case.get("failing")))
        if key not in clients:
            clients[key] = TestClient(
                build_app(localized=key[0], failing=key[1]), raise_server_exceptions=False
            )
        cases.append(_send(clients[key], case))
    return {"cases": cases}
