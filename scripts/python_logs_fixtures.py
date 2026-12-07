"""Record the Python log reader and ``make_logs_router`` for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/logs.json``. ``files`` is the log
directory every scenario starts from (text and modification time of each
file); the Rust tests write the same directory. Then:

- ``functions``: ``rotated_log_files``, ``resolve_log_files``,
  ``read_log_entries`` with filters and caps, and both exporters;
- ``construction``: the ``ValueError`` of every refused router;
- ``routers``: per router configuration, every request with status,
  ``Content-Type``, ``Cache-Control`` and body, plus the directory listing
  (name and size) after each ``DELETE``.
"""

import json
import os
import pathlib
import tempfile
from collections.abc import Iterator
from contextlib import contextmanager
from datetime import UTC, datetime
from typing import Any

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import ForbiddenException, register_exception_handlers
from tempest_fastapi_sdk.api.routers.logs import (
    make_logs_router,
    read_log_entries,
    render_entries_json,
    render_entries_markdown,
    resolve_log_files,
    rotated_log_files,
)


def _line(**record: Any) -> str:
    """One JSON log line, as the formatter writes it."""
    return json.dumps(record, ensure_ascii=False, separators=(",", ":"))


TRACEBACK: str = 'Traceback (most recent call last):\n  File "app.py", line 3, in run\nValueError: boom\n\n'

FILES: dict[str, dict[str, Any]] = {
    "info.log": {
        "mtime": 1_780_000_000,
        "text": "\n".join(
            [
                _line(timestamp="2026-05-31T10:00:00.000Z", level="INFO", logger="app", message="  Started  ", request_id="r-1", path="/a"),
                "",
                "not json",
                "[1, 2]",
                _line(timestamp="2026-05-31T10:05:00.000Z", level="INFO", logger="app.orders", message="Order placed", order_id=42, amount=10.5, tags=["x"], nested={"k": None}),
                _line(timestamp="2026-05-31T10:06:00+00:00", level="INFO", logger="app", message="Café com açúcar"),
            ]
        )
        + "\r\n"
        + _line(timestamp="2026-05-31T10:07:00.000Z", level="INFO", logger="app", message="carriage one")
        + "\r"
        + _line(timestamp="2026-05-31T10:08:00.000Z", level="INFO", logger="app", message="carriage two", request_id=None)
        + "\n",
    },
    "info.log.1": {
        "mtime": 1_770_000_000,
        "text": _line(timestamp="2026-05-30T09:00:00.000Z", level="INFO", logger="app", message="numbered backup") + "\n",
    },
    "info.log.2026-05-30": {
        "mtime": 1_770_000_000,
        "text": _line(timestamp="2026-05-30T08:00:00.000Z", level="INFO", logger="app", message="daily backup") + "\n"
        + _line(timestamp="2026-05-30T08:30:00.000Z", level="INFO", logger="app", message="daily backup two") + "\n",
    },
    "info.log.2026-05-29": {
        "mtime": 1_770_000_000,
        "text": _line(timestamp="2026-05-29T08:00:00.000Z", level="INFO", logger="app", message="older daily backup") + "\n",
    },
    "info.log.2026-05-30_13": {
        "mtime": 1_760_000_000,
        "text": _line(timestamp="2026-05-29T13:00:00.000Z", level="INFO", logger="app", message="hourly backup") + "\n",
    },
    "info.log.2026-05-30_13-05": {
        "mtime": 1_760_000_000,
        "text": _line(timestamp="2026-05-29T13:05:00.000Z", level="INFO", logger="app", message="minute backup") + "\n",
    },
    "info.log.gz": {"mtime": 1_790_000_000, "text": "ignored\n"},
    "info.log.swp": {"mtime": 1_790_000_000, "text": "ignored\n"},
    "error.log": {
        "mtime": 1_780_000_000,
        "text": _line(timestamp="2026-05-31T11:00:00.000Z", level="ERROR", logger="tempest_fastapi_sdk.api.handlers", message="Unhandled exception during GET /api/items", request_id="b1dd", path="/api/items", method="GET", status_code=500, http_500=True, exception=TRACEBACK) + "\n"
        + _line(timestamp="2026-05-31T11:30:00.000Z", level="ERROR", logger="app", message="Payment failed: BOOM", provider="pix", attempt=2) + "\n",
    },
    "500.log": {
        "mtime": 1_780_000_000,
        "text": _line(timestamp="2026-05-31T11:00:00.000Z", level="ERROR", logger="tempest_fastapi_sdk.api.handlers", message="Unhandled exception during GET /api/items", http_500=True) + "\n",
    },
    "warning.log": {
        "mtime": 1_780_000_000,
        "text": _line(timestamp="2026-05-31T09:00:00.000Z", level="  WARNING ", logger=" app ", message="Disk at 91%", exception="") + "\n",
    },
    "critical.log.1": {
        "mtime": 1_750_000_000,
        "text": _line(timestamp="2026-05-28T00:00:00.000Z", level="CRITICAL", logger="app", message="Only a backup") + "\n",
    },
}
"""The directory each scenario starts from. ``debug.log`` does not exist."""

