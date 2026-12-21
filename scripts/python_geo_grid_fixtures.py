"""Record the Python decimal grid and the offline travel estimate.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_grid.json``.

The fixture holds, for hand-picked inputs, what ``round_to_grid``,
``cell_for``, ``generate_grid``, ``neighbor_cells`` and
``GridCellSchema.to_coordinate`` answer (cells as the ``str`` of their
``Decimal``, the way Pydantic dumps them), how ``GridCellSchema`` validates
its input, and what ``duration_factor``, ``estimate_travel`` and
``estimate_route_through`` return (floats by value, compared bit for bit on
the Rust side), plus the JSON dump of the travel schemas.
"""

from __future__ import annotations

import hashlib
import json
from collections.abc import Callable
from decimal import Decimal, InvalidOperation
from typing import Any

from pydantic import ValidationError

from tempest_fastapi_sdk.geo import (
    BoundingBox,
    Coordinate,
    DistanceMatrix,
    GridCellSchema,
    RouteThroughResult,
    TravelEstimate,
    TravelModeEnum,
    cell_for,
    duration_factor,
    estimate_route_through,
    estimate_travel,
    generate_grid,
    neighbor_cells,
    round_to_grid,
)

ROUND_VALUES: list[float] = [
    -23.5505,
    -46.6333,
    0.005,
    0.015,
    0.025,
    -0.005,
    -0.0049,
    1e-05,
    2.675,
    179.995,
    -179.995,
    90.0,
    -0.0,
    123456789.125,
    1e16,
    1e-07,
    5e-324,
    float("nan"),
    float("inf"),
    float("-inf"),
]
"""Floats ``round_to_grid`` quantizes, half-up boundaries and specials."""

ROUND_PLACES: list[int] = [0, 1, 2, 3, 6, 8, 13, 26, 27, 28, 30]
"""Grid resolutions, past the 28 digits of the default ``Decimal`` context."""

ROUND_DECIMALS: list[str] = ["-23.555", "1E+2", "-0.00", "0.125", "-0.125", "89.9999"]
"""``Decimal`` inputs, given to ``round_to_grid`` as text."""

POINTS: list[tuple[float, float]] = [
    (-23.5505, -46.6333),
    (-22.9068, -43.1729),
    (0.0, 0.0),
    (-0.004, 0.005),
    (89.996, 179.996),
    (-89.996, -179.996),
    (-5.0892, -42.8019),
]
"""Coordinates for ``cell_for`` and the estimates."""

BOXES: list[tuple[tuple[float, float, float, float], int]] = [
    ((-23.56, -23.54, -46.64, -46.62), 2),
    ((-0.02, 0.02, -0.015, 0.015), 2),
    ((89.5, 90.0, 179.0, 180.0), 1),
    ((-90.0, 90.0, -180.0, 180.0), 0),
    ((-23.5505, -23.5505, -46.6333, -46.6333), 3),
    ((-5.2, -4.9, -43.0, -42.6), 2),
    ((-23.55, -23.56, -46.6, -46.5), 2),
    ((-23.55, -23.5, -46.5, -46.6), 2),
    ((1.0, 1.0, 1.0, 1.0), 28),
]
"""``(min_lat, max_lat, min_lon, max_lon)`` boxes and their resolution."""

NEIGHBORS: list[tuple[str, str, int]] = [
    ("-23.55", "-46.63", 2),
    ("90", "10", 2),
    ("-90", "-180", 2),
    ("90.00", "180.00", 2),
    ("0.00", "0.00", 2),
    ("-23.555", "-46.635", 2),
    ("0.01", "-0.01", 2),
    ("45", "179.9", 1),
    ("12", "34", 0),
]
"""Center cells, as ``Decimal`` text, and the resolution."""

