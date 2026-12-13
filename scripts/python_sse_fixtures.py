"""Record the Python SDK's SSE behavior for the Rust ``sse`` contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/sse.json``:

- ``encode``: the wire bytes of ``ServerSentEvent.encode`` per field set.
- ``streams``: the frames an ``EventStream`` yields per scenario (overflow
  policies, heartbeats), and ``dropped_events``.
- ``http``: status, every header and the raw body of ``sse_response`` and
  ``EventStream.response`` served by a FastAPI app.
- ``broker``: ``SSEBroker`` fan-out, the reserved channel, the Redis
  envelope and how ``_dispatch_raw`` decodes (or refuses) pub/sub frames.
- ``router``: every request to ``make_sse_router``.

Nothing reads the wall clock: tickets are signed under a frozen
``datetime`` and the heartbeat timeout is a few milliseconds with nothing
queued, so two runs write the same file.
"""

import asyncio
import datetime
from collections.abc import AsyncIterator
from typing import Any

import jwt as pyjwt
from fastapi import FastAPI, Request
from fastapi.testclient import TestClient
from starlette.responses import StreamingResponse

from tempest_fastapi_sdk import UnauthorizedException, register_exception_handlers
from tempest_fastapi_sdk.utils import JWTUtils
from tempest_fastapi_sdk.sse import (
    BROADCAST_CHANNEL,
    DEFAULT_SSE_TICKET_TTL,
    SSE_CHANNEL_CLAIM,
    SSE_TICKET_ERROR,
    EventStream,
    ServerSentEvent,
    SSEBroker,
    make_sse_router,
    sse_response,
)
from tempest_fastapi_sdk.utils import jwt as jwt_module

SECRET: str = "s3cret-key-with-at-least-32-bytes!!"
"""The signing secret of every ticket."""

FROZEN: datetime.datetime = datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC)
"""The instant ``JWTUtils.encode`` reads while the fixture runs."""

FAR: int = 10**10
"""An ``exp`` in 2286."""

PAST: int = 1_000_000_000
"""An ``exp`` in 2001."""

ENCODE_CASES: list[dict[str, Any]] = [
    {},
    {"data": "hello"},
    {"data": "a\nb\r\nc\rd"},
    {"data": "trailing\n"},
    {"data": "\n"},
    {"data": "\n\nx"},
    {"data": "a b\x85c\x1cd\x0be\x0cf\x1dg\x1eh i"},
    {"data": "  spaced  "},
    {"data": "ação ✓"},
    {"data": "", "json": True},
    {"data": {"a": 1, "é": "ç", "n": None, "f": 1.5, "l": [1, 2.0, True], "s": "x\ny"}, "json": True},
    {"data": [1, "two", {"three": 3}], "json": True},
    {"data": 0, "json": True},
    {"data": -7.25, "json": True},
    {"data": 1e20, "json": True},
    {"data": True, "json": True},
    {"data": None, "json": True},
    {"data": {"emoji": "😀", "ctl": "\x01\x7f"}, "json": True},
    {"event": "update"},
    {"event": ""},
    {"comment": "keepalive"},
    {"comment": ""},
    {"id": "42"},
    {"id": ""},
    {"retry": 3000},
    {"retry": 0},
    {"comment": "c", "id": "1", "retry": 10},
    {"comment": "c", "event": "e"},
    {"data": "payload", "event": "update", "id": "7", "retry": 1500, "comment": "note"},
    {"data": "x", "id": "9"},
    {"data": "", "id": "9"},
    {"data": "", "comment": "c", "event": "e"},
]
"""``ServerSentEvent`` fields per case; ``json`` marks a non-text payload."""

INJECTION_CASES: list[dict[str, Any]] = [
    {"event": "a\ndata: injected"},
    {"id": "1\r\nevent: evil"},
    {"comment": "line one\nline two"},
]
"""Fields with a line break, where the Rust encoder deviates (D11)."""


