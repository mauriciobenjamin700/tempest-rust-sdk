"""Record the Python ``[otel]`` integration for the Rust ``otel`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/otel.json``. ``setup_tracing``
installs a process-wide tracer provider, and from then on FastAPI's own
telemetry traces every app of the process, so the recording runs in a child
process (this file as ``__main__``) and the other fixtures never see a span.

Covers ``api/tracing.py`` (resource, sampler, OTLP target, the request span of
the FastAPI instrumentation and the second call), the span of ``@timed`` and
the ``trace_id`` / ``span_id`` that ``JSONFormatter`` writes. Spans are caught
by an ``InMemorySpanExporter`` added to the returned provider; their random
ids are replaced by labels in order of appearance (``s0``, ``s1``...), and a
trace id is kept only when it came from a ``traceparent`` header.
"""

import io
import json
import logging
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

PARENT_TRACE_ID: str = "0af7651916cd43dd8448eb211c80319c"
"""The trace id of every valid ``traceparent`` below."""

PARENT_SPAN_ID: str = "b7ad6b7169203331"
"""The parent span id of every valid ``traceparent`` below."""

SAMPLED: str = f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01"
"""A valid, sampled ``traceparent``."""

TRACEPARENTS: list[str] = [
    SAMPLED,
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-00",
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-03",
    f" \t00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01 \t",
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01-extra",
    f"01-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01-extra",
    f"cc-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01",
    f"ff-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01",
    f"00-{PARENT_TRACE_ID.upper()}-{PARENT_SPAN_ID}-01",
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID.upper()}-01",
    f"00-{'0' * 32}-{PARENT_SPAN_ID}-01",
    f"00-{PARENT_TRACE_ID}-{'0' * 16}-01",
    f"00-abc-{PARENT_SPAN_ID}-01",
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-1",
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}",
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01\n",
    f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-01-" + "x" * 470,
    "garbage",
    "",
]
"""Headers for the propagator: valid, unsampled, padded, versioned, malformed."""

OTLP_ENDPOINTS: list[tuple[str, bool]] = [
    ("http://otel-collector:4317", True),
    ("http://otel-collector:4317", False),
    ("https://otel-collector:4317", True),
    ("https://otel-collector:4317/v1/traces", False),
    ("otel-collector:4317", True),
    ("otel-collector:4317", False),
    ("grpc://collector", True),
    ("localhost", False),
]
"""``(otlp_endpoint, insecure)`` pairs given to the OTLP exporter."""

SAMPLE_RATIOS: list[float] = [0.0, 0.25, 0.5, 1.0]
"""Ratios whose root decision is recorded for every :data:`SAMPLED_TRACE_IDS`."""

SAMPLED_TRACE_IDS: list[str] = [
    "00000000000000000000000000000000",
    "ffffffffffffffff0000000000000000",
    "00000000000000003fffffffffffffff",
    "00000000000000004000000000000000",
    "00000000000000007fffffffffffffff",
    "00000000000000008000000000000000",
    "0000000000000000fffffffffffffffe",
    "0000000000000000ffffffffffffffff",
]
"""Trace ids around the ``0.25`` and ``0.5`` bounds of ``TraceIdRatioBased``."""

INVALID_RATIOS: list[str] = ["-0.1", "1.5", "nan", "inf"]
"""``sample_ratio`` values ``setup_tracing`` refuses, as ``float()`` input."""

RESOURCES: list[dict[str, Any]] = [
    {"service_name": "svc", "resource_attributes": None},
    {"service_name": "svc", "resource_attributes": {"deployment.environment": "prod", "team": "core"}},
    {"service_name": "svc", "resource_attributes": {"service.name": "override"}},
    {"service_name": "svc", "resource_attributes": {"service.instance.id": "pod-1"}},
]
"""Arguments whose resource ``setup_tracing`` would build."""

