"""Record the Python road graph, OSM readers and map-matcher for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_roads.json``. Sections:

- ``hypot``: ``math.hypot``, whose last bit differs from the C library's.
- ``defaults``: the constants and the default tuning.
- ``graph``: a seeded town (a jittered grid with one-way streets, missing
  blocks and a repeated segment) with the answers of every query.
- ``graph_errors`` and ``option_errors``: the ``ValueError`` messages.
- ``osm``: documents in both shapes with the graph each becomes, or ``null``
  when Python raises.
- ``matching``: seeded noisy traces over the town, timed and untimed, under
  several tunings.
- ``parity``: the scenarios of the Python SDK's own parity fixture (recorded
  from ``tempest-react-sdk``) that carry their own graph, answered by Python.

Long numeric lists are stored as compact JSON text, so the file stays small.
"""

import json
import math
import pathlib
import random
from collections.abc import Callable
from typing import Any

import tempest_fastapi_sdk
from tempest_fastapi_sdk.geo import (
    OSM_DRIVABLE_HIGHWAYS,
    OSM_GEOJSON_COORDINATE_DIGITS,
    OSM_GRAPH_CACHE_SIZE,
    ROAD_GRID_CELL_M,
    ROAD_MATCH_DEFAULTS,
    BoundingBox,
    Coordinate,
    RoadEdge,
    RoadGraph,
    RoadMatchOptions,
    RoadMatchResult,
    match_to_roads,
    road_graph_from_osm_json,
)

SIDE: int = 9
"""Corners per side of the town."""

PARITY: pathlib.Path = (
    pathlib.Path(tempest_fastapi_sdk.__file__).parent.parent / "tests" / "geo" / "fixtures" / "map_matching_parity.json"
)
"""The Python SDK's own fixture, in the pinned copy."""

OPTION_NAMES: dict[str, str] = {
    "radiusM": "radius_m", "detourPerSecondM": "detour_per_second_m", "maxIntervalS": "max_interval_s",
}
"""TypeScript option name to ``RoadMatchOptions`` field."""


def _compact(value: Any) -> str:
    """Serialize without spaces.

    Args:
        value (Any): Any JSON value.

    Returns:
        str: The text.
    """
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def _town(rng: random.Random) -> RoadGraph:
    """Build the town.

    Args:
        rng (random.Random): The seeded source.

    Returns:
        RoadGraph: About 80 corners, 100 m apart, jittered.
    """
    nodes: list[Coordinate] = [
        Coordinate(
            latitude=-5.09 + (row + rng.uniform(-0.1, 0.1)) * 0.0009,
            longitude=-42.80 + (column + rng.uniform(-0.1, 0.1)) * 0.0009,
        )
        for row in range(SIDE)
        for column in range(SIDE)
    ]
    edges: list[RoadEdge] = []
    for row in range(SIDE):
        for column in range(SIDE):
            at: int = row * SIDE + column
            for end, inside in ((at + 1, column + 1 < SIDE), (at + SIDE, row + 1 < SIDE)):
                if not inside or rng.random() < 0.08:
                    continue
                a, b = (at, end) if rng.random() < 0.5 else (end, at)
                edges.append(RoadEdge(
                    start=a, end=b, two_way=rng.choice([True, True, None, False]),
                    id=None if rng.random() < 0.2 else f"way/{at}:{end}",
                    data={"name": f"Rua {row}", "maxspeed": 40} if rng.random() < 0.5 else {},
                ))
    edges.append(RoadEdge(start=0, end=SIDE * SIDE - 1, two_way=True, id="avenue"))
    edges.append(RoadEdge(start=edges[0].start, end=edges[0].end, id="twin"))
    edges.append(RoadEdge(start=3, end=3, id="loop"))
    return RoadGraph(nodes, edges)


