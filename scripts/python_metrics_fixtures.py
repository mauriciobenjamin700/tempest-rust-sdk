"""Record the Python Prometheus metrics for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/metrics.json``. Both clocks are
scripted: ``time.time()`` of ``prometheus_client`` (the ``_created``
series) returns ``CREATED_START + CREATED_STEP * n`` on its n-th call, and
``time.perf_counter()`` of the middleware returns ``PERF_START +
PERF_STEP * n``. The Rust tests replay the same clocks.

- ``http``: requests to an app with ``PrometheusMiddleware`` and an open
  ``/metrics``, then a second app whose ``/internal/metrics`` is gated by
  ``make_token_dependency``; status, headers and body of each answer.
- ``business``: the exposition of a registry filled through
  ``BusinessMetrics`` (labels to escape, odd names, Go float formatting).
- ``errors``: the ``ValueError`` text of every refused declaration or use.
"""

from collections.abc import Callable, Iterator
from contextlib import contextmanager
from typing import Any

import prometheus_client.metrics
from fastapi import FastAPI, Response
from fastapi.testclient import TestClient
from prometheus_client import generate_latest

import tempest_fastapi_sdk.api.routers.metrics as sdk_metrics
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.api import (
    BusinessMetrics,
    PrometheusMiddleware,
    make_prometheus_registry,
    make_prometheus_router,
    make_token_dependency,
)

CREATED_START: float = 1765065600.0
CREATED_STEP: float = 0.25
PERF_START: float = 10.0
PERF_STEP: float = 0.0375

REQUESTS: list[tuple[str, str]] = [
    ("GET", "/items"),
    ("GET", "/items/1"),
    ("GET", "/items/2"),
    ("POST", "/items"),
    ("GET", "/missing"),
    ("PROPFIND", "/items"),
    ("GET", "/fail"),
    ("GET", "/boom"),
    ("GET", "/metrics"),
    ("GET", "/metrics"),
]
"""Requests to the open app, in order."""

GATED_REQUESTS: list[tuple[str, str, dict[str, str]]] = [
    ("GET", "/internal/metrics", {}),
    ("GET", "/internal/metrics", {"X-Token": "wrong"}),
    ("GET", "/items", {}),
    ("GET", "/internal/metrics", {"X-Token": "scrape"}),
]
"""Requests to the gated app, in order."""

GO_VALUES: list[float] = [
    0.1 + 0.2,
    1e-7,
    -0.0,
    123456.0,
    1234567.0,
    1e16,
    float("nan"),
    float("-inf"),
    1765065600.123,
    1e7,
]
"""Values of the ``values`` gauge, one series each."""


class _Clock:
    """A scripted replacement for the ``time`` module."""

    def __init__(self) -> None:
        """Start both counters at zero."""
        self.created_calls: int = 0
        self.perf_calls: int = 0

    def time(self) -> float:
        """The next ``_created`` stamp.

        Returns:
            float: ``CREATED_START + CREATED_STEP * n``.
        """
        value = CREATED_START + CREATED_STEP * self.created_calls
        self.created_calls += 1
        return value

    def perf_counter(self) -> float:
        """The next monotonic reading.

        Returns:
            float: ``PERF_START + PERF_STEP * n``.
        """
        value = PERF_START + PERF_STEP * self.perf_calls
        self.perf_calls += 1
        return value


@contextmanager
def scripted_clocks() -> Iterator[_Clock]:
    """Swap the ``time`` module of both libraries for a scripted clock.

    Yields:
        _Clock: The clock in use.
    """
    clock = _Clock()
    saved_metrics, saved_sdk = prometheus_client.metrics.time, sdk_metrics.time
    prometheus_client.metrics.time = clock  # type: ignore[assignment]
    sdk_metrics.time = clock  # type: ignore[assignment]
    try:
        yield clock
    finally:
        prometheus_client.metrics.time = saved_metrics
        sdk_metrics.time = saved_sdk


def answer(response: Any) -> dict[str, Any]:
    """One response as JSON.

    Args:
        response (Any): The ``httpx`` response.

    Returns:
        dict[str, Any]: Status, the headers the contract compares and body.
    """
    return {
        "status": response.status_code,
        "content_type": response.headers.get("content-type"),
        "content_length": response.headers.get("content-length"),
        "cache_control": response.headers.get("cache-control"),
        "body": response.text,
    }


