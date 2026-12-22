"""Record the Python fleet traffic for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_traffic.json``. Needs
``TEMPEST_TEST_REDIS_URL`` pointing at the disposable frozen-clock Redis
(``scripts/with_redis.sh``). Sections:

- ``defaults``: the constants, the histogram buckets and the references.
- ``errors``: the ``ValueError`` messages of the options and dimensions.
- ``histograms``: quantiles of seeded values.
- ``tracks`` and ``graphs``: seeded GPS traces and the networks they are on.
- ``scenarios``: what ``TrafficAggregator`` answers to each position, how
  much each ``process`` releases, and every snapshot.
- ``parallel``: ``MatchQualityTracker`` on hand-made matches.
- ``flush``: what Redis holds and the SSE frames after ``flush``, and which
  stored values ``load`` ignores.
- ``router``: requests to both traffic routers.
- ``live``: positions posted to the live router with ``traffic=``.

Every clock is injected and no hash is recorded, so two runs write the same
file. Long lists are stored as compact JSON text.
"""

import asyncio
import json
import math
import random
from collections.abc import Callable
from datetime import UTC, datetime, timedelta
from typing import Any

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient
from redis.asyncio import Redis

from python_cache_fixtures import dump, flush, raw_set, redis_url
from python_geo_live_fixtures import _Bus
from python_geo_roads_fixtures import _compact, _town
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.exceptions import ForbiddenException
from tempest_fastapi_sdk.geo import (
    DEFAULT_TRAFFIC_EVENT,
    DEFAULT_TRAFFIC_SNAPSHOT_KEY,
    MATCH_QUALITY_REFERENCES,
    TRAFFIC_MIN_DEVICES_FLOOR,
    Coordinate,
    InMemoryTrafficSnapshotStore,
    LivePositionSchema,
    LivePositionStore,
    MatchedFix,
    MatchQualityOptions,
    MatchQualityTracker,
    QualityHistogram,
    QualityTrackPoint,
    RedisTrafficSnapshotStore,
    RoadEdge,
    RoadGraph,
    RoadMatchResult,
    TrafficAggregator,
    TrafficPrivacy,
    TrafficSnapshotSchema,
    make_live_position_router,
    make_match_quality_router,
    make_traffic_router,
)
from tempest_fastapi_sdk.geo import match_quality
from tempest_fastapi_sdk.geo.traffic_router import TRAFFIC_INVALID_BBOX_ERROR
from tempest_fastapi_sdk.sse import SSEBroker

BASE: Coordinate = Coordinate(latitude=-5.09, longitude=-42.8)
M_PER_DEG: float = 6371008.8 * math.pi / 180
T0: int = 1793534400
"""2026-11-01T12:00:00Z: positions must not be in the future."""

Track = list[tuple[int, float, float, float | None]]
"""``(milliseconds, latitude, longitude, accuracy)`` per position."""


def _at(x: float, y: float) -> Coordinate:
    """Place a point on the plane around :data:`BASE`.

    Args:
        x (float): Metres east.
        y (float): Metres north.

    Returns:
        Coordinate: The point.
    """
    cosine: float = math.cos(math.radians(BASE.latitude))
    return Coordinate(
        latitude=BASE.latitude + y / M_PER_DEG,
        longitude=BASE.longitude + x / (M_PER_DEG * cosine),
    )


def _streets(rows: int, blocks: int, prefix: str = "s-") -> RoadGraph:
    """Build parallel two-way streets 400 m apart, never connected.

    Args:
        rows (int): How many streets.
        blocks (int): Blocks of 100 m per street.
        prefix (str): What the edge ids start with.

    Returns:
        RoadGraph: The network.
    """
    nodes: list[Coordinate] = [_at(100.0 * i, 400.0 * row) for row in range(rows) for i in range(blocks + 1)]
    limits: list[Any] = ["50", "30 mph", 60, "none", True, " 40.5 ", None]
    edges: list[RoadEdge] = [
        RoadEdge(
            start=row * (blocks + 1) + i,
            end=row * (blocks + 1) + i + 1,
            two_way=True,
            id=f"{prefix}{row * blocks + i}",
            data={"maxspeed": limits[i % len(limits)]},
        )
        for row in range(rows)
        for i in range(blocks)
    ]
    return RoadGraph(nodes, edges)


def _graphs() -> dict[str, RoadGraph]:
    """Build the networks the tracks are on.

    Returns:
        dict[str, RoadGraph]: The network per name.
    """
    return {
        "street": _streets(1, 30),
        "short": _streets(1, 10),
        "two": _streets(2, 30, "way/7:"),
        "town": _town(random.Random(17)),
    }


