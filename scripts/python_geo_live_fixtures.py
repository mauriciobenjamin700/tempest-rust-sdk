"""Record the Python live position store and router for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_live.json``. Needs
``TEMPEST_TEST_REDIS_URL`` pointing at the disposable frozen-clock Redis
(``scripts/with_redis.sh``). Sections:

- ``defaults``: the module constants.
- ``store``: scenarios of ``LivePositionStore``, each a declarative list of
  operations (the Rust side replays them) with every answer, the Redis
  contents after each operation, the frames published on the SSE bus and the
  ``matrix`` requests the ETA made.
- ``errors``: the constructor's ``ValueError`` messages the Rust options can
  still raise.
- ``router``: raw requests to ``make_live_position_router``, with the status,
  the body, which dependencies ran and what Redis holds after.

The store reads an injected clock and every ``recorded_at`` is in the past or
in 2999, so two runs write the same file.
"""

import asyncio
from typing import Any

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient
from redis.asyncio import Redis

from python_cache_fixtures import dump, flush, raw_set, redis_url
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.exceptions import AppException, ForbiddenException
from tempest_fastapi_sdk.geo import (
    DEFAULT_LIVE_POSITION_CLEARED_EVENT,
    DEFAULT_LIVE_POSITION_EVENT,
    DEFAULT_LIVE_POSITION_INTERVAL_SECONDS,
    DEFAULT_LIVE_POSITION_KEY_PREFIX,
    DEFAULT_LIVE_POSITION_MIN_DISTANCE_M,
    DEFAULT_LIVE_POSITION_TTL_SECONDS,
    LIVE_POSITION_INACTIVE_ERROR,
    LIVE_POSITION_MAX_CLOCK_SKEW,
    Coordinate,
    DistanceMatrix,
    LivePositionSchema,
    LivePositionStore,
    TravelModeEnum,
    make_live_position_router,
)
from tempest_fastapi_sdk.sse import SSEBroker

NOW: float = 1767225600.0
"""The store clock at the start of every scenario."""


def _at(second: int, lat: float = -5.0892, lng: float = -42.8019, **extra: Any) -> dict[str, Any]:
    """Build the JSON of a position.

    Args:
        second (int): Seconds of ``recorded_at`` past a fixed minute.
        lat (float): Latitude.
        lng (float): Longitude.
        **extra (Any): Other fields.

    Returns:
        dict[str, Any]: The position as a device sends it.
    """
    return {"lat": lat, "lng": lng, **extra, "recorded_at": f"2025-12-31T23:00:{second:02d}Z"}


def _publish(clock: float, position: dict[str, Any], channel: str = "trip-1") -> dict[str, Any]:
    """Build a ``publish`` operation.

    Args:
        clock (float): Seconds past :data:`NOW` the store reads.
        position (dict[str, Any]): The position.
        channel (str): The channel.

    Returns:
        dict[str, Any]: The operation.
    """
    return {"op": "publish", "clock": NOW + clock, "channel": channel, "position": position}