REQUESTS: list[dict[str, Any]] = [
    {
        "name": "sampled parent, timed child and logs",
        "method": "GET",
        "path": "/items/7?x=1",
        "headers": {"host": "testserver", "user-agent": "ua", "traceparent": SAMPLED},
    },
    {
        "name": "unsampled parent records nothing",
        "method": "GET",
        "path": "/items/7",
        "headers": {"host": "testserver", "user-agent": "ua", "traceparent": f"00-{PARENT_TRACE_ID}-{PARENT_SPAN_ID}-00"},
    },
    {
        "name": "root span without traceparent",
        "method": "GET",
        "path": "/items/8",
        "headers": {"host": "testserver", "user-agent": "testclient"},
    },
    {
        "name": "malformed traceparent starts a new trace",
        "method": "GET",
        "path": "/items/9",
        "headers": {"host": "testserver", "user-agent": "testclient", "traceparent": f"00-{PARENT_TRACE_ID.upper()}-{PARENT_SPAN_ID}-01"},
    },
    {
        "name": "handled AppException is not an error span",
        "method": "GET",
        "path": "/missing",
        "headers": {"host": "testserver", "user-agent": "testclient"},
    },
    {
        "name": "unhandled exception",
        "method": "POST",
        "path": "/fail",
        "headers": {"host": "testserver", "user-agent": "testclient"},
    },
    {
        "name": "timed error",
        "method": "GET",
        "path": "/timed-error",
        "headers": {"host": "testserver", "user-agent": "testclient"},
    },
    {
        "name": "unmatched route",
        "method": "GET",
        "path": "/nope",
        "headers": {"host": "testserver", "user-agent": "testclient"},
    },
    {
        "name": "unknown method",
        "method": "PURGE",
        "path": "/nope",
        "headers": {"host": "testserver", "user-agent": "testclient"},
    },
    {
        "name": "decoded path and query, redacted signature",
        "method": "GET",
        "path": "/echo/a%20b?q=a%20b&sig=secret&empty=&x=1&x=2",
        "headers": {"host": "testserver", "user-agent": "testclient"},
    },
    {
        "name": "host header with port and credentials",
        "method": "GET",
        "path": "/echo/z",
        "headers": {"host": "user:pw@api.example.com:8443", "user-agent": "testclient"},
    },
    {
        "name": "bot user agent",
        "method": "GET",
        "path": "/echo/z",
        "headers": {"host": "testserver", "user-agent": "Mozilla/5.0 (compatible; Googlebot/2.1)"},
    },
    {
        "name": "synthetic test user agent",
        "method": "GET",
        "path": "/echo/z",
        "headers": {"host": "testserver", "user-agent": "AlwaysOn-Probe"},
    },
]
"""Requests through the instrumented app."""

TIMESTAMP_RE: re.Pattern[str] = re.compile(r'"timestamp": "[^"]*"')
"""The only per-run value of a log line besides the ids."""

DURATION_RE: re.Pattern[str] = re.compile(r'("duration_ms": )[0-9.e-]+|( (?:ok|error) )[0-9.]+ms')
"""The measured duration of a timing line."""


class Labels:
    """Replace random span ids by ``s0``, ``s1``... in order of appearance."""

    def __init__(self) -> None:
        """Start with no label given."""
        self.seen: dict[str, str] = {}

    def __call__(self, span_id: str) -> str:
        """Label ``span_id``.

        Args:
            span_id (str): A span id as 16 hex chars.

        Returns:
            str: Its label, or the id itself for the remote parent.
        """
        if span_id == PARENT_SPAN_ID:
            return span_id
        if span_id not in self.seen:
            self.seen[span_id] = f"s{len(self.seen)}"
        return self.seen[span_id]


def _trace_label(trace_id: str) -> str:
    """Keep the propagated trace id; anything else was generated.

    Args:
        trace_id (str): A trace id as 32 hex chars.

    Returns:
        str: The id, or ``"generated"``.
    """
    return trace_id if trace_id == PARENT_TRACE_ID else "generated"


def _span(span: Any, labels: Labels) -> dict[str, Any]:
    """Describe a finished span with labelled ids.

    Args:
        span (Any): A ``ReadableSpan``.
        labels (Labels): The labeller of the scenario.

    Returns:
        dict[str, Any]: Name, kind, scope, ids, attributes, status, events.
    """
    return {
        "name": span.name,
        "kind": span.kind.name,
        "scope": span.instrumentation_scope.name,
        "trace_id": _trace_label(f"{span.context.trace_id:032x}"),
        "span_id": labels(f"{span.context.span_id:016x}"),
        "parent_id": None if span.parent is None else labels(f"{span.parent.span_id:016x}"),
        "attributes": dict(span.attributes),
        "status": span.status.status_code.name,
        "status_description": span.status.description,
        "events": [
            {"name": event.name, "attributes": {k: v for k, v in event.attributes.items() if k != "exception.stacktrace"}}
            for event in span.events
        ],
    }