def _line(
    path: Callable[[float], tuple[float, float]],
    seconds: int,
    *,
    every: float = 1.0,
    noise: float = 0.0,
    seed: int = 0,
) -> Track:
    """Sample a path on the plane.

    Args:
        path (Callable[[float], tuple[float, float]]): Seconds to metres.
        seconds (int): Duration.
        every (float): Seconds between positions.
        noise (float): Standard deviation of the error, metres.
        seed (int): Seed of the noise.

    Returns:
        Track: The positions.
    """
    rng: random.Random = random.Random(seed)
    track: Track = []
    for i in range(round(seconds / every) + 1):
        x, y = path(i * every)
        point: Coordinate = _at(x + rng.gauss(0.0, noise), y + rng.gauss(0.0, noise))
        track.append((round(1000 * i * every), point.latitude, point.longitude, 5.0))
    return track


def _drive(graph: RoadGraph, seed: int, legs: int = 3) -> Track:
    """Drive shortest paths between random corners with a noisy GPS.

    Args:
        graph (RoadGraph): The town.
        seed (int): Seed of the route, the speed and the noise.
        legs (int): Destinations visited.

    Returns:
        Track: The positions, 1 to 6 s apart.
    """
    rng: random.Random = random.Random(seed)
    route: random.Random = random.Random(seed // 10)
    node: int = 0
    driven: list[int] = []
    for _ in range(legs):
        target: int = route.randrange(len(graph.nodes))
        _, prev = graph.shortest_paths(node, [target], math.inf)
        path: list[int] = graph.path_to(prev, target)
        if path:
            driven += path
            node = target
    speed: float = rng.uniform(6.0, 14.0)
    track: Track = []
    clock: float = 0.0
    due: float = 0.0
    for directed in driven:
        (ax, ay), (bx, by) = graph.node_xy(graph.dir_from[directed]), graph.node_xy(graph.dir_to[directed])
        length: float = graph.dir_length[directed]
        duration: float = length / speed
        while due <= clock + duration:
            along: float = (due - clock) / duration
            x: float = ax + along * (bx - ax) + rng.gauss(0.0, 5.0)
            y: float = ay + along * (by - ay) + rng.gauss(0.0, 5.0)
            point: Coordinate = graph.from_plane(x, y)
            accuracy: float | None = rng.choice([None, 4.0, 12.5, 49.9, 80.0]) if rng.random() < 0.2 else 8.0
            track.append((round(1000 * due), point.latitude, point.longitude, accuracy))
            due += rng.choice([1.0, 1.0, 1.5, 2.0, 6.0])
        clock += duration
    return track


def _tracks(town: RoadGraph) -> list[Track]:
    """Build every trace.

    Args:
        town (RoadGraph): The seeded town.

    Returns:
        list[Track]: The traces, in the order the scenarios name them.
    """
    east = _line(lambda s: (10.0 * s, 2.0), 250)
    broken: Track = _line(lambda s: (10.0 * s, 3.0), 120)
    broken += [(t + 180_000, *rest) for t, *rest in _line(lambda s: (600.0 + 10.0 * s, 403.0), 120)]
    dirty: Track = list(_line(lambda s: (10.0 * s, 2.0), 150))
    far: Coordinate = _at(2900.0, 0.0)
    dirty[60] = (60_000, far.latitude, far.longitude, 5.0)
    dirty[61] = (60_000, *dirty[61][1:])
    dirty[62] = (dirty[62][0], dirty[62][1], dirty[62][2], 80.0)
    dirty[63] = (dirty[63][0], dirty[63][1], dirty[63][2], None)
    return [
        east,
        _line(lambda s: (2900.0 - 10.0 * s, 2.0), 150),
        _line(lambda s: (10.0 * s if s <= 100 else 2000.0 - 10.0 * s, 2.0), 195),
        _line(lambda s: (8.0 * s, 0.0), 150, noise=5.0, seed=1),
        _line(lambda s: (15.0 * s, 0.0), 120, noise=5.0, seed=2),
        _line(lambda s: (12.0 * s, -3.0), 200, every=5.0, noise=3.0, seed=3),
        broken,
        dirty,
        *[_drive(town, seed) for seed in (10, 11, 12, 20, 21, 22, 30, 31)],
    ]


EAST, WEST, BACK, SLOW, FAST, SPARSE, BROKEN, DIRTY = range(8)
TOWN: list[int] = list(range(8, 16))


def _fleet(*trips: tuple[str, int, int], end: bool = True, dimensions: list[dict[str, str] | None] | None = None) -> dict[str, Any]:
    """Write a ``fleet`` operation.

    Args:
        *trips (tuple[str, int, int]): Device, track and start, in seconds
            past :data:`T0`.
        end (bool): Whether ``end_trip`` is called for each at the end.
        dimensions (list[dict[str, str] | None] | None): Per trip.

    Returns:
        dict[str, Any]: The operation.
    """
    return {"op": "fleet", "trips": [list(trip) for trip in trips], "end": end, "dimensions": dimensions}


def _cars(count: int, *tracks: int, step: int = 5, prefix: str = "bus") -> list[tuple[str, int, int]]:
    """Write one trip per device over the tracks in turn.

    Args:
        count (int): How many devices.
        *tracks (int): The tracks.
        step (int): Seconds between departures.
        prefix (str): Start of the device id.

    Returns:
        list[tuple[str, int, int]]: The trips.
    """
    return [(f"{prefix}-{n}", tracks[n % len(tracks)], n * step) for n in range(count)]


SNAPSHOT: dict[str, Any] = {"op": "snapshot"}


def _clock(at: float) -> dict[str, Any]:
    """Write an operation that sets the server clock.

    Args:
        at (float): Seconds past :data:`T0`.

    Returns:
        dict[str, Any]: The operation.
    """
    return {"op": "clock", "at": at}


def _by_os(**devices: int) -> dict[str, Any]:
    """Write a fleet split by operating system.

    Args:
        **devices (int): Devices per ``os`` value.

    Returns:
        dict[str, Any]: The operation.
    """
    values: list[str] = [name for name, count in devices.items() for _ in range(count)]
    return _fleet(*_cars(len(values), EAST, SPARSE), dimensions=[{"os": value} for value in values])


HOUR: dict[str, Any] = {"window_seconds": 3600}
OS: dict[str, Any] = {**HOUR, "dimensions": ["os"]}

SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "two devices east", "graph": "street", "privacy": {"min_devices": 2},
        "ops": [_fleet(*_cars(2, EAST)), SNAPSHOT, _clock(551), SNAPSHOT, _clock(900.1234565), SNAPSHOT],
    },
    {"name": "below k", "graph": "street", "privacy": {"min_devices": 3}, "ops": [_fleet(*_cars(2, EAST)), SNAPSHOT]},
    {
        "name": "median of speeds", "graph": "street", "privacy": {"min_devices": 3},
        "ops": [_fleet(*_cars(4, SLOW, EAST, FAST, SPARSE)), SNAPSHOT],
    },
    {
        "name": "both directions and back", "graph": "street", "privacy": {"min_devices": 2},
        "ops": [_fleet(*_cars(4, WEST, BACK)), SNAPSHOT],
    },
    {
        "name": "one device twice", "graph": "street", "privacy": {"min_devices": 2},
        "ops": [_fleet(("a", EAST, 0)), _fleet(("a", EAST, 260)), SNAPSHOT],
    },
    {
        "name": "salt epochs never add up", "graph": "street", "privacy": {"min_devices": 2},
        "ops": [_fleet(("a", EAST, 60)), _fleet(("a", EAST, 320)), SNAPSHOT],
    },
    {
        "name": "silence ends the trip", "graph": "street", "privacy": {"trip_gap_seconds": 60.0, "min_devices": 2},
        "ops": [
            _fleet(*_cars(2, EAST), end=False), _clock(310), {"op": "process"}, _clock(317), {"op": "process"},
            SNAPSHOT,
        ],
    },
    {
        "name": "silence inside a trip", "graph": "two", "privacy": {"trip_gap_seconds": 60.0, "min_devices": 2},
        "quality": HOUR,
        "ops": [_fleet(*_cars(3, BROKEN)), SNAPSHOT, _clock(3601), SNAPSHOT],
    },
    {
        "name": "outliers", "graph": "street", "privacy": {"min_devices": 2}, "quality": HOUR,
        "ops": [_fleet(*_cars(3, DIRTY)), SNAPSHOT, _clock(3600), SNAPSHOT],
    },
    {
        "name": "other rules", "graph": "street",
        "privacy": {
            "min_devices": 2, "window_seconds": 120, "trim_radius_m": 50.0, "max_accuracy_m": 5.0,
            "max_speed_kmh": 45.0, "min_edge_coverage_m": 90.0,
        },
        "ops": [_fleet(*_cars(3, SLOW, EAST)), SNAPSHOT],
    },
    {
        "name": "coverage", "graph": "street", "privacy": {"min_devices": 2, "min_edge_coverage_m": 99.0},
        "ops": [_fleet(*_cars(4, SPARSE, SLOW)), SNAPSHOT],
    },
    {
        "name": "forced gap", "graph": "two", "privacy": {"min_devices": 5}, "quality": HOUR,
        "ops": [_fleet(*_cars(5, BROKEN)), _clock(3601), SNAPSHOT],
    },
    {
        "name": "past the end of the street", "graph": "short", "privacy": {"min_devices": 5}, "quality": HOUR,
        "ops": [_fleet(*_cars(6, EAST, SLOW, SPARSE)), {"op": "quality"}, _clock(3600), {"op": "quality"}],
    },
    *[
        {
            "name": f"by os {index}", "graph": "street", "quality": {**OS, **extra},
            "ops": [_by_os(**devices), _clock(3601), {"op": "quality"}],
        }
        for index, (devices, extra) in enumerate([
            ({"android": 5, "ios": 5}, {}),
            ({"android": 5, "ios": 6, "harmony": 2}, {}),
            ({"android": 5, "ios": 5, "harmony": 2, "web": 1}, {}),
            ({"android": 5, "ios": 2}, {}),
            ({"android": 4}, {}),
            ({"android": 6, "ios": 6}, {"max_cells": 1}),
        ])
    ],
    {
        "name": "two dimensions, some missing", "graph": "street", "privacy": {"min_devices": 2},
        "quality": {**HOUR, "dimensions": ["os", "app"]},
        "ops": [
            _fleet(*_cars(6, EAST, SPARSE), dimensions=[
                {"os": "ios"}, {"os": " ios "}, {"app": "2"}, {"app": "2", "os": "ios"}, {}, {"os": "ios", "app": "2"},
            ]),
            _clock(3601), {"op": "quality"},
        ],
    },
    {
        "name": "town", "graph": "town", "privacy": {"min_devices": 2}, "quality": {**OS, "window_seconds": 600},
        "ops": [
            _fleet(*_cars(16, *TOWN, step=7), dimensions=[{"os": ("ios", "android", "web")[n % 3]} for n in range(16)]),
            SNAPSHOT, _clock(600), SNAPSHOT, _clock(1300), SNAPSHOT,
        ],
    },
    {
        "name": "town, short trim", "graph": "town",
        "privacy": {"min_devices": 2, "trim_radius_m": 60.0, "window_seconds": 100}, "quality": {"window_seconds": 60},
        "ops": [_fleet(*_cars(16, *TOWN, step=3)), SNAPSHOT],
    },
]
"""What the aggregator is asked, in order."""