def _queries(graph: RoadGraph, rng: random.Random) -> dict[str, Any]:
    """Ask the graph everything it answers.

    Args:
        graph (RoadGraph): The town.
        rng (random.Random): The seeded source.

    Returns:
        dict[str, Any]: One compact list per query.
    """
    directed: range = range(graph.directed_edge_count)
    points: list[Coordinate] = [
        Coordinate(latitude=rng.uniform(-5.092, -5.080), longitude=rng.uniform(-42.802, -42.790)) for _ in range(60)
    ]
    near: list[Any] = []
    for index, point in enumerate(points):
        x, y = graph.to_plane(point)
        radius, limit = [(200.0, 16), (60.0, 3), (25.0, 1), (500.0, 40), (0.5, 5), (100.0, 0)][index % 6]
        back = graph.from_plane(x, y)
        near.append([
            [point.latitude, point.longitude], radius, limit, [x, y], [back.latitude, back.longitude],
            [list(found) for found in graph.candidates_near(x, y, radius, limit)],
            graph.distance_to_road_m(point, radius),
        ])
    paths: list[Any] = []
    for index in range(40):
        source, target = rng.randrange(SIDE * SIDE), rng.randrange(SIDE * SIDE)
        limit = [None, 300.0, 700.0][index % 3]
        dist, prev = graph.shortest_paths(source, [target], math.inf if limit is None else limit)
        paths.append([
            source, target, limit, sorted([node, metres] for node, metres in dist.items()), graph.path_to(prev, target),
        ])
    boxes: list[Any] = []
    for south, west, size in ((-5.0895, -42.7995, 0.002), (-5.2, -42.9, 0.01), (-5.1, -42.81, 0.1)):
        box = BoundingBox(
            min_latitude=south, max_latitude=south + size, min_longitude=west, max_longitude=west + size
        )
        boxes.append({"bbox": box.model_dump(), "tile": _compact(graph.extract(box).to_dict())})
    return {
        "keys": _compact([graph.edge_key(d) for d in directed]),
        "reverse": _compact([graph.reverse_of(d) for d in directed]),
        "coordinates": _compact([
            [[p.latitude, p.longitude] for p in graph.edge_coordinates(d)] for d in directed
        ]),
        "node_xy": _compact([graph.node_xy(node) for node in range(len(graph.nodes))]),
        "near": _compact(near),
        "paths": _compact(paths),
        "extract": boxes,
    }


def _answer(result: RoadMatchResult) -> str:
    """Serialize a match result.

    Args:
        result (RoadMatchResult): The result.

    Returns:
        str: Compact JSON.
    """
    return _compact({
        "matches": [
            None if m is None else [
                m.edge_index, m.reversed, m.directed, m.point.latitude, m.point.longitude, m.distance_m, m.offset_m,
                m.inferred,
            ]
            for m in result.matches
        ],
        "routes": [
            [[[t.edge_index, t.reversed] for t in r.edges], r.first_fix, r.last_fix] for r in result.routes
        ],
        "counters": [result.breaks, result.dropped, result.unmatched],
    })


def _case(
    name: str, graph: RoadGraph, fixes: list[Coordinate], options: dict[str, Any], times: list[float | None] | None,
) -> dict[str, Any]:
    """Match one trace.

    Args:
        name (str): The case's name.
        graph (RoadGraph): The network.
        fixes (list[Coordinate]): The trace.
        options (dict[str, Any]): Fields of ``RoadMatchOptions``.
        times (list[float | None] | None): The timestamps.

    Returns:
        dict[str, Any]: The input and the answer.
    """
    return {
        "name": name,
        "fixes": _compact([[fix.latitude, fix.longitude] for fix in fixes]),
        "options": options,
        "timestamps": None if times is None else _compact(times),
        "answer": _answer(match_to_roads(fixes, graph, RoadMatchOptions(**options), timestamps=times)),
    }


