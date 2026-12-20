"""Record Python's ``geo.db`` behavior for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_db.json``:

- ``model``: column order of a model mixing ``GeoPointMixin`` into
  ``BaseModel`` (with and without own columns), the composite index name and
  columns, and ``coordinate()``;
- ``haversine_sql``: ``haversine_distance_sql`` evaluated on SQLite across
  identical, short, long, antipodal (clamped above 1.0), antimeridian and
  polar pairs;
- ``stores_seed`` and ``nearby``: ``GeoRepositoryMixin.nearby`` over seeded
  ``GeoPointMixin`` rows (corners excluded, zero radius, limits, filters,
  ties, antimeridian clamping, pole expansion, whole globe, and errors);
- ``venues_seed`` and ``paginate_nearby``: ``GeoRepositoryMixin.paginate_nearby``
  over nullable custom-named ``lat``/``lng`` columns (pages, tie-breaking by
  ``id``, ``NULL`` exclusion, corners, ``extra_filters``, ``where`` with
  ``Q``, custom ``query``, empty page, ``max_page_size`` ceiling, and
  argument validation errors);
- ``postgis_errors``: ``PostGISRepositoryMixin.nearby`` column validation
  messages.
"""

from __future__ import annotations

import asyncio
import uuid
from typing import Any, ClassVar

from sqlalchemy import Float, String, inspect, literal, select
from sqlalchemy.orm import Mapped, mapped_column

from tempest_fastapi_sdk import AsyncDatabaseManager, BaseModel, BaseRepository
from tempest_fastapi_sdk.db import Q
from tempest_fastapi_sdk.exceptions import AppException
from tempest_fastapi_sdk.geo import (
    Coordinate,
    GeoPointMixin,
    GeoRepositoryMixin,
    PostGISRepositoryMixin,
    destination_point,
    haversine_distance_sql,
    make_geo_point_model,
)

SAO_PAULO: Coordinate = Coordinate(latitude=-23.5505, longitude=-46.6333)
"""Search centre used across the São Paulo scenarios."""

CORNER_POINT: Coordinate = destination_point(SAO_PAULO, 45.0, 13.0)
"""Inside the 10 km bounding box of São Paulo, outside the 10 km circle."""


class GeoStore(GeoPointMixin, BaseModel):
    """Concrete store mixing ``GeoPointMixin`` into ``BaseModel``."""

    __tablename__ = "geo_stores"

    name: Mapped[str] = mapped_column(String(64), nullable=False)
    kind: Mapped[str] = mapped_column(String(16), nullable=False, default="bar")


BareGeoPoint = make_geo_point_model(tablename="geo_bare_points", class_name="BareGeoPoint")
"""Minimal model with no own columns."""


class GeoVenue(BaseModel):
    """Model with nullable custom coordinate columns ``lat`` and ``lng``."""

    __tablename__ = "geo_venues"

    name: Mapped[str] = mapped_column(String(64), nullable=False)
    kind: Mapped[str] = mapped_column(String(16), nullable=False, default="bar")
    lat: Mapped[float | None] = mapped_column(Float, nullable=True)
    lng: Mapped[float | None] = mapped_column(Float, nullable=True)


class StoreRepository(GeoRepositoryMixin, BaseRepository[GeoStore]):
    """Portable radius repository over ``GeoStore``."""


class VenueRepository(GeoRepositoryMixin, BaseRepository[GeoVenue]):
    """Portable radius repository over ``GeoVenue``."""


class CappedVenueRepository(GeoRepositoryMixin, BaseRepository[GeoVenue]):
    """Radius repository capped at two rows per page."""

    max_page_size: ClassVar[int | None] = 2


class PostGisStoreRepository(PostGISRepositoryMixin, BaseRepository[GeoStore]):
    """PostGIS repository over ``GeoStore`` for argument validation checks."""