def _event(case: dict[str, Any]) -> ServerSentEvent:
    """Build the ``ServerSentEvent`` of an encode case.

    Args:
        case (dict[str, Any]): The fields.

    Returns:
        ServerSentEvent: The event.
    """
    fields: dict[str, Any] = {key: value for key, value in case.items() if key != "json"}
    return ServerSentEvent(**fields)


async def _drain(stream: EventStream, limit: int = 100) -> list[str]:
    """Collect the frames of a closed stream.

    Args:
        stream (EventStream): A stream whose ``close`` was already queued.
        limit (int): Safety cap on the frames read.

    Returns:
        list[str]: Every frame, decoded.
    """
    frames: list[str] = []
    async for chunk in stream.stream():
        frames.append(chunk.decode("utf-8"))
        if len(frames) >= limit:
            break
    return frames


async def _stream_scenarios() -> list[dict[str, Any]]:
    """Run every ``EventStream`` scenario.

    Returns:
        list[dict[str, Any]]: Name, options, frames and dropped count.
    """
    scenarios: list[dict[str, Any]] = []

    async def queued(name: str, options: dict[str, Any], events: list[dict[str, Any]], close: bool = True) -> None:
        """Publish ``events`` (and close) before reading anything."""
        stream: EventStream = EventStream(heartbeat_seconds=None, **options)
        for fields in events:
            await stream.publish(**{key: value for key, value in fields.items() if key != "json"})
        if close:
            await stream.close()
        frames: list[str] = await _drain(stream)
        scenarios.append(
            {
                "name": name,
                "options": options,
                "events": events,
                "frames": frames,
                "dropped_events": stream.dropped_events,
            }
        )

    five: list[dict[str, Any]] = [{"data": f"e{index}", "id": str(index)} for index in range(5)]
    await queued("fifo", {}, five)
    await queued("drop_oldest", {"max_queue": 2, "overflow": "drop_oldest"}, five)
    await queued("drop_newest", {"max_queue": 2, "overflow": "drop_newest"}, five)
    await queued("unbounded", {"max_queue": 0, "overflow": "drop_newest"}, five)
    await queued("close_when_full", {"max_queue": 1, "overflow": "drop_newest"}, five[:3])
    await queued("block_under_bound", {"max_queue": 10, "overflow": "block"}, five)
    await queued(
        "mixed",
        {},
        [{"data": {"k": [1, 2]}, "json": True, "event": "obj"}, {"data": "", "retry": 5}, {"data": "z"}],
    )

    async def beating(name: str, options: dict[str, Any], beats: int) -> None:
        """Read ``beats`` heartbeats from an idle stream, then one event."""
        counter: list[int] = [0]

        def build() -> ServerSentEvent:
            counter[0] += 1
            return ServerSentEvent(event="beat", data={"n": counter[0]})

        resolved: dict[str, Any] = dict(options)
        if resolved.pop("callable", False):
            resolved["heartbeat_event"] = build
        elif "heartbeat_event" in resolved:
            resolved["heartbeat_event"] = ServerSentEvent(**resolved["heartbeat_event"])
        stream: EventStream = EventStream(heartbeat_seconds=0.005, **resolved)
        iterator: AsyncIterator[bytes] = stream.stream()
        frames: list[str] = [(await anext(iterator)).decode("utf-8") for _ in range(beats)]
        await stream.publish("after")
        await stream.close()
        frames.extend([chunk.decode("utf-8") async for chunk in iterator])
        scenarios.append({"name": name, "options": options, "beats": beats, "frames": frames})

    await beating("heartbeat_comment", {}, 2)
    await beating("heartbeat_event", {"heartbeat_event": {"event": "ping", "data": {"ok": True}}}, 2)
    await beating("heartbeat_callable", {"callable": True}, 3)

    blocking: EventStream = EventStream(heartbeat_seconds=None, max_queue=2, overflow="block")
    await blocking.publish("b0")
    await blocking.publish("b1")
    blocked: bool = False
    try:
        await asyncio.wait_for(blocking.publish("b2"), timeout=0.05)
    except TimeoutError:
        blocked = True
    reader: asyncio.Task[list[str]] = asyncio.create_task(_drain(blocking))
    await blocking.close()
    scenarios.append(
        {
            "name": "block_full",
            "options": {"max_queue": 2, "overflow": "block"},
            "blocked": blocked,
            "frames": await reader,
            "dropped_events": blocking.dropped_events,
        }
    )
    return scenarios


