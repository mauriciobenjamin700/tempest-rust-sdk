"""Record the Python ``BodySizeLimitMiddleware`` answers for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/body_size.json``. Each case sends a
body, declared by ``Content-Length`` or streamed chunked, to an app wrapped
by the middleware and records status, content type and body.
"""

from collections.abc import Iterator
from typing import Any

from fastapi import FastAPI, Request
from fastapi.responses import PlainTextResponse
from fastapi.testclient import TestClient

from tempest_fastapi_sdk.api import BodySizeLimitMiddleware

CASES: list[dict[str, Any]] = [
    {"name": "under the cap", "max_bytes": 10, "path": "/echo", "size": 5, "chunked": False},
    {"name": "exactly the cap", "max_bytes": 10, "path": "/echo", "size": 10, "chunked": False},
    {"name": "declared over the cap", "max_bytes": 10, "path": "/echo", "size": 11, "chunked": False},
    {"name": "streamed over the cap", "max_bytes": 10, "path": "/echo", "size": 25, "chunked": True},
    {"name": "streamed under the cap", "max_bytes": 10, "path": "/echo", "size": 8, "chunked": True},
    {"name": "excluded prefix", "max_bytes": 10, "path": "/uploads/big", "size": 50, "chunked": False},
    {"name": "excluded prefix is textual", "max_bytes": 10, "path": "/uploads-legacy", "size": 50, "chunked": False},
    {"name": "disabled with zero", "max_bytes": 0, "path": "/echo", "size": 50, "chunked": False},
    {"name": "handler never reads the body", "max_bytes": 10, "path": "/ignore", "size": 25, "chunked": True},
    {"name": "declared over, handler never reads", "max_bytes": 10, "path": "/ignore", "size": 25, "chunked": False},
]
"""Every request, each against its own app."""


def build_app(max_bytes: int) -> FastAPI:
    """An app with routes that read, and that ignore, the body.

    Args:
        max_bytes (int): The cap.

    Returns:
        FastAPI: The wrapped app.
    """
    app: FastAPI = FastAPI()

    async def echo(request: Request) -> PlainTextResponse:
        """Answer the body length."""
        return PlainTextResponse(str(len(await request.body())))

    async def ignore() -> PlainTextResponse:
        """Answer without reading the body."""
        return PlainTextResponse("ignored")

    for path in ("/echo", "/uploads/big", "/uploads-legacy"):
        app.add_api_route(path, echo, methods=["POST"])
    app.add_api_route("/ignore", ignore, methods=["POST"])
    app.add_middleware(BodySizeLimitMiddleware, max_bytes=max_bytes, exclude_paths=("/uploads",))
    return app


def chunks(size: int) -> Iterator[bytes]:
    """Stream ``size`` bytes, five at a time.

    Args:
        size (int): Total bytes.

    Yields:
        bytes: The next chunk.
    """
    for start in range(0, size, 5):
        yield b"x" * min(5, size - start)


def record_body_size() -> dict[str, Any]:
    """Send every case.

    Returns:
        dict[str, Any]: The cases with the recorded answers.
    """
    recorded: list[dict[str, Any]] = []
    for case in CASES:
        client: TestClient = TestClient(build_app(case["max_bytes"]), raise_server_exceptions=False)
        content: bytes | Iterator[bytes] = (
            chunks(case["size"]) if case["chunked"] else b"x" * case["size"]
        )
        response = client.post(case["path"], content=content)
        recorded.append(
            {
                **case,
                "status": response.status_code,
                "content_type": response.headers.get("content-type"),
                "body": response.text,
            }
        )
    return {"cases": recorded}