STORES_SEED: list[dict[str, Any]] = [
    {"id": 1, "name": "se", "kind": "bar", "latitude": -23.5505, "longitude": -46.6333, "is_active": True},
    {"id": 2, "name": "paulista", "kind": "bar", "latitude": -23.5614, "longitude": -46.6559, "is_active": True},
    {"id": 3, "name": "pinheiros", "kind": "cafe", "latitude": -23.5670, "longitude": -46.7020, "is_active": True},
    {
        "id": 4,
        "name": "corner",
        "kind": "bar",
        "latitude": CORNER_POINT.latitude,
        "longitude": CORNER_POINT.longitude,
        "is_active": True,
    },
    {"id": 5, "name": "tie_a", "kind": "bar", "latitude": -23.5550, "longitude": -46.6400, "is_active": True},
    {"id": 6, "name": "tie_b", "kind": "bar", "latitude": -23.5550, "longitude": -46.6400, "is_active": True},
    {"id": 7, "name": "santos", "kind": "cafe", "latitude": -23.9608, "longitude": -46.3336, "is_active": False},
    {"id": 8, "name": "rio", "kind": "bar", "latitude": -22.9068, "longitude": -43.1729, "is_active": True},
    {"id": 9, "name": "fiji_east", "kind": "island", "latitude": 0.0, "longitude": 179.95, "is_active": True},
    {"id": 10, "name": "fiji_west", "kind": "island", "latitude": 0.0, "longitude": -179.95, "is_active": True},
    {"id": 11, "name": "north_pole_a", "kind": "pole", "latitude": 89.95, "longitude": 0.0, "is_active": True},
    {"id": 12, "name": "north_pole_b", "kind": "pole", "latitude": 89.95, "longitude": 180.0, "is_active": True},
    {"id": 13, "name": "north_pole_far", "kind": "pole", "latitude": 89.5, "longitude": 180.0, "is_active": True},
    {"id": 14, "name": "antipode", "kind": "far", "latitude": 23.5505, "longitude": 133.3667, "is_active": True},
]
"""Seed rows for ``GeoStore``."""

VENUES_SEED: list[dict[str, Any]] = [
    {"id": 1, "name": "se", "kind": "bar", "lat": -23.5505, "lng": -46.6333},
    {"id": 2, "name": "paulista", "kind": "bar", "lat": -23.5614, "lng": -46.6559},
    {"id": 20, "name": "tie_high_id", "kind": "bar", "lat": -23.5550, "lng": -46.6400},
    {"id": 10, "name": "tie_low_id", "kind": "bar", "lat": -23.5550, "lng": -46.6400},
    {"id": 3, "name": "pinheiros", "kind": "cafe", "lat": -23.5670, "lng": -46.7020},
    {"id": 4, "name": "corner", "kind": "bar", "lat": CORNER_POINT.latitude, "lng": CORNER_POINT.longitude},
    {"id": 5, "name": "santos", "kind": "cafe", "lat": -23.9608, "lng": -46.3336},
    {"id": 6, "name": "rio", "kind": "bar", "lat": -22.9068, "lng": -43.1729},
    {"id": 7, "name": "no_lat", "kind": "bar", "lat": None, "lng": -46.6333},
    {"id": 8, "name": "no_lng", "kind": "bar", "lat": -23.5505, "lng": None},
    {"id": 9, "name": "no_both", "kind": "bar", "lat": None, "lng": None},
    {"id": 11, "name": "antipode", "kind": "far", "lat": 23.5505, "lng": 133.3667},
]
"""Seed rows for ``GeoVenue`` (note ``tie_high_id`` inserted before ``tie_low_id``)."""

HAVERSINE_SQL_CASES: list[dict[str, Any]] = [
    {"label": "identical", "center": [-23.5505, -46.6333], "point": [-23.5505, -46.6333]},
    {"label": "paulista", "center": [-23.5505, -46.6333], "point": [-23.5614, -46.6559]},
    {"label": "rio", "center": [-23.5505, -46.6333], "point": [-22.9068, -43.1729]},
    {
        "label": "antipode_clamped",
        "center": [38.11504808279405, -14.123338502486462],
        "point": [-38.11504808279405, 165.87666149751354],
    },
    {"label": "exact_antipode", "center": [-23.5505, -46.6333], "point": [23.5505, 133.3667]},
    {"label": "antimeridian", "center": [0.0, 179.9], "point": [0.0, -179.9]},
    {"label": "near_pole", "center": [89.9, 0.0], "point": [89.9, 180.0]},
    {"label": "south_pole", "center": [-90.0, 0.0], "point": [-89.5, 90.0]},
]
"""Coordinate pairs evaluated through ``haversine_distance_sql``."""

