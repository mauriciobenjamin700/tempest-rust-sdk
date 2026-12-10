"""Record the Python repository's resolve, exists_excluding, delta sync and
full-text search.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/repository_reads.json``:

- ``rows``: the ``rd_docs`` rows the steps read (soft-delete model), with
  fixed ids and ``updated_at``.
- ``steps``: :data:`STEPS`, in order, over SQLite. Rows come back as
  their ``sku``; a sync page as ``items``/``next_cursor``/``has_more``/
  ``limit``, without ``server_time`` (the clock), which the Rust test
  checks on its own. An ``AppException`` is ``{error, status, message}``,
  a ``ValueError`` ``{"error": "ValueError"}``.
- ``postgres``: the full-text condition and rank compiled for PostgreSQL
  with literal binds, per case.
"""

from __future__ import annotations

import asyncio
from datetime import UTC, datetime, timedelta
from typing import Any
from uuid import UUID

from sqlalchemy import String, select
from sqlalchemy.dialects import postgresql
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import AppException, BaseModel
from tempest_fastapi_sdk.db.mixins import SoftDeleteMixin
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.db.search import (
    TextSearchLanguageEnum,
    TextSearchWeightEnum,
    TokenMatchEnum,
    full_text_condition,
    full_text_rank,
)


class RdDoc(BaseModel, SoftDeleteMixin):
    """A document with a title and a body."""

    __tablename__ = "rd_docs"

    sku: Mapped[str] = mapped_column(String(20), unique=True)
    title: Mapped[str] = mapped_column(String(80))
    body: Mapped[str | None] = mapped_column(String(200), nullable=True)


BASE: datetime = datetime(2026, 1, 1, 12, 0, tzinfo=UTC)
"""``updated_at`` of the first row; each next row is one minute later."""

ROWS: list[dict[str, Any]] = [
    {"sku": "a", "title": "Café com leite", "body": "bebida quente", "deleted": False},
    {"sku": "b", "title": "Chá gelado", "body": "bebida fria com limão", "deleted": False},
    {"sku": "c", "title": "Suco de limão", "body": None, "deleted": True},
    {"sku": "d", "title": "Bolo de café", "body": "sobremesa com café", "deleted": False},
    {"sku": "e", "title": "Pão", "body": "comprar na padaria", "deleted": False},
]
"""The rows, in ``updated_at`` order."""

STEPS: list[str] = [
    "resolve_id",
    "resolve_missing",
    "resolve_model",
    "exists_excluding_self",
    "exists_excluding_other",
    "exists_excluding_none",
    "changes_all_page_1",
    "changes_all_page_2",
    "changes_since_b",
    "changes_since_b_no_deleted",
    "changes_filtered",
    "changes_negative_lag",
    "changes_bad_order",
    "fts_cafe",
    "fts_two_words",
    "fts_any",
    "fts_blank",
    "fts_order_limit",
    "fts_filters",
    "fts_no_fields",
    "fts_secret_field",
]
"""The steps, in order."""

POSTGRES_CASES: dict[str, dict[str, Any]] = {
    "plain": {"term": "café quente", "fields": ["title", "body"]},
    "english": {
        "term": '"iced tea" -lemon',
        "fields": ["title"],
        "language": TextSearchLanguageEnum.ENGLISH,
    },
    "weighted": {
        "term": "limão",
        "fields": ["title", "body"],
        "weights": {"title": TextSearchWeightEnum.A},
    },
}
"""Full-text calls compiled for PostgreSQL."""


def _id(index: int) -> UUID:
    """The fixed id of the ``index``-th row.

    Args:
        index (int): The row position.

    Returns:
        UUID: Its id.
    """
    return UUID(int=index + 1)


def _sync(page: dict[str, Any]) -> dict[str, Any]:
    """A sync page without ``server_time``, rows as their ``sku``.

    Args:
        page (dict[str, Any]): The ``changes_since`` mapping.

    Returns:
        dict[str, Any]: The recorded page.
    """
    return {
        "items": [row.sku for row in page["items"]],
        "next_cursor": page["next_cursor"],
        "has_more": page["has_more"],
        "limit": page["limit"],
    }


