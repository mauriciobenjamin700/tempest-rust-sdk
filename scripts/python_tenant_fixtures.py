"""Record the Python tenant-scoped repository.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/tenant.json``:

- ``steps``: :data:`STEPS`, in order, over SQLite on a ``tn_items`` table
  (unique ``sku``) seeded with two rows of tenant ``A`` and one of tenant
  ``B``, through a ``TenantScopedRepository`` bound to ``A``. Each step
  records its result (rows as their ``sku``) or error, and the table
  afterwards: ``[sku, tenant, name, stock]`` ordered by ``sku``, the
  tenant as ``"A"``/``"B"``. An ``AppException`` is ``{error, status,
  message}``; a ``ValueError`` or ``AttributeError`` is ``{"error":
  <its type name>}``.
"""

from __future__ import annotations

import asyncio
from typing import Any
from uuid import UUID

from sqlalchemy import Integer, String, Uuid, select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import AppException, BaseModel
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.db.tenant import TenantScopedRepository


class TnItem(BaseModel):
    """An item owned by a tenant."""

    __tablename__ = "tn_items"

    tenant_id: Mapped[UUID] = mapped_column(Uuid)
    sku: Mapped[str] = mapped_column(String(20), unique=True)
    name: Mapped[str] = mapped_column(String(40))
    stock: Mapped[int] = mapped_column(Integer, default=0)


class TnPlain(BaseModel):
    """A table with no tenant column."""

    __tablename__ = "tn_plain"

    name: Mapped[str] = mapped_column(String(40))


TENANT_A: UUID = UUID(int=0xA)
"""The tenant the repository is bound to."""

TENANT_B: UUID = UUID(int=0xB)
"""The other tenant."""

SEED: list[tuple[int, UUID, str, str]] = [
    (1, TENANT_A, "a1", "Alfa"),
    (2, TENANT_A, "a2", "Beta"),
    (3, TENANT_B, "b1", "Bravo"),
]
"""``(id, tenant, sku, name)`` of the seeded rows."""

STEPS: list[str] = [
    "list",
    "list_other_tenant_filter",
    "count",
    "exists_other",
    "get_by_id_other",
    "get_other",
    "first_desc",
    "paginate",
    "cursor_paginate",
    "search",
    "add_stamps",
    "add_all_stamps",
    "update_own",
    "update_other",
    "update_move",
    "update_many_own",
    "bulk_update",
    "bulk_update_move",
    "update_returning",
    "bulk_create_values_stamps",
    "upsert_other_conflict",
    "upsert_own_conflict",
    "soft_delete_other",
    "delete_other",
    "delete_batch",
    "delete_many",
    "no_tenant_column",
]
"""The steps, in order."""


def _tenant(value: UUID) -> str:
    """A tenant as its letter.

    Args:
        value (UUID): The tenant id.

    Returns:
        str: ``"A"``, ``"B"`` or the id.
    """
    return {TENANT_A: "A", TENANT_B: "B"}.get(value, str(value))


async def _table(sessions: async_sessionmaker[AsyncSession]) -> list[list[Any]]:
    """The table, ordered by SKU.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.

    Returns:
        list[list[Any]]: ``[sku, tenant, name, stock]`` per row.
    """
    async with sessions() as session:
        rows = (await session.execute(select(TnItem).order_by(TnItem.sku))).scalars()
        return [[row.sku, _tenant(row.tenant_id), row.name, row.stock] for row in rows]


def _skus(rows: Any) -> list[str]:
    """Rows as their SKU.

    Args:
        rows (Any): The rows.

    Returns:
        list[str]: Their SKUs.
    """
    return [row.sku for row in rows]


async def _reads(repo: TenantScopedRepository[Any], step: str) -> Any:
    """Run a read step.

    Args:
        repo (TenantScopedRepository[Any]): The scoped repository.
        step (str): The step name.

    Returns:
        Any: The step's result.
    """
    if step == "list":
        return _skus(await repo.list(order_by=TnItem.sku))
    if step == "list_other_tenant_filter":
        return _skus(await repo.list({"tenant_id": TENANT_B}))
    if step == "count":
        return await repo.count()
    if step == "exists_other":
        return await repo.exists({"sku": "b1"})
    if step == "get_by_id_other":
        return (await repo.get_by_id(UUID(int=3))).sku
    if step == "get_other":
        return (await repo.get({"sku": "b1"})).sku
    if step == "first_desc":
        row = await repo.first(order_by=TnItem.sku, ascending=False)
        return None if row is None else row.sku
    if step == "paginate":
        page = await repo.paginate(order_by="sku", page_size=10)
        return {"items": _skus(page["items"]), "total": page["total"]}
    if step == "cursor_paginate":
        page = await repo.cursor_paginate(order_by="sku", ascending=True, limit=10)
        return _skus(page["items"])
    if step == "search":
        return sorted(_skus(await repo.search("a", fields=["name"])))
    raise AssertionError(step)