def _line(line: str, labels: Labels) -> dict[str, Any]:
    """Parse a JSON log line and label its ids.

    Args:
        line (str): A line of ``JSONFormatter``.
        labels (Labels): The labeller of the scenario.

    Returns:
        dict[str, Any]: The payload, without timestamp and duration.
    """
    payload: dict[str, Any] = json.loads(line)
    payload.pop("timestamp")
    payload.pop("duration_ms", None)
    payload["message"] = re.sub(r" [0-9.]+ms$", " <ms>", payload["message"])
    if "trace_id" in payload:
        payload["trace_id"] = _trace_label(payload["trace_id"])
        payload["span_id"] = labels(payload["span_id"])
    return payload


def _capture(logger_name: str) -> io.StringIO:
    """Route ``logger_name`` into a fresh buffer through ``JSONFormatter``.

    Args:
        logger_name (str): The logger.

    Returns:
        io.StringIO: The buffer.
    """
    from tempest_fastapi_sdk.core import JSONFormatter

    sink: io.StringIO = io.StringIO()
    logger: logging.Logger = logging.getLogger(logger_name)
    logger.handlers.clear()
    logger.propagate = False
    logger.setLevel(logging.DEBUG)
    handler: logging.StreamHandler[io.StringIO] = logging.StreamHandler(sink)
    handler.setFormatter(JSONFormatter())
    logger.addHandler(handler)
    return sink


def _record_targets() -> list[dict[str, Any]]:
    """Record where the OTLP exporter connects, and whether with TLS.

    Returns:
        list[dict[str, Any]]: One entry per :data:`OTLP_ENDPOINTS`.
    """
    from opentelemetry.exporter.otlp.proto.grpc.trace_exporter import OTLPSpanExporter

    cases: list[dict[str, Any]] = []
    for endpoint, insecure in OTLP_ENDPOINTS:
        exporter: OTLPSpanExporter = OTLPSpanExporter(endpoint=endpoint, insecure=insecure)
        cases.append({"endpoint": endpoint, "insecure": insecure, "target": exporter._endpoint, "tls": not exporter._insecure})
        exporter.shutdown()
    return cases


def _record_sampling() -> list[dict[str, Any]]:
    """Record the root decision of ``TraceIdRatioBased`` per ratio and id.

    Returns:
        list[dict[str, Any]]: ``ratio``, ``trace_id`` and ``sampled``.
    """
    from opentelemetry.sdk.trace.sampling import Decision, ParentBased, TraceIdRatioBased

    cases: list[dict[str, Any]] = []
    for ratio in SAMPLE_RATIOS:
        sampler: ParentBased = ParentBased(root=TraceIdRatioBased(ratio))
        for trace_id in SAMPLED_TRACE_IDS:
            result: Any = sampler.should_sample(None, int(trace_id, 16), "root")
            cases.append({"ratio": ratio, "trace_id": trace_id, "sampled": result.decision == Decision.RECORD_AND_SAMPLE})
    return cases


def _record_traceparents() -> list[dict[str, Any]]:
    """Record what the default propagator extracts from each header.

    Returns:
        list[dict[str, Any]]: The header and the remote span context, or
        ``None`` when the header is refused.
    """
    from opentelemetry import propagate, trace

    cases: list[dict[str, Any]] = []
    for header in TRACEPARENTS:
        context: Any = propagate.extract({"traceparent": header})
        span_context: Any = trace.get_current_span(context).get_span_context()
        extracted: dict[str, Any] | None = None
        if span_context.is_valid:
            extracted = {
                "trace_id": f"{span_context.trace_id:032x}",
                "span_id": f"{span_context.span_id:016x}",
                "sampled": span_context.trace_flags.sampled,
                "remote": span_context.is_remote,
            }
        cases.append({"traceparent": header, "context": extracted})
    return cases


def _record_resources() -> list[dict[str, Any]]:
    """Record the resource ``setup_tracing`` builds for each argument set.

    ``setup_tracing`` builds it only on the first call of the process, so
    the same two lines it runs are run here; the request scenarios check the
    first call itself. ``telemetry.sdk.*`` (language, version) and the
    random ``service.instance.id`` are reported by key only.

    Returns:
        list[dict[str, Any]]: The arguments and the resource attributes.
    """
    from opentelemetry.sdk.resources import Resource

    cases: list[dict[str, Any]] = []
    for case in RESOURCES:
        attributes: dict[str, Any] = {"service.name": case["service_name"]}
        if case["resource_attributes"]:
            attributes.update(case["resource_attributes"])
        resource: Resource = Resource.create(attributes)
        kept: dict[str, Any] = {}
        for key, value in resource.attributes.items():
            if key.startswith("telemetry.sdk."):
                continue
            if key == "service.instance.id" and value != "pod-1":
                kept[key] = "<uuid4>"
                continue
            kept[key] = value
        cases.append({**case, "attributes": kept})
    return cases