def _options(scenario: dict[str, Any]) -> dict[str, Any]:
    """Build the aggregator options of a scenario.

    Args:
        scenario (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: ``privacy=`` and ``quality=``.
    """
    options: dict[str, Any] = {"privacy": TrafficPrivacy(**scenario.get("privacy", {}))}
    if "quality" in scenario:
        quality: dict[str, Any] = dict(scenario["quality"])
        quality["dimensions"] = tuple(quality.get("dimensions", ()))
        options["quality"] = MatchQualityOptions(**quality)
    return options


def _position(point: tuple[int, float, float, float | None], start: int) -> LivePositionSchema:
    """Build the position a device sends.

    Args:
        point (tuple[int, float, float, float | None]): One of a track.
        start (int): Seconds past :data:`T0` the track starts.

    Returns:
        LivePositionSchema: The position.
    """
    ms, lat, lng, accuracy = point
    when: datetime = datetime.fromtimestamp(T0 + start, UTC) + timedelta(milliseconds=ms)
    return LivePositionSchema(lat=lat, lng=lng, accuracy_m=accuracy, recorded_at=when)


def _run_fleet(aggregator: TrafficAggregator, clock: list[float], operation: dict[str, Any], tracks: list[Track]) -> Any:
    """Feed every trip merged in time, processing every 20 s.

    Args:
        aggregator (TrafficAggregator): The aggregator.
        clock (list[float]): The server clock, moved with the positions.
        operation (dict[str, Any]): The operation.
        tracks (list[Track]): Every trace.

    Returns:
        Any: The answers per trip as ``0``/``1`` text, what each
        ``process`` released, and the open trips before the end.
    """
    trips: list[list[Any]] = operation["trips"]
    events: list[tuple[int, int, int]] = sorted(
        (1000 * start + point[0], trip, index)
        for trip, (_, track, start) in enumerate(trips)
        for index, point in enumerate(tracks[track])
    )
    kept: list[str] = ["" for _ in trips]
    released: list[int] = []
    due: int = events[0][0] + 20_000
    for ms, trip, index in events:
        while ms >= due:
            released.append(aggregator.process())
            due += 20_000
        clock[0] = T0 + ms / 1000
        device, track, start = trips[trip]
        dimensions = operation["dimensions"][trip] if operation["dimensions"] else None
        answer: bool = aggregator.add_position(device, _position(tracks[track][index], start), dimensions=dimensions)
        kept[trip] += str(int(answer))
    released.append(aggregator.process())
    active: int = aggregator.active_trips
    if operation["end"]:
        for device, _, _ in trips:
            aggregator.end_trip(device)
    return [kept, released, active]