async def _writes(
    repo: TenantScopedRepository[Any], plain: BaseRepository[Any, Any], step: str
) -> Any:
    """Run a write step.

    Args:
        repo (TenantScopedRepository[Any]): The scoped repository.
        plain (BaseRepository[Any, Any]): An unscoped repository.
        step (str): The step name.

    Returns:
        Any: The step's result.
    """
    if step == "add_stamps":
        return _tenant((await repo.add(TnItem(tenant_id=TENANT_B, sku="a3", name="Gama"))).tenant_id)
    if step == "add_all_stamps":
        rows = await repo.add_all([TnItem(tenant_id=TENANT_B, sku="a4", name="Delta")])
        return [_tenant(row.tenant_id) for row in rows]
    if step == "update_own":
        row = await repo.get_by_id(UUID(int=1))
        row.name = "Alfa 2"
        return (await repo.update(row)).name
    if step == "update_other":
        row = await plain.get_by_id(UUID(int=3))
        row.name = "Hacked"
        return (await repo.update(row)).name
    if step == "update_move":
        row = await repo.get_by_id(UUID(int=1))
        row.tenant_id = TENANT_B
        return (await repo.update(row)).name
    if step == "update_many_own":
        first = await repo.get_by_id(UUID(int=1))
        second = await repo.get_by_id(UUID(int=2))
        first.stock = 3
        second.stock = 4
        return [row.stock for row in await repo.update_many([first, second])]
    if step == "bulk_update":
        return await repo.bulk_update({"sku__in": ["a1", "b1"]}, {"stock": 9})
    if step == "bulk_update_move":
        return await repo.bulk_update({"sku": "a1"}, {"tenant_id": TENANT_B})
    if step == "update_returning":
        return await repo.update_returning({"stock__gte": 0}, {"name": "Novo"}, returning=["sku"])
    if step == "bulk_create_values_stamps":
        return await repo.bulk_create_values([{"sku": "a5", "name": "Eco", "tenant_id": str(TENANT_B)}])
    if step == "upsert_other_conflict":
        rows = await repo.bulk_upsert(
            [{"sku": "b1", "name": "Taken", "stock": 1}], conflict_columns=["sku"], returning="rows"
        )
        return _skus(rows)
    if step == "upsert_own_conflict":
        rows = await repo.bulk_upsert(
            [{"sku": "a2", "name": "Beta 2", "stock": 2}], conflict_columns=["sku"], returning="rows"
        )
        return sorted([row.sku, row.name, row.stock] for row in rows)
    if step == "soft_delete_other":
        return (await repo.soft_delete(UUID(int=3))).is_active
    if step == "delete_other":
        await repo.delete(UUID(int=3))
        return None
    if step == "delete_batch":
        return await repo.delete_batch([UUID(int=2), UUID(int=3)])
    if step == "delete_many":
        return await repo.delete_many({})
    raise AssertionError(step)


async def _run() -> list[dict[str, Any]]:
    """Seed the table and run every step.

    Returns:
        list[dict[str, Any]]: Per step, its result and the table.
    """
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(
            BaseModel.metadata.create_all, tables=[TnItem.__table__, TnPlain.__table__]
        )
    sessions: async_sessionmaker[AsyncSession] = async_sessionmaker(engine, expire_on_commit=False)
    async with sessions() as session:
        for index, tenant, sku, name in SEED:
            session.add(TnItem(id=UUID(int=index), tenant_id=tenant, sku=sku, name=name))
        await session.commit()
    recorded: list[dict[str, Any]] = []
    for step in STEPS:
        async with sessions() as session:
            try:
                if step == "no_tenant_column":
                    TenantScopedRepository(session, model=TnPlain, tenant_id=TENANT_A)
                    result: dict[str, Any] = {"ok": None}
                else:
                    repo: TenantScopedRepository[Any] = TenantScopedRepository(
                        session, model=TnItem, tenant_id=TENANT_A
                    )
                    plain: BaseRepository[Any, Any] = BaseRepository(session, model=TnItem)
                    if step in STEPS[:10]:
                        result = {"ok": await _reads(repo, step)}
                    else:
                        result = {"ok": await _writes(repo, plain, step)}
            except AppException as error:
                result = {"error": error.code, "status": error.status_code, "message": error.message}
            except (ValueError, AttributeError) as error:
                result = {"error": type(error).__name__}
        recorded.append({"step": step, **result, "table": await _table(sessions)})
    await engine.dispose()
    return recorded


def record_tenant() -> dict[str, Any]:
    """Run the recorder.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return {"steps": asyncio.run(_run())}