CELL_INPUTS: list[Any] = [
    {"latitude": "-23.55", "longitude": -46.63},
    {"latitude": "91", "longitude": "x"},
    {"latitude": "NaN", "longitude": 1},
    {"latitude": True, "longitude": "1e2"},
    {"latitude": " 1.50 ", "longitude": 1.10},
    {"latitude": -90.0, "longitude": "-0.00"},
    {"latitude": [1]},
    {"latitude": "Infinity", "longitude": "-181"},
    {"latitude": 90, "longitude": -180},
    {"latitude": "-1E+1", "longitude": ".5"},
    {"latitude": "1.", "longitude": "-inf"},
    {"latitude": None, "longitude": {}},
    {"latitude": "1e", "longitude": "+12.000"},
    {"latitude": 1e-07, "longitude": "0.0000001"},
    {},
    [1, 2],
]
"""Inputs ``GridCellSchema.model_validate`` takes or rejects."""

MODES: list[TravelModeEnum] = list(TravelModeEnum)
"""Every travel mode."""


def _coordinate(point: tuple[float, float]) -> Coordinate:
    """Build a coordinate from a ``(latitude, longitude)`` pair.

    Args:
        point (tuple[float, float]): The pair.

    Returns:
        Coordinate: The coordinate.
    """
    return Coordinate(latitude=point[0], longitude=point[1])


def _outcome(call: Callable[[], Any]) -> dict[str, Any]:
    """Run ``call`` and record its result or the error it raised.

    Args:
        call (Callable[[], Any]): A callable taking no argument.

    Returns:
        dict[str, Any]: ``{"result": ...}``, ``{"error": message}`` for a
        ``ValueError`` or ``{"error": "InvalidOperation"}``.
    """
    try:
        return {"result": call()}
    except InvalidOperation:
        return {"error": "InvalidOperation"}
    except ValueError as error:
        return {"error": str(error)}


def _cell(cell: GridCellSchema) -> list[str]:
    """Write a cell as ``[latitude, longitude]`` text.

    Args:
        cell (GridCellSchema): The cell.

    Returns:
        list[str]: The ``str`` of both ``Decimal`` components.
    """
    return [str(cell.latitude), str(cell.longitude)]


def _cells(cells: list[GridCellSchema]) -> dict[str, Any]:
    """Write a cell list, in full when short and by digest otherwise.

    Args:
        cells (list[GridCellSchema]): The cells.

    Returns:
        dict[str, Any]: ``count``, ``first``, ``last`` and either ``cells``
        or ``sha256`` over the ``lat,lon`` lines.
    """
    written: list[list[str]] = [_cell(cell) for cell in cells]
    result: dict[str, Any] = {"count": len(written)}
    if len(written) <= 50:
        result["cells"] = written
    else:
        lines: str = "\n".join(f"{lat},{lon}" for lat, lon in written)
        result["sha256"] = hashlib.sha256(lines.encode()).hexdigest()
        result["first"] = written[0]
        result["last"] = written[-1]
    return result


