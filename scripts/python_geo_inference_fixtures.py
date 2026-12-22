"""Record the Python road inference for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_inference.json``. Sections:

- ``defaults``: the constants and the default arguments.
- ``errors``: the ``ValueError`` messages of ``OffRoadDensity``.
- ``cells``: the cell of seeded coordinates, and the centre of that cell.
- ``densities``: positions added by hand across blocks and epochs, and what
  ``to_dict`` holds after each ``roll``.
- ``shapes``: committed cells in many shapes, what ``infer_road_candidates``
  draws from them under several options, and the GeoJSON.
- ``fleet``: a fleet driving a street the graph lacks through
  ``TrafficAggregator(density=...)``.
- ``candidate``: what ``RoadCandidateSchema`` accepts and refuses.

No hash is recorded, so two runs write the same file. Long lists are stored
as compact JSON text.
"""

import inspect
import math
import random
from collections.abc import Callable, Iterable
from typing import Any

from pydantic import ValidationError

from python_geo_roads_fixtures import _compact
from python_geo_traffic_fixtures import BASE, T0, Track, _at, _line, _position
from tempest_fastapi_sdk.geo import (
    DEFAULT_DENSITY_BLOCK_CELLS,
    DEFAULT_DENSITY_CELL_M,
    DEFAULT_DENSITY_EPOCH_SECONDS,
    DEFAULT_OFF_ROAD_M,
    OffRoadDensity,
    RoadCandidateSchema,
    RoadEdge,
    RoadGraph,
    TrafficAggregator,
    TrafficPrivacy,
    infer_road_candidates,
    road_candidates_geojson,
)

DAY: int = 86_400

Cell = tuple[int, int]
"""Column and row."""


def _grid() -> RoadGraph:
    """Build two streets 400 m apart, joined at both ends.

    The street at x = 300 m, which the fleet drives, is missing.

    Returns:
        RoadGraph: The network.
    """
    corners: list[tuple[float, float]] = [(0, 0), (300, 0), (600, 0), (0, 400), (300, 400), (600, 400)]
    pairs: list[Cell] = [(0, 1), (1, 2), (3, 4), (4, 5), (0, 3), (2, 5)]
    return RoadGraph([_at(x, y) for x, y in corners], [RoadEdge(a, b, True, f"g-{a}{b}") for a, b in pairs])


def _errors() -> list[Any]:
    """Collect the messages of invalid options.

    Returns:
        list[Any]: ``[kwargs, message]`` per case.
    """
    cases: list[dict[str, Any]] = [
        {"min_devices": 1}, {"min_devices": 0}, {"cell_m": 0.0}, {"cell_m": -5.0}, {"off_road_m": 0.0},
        {"block_cells": 0}, {"epoch_seconds": 0}, {"min_devices": 1, "cell_m": 0.0},
    ]
    found: list[Any] = []
    for kwargs in cases:
        try:
            OffRoadDensity(BASE, **kwargs)
        except ValueError as error:
            found.append([kwargs, str(error)])
    return found


def _cells() -> list[Any]:
    """Place seeded coordinates on two grids.

    Returns:
        list[Any]: ``[cell_m, latitude, longitude, cell, centre]`` per point.
    """
    rng: random.Random = random.Random(114)
    found: list[Any] = []
    for cell_m in (5.0, 7.3):
        density: OffRoadDensity = OffRoadDensity(BASE, cell_m=cell_m)
        for _ in range(200):
            point = _at(rng.uniform(-9000.0, 9000.0), rng.uniform(-9000.0, 9000.0))
            cell: Cell = density.cell_of(point)
            centre = density.centre_of(cell)
            found.append([cell_m, point.latitude, point.longitude, cell, [centre.latitude, centre.longitude]])
    return found


def _density(name: str, kwargs: dict[str, Any], operations: list[Any]) -> dict[str, Any]:
    """Replay hand-made additions and rolls.

    Args:
        name (str): Name of the case.
        kwargs (dict[str, Any]): Options of the density.
        operations (list[Any]): ``["add", device, x, y, t]`` in plane metres,
            or ``["roll", now]``.

    Returns:
        dict[str, Any]: The operations with coordinates, and the dict after
        each roll.
    """
    density: OffRoadDensity = OffRoadDensity(BASE, **kwargs)
    sent: list[Any] = []
    answers: list[Any] = []
    for operation in operations:
        if operation[0] == "add":
            _, device, x, y, t = operation
            point = _at(x, y)
            density.add(device.encode(), point, t)
            sent.append(["add", device, point.latitude, point.longitude, t])
        else:
            density.roll(operation[1])
            sent.append(operation)
            answers.append(density.to_dict())
    return {"name": name, "options": kwargs, "ops": _compact(sent), "answers": _compact(answers)}