def _scenario(scenario: dict[str, Any], graphs: dict[str, RoadGraph], tracks: list[Track]) -> dict[str, Any]:
    """Run one scenario.

    Args:
        scenario (dict[str, Any]): An entry of :data:`SCENARIOS`.
        graphs (dict[str, RoadGraph]): The networks.
        tracks (list[Track]): Every trace.

    Returns:
        dict[str, Any]: The entry with the answer of each operation.
    """
    clock: list[float] = [float(T0)]
    aggregator = TrafficAggregator(graphs[scenario["graph"]], clock=lambda: clock[0], **_options(scenario))
    answers: list[Any] = []
    for operation in scenario["ops"]:
        match operation["op"]:
            case "fleet":
                answers.append(_run_fleet(aggregator, clock, operation, tracks))
            case "clock":
                clock[0] = T0 + operation["at"]
                answers.append(None)
            case "process":
                answers.append([aggregator.process(), aggregator.active_trips])
            case "snapshot":
                answers.append(aggregator.snapshot().model_dump(mode="json"))
            case "quality":
                answers.append(aggregator.quality_snapshot().model_dump(mode="json"))
    return {**scenario, "answers": answers}


def _message(call: Callable[[], Any]) -> str | None:
    """Run a call that may refuse its arguments.

    Args:
        call (Callable[[], Any]): The call.

    Returns:
        str | None: The ``ValueError`` message, or ``None``.
    """
    try:
        call()
    except ValueError as error:
        return str(error)
    return None