def _trace(graph: RoadGraph, rng: random.Random, step: float, noise: float) -> list[Coordinate]:
    """Drive a random shortest path and sample it with noise.

    Args:
        graph (RoadGraph): The town.
        rng (random.Random): The seeded source.
        step (float): Metres between fixes.
        noise (float): Standard deviation of the noise, metres.

    Returns:
        list[Coordinate]: The fixes.
    """
    path: list[int] = []
    while len(path) < 5:
        source, target = rng.randrange(SIDE * SIDE), rng.randrange(SIDE * SIDE)
        path = graph.path_to(graph.shortest_paths(source, [target], math.inf)[1], target)
    fixes: list[Coordinate] = []
    ahead: float = 0.0
    for directed in path:
        length: float = graph.dir_length[directed]
        (ax, ay), (bx, by) = graph.node_xy(graph.dir_from[directed]), graph.node_xy(graph.dir_to[directed])
        while ahead < length:
            part: float = ahead / length
            fixes.append(graph.from_plane(
                ax + (bx - ax) * part + rng.gauss(0, noise), ay + (by - ay) * part + rng.gauss(0, noise)
            ))
            ahead += step
        ahead -= length
    return fixes


def _matching(graph: RoadGraph, rng: random.Random) -> list[dict[str, Any]]:
    """Match seeded traces under several tunings.

    Args:
        graph (RoadGraph): The town.
        rng (random.Random): The seeded source.

    Returns:
        list[dict[str, Any]]: The cases.
    """
    cases: list[dict[str, Any]] = [_case("empty", graph, [], {}, None)]
    tunings: list[dict[str, Any]] = [
        {}, {"sigma_m": 4.0, "beta_m": 10.0, "radius_m": 60.0}, {"max_candidates": 2, "max_detour_m": 20.0},
        {"min_spacing_m": 0.0, "radius_m": 40.0}, {"detour_per_second_m": 0.0},
    ]
    for index in range(20):
        step, noise = [(10.0, 4.0), (25.0, 8.0), (90.0, 6.0), (220.0, 5.0)][index % 4]
        fixes = _trace(graph, rng, step, noise)
        if index % 5 == 2:
            fixes[len(fixes) // 2] = Coordinate(latitude=-5.3, longitude=-42.5)
        times: list[float | None] | None = None
        if index % 2:
            times = [1767225600.0 + n * step / 10.0 for n in range(len(fixes))]
            if index % 3 == 0:
                times[len(times) // 2] = None
                times[-1] = times[0]
        cases.append(_case(f"trace {index}", graph, fixes, tunings[index % len(tunings)], times))
    return cases


def _parity() -> list[dict[str, Any]]:
    """Answer the block scenarios of the Python SDK's parity fixture.

    Returns:
        list[dict[str, Any]]: The cases, each with its graph.
    """
    cases: list[dict[str, Any]] = []
    for name, scenario in json.loads(PARITY.read_text())["scenarios"].items():
        if "graph" not in scenario:
            continue
        graph: RoadGraph = RoadGraph.from_dict(scenario["graph"])
        raw: list[dict[str, Any]] = scenario["fixes"]
        times: list[float | None] = [f["timestamp"] / 1000 if f.get("timestamp") is not None else None for f in raw]
        options: dict[str, Any] = {OPTION_NAMES[k]: v for k, v in scenario.get("options", {}).items()}
        fixes: list[Coordinate] = [Coordinate.model_validate(f) for f in raw]
        cases.append({"graph": _compact(graph.to_dict()), **_case(name, graph, fixes, options, times)})
    return cases


def _message(call: Callable[[], Any]) -> str:
    """Return the ``ValueError`` message of a call.

    Args:
        call (Callable[[], Any]): The call.

    Returns:
        str: The message.

    Raises:
        RuntimeError: When the call does not raise.
    """
    try:
        call()
    except ValueError as error:
        return str(error)
    raise RuntimeError("expected a ValueError")


def _node(ref: Any, lat: Any, lon: Any) -> dict[str, Any]:
    """Build an Overpass node.

    Args:
        ref (Any): Its id.
        lat (Any): Latitude.
        lon (Any): Longitude.

    Returns:
        dict[str, Any]: The element.
    """
    return {"type": "node", "id": ref, "lat": lat, "lon": lon}


def _way(ref: Any, nodes: Any, **tags: Any) -> dict[str, Any]:
    """Build an Overpass way.

    Args:
        ref (Any): Its id.
        nodes (Any): Node ids.
        **tags (Any): Its tags.

    Returns:
        dict[str, Any]: The element.
    """
    return {"type": "way", "id": ref, "nodes": nodes, "tags": tags}


def _line(coordinates: Any, props: Any, kind: str = "LineString", **extra: Any) -> dict[str, Any]:
    """Build a GeoJSON feature.

    Args:
        coordinates (Any): The geometry's coordinates.
        props (Any): The properties.
        kind (str): The geometry type.
        **extra (Any): Other members of the feature.

    Returns:
        dict[str, Any]: The feature.
    """
    return {"type": "Feature", **extra, "properties": props, "geometry": {"type": kind, "coordinates": coordinates}}


NODES: list[dict[str, Any]] = [_node(n, -5.09, -42.80 + n * 0.001) for n in range(1, 7)]
ROAD: dict[str, Any] = {"highway": "residential"}
A: list[Any] = [-42.8, -5.09]
B: list[Any] = [-42.799, -5.09, 12.5]
C: list[Any] = [-42.79800004, -5.09000006]
C_AGAIN: list[Any] = [-42.79800001, -5.09000014]


def _collection(*features: Any) -> dict[str, Any]:
    """Wrap features in a ``FeatureCollection``.

    Args:
        *features (Any): The features.

    Returns:
        dict[str, Any]: The document.
    """
    return {"type": "FeatureCollection", "features": list(features)}


OSM_DOCUMENTS: list[Any] = [
    {"elements": [
        *NODES,
        _way(10, [1, 2, 3], highway="residential", name="Rua A", maxspeed="40", surface="asphalt"),
        _way(11, [3, 4], highway="primary", oneway="yes"), _way(12, [4, 5], highway="primary", oneway="-1"),
        _way(13, [1, 5], highway="footway"), _way(14, [2, 99, 4, 5, 98, 6], highway="service"),
        _way(15, [5, 5, 6], highway="road", oneway=" Reverse "), _way(16, [1, 6], highway="motorway"),
        _way(17, [1, 6], highway="motorway", oneway="no"), _way(18, [2, 6], highway="tertiary", junction="Roundabout"),
        _way(19, [2, 6], highway="tertiary", junction="circular", oneway="alternating"),
        _way(20, [2, 6], highway="service", area="yes"), _way(21, [2, 6], name="no highway"),
        _way(22, [3, 6], highway="service", oneway=True, maxspeed=40, name=None), _way(23, [3, 6], highway=None),
        _way("w24", ["1", 2], highway="service", oneway=1), _way(25, [1], highway="service"),
        {"type": "way", "nodes": [1, 3], "tags": ROAD}, {"type": "way", "id": 27, "nodes": [1, 3]},
        {"type": "relation", "id": 1}, {"id": 5}, {"type": "node", "id": "x"},
    ]},
    {"elements": [_node("7", "-5.09", " -42.8 "), _node(8, -5, -42), _way(1, [7, 8], **ROAD)]},
    {"elements": []},
    _collection(
        _line([A, B], ROAD, id="way/7"), _line([B, C], {"highway": "residential", "junction": "roundabout"}),
        _line([[A, C_AGAIN], [C, B, B, A]], {"highway": "primary", "@id": "way/9", "id": 3}, "MultiLineString"),
        _line([A, B], {"id": 12, "highway": "service", "name": "Rua"}, id=0), _line([0, 0], {}, "Point"),
        _line([A, C], {"name": "drawn"}), _line([A, C], None), {"type": "Feature", "properties": ROAD},
        {"type": "Feature", "properties": ROAD, "geometry": None}, _line([], ROAD),
        _line([A, C], {"highway": "footway", "area": "yes"}),
    ),
    {"type": "FeatureCollection"},
    {"type": "Feature"}, {}, {"elements": [1]}, {"elements": [_node(None, 1, 1)]}, {"elements": [_node(1, 91, 0)]},
    {"elements": [_node(1, None, 0)]}, {"elements": [_node(1, "north", 0)]},
    {"elements": [{"type": "way", "id": 1, "nodes": [1], "tags": None}]},
    {"elements": [_way(1, ["a"], **ROAD)]},
    _collection(1), _collection(_line([["a", 1]], ROAD)), _collection(_line([[1]], ROAD)),
    _collection(_line([[200, 1], [1, 1]], ROAD)), _collection(_line([1], ROAD, "MultiLineString")),
]
"""What the readers are given."""


def _osm(document: Any, highways: str) -> str | None:
    """Read one document.

    Args:
        document (Any): The document.
        highways (str): ``drivable``, ``all`` or ``footway``.

    Returns:
        str | None: The graph in compact JSON, or ``None`` when Python raises.
    """
    options: dict[str, Any] = {
        "drivable": {}, "all": {"highways": None}, "footway": {"highways": frozenset({"footway", "service"})},
    }[highways]
    try:
        return _compact(road_graph_from_osm_json(document, **options).to_dict())
    except (ValueError, TypeError, AttributeError, KeyError, IndexError):
        return None


def _hypot(rng: random.Random) -> str:
    """Sample ``math.hypot`` over the magnitudes a plane in metres has.

    Args:
        rng (random.Random): The seeded source.

    Returns:
        str: Compact ``[x, y, hypot]`` triples.
    """
    pairs: list[tuple[float, float]] = [(0.0, 0.0), (0.0, -3.5), (3.0, 4.0), (-1e-9, 1e7), (1e200, 1e199)]
    pairs += [
        (rng.uniform(-1, 1) * 10.0 ** rng.randint(-4, 6), rng.uniform(-1, 1) * 10.0 ** rng.randint(-4, 6))
        for _ in range(1500)
    ]
    return _compact([[x, y, math.hypot(x, y)] for x, y in pairs])


def record_geo_roads() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    rng: random.Random = random.Random(112)
    town: RoadGraph = _town(rng)
    corner: Coordinate = Coordinate(latitude=0, longitude=0)
    return {
        "hypot": _hypot(random.Random(7)),
        "defaults": {
            "cell_m": ROAD_GRID_CELL_M,
            "highways": sorted(OSM_DRIVABLE_HIGHWAYS),
            "digits": OSM_GEOJSON_COORDINATE_DIGITS,
            "cache": OSM_GRAPH_CACHE_SIZE,
            "match": {name: getattr(ROAD_MATCH_DEFAULTS, name) for name in ROAD_MATCH_DEFAULTS.__slots__},
            "spacing_m": ROAD_MATCH_DEFAULTS.spacing_m,
        },
        "graph": {"town": _compact(town.to_dict()), **_queries(town, rng)},
        "graph_errors": {
            "unknown_node": _message(lambda: RoadGraph([corner], [RoadEdge(0, 0), RoadEdge(0, 5)])),
            "edge_ends": _message(lambda: RoadEdge.from_dict({"from": "a", "to": 1})),
        },
        "edge_dicts": [
            [raw, RoadEdge.from_dict(raw).to_dict()]
            for raw in (
                {"from": 0, "to": 1}, {"from": 0, "to": 1, "twoWay": 0, "id": 7, "x": [1]},
                {"id": None, "twoWay": None, "to": 2, "from": 3, "name": None},
            )
        ],
        "option_errors": [
            [options, _message(lambda options=options: RoadMatchOptions(**options))]
            for options in (
                {"sigma_m": 0.0}, {"beta_m": -1.5}, {"radius_m": 0.0}, {"max_detour_m": -1.0},
                {"max_interval_s": 0.0}, {"detour_per_second_m": -1.0}, {"min_spacing_m": -0.5}, {"max_candidates": 0},
            )
        ],
        "timestamps_error": _message(lambda: match_to_roads([corner], town, timestamps=[])),
        "osm": [
            {"document": document, **{name: _osm(document, name) for name in ("drivable", "all", "footway")}}
            for document in OSM_DOCUMENTS
        ],
        "matching": _matching(town, rng),
        "parity": _parity(),
    }
