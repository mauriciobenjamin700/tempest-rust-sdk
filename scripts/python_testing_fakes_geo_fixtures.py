"""Record the geo fakes of ``tempest_fastapi_sdk.testing`` for the Rust contract tests.

Imported by ``scripts/python_testing_fakes_fixtures.py``, which adds these
sections to ``crates/tempest-rust-sdk/tests/fixtures/testing_fakes.json``.
"""

from __future__ import annotations

from typing import Any

from python_testing_fakes_support import drive, plain
from tempest_fastapi_sdk.geo import BoundingBox, Coordinate, TravelEstimate, TravelModeEnum
from tempest_fastapi_sdk.geo.places import PlaceSchema
from tempest_fastapi_sdk.testing.fakes import (
    FakeGeocodingBackend,
    FakePlacesBackend,
    FakeRoutingBackend,
)
from tempest_integrations.testing import FakeGmapsScraperClient

GMAPS_CSV: str = (
    "place_id,title,latitude,longitude,address,category,phone,review_rating,complete_address\n"
    'gm-1,Padaria Central,-23.5505,-46.6333,"Rua A, 10",Bakery,(11) 98765-4321,4.5,'
    '"{""borough"":""Centro"",""city"":""São Paulo"",""state"":""State of São Paulo"",'
    '""postal_code"":""01000-000""}"\n'
    "gm-2,Longe,-22.9,-43.1,,Cafe,,,\n"
)
"""An export of the sidecar with one place near ``HERE`` and one far away."""

HERE: list[float] = [-23.5505, -46.6333]
"""The center of the searches."""


def at(point: list[float]) -> Coordinate:
    """Read a ``[latitude, longitude]`` pair.

    Args:
        point (list[float]): The pair.

    Returns:
        Coordinate: The coordinate.
    """
    return Coordinate(latitude=point[0], longitude=point[1])


def pair(point: Coordinate) -> list[float]:
    """Write a coordinate as ``[latitude, longitude]``.

    Args:
        point (Coordinate): The coordinate.

    Returns:
        list[float]: The pair.
    """
    return [point.latitude, point.longitude]