def _errors() -> dict[str, Any]:
    """Record every refusal.

    Returns:
        dict[str, Any]: ``[arguments, message]`` pairs per kind.
    """
    privacy: list[dict[str, Any]] = [
        {}, {"min_devices": 1}, {"window_seconds": 0}, {"trim_radius_m": 0.0}, {"trip_gap_seconds": -1.0},
        {"max_accuracy_m": 0.0}, {"max_speed_kmh": 0.0}, {"min_edge_coverage_m": -0.5}, {"min_edge_coverage_m": 0.0},
    ]
    quality: list[dict[str, Any]] = [
        {}, {"window_seconds": 0}, {"max_cells": 0}, {"max_value_length": 0}, {"dimensions": ["a", "a"]},
        {"dimensions": [" "]}, {"dimensions": ["a", "b", "c", "d", "e"]}, {"dimensions": ["a", "b", "c", "d"]},
    ]
    tracker = MatchQualityTracker(MatchQualityOptions(dimensions=("os", "app"), max_value_length=4), min_devices=2)
    cells: list[dict[str, str]] = [
        {}, {"os": "ios"}, {"os": " ação ", "app": "1"}, {"os": "ações"}, {"os": "  "}, {"z": "1", "b'": "2"},
        {"os": "", "z": "1"}, {"app": "12345"},
    ]
    unknown = MatchQualityTracker(MatchQualityOptions(dimensions=("os",)), min_devices=2)
    street: RoadGraph = _streets(1, 2)
    position: LivePositionSchema = _position((0, BASE.latitude, BASE.longitude, 5.0), 0)
    return {
        "privacy": [[kwargs, _message(lambda: TrafficPrivacy(**kwargs))] for kwargs in privacy],
        "quality": [
            [kwargs, _message(lambda: MatchQualityOptions(**{**kwargs, "dimensions": tuple(kwargs.get("dimensions", ()))}))]
            for kwargs in quality
        ],
        "cells": [
            [cell, _message(lambda: tracker.cell_of(cell)) or list(tracker.cell_of(cell))] for cell in cells
        ],
        "unknown": list(unknown.cell_of({})),
        "min_devices": _message(lambda: MatchQualityTracker(MatchQualityOptions(), min_devices=1)),
        "without_quality": _message(
            lambda: TrafficAggregator(street).add_position("a", position, dimensions={"os": "ios"}),
        ),
        "quantile": _message(lambda: QualityHistogram((1.0,)).quantile(1.5)),
        "bounds": _message(lambda: QualityHistogram((2.0, 1.0))),
        "merge": _message(lambda: QualityHistogram((1.0,)).merge(QualityHistogram((2.0,)))),
    }