def record_grid() -> dict[str, Any]:
    """Record the grid helpers.

    Returns:
        dict[str, Any]: The cases by helper.
    """
    round_cases: list[dict[str, Any]] = [
        {
            "value": value,
            "decimal_places": places,
            **_outcome(lambda value=value, places=places: str(round_to_grid(value, decimal_places=places))),
        }
        for value in ROUND_VALUES
        for places in ROUND_PLACES
        if value == value and abs(value) != float("inf")
    ]
    special_cases: list[dict[str, Any]] = [
        {
            "value": str(value),
            "decimal_places": places,
            **_outcome(lambda value=value, places=places: str(round_to_grid(value, decimal_places=places))),
        }
        for value in ROUND_VALUES
        for places in (0, 2)
        if value != value or abs(value) == float("inf")
    ]
    decimal_cases: list[dict[str, Any]] = [
        {
            "decimal": text,
            "decimal_places": places,
            **_outcome(
                lambda text=text, places=places: str(round_to_grid(Decimal(text), decimal_places=places))
            ),
        }
        for text in ROUND_DECIMALS
        for places in (0, 1, 2, 4)
    ]
    cell_cases: list[dict[str, Any]] = [
        {
            "point": list(point),
            "decimal_places": places,
            "cell": json.loads(cell_for(_coordinate(point), decimal_places=places).model_dump_json()),
        }
        for point in POINTS
        for places in (0, 2, 3)
    ]
    box_cases: list[dict[str, Any]] = []
    for (min_lat, max_lat, min_lon, max_lon), places in BOXES:
        bbox: BoundingBox = BoundingBox(
            min_latitude=min_lat,
            max_latitude=max_lat,
            min_longitude=min_lon,
            max_longitude=max_lon,
        )
        box_cases.append(
            {
                "box": [min_lat, max_lat, min_lon, max_lon],
                "decimal_places": places,
                **_outcome(lambda bbox=bbox, places=places: _cells(generate_grid(bbox, decimal_places=places))),
            }
        )
    neighbor_cases: list[dict[str, Any]] = [
        {
            "cell": [lat, lon],
            "decimal_places": places,
            "cells": [
                _cell(cell)
                for cell in neighbor_cells(
                    GridCellSchema(latitude=Decimal(lat), longitude=Decimal(lon)),
                    decimal_places=places,
                )
            ],
        }
        for lat, lon, places in NEIGHBORS
    ]
    coordinate_cases: list[dict[str, Any]] = [
        {
            "cell": [lat, lon],
            "coordinate": [
                GridCellSchema(latitude=Decimal(lat), longitude=Decimal(lon)).to_coordinate().latitude,
                GridCellSchema(latitude=Decimal(lat), longitude=Decimal(lon)).to_coordinate().longitude,
            ],
        }
        for lat, lon in [
            ("-23.55", "-46.63"),
            ("0.1", "0.3"),
            ("89.999999999999999999", "-179.99"),
            ("1E+1", "-0.00"),
        ]
    ]
    equal_cases: list[dict[str, Any]] = [
        {
            "a": [a_lat, a_lon],
            "b": [b_lat, b_lon],
            "equal": GridCellSchema(latitude=Decimal(a_lat), longitude=Decimal(a_lon))
            == GridCellSchema(latitude=Decimal(b_lat), longitude=Decimal(b_lon)),
            "same_hash": hash(GridCellSchema(latitude=Decimal(a_lat), longitude=Decimal(a_lon)))
            == hash(GridCellSchema(latitude=Decimal(b_lat), longitude=Decimal(b_lon))),
        }
        for a_lat, a_lon, b_lat, b_lon in [
            ("1.0", "2", "1.00", "2.0"),
            ("0.00", "-0", "0", "0.0"),
            ("1.10", "2", "1.1", "2"),
            ("1.1", "2", "1.2", "2"),
            ("1E+1", "2", "10", "2.000"),
        ]
    ]
    return {
        "round": round_cases,
        "round_special": special_cases,
        "round_decimal": decimal_cases,
        "cell_for": cell_cases,
        "generate_grid": box_cases,
        "neighbor_cells": neighbor_cases,
        "to_coordinate": coordinate_cases,
        "equality": equal_cases,
        "input": [_validate(data) for data in CELL_INPUTS],
    }


def _validate(data: Any) -> dict[str, Any]:
    """Validate one ``GridCellSchema`` input and record the outcome.

    Args:
        data (Any): The input.

    Returns:
        dict[str, Any]: ``input`` and ``ok`` or ``errors``.
    """
    try:
        dumped: Any = json.loads(GridCellSchema.model_validate(data).model_dump_json())
    except ValidationError as error:
        return {"input": data, "errors": json.loads(error.json(include_url=False))}
    return {"input": data, "ok": dumped}


def _estimate(estimate: TravelEstimate | RouteThroughResult) -> Any:
    """Dump an estimate as JSON.

    Args:
        estimate (TravelEstimate | RouteThroughResult): The estimate.

    Returns:
        Any: Its ``model_dump_json`` parsed back.
    """
    return json.loads(estimate.model_dump_json())