TOKEN: str = "s3cret"

ROUTERS: dict[str, dict[str, Any]] = {
    "token": {"token_secret": f"  {TOKEN} ", "default_page_size": 2, "max_page_size": 3},
    "dependency": {"dependencies": True},
    "both": {"token_secret": TOKEN, "dependencies": True, "prefix": "/ops/logs", "header_name": "X-Ops"},
    "open": {"allow_unauthenticated": True, "max_records_per_file": 2},
}
"""Router configurations; ``dependencies`` adds the ``X-Role: admin`` check."""

AUTH: dict[str, str] = {"X-Token": TOKEN}

REQUESTS: dict[str, list[dict[str, Any]]] = {
    "token": [
        {"method": "GET", "url": "/logs", "headers": {}},
        {"method": "GET", "url": "/logs", "headers": {"X-Token": "wrong"}},
        {"method": "GET", "url": "/logs", "headers": AUTH},
        {"method": "GET", "url": "/logs?page=2", "headers": AUTH},
        {"method": "GET", "url": "/logs?page=3&page_size=10", "headers": AUTH},
        {"method": "GET", "url": "/logs?page=99", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=error&page_size=3", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=500", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=critical", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=debug", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=warning", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=bogus&page=0&page_size=abc", "headers": AUTH},
        {"method": "GET", "url": "/logs?q=CAF%C3%89", "headers": AUTH},
        {"method": "GET", "url": "/logs?q=boom&source=error", "headers": AUTH},
        {"method": "GET", "url": "/logs?q=&source=500", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=error&start=2026-05-31T11:10:00Z&end=2026-05-31T12:00:00%2B00:00", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=info&start=2026-05-31T10:05:00&page_size=3", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=info&end=2026-05-30&page_size=3", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=info&start=garbage", "headers": AUTH},
        {"method": "GET", "url": "/logs?page=2&page=1", "headers": AUTH},
        {"method": "DELETE", "url": "/logs?source=bogus", "headers": AUTH},
        {"method": "DELETE", "url": "/logs?source=info", "headers": {}},
        {"method": "DELETE", "url": "/logs?source=info", "headers": AUTH},
        {"method": "GET", "url": "/logs?source=info&page_size=3", "headers": AUTH},
        {"method": "DELETE", "url": "/logs?source=info&delete_backups=true", "headers": AUTH},
        {"method": "DELETE", "url": "/logs", "headers": AUTH},
        {"method": "GET", "url": "/logs", "headers": AUTH},
    ],
    "dependency": [
        {"method": "GET", "url": "/logs?source=500", "headers": {}},
        {"method": "GET", "url": "/logs?source=500", "headers": {"X-Token": TOKEN}},
        {"method": "GET", "url": "/logs?source=500", "headers": {"X-Role": "admin"}},
        {"method": "GET", "url": "/logs?source=nope", "headers": {}},
        {"method": "DELETE", "url": "/logs?source=error&delete_backups=1", "headers": {"X-Role": "admin"}},
    ],
    "both": [
        {"method": "GET", "url": "/ops/logs?source=500", "headers": {"X-Role": "admin"}},
        {"method": "GET", "url": "/ops/logs?source=500", "headers": {"X-Ops": TOKEN}},
        {"method": "GET", "url": "/ops/logs?source=500", "headers": {"X-Ops": TOKEN, "X-Role": "admin"}},
        {"method": "GET", "url": "/logs", "headers": {"X-Ops": TOKEN, "X-Role": "admin"}},
    ],
    "open": [
        {"method": "GET", "url": "/logs?source=info", "headers": {}},
        {"method": "GET", "url": "/logs?source=error", "headers": {}},
        {"method": "GET", "url": "/logs?source=critical", "headers": {}},
    ],
}
"""Requests per router, in order, against one copy of :data:`FILES`."""


def write_files(directory: pathlib.Path) -> None:
    """Write :data:`FILES` into ``directory``.

    Args:
        directory (pathlib.Path): The log directory.
    """
    for name, spec in FILES.items():
        path = directory / name
        path.write_bytes(spec["text"].encode("utf-8"))
        os.utime(path, (spec["mtime"], spec["mtime"]))


@contextmanager
def log_directory() -> Iterator[pathlib.Path]:
    """A fresh copy of :data:`FILES`.

    Yields:
        pathlib.Path: The directory.
    """
    with tempfile.TemporaryDirectory() as root:
        directory = pathlib.Path(root) / "logs"
        directory.mkdir()
        write_files(directory)
        yield directory


def listing(directory: pathlib.Path) -> list[list[Any]]:
    """Every file of ``directory`` and its size, by name.

    Args:
        directory (pathlib.Path): The log directory.

    Returns:
        list[list[Any]]: ``[name, size]`` pairs.
    """
    return [[path.name, path.stat().st_size] for path in sorted(directory.iterdir())]