def _histograms() -> list[Any]:
    """Record quantiles of seeded values.

    Returns:
        list[Any]: ``[bounds, values, quantiles, total, largest]`` each.
    """
    rng: random.Random = random.Random(5)
    quantiles: list[float] = [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 0.99, 1.0]
    out: list[Any] = []
    for name in ("SNAP_DISTANCE_BUCKETS_M", "SAMPLING_INTERVAL_BUCKETS_S"):
        for values in (
            [], [3.33], [900.0], [float(n) for n in range(1, 41)], [0.0, 0.1, 0.1, 0.3],
            [round(abs(rng.gauss(0.0, 40.0)), 3) for _ in range(150)], [rng.uniform(0, 700) for _ in range(60)],
        ):
            histogram = QualityHistogram(getattr(match_quality, name))
            for value in values:
                histogram.add(value)
            out.append([name, values, [[q, histogram.quantile(q)] for q in quantiles], histogram.total])
    return out


def _parallel() -> list[Any]:
    """Record the tracker on hand-made matches over three edges.

    Returns:
        list[Any]: ``[ids, ys, edges, skip, overall]`` each.
    """
    jump: list[int | None] = [0] * 10 + [2] * 11
    near: list[int | None] = [0] * 10 + [1] * 11
    cases: list[tuple[list[str | None], list[float], list[int | None], int]] = [
        (["s:0", "s:1", "p:0"], [0, 0, 20], jump, 0),
        (["s-0", "s-1", "p-0"], [0, 0, 20], near, 0),
        (["way/7:0", "way/7:1", "way/8:0"], [0, 20, 40], near, 0),
        (["a", "b", "c"], [0, 20, 40], near, 0),
        ([None, None, None], [0, 0, 20], jump, 0),
        (["s:0", "s:1", "p:0"], [0, 0, 7.9], jump, 0),
        (["s:0", "s:1", "p:0"], [0, 0, 20], jump, 11),
        (["s:0", "s:1", "p:0"], [0, 0, 20], [0, 0, 0, 2, None, 0, 2, 0] + [None] * 5 + [2] * 8, 3),
    ]
    out: list[Any] = []
    for ids, ys, on, skip in cases:
        graph: RoadGraph = RoadGraph(
            [_at(0.0, ys[0]), _at(500.0, ys[0]), _at(1000.0, ys[1]), _at(0.0, ys[2]), _at(1000.0, ys[2])],
            [RoadEdge(0, 1, True, ids[0]), RoadEdge(1, 2, True, ids[1]), RoadEdge(3, 4, True, ids[2])],
        )
        points = [QualityTrackPoint(50.0 * i, 5.0, float(i)) for i in range(21)]
        matches: list[MatchedFix | None] = []
        for edge, p in zip(on, points, strict=True):
            if edge is None:
                matches.append(None)
                continue
            found = graph.project_onto(2 * edge, p.x, p.y)
            matches.append(MatchedFix(
                edge=graph.edges[edge], edge_index=edge, reversed=False, directed=2 * edge,
                point=graph.from_plane(found.px, found.py), distance_m=found.distance, offset_m=found.offset,
                inferred=False,
            ))
        result = RoadMatchResult(matches=matches, routes=[], breaks=1, dropped=0, unmatched=0)
        tracker = MatchQualityTracker(MatchQualityOptions(), min_devices=2)
        for device in (b"a", b"b"):
            tracker.record(float(T0), device, (), graph, points, result, skip=skip)
        out.append([ids, ys, on, skip, tracker.snapshot(T0 + 7200.0).overall.model_dump(mode="json")])
    return out


STORED: list[str] = [
    "{not json", "[]", "null", "{}", '{"edges": null}', '{"generated_at": "2026-01-01T00:00:00"}',
    '{"generated_at": "2026-01-01T00:00:00Z", "min_devices": 1}',
    '{"generated_at": "2026-01-01T00:00:00Z", "min_devices": 2, "extra": 1}',
    '{"quality": {"window_start": "2026-01-01"}}', '{"quality": {"window_start": "2026-01-01T00:00:00Z"}}',
]
"""Values another program may have left under the key."""