async def record_geocoding_fake() -> dict[str, Any]:
    """Drive ``FakeGeocodingBackend``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeGeocodingBackend()

    async def queue(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def add(query: str, point: list[float], name: str | None, kind: str | None) -> None:
        fake.add_place(query, at(point), display_name=name, place_type=kind)

    async def geocode(query: str) -> Any:
        return await fake.geocode(query)

    async def reverse(point: list[float]) -> Any:
        return await fake.reverse(at(point))

    steps = await drive(
        {"fail_next": queue, "add_place": add, "geocode": geocode, "reverse": reverse},
        [
            ("reverse", [HERE]),
            ("add_place", ["Praça da Sé", HERE, None, None]),
            ("add_place", ["STRASSE", [52.5, 13.4], "Berlin", "city"]),
            ("add_place", ["empty name", [0.0, 0.0], "", None]),
            ("geocode", ["praça da SÉ"]),
            ("geocode", ["straße"]),
            ("geocode", ["empty name"]),
            ("geocode", ["Atlantis"]),
            ("fail_next", ["geocoder down"]),
            ("reverse", [[52.0, 13.0]]),
            ("reverse", [[52.0, 13.0]]),
            ("reverse", [[1e-05, -46.0]]),
        ],
    )
    return {"steps": steps, "calls": fake.calls, "state": fake.queries}


async def record_routing_fake() -> dict[str, Any]:
    """Drive ``FakeRoutingBackend``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeRoutingBackend(source="road")

    async def queue(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def add(origin: list[float], destination: list[float], kilometres: float) -> None:
        estimate = TravelEstimate(
            mode=TravelModeEnum.BUS,
            distance_km=kilometres,
            duration_minutes=9.5,
            source="pinned",
        )
        fake.add_route(at(origin), at(destination), estimate)

    async def route(origin: list[float], destination: list[float], mode: str) -> Any:
        return await fake.route(at(origin), at(destination), mode=TravelModeEnum(mode))

    async def through(points: list[list[float]], mode: str, with_geometry: bool) -> Any:
        return await fake.route_through(
            [at(point) for point in points],
            mode=TravelModeEnum(mode),
            with_geometry=with_geometry,
        )

    async def matrix(sources: list[list[float]], targets: list[list[float]] | None) -> Any:
        return await fake.matrix(
            [at(point) for point in sources],
            targets if targets is None else [at(point) for point in targets],
        )

    work = [-23.5614, -46.6559]
    beach = [-23.9608, -46.3336]
    steps = await drive(
        {
            "fail_next": queue,
            "add_route": add,
            "route": route,
            "route_through": through,
            "matrix": matrix,
        },
        [
            ("route", [HERE, work, "car"]),
            ("route", [HERE, work, "bus"]),
            ("add_route", [HERE, work, 12.0]),
            ("route", [HERE, work, "car"]),
            ("route", [work, HERE, "car"]),
            ("route_through", [[HERE, work, beach, HERE], "car", True]),
            ("route_through", [[work, beach], "bus", False]),
            ("route_through", [[HERE], "car", False]),
            ("matrix", [[HERE, work], None]),
            ("matrix", [[HERE], [work, beach]]),
            ("matrix", [[HERE], []]),
            ("matrix", [[], None]),
            ("fail_next", ["router down"]),
            ("matrix", [[HERE], None]),
            ("route", [beach, HERE, "car"]),
        ],
    )
    return {
        "steps": steps,
        "calls": fake.calls,
        "state": [[pair(origin), pair(destination)] for origin, destination in fake.routes],
    }


def place(identity: str, point: list[float] | None) -> PlaceSchema:
    """Build a place.

    Args:
        identity (str): Its id and its name.
        point (list[float] | None): Where it is.

    Returns:
        PlaceSchema: The place.
    """
    return PlaceSchema(
        source="test",
        external_id=identity,
        name=identity.title(),
        coordinate=point and at(point),
    )


async def record_places_fake() -> dict[str, Any]:
    """Drive ``FakePlacesBackend``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakePlacesBackend([place("near", HERE), place("nowhere", None)])

    async def queue(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def add(identity: str, point: list[float]) -> None:
        fake.add_place(place(identity, point))

    async def add_tags(osm_id: str, tags: dict[str, str]) -> None:
        fake.add_tags(osm_id, tags)

    async def nearby(point: list[float], radius_m: int) -> Any:
        return await fake.search_nearby(at(point), radius_m=radius_m)

    async def bbox(south: float, north: float, west: float, east: float) -> Any:
        box = BoundingBox(
            min_latitude=south, max_latitude=north, min_longitude=west, max_longitude=east
        )
        return await fake.search_bbox(box)

    async def tags(osm_id: str) -> dict[str, str]:
        return await fake.fetch_tags(osm_id)

    steps = await drive(
        {
            "fail_next": queue,
            "add_place": add,
            "add_tags": add_tags,
            "search_nearby": nearby,
            "search_bbox": bbox,
            "fetch_tags": tags,
        },
        [
            ("search_nearby", [HERE, 800]),
            ("add_place", ["block away", [-23.5515, -46.6333]]),
            ("add_place", ["far", [-22.9, -43.1]]),
            ("search_nearby", [HERE, 800]),
            ("search_nearby", [HERE, 100]),
            ("search_nearby", [HERE, 0]),
            ("search_bbox", [-23.0, -22.0, -44.0, -43.0]),
            ("search_bbox", [-22.0, -23.0, -44.0, -43.0]),
            ("add_tags", ["node/1", {"shop": "bakery"}]),
            ("fetch_tags", ["node/1"]),
            ("fetch_tags", ["node/2"]),
            ("fail_next", ["overpass down"]),
            ("fetch_tags", ["node/1"]),
            ("fail_next", ["overpass down"]),
            ("search_bbox", [-23.0, -22.0, -44.0, -43.0]),
        ],
    )
    return {
        "steps": steps,
        "calls": fake.calls,
        "state": {
            "nearby_queries": [[pair(point), radius] for point, radius in fake.nearby_queries],
            "bbox_queries": plain(fake.bbox_queries),
            "tag_queries": fake.tag_queries,
        },
    }


async def record_gmaps_fake() -> dict[str, Any]:
    """Drive ``FakeGmapsScraperClient``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeGmapsScraperClient(default_keywords=[" padaria ", "cafe"], zoom=14)

    async def queue(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def add_csv(text: str) -> Any:
        return fake.add_csv(text)

    async def nearby(point: list[float], radius_m: int) -> Any:
        return await fake.search_nearby(at(point), radius_m=radius_m)

    async def scrape(point: list[float], keywords: list[str], radius_m: int, depth: int) -> Any:
        return await fake.scrape(at(point), keywords=keywords, radius_m=radius_m, depth=depth)

    steps = await drive(
        {"fail_next": queue, "add_csv": add_csv, "search_nearby": nearby, "scrape": scrape},
        [
            ("search_nearby", [HERE, 800]),
            ("add_csv", [GMAPS_CSV]),
            ("search_nearby", [HERE, 800]),
            ("scrape", [HERE, ["bar"], 1_000_000, 2]),
            ("scrape", [[-23.5505, 10.0], ["bar"], 100, 1]),
            ("fail_next", ["sidecar down"]),
            ("fail_next", ["sidecar down again"]),
            ("search_nearby", [HERE, 800]),
            ("scrape", [HERE, ["bar"], 800, 1]),
            ("search_nearby", [HERE, 0]),
        ],
    )
    without_keywords = FakeGmapsScraperClient()
    try:
        await without_keywords.search_nearby(at(HERE))
        missing: str | None = None
    except ValueError as error:
        missing = str(error)
    return {
        "steps": steps,
        "calls": fake.calls,
        "missing_keywords": missing,
        "state": {
            "jobs": fake.jobs,
            "scrape_calls": [
                [pair(point), list(keywords), radius]
                for point, keywords, radius in fake.scrape_calls
            ],
        },
    }


async def record_geo_fakes() -> dict[str, Any]:
    """Drive the geo fakes.

    Returns:
        dict[str, Any]: The sections, by name.
    """
    return {
        "geocoding": await record_geocoding_fake(),
        "routing": await record_routing_fake(),
        "places": await record_places_fake(),
        "gmaps_scraper": await record_gmaps_fake(),
    }