def _http_app(log: list[str]) -> FastAPI:
    """Build the app whose SSE responses are recorded.

    Args:
        log (list[str]): Receives one entry per ``on_disconnect`` call.

    Returns:
        FastAPI: The app.
    """
    app: FastAPI = FastAPI()

    @app.get("/events")
    async def events() -> StreamingResponse:
        """``EventStream.response`` over a closed stream."""
        stream: EventStream = EventStream(heartbeat_seconds=None)
        await stream.publish({"hello": "world"}, event="greeting", id="1")
        await stream.publish("bye")
        await stream.close()
        return stream.response(on_disconnect=lambda: log.append("events"))

    @app.get("/custom")
    async def custom() -> StreamingResponse:
        """``sse_response`` with a status and headers that try to override."""
        stream: EventStream = EventStream(heartbeat_seconds=None)
        await stream.publish("x")
        await stream.close()
        return sse_response(
            stream.stream(),
            status_code=201,
            headers={
                "X-Extra": "1",
                "Cache-Control": "max-age=5",
                "X-Accel-Buffering": "yes",
            },
        )

    @app.get("/lowercase")
    async def lowercase() -> StreamingResponse:
        """``sse_response`` with a lowercase header the SSE defaults also set."""
        stream: EventStream = EventStream(heartbeat_seconds=None)
        await stream.close()
        return sse_response(stream.stream(), headers={"cache-control": "max-age=5"})

    @app.get("/async-disconnect")
    async def async_disconnect() -> StreamingResponse:
        """``on_disconnect`` returning an awaitable."""

        async def cleanup() -> None:
            log.append("async")

        async def frames() -> AsyncIterator[bytes]:
            yield ServerSentEvent(data="only").encode().encode("utf-8")

        return sse_response(frames(), on_disconnect=cleanup)

    return app


def _record_http() -> list[dict[str, Any]]:
    """Request every SSE route.

    Returns:
        list[dict[str, Any]]: Path, status, header pairs, body and the
        ``on_disconnect`` calls seen after the response.
    """
    log: list[str] = []
    client: TestClient = TestClient(_http_app(log))
    cases: list[dict[str, Any]] = []
    for path in ("/events", "/custom", "/lowercase", "/async-disconnect"):
        log.clear()
        response = client.get(path)
        cases.append(
            {
                "path": path,
                "status": response.status_code,
                "headers": [
                    [key, value]
                    for key, value in response.headers.multi_items()
                    if key not in ("content-length", "date", "server")
                ],
                "body": response.text,
                "disconnects": list(log),
            }
        )
    return cases


