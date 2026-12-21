"""Record the database half of the Python ``geo.location`` for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_location.json``:

- ``columns``: the mapper order of a model with ``BRLocationMixin`` mixed
  into ``BaseModel``;
- ``schema``: ``BRLocationSchema.model_validate`` over valid and invalid
  inputs, the dump or the error list;
- ``mixin``: ``set_br_location``, ``clear_br_location`` and
  ``br_municipality`` on one row, the columns after each step;
- ``seed`` and ``distribution``: ``br_location_distribution`` over seeded
  rows on SQLite, with no option, a ``where`` and two ``city_limit``.
"""

from __future__ import annotations

import asyncio
import json
import uuid
from typing import Any

from pydantic import ValidationError
from sqlalchemy import String, inspect
from sqlalchemy.orm import Mapped, mapped_column

from tempest_fastapi_sdk import AsyncDatabaseManager, BaseModel
from tempest_fastapi_sdk.geo import (
    BRLocationMixin,
    BRLocationSchema,
    UnknownMunicipalityError,
    br_location_distribution,
)


class GeoPlace(BRLocationMixin, BaseModel):
    """A row with a Brazilian city and state."""

    __tablename__ = "geo_places"

    label: Mapped[str] = mapped_column(String(40))


SCHEMA_CASES: list[Any] = [
    {"city": "sao paulo", "state": "SP"},
    {"city": "  Niterói  ", "state": "RJ", "city_ibge_code": 1},
    {"city": "SAO LUIS", "state": "MA", "city_ibge_code": None},
    {"city": "Atlantis", "state": "SP"},
    {"city": "Recife", "state": "SP"},
    {"city": "", "state": "SP"},
    {"city": "   ", "state": "SP"},
    {"city": "x" * 65, "state": "SP"},
    {"city": "Recife", "state": "XX"},
    {"city": "Recife", "state": "pe"},
    {"state": "SP"},
    {"city": "Recife"},
    {},
    {"city": 5, "state": "SP"},
    {"city": "Recife", "state": "PE", "city_ibge_code": "abc"},
    {"city": "Recife", "state": "PE", "city_ibge_code": "2611606"},
    "not an object",
]
"""Inputs of ``BRLocationSchema.model_validate``."""

MIXIN_STEPS: list[list[Any]] = [
    ["set", "sao paulo", "sp", None],
    ["set", "Atlantis", "SP", None],
    ["set", "Sao Pualo", "SP", 0.8],
    ["set", "Belem", "PA", 1.5],
    ["set", "Recife", "XX", None],
    ["clear"],
    ["set", "Mogi Mirim", "SP", None],
]
"""``["set", city, state, typo_cutoff]`` or ``["clear"]``, in order on one row."""

SEED: list[dict[str, Any]] = [
    {"label": "a", "city": "São Paulo", "state": "SP", "city_ibge_code": 3550308, "is_active": True},
    {"label": "b", "city": "São Paulo", "state": "SP", "city_ibge_code": 3550308, "is_active": False},
    {"label": "c", "city": "Campinas", "state": "SP", "city_ibge_code": 3509502, "is_active": True},
    {"label": "d", "city": "Salvador", "state": "BA", "city_ibge_code": 2927408, "is_active": True},
    {"label": "e", "city": "Feira de Santana", "state": "BA", "city_ibge_code": 2910800, "is_active": True},
    {"label": "f", "city": None, "state": "BA", "city_ibge_code": None, "is_active": True},
    {"label": "g", "city": "Nowhere", "state": "AC", "city_ibge_code": 1234567, "is_active": False},
    {"label": "h", "city": None, "state": None, "city_ibge_code": None, "is_active": True},
    {"label": "i", "city": None, "state": None, "city_ibge_code": None, "is_active": False},
    {"label": "j", "city": "Aracaju", "state": "SE", "city_ibge_code": 2800308, "is_active": True},
]
"""The rows counted, ids ``uuid(int=1..)`` in order."""

DISTRIBUTIONS: list[dict[str, Any]] = [
    {"active_only": False, "city_limit": None},
    {"active_only": True, "city_limit": None},
    {"active_only": False, "city_limit": 2},
    {"active_only": True, "city_limit": 0},
]
"""The ``br_location_distribution`` calls: ``where`` ``is_active`` or none, and the cap."""


def _schema_case(data: Any) -> dict[str, Any]:
    """Validate one input and record the dump or the errors."""
    try:
        dumped = json.loads(BRLocationSchema.model_validate(data).model_dump_json())
    except ValidationError as error:
        return {"input": data, "errors": json.loads(error.json(include_url=False))}
    return {"input": data, "ok": dumped}


def _columns(place: GeoPlace) -> dict[str, Any]:
    """The mixin's columns of a row."""
    return {"city": place.city, "state": place.state, "city_ibge_code": place.city_ibge_code}


def _mixin() -> list[dict[str, Any]]:
    """Run the mixin steps on one row."""
    place = GeoPlace(label="x")
    recorded: list[dict[str, Any]] = []
    for step in MIXIN_STEPS:
        outcome: dict[str, Any] = {"step": step}
        if step[0] == "clear":
            place.clear_br_location()
        else:
            try:
                found = place.set_br_location(step[1], step[2], typo_cutoff=step[3])
            except UnknownMunicipalityError as error:
                outcome["error"] = str(error)
            except ValueError as error:
                outcome["cutoff_error"] = str(error)
            else:
                outcome["ibge_code"] = found.ibge_code
        municipality = place.br_municipality()
        outcome["columns"] = _columns(place)
        outcome["municipality"] = None if municipality is None else municipality.ibge_code
        recorded.append(outcome)
    return recorded


async def _distributions() -> list[dict[str, Any]]:
    """Seed the rows on SQLite and count them per call."""
    db = AsyncDatabaseManager("sqlite+aiosqlite://")
    await db.connect()
    try:
        async with db.engine.begin() as connection:
            await connection.run_sync(GeoPlace.__table__.create)
            for index, row in enumerate(SEED, start=1):
                await connection.execute(GeoPlace.__table__.insert().values(id=uuid.UUID(int=index), **row))
        recorded: list[dict[str, Any]] = []
        async with db.get_session_context() as session:
            for call in DISTRIBUTIONS:
                distribution = await br_location_distribution(
                    session,
                    GeoPlace,
                    where=GeoPlace.is_active.is_(True) if call["active_only"] else None,
                    city_limit=call["city_limit"],
                )
                recorded.append({**call, "expected": distribution.model_dump(mode="json")})
        return recorded
    finally:
        await db.disconnect()


def record_geo_location() -> dict[str, Any]:
    """Record the columns, the schema, the mixin and the distributions."""
    return {
        "columns": [attribute.key for attribute in inspect(GeoPlace).mapper.column_attrs],
        "schema": [_schema_case(case) for case in SCHEMA_CASES],
        "mixin": _mixin(),
        "seed": SEED,
        "distribution": asyncio.run(_distributions()),
    }