def _densities() -> list[dict[str, Any]]:
    """Build the hand-made densities.

    Returns:
        list[dict[str, Any]]: One entry per case.
    """
    rng: random.Random = random.Random(5)
    scattered: list[Any] = [
        ["add", f"bus-{rng.randrange(9)}", rng.uniform(-60.0, 60.0), rng.uniform(-60.0, 60.0), rng.uniform(0.0, 3.0 * DAY)]
        for _ in range(900)
    ]
    five: list[Any] = [["add", f"d{n}", 2.0 + 5 * n, 1.0, 10.0 + n] for n in range(5)]
    return [
        _density("k in the block", {}, [*five, ["roll", DAY - 1.0], ["roll", float(DAY)]]),
        _density("below k", {}, [*five[:4], five[0], ["roll", float(DAY)]]),
        _density("k across two blocks is not k", {}, [
            *five[:3], *[["add", f"e{n}", 26.0, 1.0, 5.0] for n in range(3)], ["roll", float(DAY)],
        ]),
        _density("k across two epochs is not k", {"min_devices": 2}, [
            ["add", "a", 1.0, 1.0, 5.0], ["add", "b", 1.0, 1.0, DAY + 5.0], ["roll", 2.0 * DAY],
        ]),
        _density("late is ignored", {"min_devices": 2}, [
            ["roll", float(DAY)], ["add", "a", 1.0, 1.0, 5.0], ["add", "b", 1.0, 1.0, 5.0], ["roll", 2.0 * DAY],
        ]),
        _density("scattered", {"min_devices": 2}, [*scattered, *[["roll", float(DAY * n)] for n in (1, 2, 3)]]),
        _density(
            "other grid",
            {"min_devices": 3, "cell_m": 7.5, "block_cells": 3, "epoch_seconds": 3600, "off_road_m": 12.0},
            [*scattered, *[["roll", float(DAY * n)] for n in (1, 3)]],
        ),
    ]


def _thick(path: Iterable[tuple[float, float]], rng: random.Random, width: float) -> dict[Cell, tuple[int, int]]:
    """Scatter counts around a path, as a noisy fleet leaves them.

    Args:
        path (Iterable[tuple[float, float]]): Points in cells.
        rng (random.Random): The seeded source.
        width (float): Standard deviation, in cells.

    Returns:
        dict[Cell, tuple[int, int]]: ``(points, devices)`` per cell.
    """
    counts: dict[Cell, tuple[int, int]] = {}
    for x, y in path:
        for _ in range(12):
            cell: Cell = (math.floor(x + rng.gauss(0.0, width)), math.floor(y + rng.gauss(0.0, width)))
            points, _devices = counts.get(cell, (0, 0))
            counts[cell] = (points + 1, rng.randrange(5, 40))
    return counts


def _segment(x0: float, y0: float, x1: float, y1: float) -> list[tuple[float, float]]:
    """Sample a segment once per half cell.

    Args:
        x0 (float): Start column.
        y0 (float): Start row.
        x1 (float): End column.
        y1 (float): End row.

    Returns:
        list[tuple[float, float]]: The points.
    """
    steps: int = max(1, round(2 * math.hypot(x1 - x0, y1 - y0)))
    return [(x0 + (x1 - x0) * i / steps, y0 + (y1 - y0) * i / steps) for i in range(steps + 1)]


def _shapes() -> dict[str, dict[Cell, tuple[int, int]]]:
    """Draw the committed cells of every shape.

    Returns:
        dict[str, dict[Cell, tuple[int, int]]]: Counts per cell, per shape.
    """
    rng: random.Random = random.Random(640)
    ring: list[tuple[float, float]] = [
        (60 + 18 * math.cos(math.tau * i / 200), 40 + 18 * math.sin(math.tau * i / 200)) for i in range(200)
    ]
    winding: list[tuple[float, float]] = [(20 + i / 3, 40 + 12 * math.sin(i / 25)) for i in range(250)]
    return {
        "missing street": _thick(_segment(60, 5, 60, 75), rng, 0.8),
        "diagonal": _thick(_segment(10, 10, 110, 70), rng, 0.8),
        "crossing": _thick([*_segment(60, 8, 60, 72), *_segment(20, 40, 100, 44)], rng, 0.7),
        "ring": _thick(ring, rng, 0.7),
        "clean ring": {(math.floor(x), math.floor(y)): (9, 6) for x, y in ring},
        "winding": _thick(winding, rng, 1.0),
        "along a known road": _thick(_segment(5, 2, 115, 2), rng, 0.6),
        "leaves a known road": _thick([*_segment(5, 3, 60, 3), *_segment(60, 3, 80, 60)], rng, 0.6),
        "blob": {(x, y): (rng.randrange(1, 9), 5) for x in range(30, 60) for y in range(30, 55) if rng.random() < 0.7},
        "noise": {(rng.randrange(-40, 160), rng.randrange(-40, 120)): (rng.randrange(1, 9), 5) for _ in range(3000)},
        "one cell": {(60, 40): (50, 9)},
        "empty": {},
    }


OPTIONS: list[dict[str, Any]] = [
    {},
    {"connect_m": 0.0},
    {"connect_m": 150.0, "min_points": 1},
    {"min_length_m": 0.0, "min_novel_fraction": 0.0},
    {"min_points": 5, "min_length_m": 120.0, "min_novel_fraction": 1.0},
]