async def _flush(graphs: dict[str, RoadGraph], tracks: list[Track]) -> dict[str, Any]:
    """Flush to Redis and to the SSE bus.

    Args:
        graphs (dict[str, RoadGraph]): The networks.
        tracks (list[Track]): Every trace.

    Returns:
        dict[str, Any]: Redis, the frames and what ``load`` makes of each
        value of :data:`STORED`.
    """
    flush()
    redis: Redis = Redis.from_url(redis_url())
    bus: _Bus = _Bus()
    clock: list[float] = [float(T0)]

    async def audience() -> list[str]:
        """Name two viewers, one of them twice."""
        return ["ops", "ops", "dispatch"]

    aggregator = TrafficAggregator(
        graphs["street"], privacy=TrafficPrivacy(min_devices=2), quality=MatchQualityOptions(window_seconds=60),
        store=RedisTrafficSnapshotStore(redis), broker=SSEBroker(redis=bus, channel_prefix="traffic-test"),
        audience=audience, clock=lambda: clock[0],
    )
    _run_fleet(aggregator, clock, _fleet(*_cars(3, EAST, SPARSE)), tracks)
    clock[0] += 60.25
    await aggregator.flush()
    out: dict[str, Any] = {"redis": dump(), "frames": bus.frames, "stored": []}
    store = RedisTrafficSnapshotStore(redis)
    for value in STORED:
        raw_set(DEFAULT_TRAFFIC_SNAPSHOT_KEY, value)
        loaded = await store.load()
        out["stored"].append([value, None if loaded is None else loaded.model_dump(mode="json")])
    await redis.aclose()
    return out


def _box(x0: float, y0: float, x1: float, y1: float) -> str:
    """Write the query string of a box.

    Args:
        x0 (float): West edge, metres.
        y0 (float): South edge, metres.
        x1 (float): East edge, metres.
        y1 (float): North edge, metres.

    Returns:
        str: The four bounds.
    """
    a, b = _at(x0, y0), _at(x1, y1)
    return (
        f"min_latitude={a.latitude}&max_latitude={b.latitude}"
        f"&min_longitude={a.longitude}&max_longitude={b.longitude}"
    )


REQUESTS: list[dict[str, Any]] = [
    {"path": f"/traffic?{_box(450, -50, 650, 50)}"},
    {"path": f"/traffic?{_box(-100, -50, 5000, 50)}"},
    {"path": f"/traffic?{_box(9000, -50, 9100, 50)}"},
    {"path": f"/traffic?{_box(650, -50, 450, 50)}"},
    {"path": f"/traffic?{_box(450, 50, 650, -50)}"},
    {"path": "/traffic"},
    {"path": "/traffic?min_latitude=-91&max_latitude=x&min_longitude=181&max_longitude="},
    {"path": "/traffic?min_latitude=nan&max_latitude=1&min_longitude=1&max_longitude=2"},
    {"path": "/traffic?min_latitude=50&min_latitude=-10&max_latitude=1&min_longitude=-50&max_longitude=2&other=1"},
    {"path": "/traffic", "user": "x"},
    {"path": f"/traffic?{_box(450, -50, 650, 50)}", "user": None},
    {"path": f"/traffic?{_box(450, -50, 650, 50)}", "empty": True},
    {"path": f"/traffic?{_box(450, -50, 650, 50)}", "method": "POST"},
    {"path": f"/traffic/graph?{_box(150, -50, 250, 50)}"},
    {"path": f"/traffic/graph?{_box(9000, -50, 9100, 50)}"},
    {"path": "/traffic/graph"},
    {"path": f"/traffic/graph?{_box(150, -50, 250, 50)}", "user": "x"},
    {"path": "/traffic/quality"},
    {"path": "/traffic/quality", "empty": True},
    {"path": "/traffic/quality", "user": "x"},
]
"""What the traffic routers are asked."""


async def _ops_only(x_user: str = Header(default="")) -> None:
    """Let only the operations team read."""
    if x_user != "ops":
        raise ForbiddenException()


def _router(snapshot: dict[str, Any], graph: RoadGraph) -> list[dict[str, Any]]:
    """Send every request to an app over a stored snapshot.

    Args:
        snapshot (dict[str, Any]): What the store holds.
        graph (RoadGraph): The network behind ``/graph``.

    Returns:
        list[dict[str, Any]]: The requests with what came back.
    """
    out: list[dict[str, Any]] = []
    for case in REQUESTS:
        store = InMemoryTrafficSnapshotStore()
        if not case.get("empty"):
            asyncio.run(store.save(TrafficSnapshotSchema.model_validate(snapshot), 3600))
        app: FastAPI = FastAPI()
        register_exception_handlers(app)
        app.include_router(make_match_quality_router(store, authorize=_ops_only))
        app.include_router(make_traffic_router(store, authorize=_ops_only, graph=graph))
        user: str | None = case.get("user", "ops")
        with TestClient(app) as client:
            response = client.request(
                case.get("method", "GET"), case["path"], headers={} if user is None else {"X-User": user},
            )
        out.append({**case, "status": response.status_code, "response": response.text})
    return out