LATEST: dict[str, Any] = {"op": "latest", "channel": "trip-1"}
CLEAR: dict[str, Any] = {"op": "clear", "channel": "trip-1"}
KEY: str = "geo:live:trip-1"
BOARDING: list[float] = [-5.0381, -42.4608]
OTHER: list[float] = [-4.8278, -42.1686]
STORED: str = '{"position": {"lat": 1, "lng": 2, "recorded_at": "2025-01-01T00:00:00Z"}, "received_at": %s}'

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "full position and utc conversion",
        "ops": [
            _publish(0, {
                "lat": "-5.0892", "lng": -42, "accuracy_m": 8, "speed_kmh": 42.5, "heading": 359.9,
                "recorded_at": "2025-12-31T20:00:00.120000-03:00", "ignored": 1,
            }),
            LATEST,
        ],
    },
    {
        "name": "unix timestamp",
        "ops": [_publish(0, {"lat": 0, "lng": 0, "recorded_at": 1767000000.5}), LATEST],
    },
    {
        "name": "throttle, replay, distance and ttl renewal",
        "options": {"ttl_seconds": 120},
        "ops": [
            _publish(0, _at(0)),
            _publish(4, _at(4, lng=-42.79)),
            {"op": "expire", "key": KEY, "seconds": 3},
            _publish(30, _at(0, lng=-42.79)),
            _publish(30, _at(30, lng=-42.80189)),
            _publish(31, _at(31, lng=-42.8017)),
            _publish(36, _at(36, lng=-42.79)),
            _publish(5, _at(59, lng=-42.7)),
            LATEST,
        ],
    },
    {
        "name": "disabled checks",
        "options": {"min_interval_seconds": 0.0, "min_distance_m": 0.0},
        "ops": [_publish(0, _at(0)), _publish(0, _at(1)), _publish(-1, _at(2)), LATEST],
    },
    {
        "name": "own prefix and independent channels",
        "options": {"key_prefix": "rides"},
        "ops": [
            _publish(0, _at(0)),
            _publish(0, _at(0), "ação 2"),
            {"op": "latest", "channel": "ação 2"},
            {"op": "latest", "channel": "never"},
            CLEAR,
            LATEST,
        ],
    },
    *[
        {
            "name": f"stored value {index}",
            "ops": [{"op": "raw_set", "key": KEY, "value": value}, LATEST, _publish(0, _at(0))],
        }
        for index, value in enumerate([
            "not json", "[]", "1", "null", "{}", '{"position": null, "received_at": 1}',
            '{"position": {"lat": 1, "lng": 2}, "received_at": 1}',
            '{"position": {"lat": 1, "lng": 2, "recorded_at": "2025-01-01T00:00:00"}, "received_at": 1}',
            '{"position": {"lat": 1, "lng": 2, "recorded_at": "2025-01-01T00:00:00Z"}}',
            STORED % "null", STORED % '"x"', STORED % "[1]", STORED % f"{NOW - 1}",
            STORED % f'" {NOW - 1} "', STORED % "true",
        ])
    ],
    {
        "name": "audience",
        "audience": ["bob", "alice", "bob"],
        "options": {"event_name": "moved", "cleared_event_name": "gone"},
        "ops": [
            _publish(0, _at(0)), _publish(1, _at(1, lng=-42.0)), CLEAR,
            _publish(1, _at(1), " trip ção "), {"op": "clear", "channel": " trip ção "},
        ],
    },
    {"name": "empty audience", "audience": [], "ops": [_publish(0, _at(0)), LATEST, CLEAR]},
    {
        "name": "eta without routing",
        "audience": ["alice", "bob", "carol"],
        "targets": {"alice": BOARDING, "bob": OTHER, "mallory": OTHER},
        "options": {"mode": "bicycle"},
        "ops": [_publish(0, _at(0))],
    },
    {"name": "no targets", "audience": ["alice"], "targets": {}, "routing": "ok", "ops": [_publish(0, _at(0))]},
    {
        "name": "targets of nobody in the audience",
        "audience": ["alice"], "targets": {"mallory": OTHER}, "routing": "ok",
        "ops": [_publish(0, _at(0))],
    },
    *[
        {
            "name": f"eta with a routing that answers {routing}",
            "audience": ["alice", "bob", "carol", "dave"],
            "targets": {"alice": BOARDING, "bob": OTHER, "dave": BOARDING, "mallory": [0.0, 0.0]},
            "routing": routing,
            "ops": [_publish(0, _at(0))],
        }
        for routing in ("ok", "error", "short", "empty", "negative")
    ],
]
"""What the store is asked, in order."""

GOOD: str = '{"lat": -5.0892, "lng": -42.8019, "recorded_at": "2025-12-31T23:00:00Z"}'


def _body(**changes: str) -> str:
    """Write a position's JSON with some raw members replaced.

    Args:
        **changes (str): Raw JSON per field.

    Returns:
        str: The body.
    """
    fields: dict[str, str] = {"lat": "-5.0892", "lng": "-42.8019", "recorded_at": '"2025-12-31T23:00:00Z"', **changes}
    return "{" + ", ".join(f'"{name}": {raw}' for name, raw in fields.items()) + "}"