NEARBY_CASES: list[dict[str, Any]] = [
    {"label": "sp_10km", "center": [-23.5505, -46.6333], "radius_km": 10.0},
    {"label": "sp_zero_radius", "center": [-23.5505, -46.6333], "radius_km": 0.0},
    {"label": "sp_limit_2", "center": [-23.5505, -46.6333], "radius_km": 100.0, "limit": 2},
    {"label": "sp_limit_0", "center": [-23.5505, -46.6333], "radius_km": 100.0, "limit": 0},
    {
        "label": "sp_extra_filters_cafe",
        "center": [-23.5505, -46.6333],
        "radius_km": 100.0,
        "extra_filters": {"kind": "cafe"},
    },
    {
        "label": "sp_extra_filters_active_cafe",
        "center": [-23.5505, -46.6333],
        "radius_km": 100.0,
        "extra_filters": {"kind": "cafe", "is_active": True},
    },
    {"label": "empty", "center": [10.0, 10.0], "radius_km": 1.0},
    {"label": "antimeridian_clamped", "center": [0.0, 179.9], "radius_km": 50.0},
    {"label": "near_north_pole", "center": [89.9, 0.0], "radius_km": 20.0},
    {"label": "whole_globe", "center": [-23.5505, -46.6333], "radius_km": 20100.0},
    {"label": "negative_radius", "center": [-23.5505, -46.6333], "radius_km": -1.0},
    {
        "label": "unknown_lat_field",
        "center": [-23.5505, -46.6333],
        "radius_km": 10.0,
        "latitude_field": "nope",
    },
    {
        "label": "unknown_extra_filter",
        "center": [-23.5505, -46.6333],
        "radius_km": 10.0,
        "extra_filters": {"nope": 1},
    },
]
"""Calls recorded for ``GeoRepositoryMixin.nearby``."""

PAGINATE_NEARBY_CASES: list[dict[str, Any]] = [
    {"label": "page_1", "center": [-23.5505, -46.6333], "radius_km": 100.0, "page": 1, "page_size": 3},
    {"label": "page_2", "center": [-23.5505, -46.6333], "radius_km": 100.0, "page": 2, "page_size": 3},
    {"label": "page_3", "center": [-23.5505, -46.6333], "radius_km": 100.0, "page": 3, "page_size": 3},
    {"label": "page_past_end", "center": [-23.5505, -46.6333], "radius_km": 100.0, "page": 4, "page_size": 3},
    {"label": "corner_excluded", "center": [-23.5505, -46.6333], "radius_km": 10.0, "page": 1, "page_size": 10},
    {"label": "whole_globe_excludes_nulls", "center": [-23.5505, -46.6333], "radius_km": 20100.0, "page": 1, "page_size": 50},
    {
        "label": "extra_filters",
        "center": [-23.5505, -46.6333],
        "radius_km": 100.0,
        "extra_filters": {"kind": "cafe"},
    },
    {
        "label": "where_or",
        "center": [-23.5505, -46.6333],
        "radius_km": 100.0,
        "where_or_names": ["paulista", "pinheiros"],
    },
    {
        "label": "custom_query_exclude_se",
        "center": [-23.5505, -46.6333],
        "radius_km": 100.0,
        "exclude_name": "se",
    },
    {"label": "empty", "center": [10.0, 10.0], "radius_km": 1.0},
    {"label": "capped_ok", "center": [-23.5505, -46.6333], "radius_km": 100.0, "page": 1, "page_size": 2, "capped": True},
    {"label": "capped_exceeded", "center": [-23.5505, -46.6333], "radius_km": 100.0, "page": 1, "page_size": 3, "capped": True},
    {"label": "page_zero", "center": [-23.5505, -46.6333], "radius_km": 10.0, "page": 0, "page_size": 10},
    {"label": "page_size_zero", "center": [-23.5505, -46.6333], "radius_km": 10.0, "page": 1, "page_size": 0},
    {"label": "bad_lat_field", "center": [-23.5505, -46.6333], "radius_km": 10.0, "latitude_field": "nope"},
    {"label": "bad_lng_field", "center": [-23.5505, -46.6333], "radius_km": 10.0, "longitude_field": "name; DROP"},
    {"label": "negative_radius", "center": [-23.5505, -46.6333], "radius_km": -1.0},
]
"""Calls recorded for ``GeoRepositoryMixin.paginate_nearby``."""


def _app_error(error: AppException) -> dict[str, Any]:
    """Serialize an ``AppException`` for contract comparison."""
    return {
        "status": error.status_code,
        "code": error.code,
        "detail": error.detail,
        "details": error.details,
    }


def _model_info() -> dict[str, Any]:
    """Record ``GeoPointMixin`` column order, index metadata and ``coordinate()``."""
    indexes: list[dict[str, Any]] = [
        {"name": ix.name, "columns": [column.name for column in ix.columns]}
        for ix in sorted(GeoStore.__table__.indexes, key=lambda item: item.name or "")
    ]
    sample = GeoStore(name="se", kind="bar", latitude=-23.5505, longitude=-46.6333)
    return {
        "store_columns": [attr.key for attr in inspect(GeoStore).mapper.column_attrs],
        "bare_columns": [attr.key for attr in inspect(BareGeoPoint).mapper.column_attrs],
        "store_indexes": indexes,
        "coordinate": sample.coordinate().model_dump(mode="json"),
    }