async def require_admin(x_role: str | None = Header(default=None)) -> None:
    """The service's own check: ``X-Role: admin``.

    Raises:
        ForbiddenException: For any other role.
    """
    if x_role != "admin":
        raise ForbiddenException()


def build_router(directory: pathlib.Path, config: dict[str, Any]) -> Any:
    """``make_logs_router`` for one configuration.

    Args:
        directory (pathlib.Path): The log directory.
        config (dict[str, Any]): A :data:`ROUTERS` value.

    Returns:
        Any: The router.
    """
    options = {key: value for key, value in config.items() if key != "dependencies"}
    if config.get("dependencies"):
        options["dependencies"] = [require_admin]
    return make_logs_router(log_dir=str(directory), **options)


def record_routers() -> dict[str, list[dict[str, Any]]]:
    """Replay :data:`REQUESTS` against each router.

    Returns:
        dict[str, list[dict[str, Any]]]: The answers per router.
    """
    recorded: dict[str, list[dict[str, Any]]] = {}
    for name, config in ROUTERS.items():
        with log_directory() as directory:
            app = FastAPI()
            register_exception_handlers(app)
            app.include_router(build_router(directory, config))
            client = TestClient(app, raise_server_exceptions=False)
            answers: list[dict[str, Any]] = []
            for request in REQUESTS[name]:
                response = client.request(request["method"], request["url"], headers=request["headers"])
                answer: dict[str, Any] = {
                    **request,
                    "status": response.status_code,
                    "content_type": response.headers.get("content-type"),
                    "cache_control": response.headers.get("cache-control"),
                    "body": response.text,
                }
                if request["method"] == "DELETE":
                    answer["listing"] = listing(directory)
                answers.append(answer)
            recorded[name] = answers
    return recorded


def record_construction() -> list[dict[str, Any]]:
    """Every refused router.

    Returns:
        list[dict[str, Any]]: The keyword arguments and the error text.
    """
    cases: list[dict[str, Any]] = [
        {},
        {"token_secret": "   "},
        {"token_secret": "", "prefix": "/ops/logs", "header_name": "X-Ops"},
        {"log_dir": "", "allow_unauthenticated": True},
        {"log_dir": "  ", "token_secret": TOKEN},
    ]
    recorded: list[dict[str, Any]] = []
    for kwargs in cases:
        try:
            make_logs_router(**kwargs)
        except ValueError as failure:
            recorded.append({"kwargs": kwargs, "error": str(failure)})
        else:
            raise AssertionError(f"{kwargs} was accepted")
    return recorded


def record_functions() -> dict[str, Any]:
    """The public functions under the router.

    Returns:
        dict[str, Any]: Their results on :data:`FILES`.
    """
    with log_directory() as directory:
        sources = ["all", "debug", "info", "warning", "error", "critical", "500"]
        reads: list[dict[str, Any]] = []
        for source, options in [
            ("all", {}),
            ("info", {"max_records_per_file": 3}),
            ("info", {"max_records_per_file": 6}),
            ("info", {"max_records_per_file": 7}),
            ("info", {"max_records_per_file": 0}),
            ("all", {"q": "BACKUP"}),
            ("all", {"start": "2026-05-31T09:00:00+00:00", "end": "2026-05-31T10:06:00+00:00"}),
        ]:
            arguments = {
                key: datetime.fromisoformat(value) if key in {"start", "end"} else value
                for key, value in options.items()
            }
            result = read_log_entries(directory, source, **arguments)
            reads.append({"source": source, "options": options, "entries": result.entries, "truncated": result.truncated})
        errors = read_log_entries(directory, "error").entries
        return {
            "rotated": {
                name: [path.name for path in rotated_log_files(directory / name)]
                for name in ["info.log", "critical.log", "debug.log", "error.log"]
            },
            "rotated_missing_directory": [path.name for path in rotated_log_files(directory / "nope" / "info.log")],
            "resolve": {
                source: {
                    "read": [path.name for path in resolve_log_files(directory, source)],
                    "clear": [path.name for path in resolve_log_files(directory, source, include_http_500=True)],
                }
                for source in sources
            },
            "reads": reads,
            "unset_read": read_log_entries("", "all").entries,
            "markdown": render_entries_markdown(errors, source="error", query="boom", truncated_from=10),
            "markdown_plain": render_entries_markdown(read_log_entries(directory, "warning").entries),
            "markdown_empty": render_entries_markdown([], query=""),
            "json": render_entries_json(errors),
            "json_empty": render_entries_json([]),
        }


def record_logs() -> dict[str, Any]:
    """Record every group.

    Returns:
        dict[str, Any]: The fixture.
    """
    assert datetime.now(UTC).year >= 2026
    return {
        "files": FILES,
        "functions": record_functions(),
        "construction": record_construction(),
        "routers": record_routers(),
    }