async def _broker_scenarios() -> dict[str, Any]:
    """Run the ``SSEBroker`` scenarios.

    Returns:
        dict[str, Any]: Fan-out, reserved channel, envelopes and dispatch.
    """
    broker: SSEBroker = SSEBroker(heartbeat_seconds=None)
    a1: EventStream = broker.register("a")
    a2: EventStream = broker.register("a")
    b1: EventStream = broker.register("b")
    counts_before: dict[str, int] = {name: broker.local_subscribers(name) for name in ("a", "b", "c")}
    channels_before: list[str] = broker.local_channels()
    await broker.publish("a", "to-a", event="msg", id="1")
    await broker.publish("c", "to-nobody")
    await broker.broadcast({"notice": "maintenance"}, event="system")
    broker.unregister("b", b1)
    broker.unregister("b", b1)
    broker.unregister("zzz", b1)
    await broker.broadcast("after-unregister")
    channels_after: list[str] = broker.local_channels()
    for stream in (a1, a2, b1):
        await stream.close()
    fanout: dict[str, list[str]] = {
        "a1": await _drain(a1),
        "a2": await _drain(a2),
        "b1": await _drain(b1),
    }

    reserved: dict[str, str] = {}
    for operation in ("register", "publish"):
        try:
            if operation == "register":
                broker.register(BROADCAST_CHANNEL)
            else:
                await broker.publish(BROADCAST_CHANNEL, "x")
        except ValueError as error:
            reserved[operation] = str(error)

    envelope_cases: list[dict[str, Any]] = [
        {"data": "text"},
        {"data": "", "event": "e", "id": "1", "retry": 10},
        {"data": {"é": [1, 2.5, None, True]}},
        {"data": None},
        {"data": "😀\n"},
    ]
    prefixed: SSEBroker = SSEBroker(heartbeat_seconds=None, channel_prefix="app")
    envelopes: list[dict[str, Any]] = [
        {
            "input": case,
            "envelope": prefixed._envelope(
                case["data"], event=case.get("event"), id=case.get("id"), retry=case.get("retry")
            ),
        }
        for case in envelope_cases
    ]

    dispatch_inputs: list[tuple[Any, Any]] = [
        ("app:room", '{"data": "hi", "event": "m", "id": "1", "retry": 5, "prefix": "app"}'),
        ("app:room", '{"data": {"x": 1}}'),
        ("app:room", '{"data": "legacy", "prefix": null}'),
        ("app:room", '{"event": "noisy"}'),
        ("app:room", '{"data": "nested", "prefix": "app:chat"}'),
        ("app:room", '{"data": "x", "prefix": 7}'),
        ("app:__broadcast__", '{"data": "all", "prefix": "app"}'),
        ("app:nobody", '{"data": "lost", "prefix": "app"}'),
        ("other:room", '{"data": "odd key", "prefix": "app"}'),
        ("app:room", "not json"),
        ("app:room", "[1, 2]"),
        ("app:room", '"text"'),
        ("app:room", '{"data": "x", "event": 5}'),
        ("app:room", '{"data": "x", "id": 1}'),
        ("app:room", '{"data": "x", "retry": true}'),
        ("app:room", '{"data": "x", "retry": 1.5}'),
        ("app:room", '{"data": "x", "retry": "5"}'),
        (b"app:room", b'{"data": "bytes"}'),
        (b"app:room", b'{"data": "\xff"}'),
        (b"app:\xffroom", b'{"data": "x"}'),
        ("app:room", '{"data": NaN}'),
    ]
    dispatch: list[dict[str, Any]] = []
    for key, raw in dispatch_inputs:
        target: SSEBroker = SSEBroker(heartbeat_seconds=None, channel_prefix="app")
        streams: dict[str, EventStream] = {
            "room": target.register("room"),
            "odd key": target.register("other:room"),
            "lobby": target.register("lobby"),
        }
        outcome: dict[str, Any] = {
            "channel_key": key.decode("latin-1") if isinstance(key, bytes) else key,
            "raw": raw.decode("latin-1") if isinstance(raw, bytes) else raw,
            "bytes": isinstance(raw, bytes),
        }
        try:
            await target._dispatch_raw(key, raw)
            outcome["error"] = None
        except Exception as error:
            outcome["error"] = type(error).__name__
        for stream in streams.values():
            await stream.close()
        outcome["delivered"] = {name: await _drain(stream) for name, stream in streams.items()}
        dispatch.append(outcome)

    return {
        "broadcast_channel": BROADCAST_CHANNEL,
        "counts_before": counts_before,
        "channels_before": channels_before,
        "channels_after": channels_after,
        "fanout": fanout,
        "reserved": reserved,
        "envelopes": envelopes,
        "dispatch": dispatch,
    }


class _FiniteBroker(SSEBroker):
    """A broker whose response names the channel and ends.

    ``TestClient`` reads a response to its end, and a real broker stream
    never ends; the router contract is the channel it subscribes to.
    """

    def response(
        self, channel: str, *, status_code: int = 200, headers: dict[str, str] | None = None
    ) -> StreamingResponse:
        """Answer one ``channel`` event and finish."""

        async def frames() -> AsyncIterator[bytes]:
            yield ServerSentEvent(event="channel", data=channel).encode().encode("utf-8")

        return sse_response(frames(), status_code=status_code, headers=headers)