def _inferred(name: str, cells: dict[Cell, tuple[int, int]]) -> dict[str, Any]:
    """Infer the candidates of one shape under every option set.

    Args:
        name (str): Name of the shape.
        cells (dict[Cell, tuple[int, int]]): Its counts.

    Returns:
        dict[str, Any]: The persisted density, the candidates per option set
        over the grid, over no road at all, and the GeoJSON of the first.
    """
    density: OffRoadDensity = OffRoadDensity(BASE)
    density.cells = dict(cells)
    grid: RoadGraph = _grid()
    dump: Callable[[list[RoadCandidateSchema]], list[Any]] = lambda found: [c.model_dump(mode="json") for c in found]
    return {
        "name": name,
        "density": _compact(density.to_dict()),
        "candidates": _compact([dump(infer_road_candidates(density, grid, **options)) for options in OPTIONS]),
        "without_roads": _compact(dump(infer_road_candidates(density, RoadGraph([], [])))),
        "geojson": _compact(road_candidates_geojson(infer_road_candidates(density, grid))),
    }


def _route(s: float) -> tuple[float, float]:
    """Drive in, north through the unmapped street, and out, at 10 m/s.

    Args:
        s (float): Seconds.

    Returns:
        tuple[float, float]: Position, metres.
    """
    d: float = 10.0 * s
    if d <= 300:
        return d, 0.0
    if d <= 700:
        return 300.0, d - 300
    return 300.0 + d - 700, 400.0


def _fleet() -> list[dict[str, Any]]:
    """Drive fleets of several sizes through the missing street.

    Returns:
        list[dict[str, Any]]: Per fleet, the tracks, the density before and
        after its epoch closes, and the candidates.
    """
    found: list[dict[str, Any]] = []
    for name, devices, noise in (("below k", 4, 3.0), ("at k", 5, 3.0), ("busy", 14, 5.0)):
        clock: list[float] = [float(T0)]
        density: OffRoadDensity = OffRoadDensity(BASE)
        graph: RoadGraph = _grid()
        aggregator: TrafficAggregator = TrafficAggregator(
            graph, privacy=TrafficPrivacy(min_devices=2, window_seconds=600), density=density, clock=lambda c=clock: c[0]
        )
        tracks: list[Track] = [_line(_route, 100, noise=noise, seed=n) for n in range(devices)]
        for n, track in enumerate(tracks):
            for i, point in enumerate(track):
                clock[0] = T0 + 60 * n + point[0] / 1000
                aggregator.add_position(f"bus-{n}", _position(point, 60 * n))
                if i % 20 == 19:
                    aggregator.process()
            aggregator.end_trip(f"bus-{n}")
        aggregator.snapshot()
        before: dict[str, Any] = density.to_dict()
        clock[0] = T0 + 2.0 * DAY
        aggregator.process()
        found.append({
            "name": name, "tracks": _compact(tracks), "before": _compact(before),
            "after": _compact(density.to_dict()),
            "candidates": _compact([c.model_dump(mode="json") for c in infer_road_candidates(density, graph)]),
        })
    return found


def _candidate() -> list[Any]:
    """Validate bodies against ``RoadCandidateSchema``.

    Returns:
        list[Any]: ``[body, dump]`` or ``[body, {"errors": [...]}]``.
    """
    least: dict[str, Any] = {"length_m": 41.5, "points": 3, "devices": 5, "novel_fraction": 0.9}
    bodies: list[dict[str, Any]] = [
        least,
        {**least, "status": "candidate", "coordinates": [{"latitude": -5.0, "longitude": -42.0}]},
        {**least, "status": "accepted"},
        {**least, "length_m": -1.0, "novel_fraction": 1.5},
        {},
    ]
    found: list[Any] = []
    for body in bodies:
        try:
            found.append([body, RoadCandidateSchema.model_validate(body).model_dump(mode="json")])
        except ValidationError as error:
            found.append([body, {"errors": error.errors(include_url=False)}])
    return found


def record_geo_inference() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    signature = inspect.signature(infer_road_candidates).parameters.values()
    density: dict[str, Any] = OffRoadDensity(BASE).to_dict()
    return {
        "defaults": {
            "constants": [
                DEFAULT_DENSITY_CELL_M, DEFAULT_OFF_ROAD_M, DEFAULT_DENSITY_BLOCK_CELLS, DEFAULT_DENSITY_EPOCH_SECONDS,
            ],
            "density": density,
            "infer": {p.name: p.default for p in signature if p.kind is inspect.Parameter.KEYWORD_ONLY},
        },
        "errors": _errors(),
        "graph": _compact(_grid().to_dict()),
        "cells": _compact(_cells()),
        "densities": _densities(),
        "options": OPTIONS,
        "shapes": [_inferred(name, cells) for name, cells in _shapes().items()],
        "fleet": _fleet(),
        "candidate": _candidate(),
    }