REQUESTS: list[dict[str, Any]] = [
    {"name": "accepted", "body": GOOD},
    {"name": "throttled", "body": GOOD, "repeat": True},
    {"name": "encoded channel", "path": "/live/trip%20%C3%A7/position", "body": GOOD},
    {"name": "inactive", "body": GOOD, "active": "no"},
    {"name": "forbidden", "body": GOOD, "user": "passenger"},
    {"name": "no user", "body": GOOD, "user": None},
    {"name": "forbidden and inactive", "body": GOOD, "user": "passenger", "active": "no"},
    {"name": "forbidden and invalid", "body": "{}", "user": "passenger"},
    {"name": "forbidden and empty", "body": "", "user": "passenger"},
    {"name": "forbidden and not json", "body": "{", "user": "passenger"},
    {"name": "inactive and invalid", "body": "{}", "active": "no"},
    {"name": "active raises", "body": GOOD, "active": "raise"},
    {"name": "active raises and invalid", "body": "{}", "active": "raise"},
    {"name": "empty body", "body": ""},
    {"name": "list body", "body": "[]"},
    {"name": "text body", "body": GOOD, "content_type": "text/plain"},
    {"name": "get", "method": "GET", "body": ""},
    *[
        {"name": f"invalid {index}", "body": _body(**changes)}
        for index, changes in enumerate([
            {"lat": "91"}, {"lat": "-90.5"}, {"lng": "-181.0"}, {"lng": '"x"'}, {"lat": "null"},
            {"heading": "360"}, {"heading": "-0.5"}, {"heading": "359.99"}, {"heading": '"a"'},
            {"speed_kmh": "-1"}, {"accuracy_m": "-0.1"}, {"accuracy_m": "null"},
            {"recorded_at": '"2025-12-31T23:00:00"'}, {"recorded_at": '"2025-12-31"'},
            {"recorded_at": '"2999-01-01T00:00:00Z"'}, {"recorded_at": '"soon"'}, {"recorded_at": "null"},
            {"recorded_at": "true"}, {"recorded_at": "1767000000"}, {"recorded_at": '"1767000000"'},
            {"lat": "91", "lng": "181", "speed_kmh": "-1", "recorded_at": '"2025-12-31T23:00:00"'},
        ])
    ],
]
"""What the router is asked; each on an empty Redis."""


class _Bus:
    """The ``publish`` half of a Redis client, recording every frame."""

    def __init__(self) -> None:
        """Start with nothing published."""
        self.frames: list[list[str]] = []

    async def publish(self, channel: str, message: str) -> None:
        """Record one frame.

        Args:
            channel (str): The bus channel.
            message (str): The JSON envelope.
        """
        self.frames.append([channel, message])


class _Routing:
    """A routing backend whose ``matrix`` answers as told."""

    def __init__(self, answer: str) -> None:
        """Remember the answer.

        Args:
            answer (str): ``ok``, ``error``, ``short``, ``empty`` or
                ``negative``.
        """
        self.answer: str = answer
        self.requests: list[Any] = []

    async def matrix(
        self, sources: list[Coordinate], destinations: list[Coordinate], *, mode: TravelModeEnum,
    ) -> DistanceMatrix:
        """Answer one row, a multiple of 2 km and 1.5 min per destination.

        Args:
            sources (list[Coordinate]): The origins.
            destinations (list[Coordinate]): The targets.
            mode (TravelModeEnum): The travel mode.

        Returns:
            DistanceMatrix: The matrix.

        Raises:
            RuntimeError: When told to fail.
        """
        self.requests.append([
            [[point.latitude, point.longitude] for point in sources],
            [[point.latitude, point.longitude] for point in destinations],
            str(mode),
        ])
        if self.answer == "error":
            raise RuntimeError("down")
        count: int = len(destinations) - (self.answer == "short")
        sign: float = -1.0 if self.answer == "negative" else 1.0
        empty: bool = self.answer == "empty"
        return DistanceMatrix(
            distances_km=[] if empty else [[sign * 2.0 * (index + 1) for index in range(count)]],
            durations_minutes=[] if empty else [[1.5 * (index + 1) for index in range(count)]],
            source_label="fake",
        )