class _User:
    """The user the fixture dependencies resolve."""

    def __init__(self, user_id: str) -> None:
        """Keep ``user_id``."""
        self.id: str = user_id


async def _current_user(request: Request) -> _User:
    """Resolve ``X-User`` or raise ``401``."""
    user_id: str | None = request.headers.get("x-user")
    if user_id is None:
        raise UnauthorizedException()
    return _User(user_id)


async def _fallback_user(request: Request) -> _User | None:
    """Resolve ``X-Fallback`` or ``None``."""
    user_id: str | None = request.headers.get("x-fallback")
    return None if user_id is None else _User(user_id)


ROUTER_CONFIGURATIONS: dict[str, dict[str, Any]] = {
    "defaults": {},
    "custom": {
        "prefix": "/events",
        "ticket_param": "t",
        "ticket_ttl_seconds": 120,
        "fallback": True,
        "channel_prefix": "user:",
    },
}
"""``make_sse_router`` options per configuration."""


def _router_app(options: dict[str, Any]) -> FastAPI:
    """Build an app around ``make_sse_router`` with ``options``.

    Args:
        options (dict[str, Any]): A :data:`ROUTER_CONFIGURATIONS` entry.

    Returns:
        FastAPI: The app.
    """
    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    prefix: str = options.get("channel_prefix", "")
    kwargs: dict[str, Any] = {}
    if "prefix" in options:
        kwargs["prefix"] = options["prefix"]
    if "ticket_param" in options:
        kwargs["ticket_param"] = options["ticket_param"]
    if "ticket_ttl_seconds" in options:
        kwargs["ticket_ttl"] = datetime.timedelta(seconds=options["ticket_ttl_seconds"])
    if options.get("fallback"):
        kwargs["fallback_user"] = _fallback_user
    if prefix:
        kwargs["channel_for"] = lambda user: f"{prefix}{user.id}"
    app.include_router(
        make_sse_router(
            _FiniteBroker(heartbeat_seconds=None),
            tokens=JWTUtils(secret=SECRET),
            current_user=_current_user,
            **kwargs,
        )
    )
    return app


def _ticket(claims: dict[str, Any], *, exp: int = FAR) -> str:
    """Sign ``claims`` plus ``exp`` with :data:`SECRET`."""
    return pyjwt.encode({**claims, "exp": exp}, SECRET, algorithm="HS256")


def _router_requests(param: str, base: str) -> list[dict[str, Any]]:
    """The requests sent to each router configuration.

    Args:
        param (str): The ticket query parameter.
        base (str): The router prefix.

    Returns:
        list[dict[str, Any]]: Method, path and headers per request.
    """
    valid: str = _ticket({"typ": "stream", SSE_CHANNEL_CLAIM: "room-1"})
    return [
        {"method": "POST", "path": f"{base}/ticket", "headers": {}},
        {"method": "POST", "path": f"{base}/ticket", "headers": {"X-User": "u-7"}},
        {"method": "GET", "path": f"{base}/stream", "headers": {}},
        {"method": "GET", "path": f"{base}/stream?{param}={valid}", "headers": {}},
        {"method": "GET", "path": f"{base}/stream?{param}=", "headers": {}},
        {"method": "GET", "path": f"{base}/stream?{param}=garbage", "headers": {}},
        {
            "method": "GET",
            "path": f"{base}/stream?{param}={_ticket({'typ': 'stream', SSE_CHANNEL_CLAIM: 'room-1'}, exp=PAST)}",
            "headers": {},
        },
        {
            "method": "GET",
            "path": f"{base}/stream?{param}={_ticket({'typ': 'access', SSE_CHANNEL_CLAIM: 'room-1'})}",
            "headers": {},
        },
        {"method": "GET", "path": f"{base}/stream?{param}={_ticket({SSE_CHANNEL_CLAIM: 'room-1'})}", "headers": {}},
        {
            "method": "GET",
            "path": f"{base}/stream?{param}={_ticket({'typ': 'stream', SSE_CHANNEL_CLAIM: 7})}",
            "headers": {},
        },
        {"method": "GET", "path": f"{base}/stream?{param}={_ticket({'typ': 'stream'})}", "headers": {}},
        {
            "method": "GET",
            "path": f"{base}/stream?{param}={_ticket({'typ': 'stream', SSE_CHANNEL_CLAIM: ''})}",
            "headers": {},
        },
        {
            "method": "GET",
            "path": f"{base}/stream?{param}=garbage&{param}={valid}",
            "headers": {},
        },
        {"method": "GET", "path": f"{base}/stream", "headers": {"X-Fallback": "u-9"}},
        {"method": "GET", "path": f"{base}/stream?{param}=garbage", "headers": {"X-Fallback": "u-9"}},
        {"method": "GET", "path": f"{base}/stream?{param}={valid}", "headers": {"X-Fallback": "u-9"}},
        {"method": "GET", "path": f"{base}/stream?ticket={valid}", "headers": {}},
    ]