def _record_ratio_errors() -> list[dict[str, Any]]:
    """Record the ``ValueError`` of each refused ``sample_ratio``.

    Returns:
        list[dict[str, Any]]: The ratio (as text) and the message.
    """
    from fastapi import FastAPI

    from tempest_fastapi_sdk.api.tracing import setup_tracing

    cases: list[dict[str, Any]] = []
    for ratio in INVALID_RATIOS:
        try:
            setup_tracing(FastAPI(), service_name="svc", sample_ratio=float(ratio))
        except ValueError as exc:
            cases.append({"ratio": ratio, "error": str(exc)})
    return cases


def _record_console() -> dict[str, Any]:
    """Render one fixed span the way ``ConsoleSpanExporter`` prints it.

    The resource attributes are given in key order: the Rust SDK keeps them
    in a hash map and the Rust exporter prints them sorted.

    Returns:
        dict[str, Any]: The span's fields and the exact output.
    """
    from opentelemetry import trace
    from opentelemetry.sdk.resources import Resource
    from opentelemetry.sdk.trace import Event, ReadableSpan
    from opentelemetry.sdk.trace.export import ConsoleSpanExporter
    from opentelemetry.trace import SpanContext, SpanKind, Status, StatusCode, TraceFlags

    span_input: dict[str, Any] = {
        "name": "service.work",
        "trace_id": PARENT_TRACE_ID,
        "span_id": "00f067aa0ba902b7",
        "parent_id": PARENT_SPAN_ID,
        "kind": "INTERNAL",
        "start_time_ns": 1_700_000_000_123_456_000,
        "end_time_ns": 1_700_000_000_250_000_000,
        "attributes": {"tempest.layer": "service", "tempest.op": "work", "count": 3, "ratio": 0.5, "ok": True},
        "events": [{"name": "exception", "timestamp_ns": 1_700_000_000_200_000_000, "attributes": {"exception.type": "ValueError", "exception.message": "boom"}}],
        "status_description": "boom",
        "resource": {"deployment.environment": "test", "service.name": "svc"},
    }
    span: ReadableSpan = ReadableSpan(
        name=span_input["name"],
        context=SpanContext(int(span_input["trace_id"], 16), int(span_input["span_id"], 16), is_remote=False, trace_flags=TraceFlags(1)),
        parent=SpanContext(int(PARENT_TRACE_ID, 16), int(PARENT_SPAN_ID, 16), is_remote=True, trace_flags=TraceFlags(1)),
        resource=Resource(span_input["resource"]),
        attributes=span_input["attributes"],
        events=[Event(event["name"], event["attributes"], event["timestamp_ns"]) for event in span_input["events"]],
        kind=SpanKind.INTERNAL,
        status=Status(StatusCode.ERROR, span_input["status_description"]),
        start_time=span_input["start_time_ns"],
        end_time=span_input["end_time_ns"],
    )
    sink: io.StringIO = io.StringIO()
    ConsoleSpanExporter(out=sink).export([span])
    del trace
    return {"span": span_input, "output": sink.getvalue()}


def _build_app() -> Any:
    """The app every request scenario goes through.

    Returns:
        FastAPI: Exception handlers, two timed routes, a failing one.
    """
    from fastapi import FastAPI

    from tempest_fastapi_sdk import NotFoundException, register_exception_handlers
    from tempest_fastapi_sdk.core.timing import timed

    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    log: logging.Logger = logging.getLogger("svc")

    @timed("service", "work")
    async def work() -> int:
        log.info("inside")
        return 1

    @timed("service", "explode")
    async def explode() -> int:
        raise ValueError("kaboom")

    @app.get("/items/{item_id}")
    async def item(item_id: int) -> dict[str, int]:
        log.info("handler")
        await work()
        return {"id": item_id}

    @app.get("/missing")
    async def missing() -> None:
        raise NotFoundException("Item not found")

    @app.post("/fail")
    async def fail() -> None:
        raise RuntimeError("secret detail")

    @app.get("/timed-error")
    async def timed_error() -> dict[str, str]:
        try:
            await explode()
        except ValueError:
            return {"status": "recovered"}
        return {"status": "unreachable"}

    @app.get("/echo/{name}")
    async def echo(name: str) -> dict[str, str]:
        return {"name": name}

    return app