def record_estimate() -> dict[str, Any]:
    """Record the offline travel estimate.

    Returns:
        dict[str, Any]: The cases by helper.
    """
    overrides: dict[TravelModeEnum, float] = {TravelModeEnum.CAR: 2.0, TravelModeEnum.BUS: 0.5}
    factors: list[dict[str, Any]] = [
        {
            "mode": mode.value,
            "default": duration_factor(mode),
            "override": duration_factor(mode, overrides),
            "empty": duration_factor(mode, {}),
        }
        for mode in MODES
    ]
    travel: list[dict[str, Any]] = []
    for origin in POINTS:
        for destination in POINTS[:4]:
            for mode in MODES:
                travel.append(
                    {
                        "origin": list(origin),
                        "destination": list(destination),
                        "mode": mode.value,
                        "estimate": _estimate(
                            estimate_travel(_coordinate(origin), _coordinate(destination), mode)
                        ),
                    }
                )
    options: list[dict[str, Any]] = []
    for circuity, speed, use_overrides in [
        (1.0, 50.0, False),
        (1.45, 37.5, True),
        (0.0, 50.0, False),
        (1.3, 0.0, False),
        (-1.0, -1.0, False),
        (1.3, float("inf"), False),
    ]:
        options.append(
            {
                "circuity_factor": str(circuity),
                "car_speed_kmh": str(speed),
                "overrides": use_overrides,
                "by_mode": [
                    {
                        "mode": mode.value,
                        **_outcome(
                            lambda mode=mode, circuity=circuity, speed=speed, use_overrides=use_overrides: (
                                _estimate(
                                    estimate_travel(
                                        _coordinate(POINTS[0]),
                                        _coordinate(POINTS[1]),
                                        mode,
                                        circuity_factor=circuity,
                                        car_speed_kmh=speed,
                                        mode_duration_factors=overrides if use_overrides else None,
                                    )
                                )
                            )
                        ),
                    }
                    for mode in MODES
                ],
            }
        )
    routes: list[dict[str, Any]] = []
    for count in (0, 1, 2, 3, 5, 7):
        for mode in (TravelModeEnum.CAR, TravelModeEnum.BICYCLE):
            for with_geometry in (False, True):
                points: list[Coordinate] = [_coordinate(point) for point in POINTS[:count]]
                routes.append(
                    {
                        "count": count,
                        "mode": mode.value,
                        "with_geometry": with_geometry,
                        **_outcome(
                            lambda points=points, mode=mode, with_geometry=with_geometry: _estimate(
                                estimate_route_through(points, mode, with_geometry=with_geometry)
                            )
                        ),
                    }
                )
    route_options: list[dict[str, Any]] = [
        {
            "circuity_factor": circuity,
            "car_speed_kmh": speed,
            **_outcome(
                lambda circuity=circuity, speed=speed: _estimate(
                    estimate_route_through(
                        [_coordinate(point) for point in POINTS],
                        TravelModeEnum.BUS,
                        circuity_factor=circuity,
                        car_speed_kmh=speed,
                        mode_duration_factors=overrides,
                    )
                )
            ),
        }
        for circuity, speed in [(1.1, 80.0), (1.3, -5.0), (0.0, 50.0)]
    ]
    return {
        "duration_factor": factors,
        "estimate_travel": travel,
        "estimate_travel_options": options,
        "estimate_route_through": routes,
        "estimate_route_through_options": route_options,
        "schemas": {
            "travel_estimate": json.loads(
                TravelEstimate(mode=TravelModeEnum.BUS, distance_km=1, duration_minutes=2.5).model_dump_json()
            ),
            "distance_matrix": json.loads(DistanceMatrix().model_dump_json()),
            "route_through_result": json.loads(
                RouteThroughResult(mode=TravelModeEnum.CAR, distance_km=0, duration_minutes=0).model_dump_json()
            ),
        },
    }


def record_geo_grid() -> dict[str, Any]:
    """Record every grid and estimate case.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {"grid": record_grid(), "estimate": record_estimate()}
