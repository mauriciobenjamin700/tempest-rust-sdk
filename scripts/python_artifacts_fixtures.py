"""Record the Python artifacts module for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/artifacts.json``:

- ``calls``: every :data:`CALLS` step against an ``ArtifactRegistry`` over
  SQLite, with the rows it returned (or the exception it raised) and the
  ``is_current`` flag of every row afterwards;
- ``manifest``: ``build_manifest_entries`` over the final state, with a
  digest source hashing the ``file_key`` text;
- ``digests``: ``file_digest`` of files around the 1 MiB chunk boundary;
- ``columns``: the columns ``ArtifactVersionMixin`` adds, with type,
  nullability and index flag.

The rows carry ids chosen here, so nothing is marked.
"""

from __future__ import annotations

import asyncio
import hashlib
import json
import tempfile
import uuid
from pathlib import Path
from typing import Any

from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import AppException, BaseModel
from tempest_fastapi_sdk.artifacts import (
    ArtifactRegistry,
    ArtifactVersionMixin,
    build_manifest_entries,
    file_digest,
)
from tempest_fastapi_sdk.db.repository import BaseRepository


class ArtifactModel(ArtifactVersionMixin, BaseModel):
    """The concrete artifact-version table."""

    __tablename__ = "af_model_versions"


ROWS: list[dict[str, Any]] = [
    {"id": "00000000-0000-4000-8000-0000000000a1", "name": "detect", "version": "1.0.0", "file_key": "models/detect/1.0.0.onnx"},
    {"id": "00000000-0000-4000-8000-0000000000a2", "name": "detect", "version": "1.1.0", "file_key": "models/detect/1.1.0.onnx"},
    {"id": "00000000-0000-4000-8000-0000000000b1", "name": "classify", "version": "", "file_key": "models/classify/x.onnx"},
]
"""The versions inserted before the calls, none current."""

MISSING: str = "00000000-0000-4000-8000-0000000000ff"
"""An id no row has."""

CALLS: list[dict[str, Any]] = [
    {"call": "current", "arg": "detect"},
    {"call": "list_current"},
    {"call": "activate", "arg": ROWS[0]["id"]},
    {"call": "current", "arg": "detect"},
    {"call": "activate", "arg": ROWS[1]["id"]},
    {"call": "current", "arg": "detect"},
    {"call": "activate", "arg": ROWS[1]["id"]},
    {"call": "activate", "arg": ROWS[2]["id"]},
    {"call": "list_current"},
    {"call": "current", "arg": "nothing"},
    {"call": "activate", "arg": MISSING},
]
"""The registry calls, in order."""

DIGEST_SIZES: list[int] = [0, 3, 1024 * 1024, 1024 * 1024 + 1, 3 * 1024 * 1024 + 7]
"""File sizes for ``file_digest``: empty, tiny, and around the chunk size."""


def content(size: int) -> bytes:
    """The bytes of a digest case: ``size`` bytes cycling through 0..250.

    Args:
        size (int): The length.

    Returns:
        bytes: The content.
    """
    return bytes(index % 251 for index in range(size))


def _row(row: ArtifactModel) -> dict[str, Any]:
    """The artifact columns of a row.

    Args:
        row (ArtifactModel): The row.

    Returns:
        dict[str, Any]: Id, name, version, file key and current flag.
    """
    return {
        "id": str(row.id),
        "name": row.name,
        "version": row.version,
        "file_key": row.file_key,
        "is_current": row.is_current,
    }


async def _flags(session: AsyncSession) -> dict[str, bool]:
    """Every row's ``is_current``, by id.

    Args:
        session (AsyncSession): A session.

    Returns:
        dict[str, bool]: The flags.
    """
    rows = (await session.execute(select(ArtifactModel))).scalars().all()
    return {str(row.id): row.is_current for row in sorted(rows, key=lambda row: str(row.id))}


async def _record() -> dict[str, Any]:
    """Run the calls on a fresh in-memory SQLite.

    Returns:
        dict[str, Any]: ``calls`` and ``manifest``.
    """
    engine = create_async_engine(
        "sqlite+aiosqlite://", poolclass=StaticPool, connect_args={"check_same_thread": False}
    )
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all, tables=[ArtifactModel.__table__])
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    async with sessions() as session:
        for row in ROWS:
            session.add(ArtifactModel(**{**row, "id": uuid.UUID(row["id"])}))
        await session.commit()
    calls: list[dict[str, Any]] = []
    for step in CALLS:
        async with sessions() as session:
            registry = ArtifactRegistry(BaseRepository(session, model=ArtifactModel))
            result: dict[str, Any]
            try:
                if step["call"] == "current":
                    found = await registry.current(step["arg"])
                    result = {"row": _row(found) if found is not None else None}
                elif step["call"] == "list_current":
                    rows = await registry.list_current()
                    result = {"rows": sorted((_row(row) for row in rows), key=lambda row: row["name"])}
                else:
                    result = {"row": _row(await registry.activate(uuid.UUID(step["arg"])))}
            except AppException as error:
                result = {
                    "error": {
                        "status": error.status_code,
                        "code": error.code,
                        "message": error.message,
                    }
                }
        async with sessions() as session:
            result["flags"] = await _flags(session)
        calls.append({**step, **result})

    async def digest_source(row: ArtifactModel) -> tuple[str, int]:
        """Hash the row's ``file_key`` text, standing in for its bytes."""
        data: bytes = row.file_key.encode()
        return hashlib.sha256(data).hexdigest(), len(data)

    async with sessions() as session:
        registry = ArtifactRegistry(BaseRepository(session, model=ArtifactModel))
        entries = await build_manifest_entries(registry, digest_source=digest_source)
        manifest = sorted(
            (json.loads(entry.model_dump_json()) for entry in entries), key=lambda entry: entry["name"]
        )
    await engine.dispose()
    return {"calls": calls, "manifest": manifest}


async def _digests() -> list[dict[str, Any]]:
    """``file_digest`` of every :data:`DIGEST_SIZES` file.

    Returns:
        list[dict[str, Any]]: Size, hex SHA-256 and reported size.
    """
    cases: list[dict[str, Any]] = []
    with tempfile.TemporaryDirectory() as folder:
        for size in DIGEST_SIZES:
            path = Path(folder) / f"{size}.bin"
            path.write_bytes(content(size))
            sha256, reported = await file_digest(path)
            cases.append({"size": size, "sha256": sha256, "reported": reported})
    return cases


def _columns() -> list[dict[str, Any]]:
    """The columns the mixin adds.

    Returns:
        list[dict[str, Any]]: Name, SQL type, nullability and index flag.
    """
    own: set[str] = {"name", "version", "file_key", "is_current"}
    return [
        {
            "name": column.name,
            "type": str(column.type),
            "nullable": column.nullable,
            "index": bool(column.index),
        }
        for column in ArtifactModel.__table__.columns
        if column.name in own
    ]


def record_artifacts() -> dict[str, Any]:
    """Record every case.

    Returns:
        dict[str, Any]: The fixture document.
    """
    loop = asyncio.new_event_loop()
    try:
        recorded: dict[str, Any] = loop.run_until_complete(_record())
        digests: list[dict[str, Any]] = loop.run_until_complete(_digests())
    finally:
        loop.close()
    return {**recorded, "digests": digests, "columns": _columns()}