async def _record_async() -> dict[str, Any]:
    """Run the SQLite queries and record every outcome."""
    db = AsyncDatabaseManager("sqlite+aiosqlite://")
    await db.connect()
    try:
        async with db.engine.begin() as connection:
            await connection.run_sync(GeoStore.__table__.create)
            await connection.run_sync(GeoVenue.__table__.create)
            for row in STORES_SEED:
                await connection.execute(
                    GeoStore.__table__.insert().values(
                        id=uuid.UUID(int=row["id"]),
                        name=row["name"],
                        kind=row["kind"],
                        latitude=row["latitude"],
                        longitude=row["longitude"],
                        is_active=row["is_active"],
                    )
                )
            for row in VENUES_SEED:
                await connection.execute(
                    GeoVenue.__table__.insert().values(
                        id=uuid.UUID(int=row["id"]),
                        name=row["name"],
                        kind=row["kind"],
                        lat=row["lat"],
                        lng=row["lng"],
                    )
                )

        async with db.get_session_context() as session:
            haversine_sql: list[dict[str, Any]] = []
            for case in HAVERSINE_SQL_CASES:
                center = Coordinate(latitude=case["center"][0], longitude=case["center"][1])
                lat = literal(case["point"][0], Float)
                lon = literal(case["point"][1], Float)
                distance = (
                    await session.execute(select(haversine_distance_sql(lat, lon, center)))
                ).scalar_one()
                haversine_sql.append({**case, "distance_km": float(distance)})

            store_repo = StoreRepository(session, model=GeoStore)
            nearby: list[dict[str, Any]] = []
            for case in NEARBY_CASES:
                center = Coordinate(latitude=case["center"][0], longitude=case["center"][1])
                kwargs: dict[str, Any] = {}
                for key in ("limit", "extra_filters", "latitude_field", "longitude_field"):
                    if key in case:
                        kwargs[key] = case[key]
                try:
                    rows = await store_repo.nearby(center, case["radius_km"], **kwargs)
                except ValueError as error:
                    nearby.append({**case, "value_error": str(error)})
                except AppException as error:
                    nearby.append({**case, "app_error": _app_error(error)})
                else:
                    nearby.append({**case, "names": [row.name for row in rows]})

            venue_repo = VenueRepository(session, model=GeoVenue)
            capped_repo = CappedVenueRepository(session, model=GeoVenue)
            paginate_nearby: list[dict[str, Any]] = []
            for case in PAGINATE_NEARBY_CASES:
                center = Coordinate(latitude=case["center"][0], longitude=case["center"][1])
                repo = capped_repo if case.get("capped") else venue_repo
                kwargs = {
                    "latitude_field": case.get("latitude_field", "lat"),
                    "longitude_field": case.get("longitude_field", "lng"),
                }
                for key in ("page", "page_size", "extra_filters"):
                    if key in case:
                        kwargs[key] = case[key]
                if "where_or_names" in case:
                    names = case["where_or_names"]
                    kwargs["where"] = Q(name=names[0]) | Q(name=names[1])
                if "exclude_name" in case:
                    kwargs["query"] = select(GeoVenue).where(GeoVenue.name != case["exclude_name"])
                try:
                    page = await repo.paginate_nearby(center, case["radius_km"], **kwargs)
                except ValueError as error:
                    paginate_nearby.append({**case, "value_error": str(error)})
                except AppException as error:
                    paginate_nearby.append({**case, "app_error": _app_error(error)})
                else:
                    paginate_nearby.append(
                        {
                            **case,
                            "page_result": {
                                "items": [
                                    {"name": match.row.name, "distance_km": match.distance_km}
                                    for match in page["items"]
                                ],
                                "total": page["total"],
                                "page": page["page"],
                                "page_size": page["page_size"],
                                "pages": page["pages"],
                            },
                        }
                    )

            postgis_repo = PostGisStoreRepository(session, model=GeoStore)
            postgis_errors: list[dict[str, Any]] = []
            for field_key, field_val in (("latitude_field", "nope"), ("longitude_field", "name; DROP")):
                try:
                    await postgis_repo.nearby(SAO_PAULO, 10.0, **{field_key: field_val})
                except ValueError as error:
                    postgis_errors.append({field_key: field_val, "value_error": str(error)})

            return {
                "haversine_sql": haversine_sql,
                "nearby": nearby,
                "paginate_nearby": paginate_nearby,
                "postgis_errors": postgis_errors,
            }
    finally:
        await db.disconnect()


def record_geo_db() -> dict[str, Any]:
    """Record ``geo.db`` model metadata, Haversine SQL and repository queries."""
    recorded: dict[str, Any] = asyncio.run(_record_async())
    return {
        "model": _model_info(),
        "stores_seed": STORES_SEED,
        "venues_seed": VENUES_SEED,
        **recorded,
    }