async def _scenario(scenario: dict[str, Any]) -> dict[str, Any]:
    """Run one store scenario.

    Args:
        scenario (dict[str, Any]): An entry of :data:`SCENARIOS`.

    Returns:
        dict[str, Any]: The entry with ``steps``, ``frames`` and ``matrix``.
    """
    flush()
    redis: Redis = Redis.from_url(redis_url())
    bus: _Bus = _Bus()
    clock: list[float] = [NOW]
    options: dict[str, Any] = dict(scenario.get("options", {}))
    if "mode" in options:
        options["mode"] = TravelModeEnum(options["mode"])
    routing: _Routing | None = None
    if "audience" in scenario:

        async def audience(channel_id: str) -> list[str]:
            """Answer the scenario's audience."""
            return list(scenario["audience"])

        options.update(broker=SSEBroker(redis=bus, channel_prefix="live-test"), audience=audience)
    if "targets" in scenario:

        async def targets(channel_id: str) -> dict[str, Coordinate]:
            """Answer the scenario's targets."""
            return {
                name: Coordinate(latitude=point[0], longitude=point[1])
                for name, point in scenario["targets"].items()
            }

        options["eta_targets"] = targets
    if "routing" in scenario:
        routing = _Routing(scenario["routing"])
        options["routing"] = routing
    store: LivePositionStore = LivePositionStore(redis, clock=lambda: clock[0], **options)
    steps: list[dict[str, Any]] = []
    for operation in scenario["ops"]:
        answer: Any = None
        match operation["op"]:
            case "publish":
                clock[0] = operation["clock"]
                position = LivePositionSchema.model_validate(operation["position"])
                answer = await store.publish(operation["channel"], position)
            case "latest":
                latest = await store.latest(operation["channel"])
                answer = None if latest is None else latest.model_dump(mode="json")
            case "clear":
                await store.clear(operation["channel"])
            case "expire":
                await redis.expire(operation["key"], operation["seconds"])
            case "raw_set":
                raw_set(operation["key"], operation["value"])
        steps.append({"answer": answer, "redis": dump()})
    await redis.aclose()
    return {**scenario, "steps": steps, "frames": bus.frames, "matrix": routing.requests if routing else []}


def _errors() -> dict[str, str]:
    """Record the constructor errors.

    Returns:
        dict[str, str]: The message per bad option.
    """
    messages: dict[str, str] = {}
    for name, value in (("ttl_seconds", 0), ("min_interval_seconds", -0.1), ("min_distance_m", -1.0)):
        try:
            LivePositionStore(Redis.from_url(redis_url()), **{name: value})
        except ValueError as error:
            messages[name] = str(error)
    return messages


def _request(case: dict[str, Any]) -> dict[str, Any]:
    """Send one router case to a fresh app over an empty Redis.

    Args:
        case (dict[str, Any]): An entry of :data:`REQUESTS`.

    Returns:
        dict[str, Any]: The entry with what came back.
    """
    flush()
    calls: list[list[str]] = []

    async def authorize(channel_id: str, x_user: str = Header(default="")) -> None:
        """Let only the driver through."""
        calls.append(["authorize", channel_id])
        if x_user != "driver":
            raise ForbiddenException()

    async def channel_active(channel_id: str) -> bool:
        """Answer what the case says."""
        calls.append(["channel_active", channel_id])
        active: str = case.get("active", "yes")
        if active == "raise":
            raise AppException("no such channel", status_code=404, code="CHANNEL_NOT_FOUND")
        return active == "yes"

    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    store: LivePositionStore = LivePositionStore(Redis.from_url(redis_url()), clock=lambda: NOW)
    app.include_router(make_live_position_router(store, authorize=authorize, channel_active=channel_active))
    headers: dict[str, str] = {"Content-Type": case.get("content_type", "application/json")}
    if case.get("user", "driver") is not None:
        headers["X-User"] = case.get("user", "driver")
    with TestClient(app) as client:
        for _ in range(2 if case.get("repeat") else 1):
            calls.clear()
            response = client.request(
                case.get("method", "POST"),
                case.get("path", "/live/trip-1/position"),
                content=case["body"].encode(),
                headers=headers,
            )
    return {**case, "status": response.status_code, "response": response.text, "calls": calls, "redis": dump()}


async def _stores() -> list[dict[str, Any]]:
    """Run every store scenario.

    Returns:
        list[dict[str, Any]]: One entry per scenario.
    """
    return [await _scenario(scenario) for scenario in SCENARIOS]


def record_geo_live() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "defaults": {
            "max_clock_skew_seconds": LIVE_POSITION_MAX_CLOCK_SKEW.total_seconds(),
            "key_prefix": DEFAULT_LIVE_POSITION_KEY_PREFIX,
            "ttl_seconds": DEFAULT_LIVE_POSITION_TTL_SECONDS,
            "interval_seconds": DEFAULT_LIVE_POSITION_INTERVAL_SECONDS,
            "min_distance_m": DEFAULT_LIVE_POSITION_MIN_DISTANCE_M,
            "event": DEFAULT_LIVE_POSITION_EVENT,
            "cleared_event": DEFAULT_LIVE_POSITION_CLEARED_EVENT,
            "inactive_error": LIVE_POSITION_INACTIVE_ERROR,
        },
        "store": asyncio.run(_stores()),
        "errors": _errors(),
        "router": [_request(case) for case in REQUESTS],
    }