class _FrozenDatetime(datetime.datetime):
    """``datetime`` whose ``now`` is :data:`FROZEN`."""

    @classmethod
    def now(cls, tz: datetime.tzinfo | None = None) -> "_FrozenDatetime":
        """Return :data:`FROZEN`."""
        return cls.fromtimestamp(FROZEN.timestamp(), tz)


def _record_router() -> dict[str, Any]:
    """Send every router request, with ``JWTUtils.encode`` on a frozen clock.

    Returns:
        dict[str, Any]: Configurations, cases and the ``ticket_ttl`` errors.
    """
    cases: list[dict[str, Any]] = []
    original: type[datetime.datetime] = jwt_module.datetime
    jwt_module.datetime = _FrozenDatetime
    try:
        for name, options in ROUTER_CONFIGURATIONS.items():
            client: TestClient = TestClient(_router_app(options), raise_server_exceptions=False)
            for request in _router_requests(options.get("ticket_param", "ticket"), options.get("prefix", "/sse")):
                response = client.request(request["method"], request["path"], headers=request["headers"])
                case: dict[str, Any] = {
                    "configuration": name,
                    "request": request,
                    "status": response.status_code,
                    "headers": {
                        key: response.headers[key]
                        for key in ("content-type", "www-authenticate", "cache-control", "x-accel-buffering")
                        if key in response.headers
                    },
                    "body": response.text,
                }
                if request["method"] == "POST" and response.status_code == 200:
                    case["claims"] = pyjwt.decode(
                        response.json()["ticket"], SECRET, algorithms=["HS256"], options={"verify_exp": False}
                    )
                cases.append(case)
    finally:
        jwt_module.datetime = original
    ttl_errors: list[dict[str, Any]] = []
    for seconds in (0.5, 0, -5, 1, 1.9):
        try:
            make_sse_router(
                SSEBroker(),
                tokens=JWTUtils(secret=SECRET),
                current_user=_current_user,
                ticket_ttl=datetime.timedelta(seconds=seconds),
            )
            ttl_errors.append({"seconds": seconds, "error": None})
        except ValueError as error:
            ttl_errors.append({"seconds": seconds, "error": str(error)})
    return {
        "secret": SECRET,
        "default_ticket_ttl": int(DEFAULT_SSE_TICKET_TTL.total_seconds()),
        "channel_claim": SSE_CHANNEL_CLAIM,
        "ticket_error": SSE_TICKET_ERROR,
        "configurations": ROUTER_CONFIGURATIONS,
        "cases": cases,
        "ttl_errors": ttl_errors,
    }


def _record_injection(case: dict[str, Any]) -> dict[str, Any]:
    """Record either the encoded frame or the ``ValueError`` for an injection case."""
    try:
        return {"input": case, "encoded": _event(case).encode()}
    except ValueError as error:
        return {"input": case, "error": str(error)}


def record_sse() -> dict[str, Any]:
    """Record every SSE section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "encode": [{"input": case, "encoded": _event(case).encode()} for case in ENCODE_CASES],
        "injection": [_record_injection(case) for case in INJECTION_CASES],
        "streams": asyncio.run(_stream_scenarios()),
        "http": _record_http(),
        "broker": asyncio.run(_broker_scenarios()),
        "router": _record_router(),
    }
