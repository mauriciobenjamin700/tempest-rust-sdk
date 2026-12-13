"""Record the Python ``core.timing`` lines for the Rust ``core::Timed`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/timing.json``. ``perf_counter`` is
replaced in ``core.timing`` only, so each timed call takes exactly the
duration of its case, and the lines are rendered by ``JSONFormatter``.
"""

import asyncio
import re
import io
import logging
import types
from collections.abc import Iterator
from typing import Any

from fastapi import FastAPI
from fastapi.testclient import TestClient

from tempest_fastapi_sdk.api import AccessLogMiddleware
from tempest_fastapi_sdk.core import JSONFormatter
from tempest_fastapi_sdk.core import timing
from tempest_fastapi_sdk.core.timing import get_layer_timings, start_layer_timings, timed

from python_core_fixtures import normalize_line

TIMESTAMP_RE: re.Pattern[str] = re.compile(r'"timestamp": "[^"]*"')
"""The only per-run value of a timing line."""

CASES: list[dict[str, Any]] = [
    {"name": "ok", "layer": "service", "op": "create", "elapsed_ms": 12.3456, "error": None, "options": {}},
    {"name": "tie rounds to even", "layer": "service", "op": "get", "elapsed_ms": 0.0625, "error": None, "options": {}},
    {"name": "below threshold", "layer": "repository", "op": "list", "elapsed_ms": 2.0, "error": None, "options": {"threshold_ms": 5.0}},
    {"name": "at threshold", "layer": "repository", "op": "list", "elapsed_ms": 5.0, "error": None, "options": {"threshold_ms": 5.0}},
    {"name": "error below threshold", "layer": "repository", "op": "add", "elapsed_ms": 1.0, "error": "ValueError", "options": {"threshold_ms": 5.0}},
    {"name": "custom levels and logger", "layer": "controller", "op": "update", "elapsed_ms": 7.25, "error": "ValueError", "options": {"level": logging.DEBUG, "error_level": logging.WARNING, "logger_name": "svc.timing"}},
    {"name": "trimmed layer", "layer": "  external  ", "op": "call", "elapsed_ms": 100.0, "error": None, "options": {"level": logging.WARNING}},
]
"""One timed call per case."""

LAYER_CALLS: list[tuple[str, float]] = [("service", 1.5), ("repository", 0.25), ("service", 1.0), ("repository", 0.125)]
"""The timed calls of the access-log route, as (layer, duration in ms)."""


def _clock(steps: list[float]) -> types.SimpleNamespace:
    """A ``time`` stand-in whose ``perf_counter`` walks ``steps``.

    Args:
        steps (list[float]): The successive readings, in seconds.

    Returns:
        types.SimpleNamespace: The stand-in module.
    """
    readings: Iterator[float] = iter(steps)
    return types.SimpleNamespace(perf_counter=lambda: next(readings))


def _capture(logger_name: str) -> io.StringIO:
    """Route ``logger_name`` into a fresh buffer through ``JSONFormatter``.

    Args:
        logger_name (str): The logger.

    Returns:
        io.StringIO: The buffer.
    """
    sink: io.StringIO = io.StringIO()
    logger: logging.Logger = logging.getLogger(logger_name)
    logger.handlers.clear()
    logger.propagate = False
    logger.setLevel(logging.DEBUG)
    handler: logging.StreamHandler[io.StringIO] = logging.StreamHandler(sink)
    handler.setFormatter(JSONFormatter())
    logger.addHandler(handler)
    return sink


def _record_case(case: dict[str, Any]) -> dict[str, Any]:
    """Run one timed call and record its line and the accumulator.

    Args:
        case (dict[str, Any]): An entry of :data:`CASES`.

    Returns:
        dict[str, Any]: The case with the lines and the timings.
    """
    options: dict[str, Any] = case["options"]
    sink: io.StringIO = _capture(options.get("logger_name", "tempest.timing"))
    original: Any = timing.time
    timing.time = _clock([0.0, case["elapsed_ms"] / 1000.0])

    async def body() -> None:
        if case["error"] is not None:
            raise ValueError("boom")

    wrapped = timed(case["layer"], case["op"], **options)(body)

    async def scenario() -> dict[str, float] | None:
        start_layer_timings()
        try:
            await wrapped()
        except ValueError:
            pass
        return get_layer_timings()

    try:
        timings: dict[str, float] | None = asyncio.run(scenario())
    finally:
        timing.time = original
    return {
        **case,
        "lines": [
            TIMESTAMP_RE.sub('"timestamp": "<timestamp>"', line) for line in sink.getvalue().splitlines()
        ],
        "timings": [[layer, value] for layer, value in (timings or {}).items()],
    }


def _record_access() -> dict[str, Any]:
    """Record the access line of a request whose route records layer timings.

    Returns:
        dict[str, Any]: The calls and the normalized access lines, with and
        without ``include_layer_timings``.
    """
    lines: dict[str, list[str]] = {}
    for include in (True, False):
        app: FastAPI = FastAPI()

        @app.get("/work")
        async def work() -> dict[str, str]:
            for layer, duration in LAYER_CALLS:
                timing.record_layer_timing(layer, duration)
            return {"status": "ok"}

        app.add_middleware(AccessLogMiddleware, include_layer_timings=include)
        sink: io.StringIO = _capture("tempest.access")
        TestClient(app, client=("10.0.0.1", 5000)).get("/work")
        lines["with" if include else "without"] = [
            normalize_line(line) for line in sink.getvalue().splitlines()
        ]
    return {"calls": LAYER_CALLS, "lines": lines}


def record_timing() -> dict[str, Any]:
    """Record every timing case and the access-log summary.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {"cases": [_record_case(case) for case in CASES], "access": _record_access()}