def _live(graphs: dict[str, RoadGraph], tracks: list[Track]) -> list[dict[str, Any]]:
    """Post two trips to the live router that also feeds the traffic.

    Args:
        graphs (dict[str, RoadGraph]): The networks.
        tracks (list[Track]): Every trace.

    Returns:
        list[dict[str, Any]]: Per header, what the aggregator published.
    """
    out: list[dict[str, Any]] = []

    async def allow(channel_id: str) -> None:
        """Let anyone publish."""

    async def active(channel_id: str) -> bool:
        """Refuse only the channel that ended."""
        return channel_id != "ended"

    async def os_of(channel_id: str, x_os: str = Header(default="")) -> dict[str, str] | None:
        """Read the dimension from the header."""
        return {"os": x_os} if x_os else None

    for header in ("ios", "x" * 40):
        flush()
        clock: list[float] = [float(T0)]
        aggregator = TrafficAggregator(
            graphs["street"], privacy=TrafficPrivacy(min_devices=2), clock=lambda: clock[0],
            quality=MatchQualityOptions(window_seconds=600, dimensions=("os",)),
        )
        app: FastAPI = FastAPI()
        register_exception_handlers(app)
        store = LivePositionStore(Redis.from_url(redis_url()), clock=lambda: clock[0])
        app.include_router(make_live_position_router(
            store, authorize=allow, channel_active=active, traffic=aggregator, traffic_dimensions=os_of,
        ))
        accepted: str = ""
        with TestClient(app) as client:
            for channel in ("bus-1", "bus-2", "ended"):
                for point in tracks[SPARSE]:
                    clock[0] = T0 + point[0] / 1000
                    body: str = _position(point, 0).model_dump_json()
                    response = client.post(f"/live/{channel}/position", content=body, headers={"X-OS": header, "Content-Type": "application/json"})
                    accepted += str(int(response.json().get("accepted", False)))
        trips: int = aggregator.active_trips
        for channel in ("bus-1", "bus-2", "ended"):
            aggregator.end_trip(channel)
        edges = aggregator.snapshot().model_dump(mode="json")["edges"]
        clock[0] = T0 + 601.0
        case: dict[str, Any] = {"header": header, "accepted": accepted, "trips": trips, "edges": edges}
        case["quality"] = None
        if header == "ios":
            case["quality"] = aggregator.quality_snapshot().model_dump(mode="json")
        out.append(case)
    return out


def record_geo_traffic() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    graphs: dict[str, RoadGraph] = _graphs()
    tracks: list[Track] = _tracks(graphs["town"])
    scenarios: list[dict[str, Any]] = [_scenario(scenario, graphs, tracks) for scenario in SCENARIOS]
    stored: dict[str, Any] = next(s for s in scenarios if s["name"] == "outliers")["answers"][1]
    quality: dict[str, Any] = next(s for s in scenarios if s["name"] == "by os 1")["answers"][2]
    snapshot: dict[str, Any] = {**stored, "quality": quality}
    privacy: TrafficPrivacy = TrafficPrivacy()
    options: MatchQualityOptions = MatchQualityOptions()
    return {
        "defaults": {
            "event": DEFAULT_TRAFFIC_EVENT,
            "key": DEFAULT_TRAFFIC_SNAPSHOT_KEY,
            "floor": TRAFFIC_MIN_DEVICES_FLOOR,
            "bbox_error": TRAFFIC_INVALID_BBOX_ERROR,
            "privacy": {name: getattr(privacy, name) for name in TrafficPrivacy.__slots__},
            "quality": {name: getattr(options, name) for name in MatchQualityOptions.__slots__},
            "thresholds": [
                match_quality.STRAIGHT_HALF_M, match_quality.STRAIGHT_MAX_TURN_DEG, match_quality.PARALLEL_MAX_DEG,
                match_quality.PARALLEL_MIN_OFFSET_M,
            ],
            "max_dimensions": match_quality.MATCH_QUALITY_MAX_DIMENSIONS,
            "unknown": match_quality.UNKNOWN_DIMENSION_VALUE,
            "snap_buckets": _compact(match_quality.SNAP_DISTANCE_BUCKETS_M),
            "interval_buckets": _compact(match_quality.SAMPLING_INTERVAL_BUCKETS_S),
            "references": [reference.model_dump(mode="json") for reference in MATCH_QUALITY_REFERENCES],
        },
        "errors": _errors(),
        "histograms": _compact(_histograms()),
        "graphs": {name: _compact(graph.to_dict()) for name, graph in graphs.items()},
        "tracks": [_compact(track) for track in tracks],
        "scenarios": [{**scenario, "answers": _compact(scenario["answers"])} for scenario in scenarios],
        "parallel": _compact(_parallel()),
        "flush": asyncio.run(_flush(graphs, tracks)),
        "snapshot": _compact(snapshot),
        "router": _router(snapshot, graphs["street"]),
        "live": _live(graphs, tracks),
    }
