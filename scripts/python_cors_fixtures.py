"""Record the Python SDK's CORS answers for the Rust ``api::CorsLayer`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/cors.json``. Each configuration is
applied with ``apply_cors`` to a FastAPI app with two routes; every request
records the status, the body and the CORS headers.
"""

from typing import Any

from fastapi import FastAPI
from fastapi.responses import PlainTextResponse
from fastapi.testclient import TestClient

from tempest_fastapi_sdk.api import apply_cors
from tempest_fastapi_sdk.settings import CORSSettings

RECORDED_HEADERS: tuple[str, ...] = (
    "access-control-allow-origin",
    "access-control-allow-credentials",
    "access-control-allow-methods",
    "access-control-allow-headers",
    "access-control-allow-private-network",
    "access-control-expose-headers",
    "access-control-max-age",
    "vary",
    "content-type",
)
"""Response headers compared by the Rust tests."""

CONFIGURATIONS: dict[str, dict[str, Any]] = {
    "defaults": {},
    "listed": {
        "CORS_ORIGINS": ["https://app.example.com"],
        "CORS_ALLOW_METHODS": ["GET", "POST"],
        "CORS_ALLOW_HEADERS": ["Authorization", "X-Custom"],
        "CORS_EXPOSE_HEADERS": ["X-Request-ID", "X-Total"],
        "CORS_MAX_AGE": 300,
    },
    "credentials": {
        "CORS_ORIGINS": ["https://app.example.com"],
        "CORS_ALLOW_CREDENTIALS": True,
    },
    "wildcard credentials": {"CORS_ALLOW_CREDENTIALS": True, "CORS_EXPOSE_HEADERS": []},
    "regex": {
        "CORS_ORIGINS": [],
        "CORS_ORIGIN_REGEX": r"https://(?!evil)[a-z0-9]+\.preview\.example\.com",
    },
}
"""``CORSSettings`` values per configuration."""

REQUESTS: list[dict[str, Any]] = [
    {"method": "GET", "path": "/items", "headers": {}},
    {"method": "GET", "path": "/items", "headers": {"Origin": "https://app.example.com"}},
    {"method": "GET", "path": "/items", "headers": {"Origin": "https://evil.example.org"}},
    {"method": "GET", "path": "/vary", "headers": {"Origin": "https://app.example.com"}},
    {"method": "GET", "path": "/vary", "headers": {"Origin": "https://evil.example.org"}},
    {"method": "GET", "path": "/items", "headers": {"Origin": "https://pr1.preview.example.com"}},
    {"method": "GET", "path": "/items", "headers": {"Origin": "https://evil.preview.example.com"}},
    {"method": "GET", "path": "/items", "headers": {"Origin": "https://pr1.preview.example.com.evil.net"}},
    {"method": "OPTIONS", "path": "/items", "headers": {"Origin": "https://app.example.com"}},
    {
        "method": "OPTIONS",
        "path": "/items",
        "headers": {"Origin": "https://app.example.com", "Access-Control-Request-Method": "GET"},
    },
    {
        "method": "OPTIONS",
        "path": "/items",
        "headers": {"Origin": "https://evil.example.org", "Access-Control-Request-Method": "GET"},
    },
    {
        "method": "OPTIONS",
        "path": "/items",
        "headers": {"Origin": "https://app.example.com", "Access-Control-Request-Method": "DELETE"},
    },
    {
        "method": "OPTIONS",
        "path": "/items",
        "headers": {
            "Origin": "https://app.example.com",
            "Access-Control-Request-Method": "POST",
            "Access-Control-Request-Headers": "authorization, X-Custom",
        },
    },
    {
        "method": "OPTIONS",
        "path": "/items",
        "headers": {
            "Origin": "https://app.example.com",
            "Access-Control-Request-Method": "POST",
            "Access-Control-Request-Headers": "X-Other",
        },
    },
    {
        "method": "OPTIONS",
        "path": "/items",
        "headers": {
            "Origin": "https://evil.example.org",
            "Access-Control-Request-Method": "PURGE",
            "Access-Control-Request-Headers": "X-Other",
            "Access-Control-Request-Private-Network": "true",
        },
    },
    {
        "method": "OPTIONS",
        "path": "/items",
        "headers": {"Origin": "https://pr1.preview.example.com", "Access-Control-Request-Method": "GET"},
    },
    {"method": "OPTIONS", "path": "/items", "headers": {"Access-Control-Request-Method": "GET"}},
]
"""The same requests against every configuration."""


def build_app(values: dict[str, Any]) -> FastAPI:
    """Build an app with ``apply_cors`` over ``values``.

    Args:
        values (dict[str, Any]): ``CORSSettings`` fields.

    Returns:
        FastAPI: The app.
    """
    app: FastAPI = FastAPI()

    @app.get("/items")
    async def items() -> PlainTextResponse:
        """A plain route."""
        return PlainTextResponse("ok")

    @app.get("/vary")
    async def vary() -> PlainTextResponse:
        """A route that sets its own ``Vary``."""
        return PlainTextResponse("ok", headers={"Vary": "Accept-Encoding"})

    apply_cors(app, CORSSettings.model_construct(**{**CORSSettings().model_dump(), **values}))
    return app


def record_cors() -> dict[str, Any]:
    """Run every request against every configuration.

    Returns:
        dict[str, Any]: The configurations and the recorded answers.
    """
    cases: list[dict[str, Any]] = []
    for name, values in CONFIGURATIONS.items():
        client: TestClient = TestClient(build_app(values))
        for request in REQUESTS:
            response = client.request(request["method"], request["path"], headers=request["headers"])
            cases.append(
                {
                    "configuration": name,
                    "request": request,
                    "status": response.status_code,
                    "body": response.text,
                    "headers": {
                        key: response.headers[key] for key in RECORDED_HEADERS if key in response.headers
                    },
                }
            )
    return {"configurations": CONFIGURATIONS, "cases": cases}