async def _call(repo: BaseRepository[Any, Any], step: str, cursors: dict[str, Any]) -> Any:
    """Run one step.

    Args:
        repo (BaseRepository[Any, Any]): The repository.
        step (str): The step name.
        cursors (dict[str, Any]): Cursors carried between steps.

    Returns:
        Any: The step's result.
    """
    if step == "resolve_id":
        return (await repo.resolve(_id(1))).sku
    if step == "resolve_missing":
        return (await repo.resolve(UUID(int=999))).sku
    if step == "resolve_model":
        loaded = await repo.get_by_id(_id(3))
        return (await repo.resolve(loaded)).sku
    if step == "exists_excluding_self":
        return await repo.exists_excluding({"sku": "a"}, exclude_id=_id(0))
    if step == "exists_excluding_other":
        return await repo.exists_excluding({"sku": "a"}, exclude_id=_id(1))
    if step == "exists_excluding_none":
        return await repo.exists_excluding({"sku": "a"}, exclude_id=None)
    if step == "changes_all_page_1":
        page = await repo.changes_since(None, limit=3)
        cursors["next"] = page["next_cursor"]
        return _sync(page)
    if step == "changes_all_page_2":
        return _sync(await repo.changes_since(None, limit=3, cursor=cursors["next"]))
    if step == "changes_since_b":
        return _sync(await repo.changes_since(BASE + timedelta(minutes=1)))
    if step == "changes_since_b_no_deleted":
        return _sync(await repo.changes_since(BASE + timedelta(minutes=1), include_deleted=False))
    if step == "changes_filtered":
        return _sync(await repo.changes_since(None, filters={"title__icontains": "café"}))
    if step == "changes_negative_lag":
        return _sync(await repo.changes_since(None, watermark_lag=timedelta(seconds=-1)))
    if step == "changes_bad_order":
        return _sync(await repo.changes_since(None, order_by="nope"))
    if step == "fts_cafe":
        return [row.sku for row in await repo.full_text_search("café", fields=["title", "body"])]
    if step == "fts_two_words":
        rows = await repo.full_text_search("bebida limão", fields=["title", "body"])
        return [row.sku for row in rows]
    if step == "fts_any":
        rows = await repo.full_text_search(
            "pão chá", fields=["title"], token_match=TokenMatchEnum.ANY
        )
        return sorted(row.sku for row in rows)
    if step == "fts_blank":
        return sorted(row.sku for row in await repo.full_text_search("   ", fields=["title"]))
    if step == "fts_order_limit":
        rows = await repo.full_text_search(
            "bebida", fields=["body"], order_by=RdDoc.sku, ascending=False, limit=1
        )
        return [row.sku for row in rows]
    if step == "fts_filters":
        rows = await repo.full_text_search("café", fields=["title", "body"], filters={"sku": "d"})
        return [row.sku for row in rows]
    if step == "fts_no_fields":
        return await repo.full_text_search("café", fields=[])
    if step == "fts_secret_field":
        return await repo.full_text_search("café", fields=["hashed_password"])
    raise AssertionError(step)


def _compiled(expression: Any) -> str:
    """An expression compiled for PostgreSQL with literal binds.

    Args:
        expression (Any): The SQL expression.

    Returns:
        str: Its SQL text.
    """
    return str(
        expression.compile(dialect=postgresql.dialect(), compile_kwargs={"literal_binds": True})
    )


def _record_postgres() -> dict[str, Any]:
    """Compile every PostgreSQL case.

    Returns:
        dict[str, Any]: Per case, its input, condition and rank SQL.
    """
    recorded: dict[str, Any] = {}
    for name, case in POSTGRES_CASES.items():
        language = case.get("language", TextSearchLanguageEnum.PORTUGUESE)
        weights = case.get("weights")
        condition = full_text_condition(
            RdDoc, case["term"], case["fields"], language=language, weights=weights
        )
        rank = full_text_rank(RdDoc, case["term"], case["fields"], language=language, weights=weights)
        recorded[name] = {
            "term": case["term"],
            "fields": case["fields"],
            "language": language.value,
            "weights": {key: value.value for key, value in (weights or {}).items()},
            "condition": _compiled(condition),
            "rank": _compiled(rank),
        }
    return recorded


async def _run() -> dict[str, Any]:
    """Seed the table and run every step.

    Returns:
        dict[str, Any]: The fixture document.
    """
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all, tables=[RdDoc.__table__])
    sessions: async_sessionmaker[AsyncSession] = async_sessionmaker(engine, expire_on_commit=False)
    rows: list[dict[str, Any]] = []
    async with sessions() as session:
        for index, spec in enumerate(ROWS):
            stamp = BASE + timedelta(minutes=index)
            session.add(
                RdDoc(
                    id=_id(index),
                    sku=spec["sku"],
                    title=spec["title"],
                    body=spec["body"],
                    created_at=stamp,
                    updated_at=stamp,
                    deleted_at=stamp if spec["deleted"] else None,
                )
            )
            rows.append({**spec, "id": str(_id(index)), "updated_at": stamp.isoformat()})
        await session.commit()
    cursors: dict[str, Any] = {}
    recorded: list[dict[str, Any]] = []
    for step in STEPS:
        async with sessions() as session:
            repo: BaseRepository[Any, Any] = BaseRepository(session, model=RdDoc)
            try:
                result: dict[str, Any] = {"ok": await _call(repo, step, cursors)}
            except AppException as error:
                result = {"error": error.code, "status": error.status_code, "message": error.message}
            except ValueError:
                result = {"error": "ValueError"}
        recorded.append({"step": step, **result})
    async with sessions() as session:
        assert len((await session.execute(select(RdDoc))).scalars().all()) == len(ROWS)
    await engine.dispose()
    return {"rows": rows, "steps": recorded, "postgres": _record_postgres()}


def record_repository_reads() -> dict[str, Any]:
    """Run the recorder.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return asyncio.run(_run())