def _record_requests() -> dict[str, Any]:
    """Install tracing on the app and record every request scenario.

    Returns:
        dict[str, Any]: The first call's resource, the scenarios, a timed
        call outside any request and the second ``setup_tracing`` call.
    """
    import asyncio

    import opentelemetry.sdk.trace.export as export_module
    from fastapi import FastAPI
    from fastapi.testclient import TestClient
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

    from tempest_fastapi_sdk.api.tracing import setup_tracing
    from tempest_fastapi_sdk.core.timing import timed

    class QuietConsole(export_module.ConsoleSpanExporter):
        """The console exporter ``setup_tracing`` installs, writing nowhere."""

        def __init__(self) -> None:
            """Print to a buffer nobody reads."""
            super().__init__(out=io.StringIO())

    export_module.ConsoleSpanExporter = QuietConsole  # type: ignore[misc]
    app: FastAPI = _build_app()
    provider: Any = setup_tracing(
        app,
        service_name="svc",
        resource_attributes={"deployment.environment": "test"},
        instrument_httpx=False,
    )
    memory: InMemorySpanExporter = InMemorySpanExporter()
    provider.add_span_processor(SimpleSpanProcessor(memory))
    client: TestClient = TestClient(app, raise_server_exceptions=False, client=("10.0.0.1", 5000))
    svc_sink: io.StringIO = _capture("svc")
    timing_sink: io.StringIO = _capture("tempest.timing")
    scenarios: list[dict[str, Any]] = []
    for case in REQUESTS:
        memory.clear()
        svc_sink.truncate(0)
        svc_sink.seek(0)
        timing_sink.truncate(0)
        timing_sink.seek(0)
        response: Any = client.request(case["method"], case["path"], headers=case["headers"])
        labels: Labels = Labels()
        spans: list[Any] = list(memory.get_finished_spans())
        kept: list[Any] = [span for span in spans if not span.name.endswith((" http send", " http receive"))]
        scenarios.append(
            {
                **case,
                "status": response.status_code,
                "spans": [_span(span, labels) for span in kept],
                "asgi_event_spans": len(spans) - len(kept),
                "logs": [_line(line, labels) for line in svc_sink.getvalue().splitlines()],
                "timing_logs": [_line(line, labels) for line in timing_sink.getvalue().splitlines()],
            }
        )

    memory.clear()
    timing_sink.truncate(0)
    timing_sink.seek(0)

    @timed("repository", "list")
    async def standalone() -> int:
        logging.getLogger("svc").info("standalone")
        return 0

    svc_sink.truncate(0)
    svc_sink.seek(0)
    asyncio.run(standalone())
    labels = Labels()
    outside: dict[str, Any] = {
        "spans": [_span(span, labels) for span in memory.get_finished_spans()],
        "logs": [_line(line, labels) for line in svc_sink.getvalue().splitlines()],
        "timing_logs": [_line(line, labels) for line in timing_sink.getvalue().splitlines()],
    }

    other: FastAPI = FastAPI()

    @other.get("/ping")
    async def ping() -> dict[str, str]:
        return {"pong": "ok"}

    again: Any = setup_tracing(other, service_name="other", sample_ratio=0.0)
    memory.clear()
    TestClient(other).get("/ping")
    second_spans: list[Any] = [span for span in memory.get_finished_spans() if not span.name.endswith(" http send")]
    return {
        "first_resource": {
            key: value for key, value in provider.resource.attributes.items() if not key.startswith("telemetry.sdk.") and key != "service.instance.id"
        },
        "requests": scenarios,
        "timed_outside_request": outside,
        "second_call": {
            "same_provider": again is provider,
            "span_names": [span.name for span in second_spans],
            "service_name": second_spans[0].resource.attributes["service.name"] if second_spans else None,
        },
    }


def _collect() -> dict[str, Any]:
    """Build the whole fixture in this (child) process.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "otlp_targets": _record_targets(),
        "sampling": _record_sampling(),
        "traceparents": _record_traceparents(),
        "resources": _record_resources(),
        "invalid_ratios": _record_ratio_errors(),
        "console": _record_console(),
        **_record_requests(),
    }


def record_otel() -> dict[str, Any]:
    """Record the fixture in a child process, so no other fixture is traced.

    Returns:
        dict[str, Any]: The fixture.
    """
    completed: subprocess.CompletedProcess[str] = subprocess.run(
        [sys.executable, str(Path(__file__).resolve())],
        capture_output=True,
        check=True,
        text=True,
    )
    return json.loads(completed.stdout)


if __name__ == "__main__":
    logging.getLogger("tempest_fastapi_sdk").addHandler(logging.NullHandler())
    sys.stdout.write(json.dumps(_collect(), ensure_ascii=False))