def record_http() -> dict[str, Any]:
    """The open app, then the gated one, each on its own registry.

    Returns:
        dict[str, Any]: Every answer, in order.
    """
    with scripted_clocks():
        registry = make_prometheus_registry()
        app = FastAPI()

        @app.get("/items")
        async def items() -> dict[str, bool]:
            """List."""
            return {"ok": True}

        @app.get("/items/{item_id}")
        async def item(item_id: int) -> dict[str, int]:
            """Detail."""
            return {"id": item_id}

        @app.get("/fail")
        async def fail() -> Response:
            """Unavailable."""
            return Response(status_code=503)

        @app.get("/boom")
        async def boom() -> Response:
            """Raise before answering, so the middleware's ``finally`` keeps ``500``.

            Raises:
                RuntimeError: Always.
            """
            raise RuntimeError("boom")

        app.include_router(make_prometheus_router(registry=registry))
        app.add_middleware(PrometheusMiddleware, registry=registry)
        client = TestClient(app, raise_server_exceptions=False)
        open_answers = [answer(client.request(method, path)) for method, path in REQUESTS]

    with scripted_clocks():
        registry = make_prometheus_registry()
        gated = FastAPI()
        register_exception_handlers(gated)

        @gated.get("/items")
        async def gated_items() -> dict[str, bool]:
            """List."""
            return {"ok": True}

        gated.include_router(
            make_prometheus_router(
                registry=registry,
                path="/internal/metrics",
                dependencies=[make_token_dependency("scrape")],
            )
        )
        gated.add_middleware(PrometheusMiddleware, registry=registry, latency_buckets=(0.01, 0.1))
        client = TestClient(gated, raise_server_exceptions=False)
        gated_answers = [
            {"headers": headers, **answer(client.request(method, path, headers=headers))}
            for method, path, headers in GATED_REQUESTS
        ]
    return {
        "open": [{"method": m, "path": p, **a} for (m, p), a in zip(REQUESTS, open_answers, strict=True)],
        "gated": [{"method": m, "path": p, **a} for (m, p, _), a in zip(GATED_REQUESTS, gated_answers, strict=True)],
    }


def record_business() -> str:
    """Fill a registry through ``BusinessMetrics`` and expose it.

    Returns:
        str: ``generate_latest`` of the registry.
    """
    with scripted_clocks():
        registry = make_prometheus_registry()
        shop = BusinessMetrics(registry, namespace="shop")
        orders = shop.counter("orders_total", "Orders placed", labelnames=["status"])
        orders.labels("paid").inc()
        orders.labels("paid").inc()
        orders.labels("refunded").inc(2.5)
        assert shop.counter("orders_total", "ignored") is orders
        orders.labels("paid").inc()
        depth = shop.gauge("queue_depth", "Queue depth")
        depth.set(7)
        depth.inc(2)
        depth.dec(0.5)
        jobs = shop.histogram("job_seconds", "Job duration", labelnames=["queue"], buckets=[0.1, 1, 10])
        jobs.labels("default").observe(0.05)
        jobs.labels("default").observe(0.5)
        jobs.labels("bulk").observe(20)
        BusinessMetrics(registry).counter("plain", "Plain \\ counter\nsecond line").inc()
        shop.counter("empty", "Never used", labelnames=["x"])
        escaped = shop.gauge("escaped", "Escaped labels", labelnames=["value"])
        escaped.labels('a"b\\c\nd').set(1e20)
        escaped.labels("çã").set(-2)
        shop.histogram("negative", "Negative first bucket", buckets=[-1.0, 1.0]).observe(0.5)
        shop.histogram("defaults", "Default buckets").observe(0.3)
        shop.gauge("ünits-x", "Odd name").set(1)
        shop.gauge("labelled", "Odd label", labelnames=["my-label", "9lives"]).labels("v", "w").set(3)
        values = shop.gauge("values", "Go floats", labelnames=["index"])
        for index, value in enumerate(GO_VALUES):
            values.labels(str(index)).set(value)
        return generate_latest(registry).decode("utf-8")


def record_errors() -> list[dict[str, str]]:
    """Every refused declaration or use, each on a fresh registry.

    Returns:
        list[dict[str, str]]: The case name and the ``ValueError`` text.
    """
    def labelled() -> Any:
        return BusinessMetrics(make_prometheus_registry()).counter("orders", "o", labelnames=["status"])

    def duplicate() -> None:
        registry = make_prometheus_registry()
        BusinessMetrics(registry).counter("dup", "d")
        BusinessMetrics(registry).gauge("dup", "d")

    cases: dict[str, Callable[[], Any]] = {
        "negative_increment": lambda: labelled().labels("paid").inc(-1),
        "unsorted_buckets": lambda: BusinessMetrics(make_prometheus_registry()).histogram("h", "h", buckets=[1, 0.5]),
        "one_bucket": lambda: BusinessMetrics(make_prometheus_registry()).histogram("h", "h", buckets=[float("inf")]),
        "reserved_le": lambda: BusinessMetrics(make_prometheus_registry()).histogram("h", "h", labelnames=["le"]),
        "reserved_dunder": lambda: BusinessMetrics(make_prometheus_registry()).counter("c", "c", labelnames=["__x"]),
        "missing_label_values": lambda: labelled().inc(),
        "labels_on_unlabelled": lambda: BusinessMetrics(make_prometheus_registry()).counter("plain", "p").labels("x"),
        "label_count": lambda: labelled().labels("a", "b"),
        "chained_labels": lambda: labelled().labels("paid").labels("x"),
        "duplicate": duplicate,
        "empty_name": lambda: BusinessMetrics(make_prometheus_registry()).counter("", "e"),
        "total_only": lambda: BusinessMetrics(make_prometheus_registry()).counter("_total", "e"),
    }
    recorded: list[dict[str, str]] = []
    for name, case in cases.items():
        try:
            case()
        except ValueError as failure:
            recorded.append({"case": name, "error": str(failure)})
        else:
            raise AssertionError(f"{name} was accepted")
    return recorded


def record_metrics() -> dict[str, Any]:
    """Record every group.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "clocks": {
            "created_start": CREATED_START,
            "created_step": CREATED_STEP,
            "perf_start": PERF_START,
            "perf_step": PERF_STEP,
        },
        "go_values": [repr(value) for value in GO_VALUES],
        "http": record_http(),
        "business": record_business(),
        "errors": record_errors(),
    }
