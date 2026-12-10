"""Record the Python repository's signals and set-based writes.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/repository_writes.json``:

- ``steps``: :data:`STEPS`, in order, over SQLite on a ``wr_products``
  table (unique ``sku``): each ``BaseRepository`` call with its result or
  error, the signals it fired as ``[signal, sku, name]``, and the table
  afterwards (``sku``, ``name``, ``stock``, ``price``, ``is_active``,
  ordered by ``sku``). A ``ValueError`` is recorded as
  ``{"error": "ValueError"}``: the 500 an unhandled one answers.

The Rust test runs the same steps by name.
"""

from __future__ import annotations

import asyncio
from typing import Any

from sqlalchemy import Float, Integer, String, select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import AppException, BaseModel, ConflictException
from tempest_fastapi_sdk.db.expressions import F
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.db.signals import RepositorySignalEnum, clear_signals, connect, disconnect


class WrProduct(BaseModel):
    """A product with a unique SKU."""

    __tablename__ = "wr_products"

    sku: Mapped[str] = mapped_column(String(20), unique=True)
    name: Mapped[str] = mapped_column(String(60))
    stock: Mapped[int] = mapped_column(Integer, default=0)
    price: Mapped[float] = mapped_column(Float, default=0.0)


STEPS: list[str] = [
    "add_a",
    "add_all_b_c",
    "update_a",
    "update_many_a_b",
    "soft_delete_c",
    "restore_c",
    "delete_b",
    "delete_missing",
    "add_veto",
    "add_duplicate",
    "disconnect_add_d",
    "bulk_update_stock",
    "bulk_update_arithmetic",
    "bulk_update_empty",
    "bulk_update_conflict",
    "update_returning",
    "update_returning_no_filter",
    "bulk_create_values",
    "bulk_create_values_conflict",
    "bulk_create_values_empty",
    "upsert_update_all",
    "upsert_update_columns",
    "upsert_set",
    "upsert_nothing",
    "upsert_empty",
    "delete_batch",
]
"""The steps, in order."""


async def _table(sessions: async_sessionmaker[AsyncSession]) -> list[list[Any]]:
    """The table, ordered by SKU.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.

    Returns:
        list[list[Any]]: ``[sku, name, stock, price, is_active]`` per row.
    """
    async with sessions() as session:
        rows = (await session.scalars(select(WrProduct).order_by(WrProduct.sku))).all()
        return [[row.sku, row.name, row.stock, row.price, row.is_active] for row in rows]


async def _call(repo: BaseRepository, step: str, ids: dict[str, Any]) -> Any:
    """Run one step.

    Args:
        repo (BaseRepository): The repository.
        step (str): The step name.
        ids (dict[str, Any]): SKU to id, filled as rows are added.

    Returns:
        Any: The JSON-friendly result.
    """
    if step == "add_a":
        row = await repo.add(WrProduct(sku="a", name="Alfa", stock=5, price=10.0))
        ids["a"] = row.id
        return row.sku
    if step == "add_all_b_c":
        rows = await repo.add_all([WrProduct(sku="b", name="Beta", stock=2), WrProduct(sku="c", name="Gama", stock=1)])
        for row in rows:
            ids[row.sku] = row.id
        return [row.sku for row in rows]
    if step == "update_a":
        row = await repo.get_by_id(ids["a"])
        row.name = "Alfa 2"
        return (await repo.update(row)).name
    if step == "update_many_a_b":
        first = await repo.get_by_id(ids["a"])
        second = await repo.get_by_id(ids["b"])
        first.stock = 7
        second.stock = 3
        return [row.stock for row in await repo.update_many([first, second])]
    if step == "soft_delete_c":
        return (await repo.soft_delete(ids["c"])).is_active
    if step == "restore_c":
        return (await repo.restore(ids["c"])).is_active
    if step == "delete_b":
        await repo.delete(ids["b"])
        return None
    if step == "delete_missing":
        await repo.delete(ids["b"])
        return None
    if step == "add_veto":
        return (await repo.add(WrProduct(sku="v", name="veto"))).sku
    if step == "add_duplicate":
        return (await repo.add(WrProduct(sku="a", name="Outro"))).sku
    if step == "disconnect_add_d":
        disconnect(WrProduct, RepositorySignalEnum.PRE_SAVE, _pre_save)
        disconnect(WrProduct, RepositorySignalEnum.POST_SAVE, _post_save)
        row = await repo.add(WrProduct(sku="d", name="Delta", stock=4, price=2.5))
        ids["d"] = row.id
        return row.sku
    if step == "bulk_update_stock":
        return await repo.bulk_update({"sku": "a"}, {"stock": F("stock") - 1})
    if step == "bulk_update_arithmetic":
        return await repo.bulk_update({"stock__gte": 1}, {"price": F("price") * 2 + 1, "stock": 10 - F("stock")})
    if step == "bulk_update_empty":
        return await repo.bulk_update({}, {"stock": 0})
    if step == "bulk_update_conflict":
        return await repo.bulk_update({"sku": "d"}, {"sku": "a"})
    if step == "update_returning":
        return await repo.update_returning({"sku__in": ["a", "d"]}, {"name": "Novo"}, returning=["sku", "name", "stock"])
    if step == "update_returning_no_filter":
        return await repo.update_returning({}, {"name": "Novo"}, returning=["sku"])
    if step == "bulk_create_values":
        return await repo.bulk_create_values([{"sku": "e", "name": "Eco", "stock": 1}, {"sku": "f", "name": "Foxtrot", "price": 3.5}])
    if step == "bulk_create_values_conflict":
        return await repo.bulk_create_values([{"sku": "g", "name": "Golf"}, {"sku": "e", "name": "Eco 2"}])
    if step == "bulk_create_values_empty":
        return await repo.bulk_create_values([])
    if step == "upsert_update_all":
        rows = await repo.bulk_upsert([{"sku": "e", "name": "Eco 3", "stock": 9}, {"sku": "h", "name": "Hotel"}], conflict_columns=["sku"], returning="rows")
        return sorted([row.sku, row.name, row.stock] for row in rows)
    if step == "upsert_update_columns":
        rows = await repo.bulk_upsert([{"sku": "f", "name": "Ignorado", "stock": 6}], conflict_columns=["sku"], update_columns=["stock"], returning="rows")
        return sorted([row.sku, row.name, row.stock] for row in rows)
    if step == "upsert_set":
        rows = await repo.bulk_upsert(
            [{"sku": "f", "name": "x", "stock": 4}],
            conflict_columns=["sku"],
            set_=lambda excluded: {"stock": WrProduct.stock + excluded.stock},
            returning="rows",
        )
        return sorted([row.sku, row.name, row.stock] for row in rows)
    if step == "upsert_nothing":
        rows = await repo.bulk_upsert([{"sku": "f", "name": "x"}, {"sku": "i", "name": "India"}], conflict_columns=["sku"], on_conflict="nothing", returning="rows")
        return sorted([row.sku, row.name, row.stock] for row in rows)
    if step == "upsert_empty":
        return await repo.bulk_upsert([], conflict_columns=["sku"])
    if step == "delete_batch":
        return await repo.delete_batch([ids["a"], ids["d"], ids["b"]])
    raise AssertionError(step)


LOG: list[list[Any]] = []
"""The signals fired by the current step."""


async def _pre_save(instance: WrProduct) -> None:
    """Record, and veto a product named ``veto``."""
    LOG.append(["pre_save", instance.sku, instance.name])
    if instance.name == "veto":
        raise ConflictException(message="vetoed")


def _post_save(instance: WrProduct) -> None:
    """Record."""
    LOG.append(["post_save", instance.sku, instance.name])


def _pre_delete(instance: WrProduct) -> None:
    """Record."""
    LOG.append(["pre_delete", instance.sku, instance.name])


async def _post_delete(instance: WrProduct) -> None:
    """Record."""
    LOG.append(["post_delete", instance.sku, instance.name])


async def _run() -> list[dict[str, Any]]:
    """Run every step.

    Returns:
        list[dict[str, Any]]: Per step, its result, signals and table.
    """
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all, tables=[WrProduct.__table__])
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    clear_signals()
    connect(WrProduct, RepositorySignalEnum.PRE_SAVE, _pre_save)
    connect(WrProduct, RepositorySignalEnum.POST_SAVE, _post_save)
    connect(WrProduct, RepositorySignalEnum.PRE_DELETE, _pre_delete)
    connect(WrProduct, RepositorySignalEnum.POST_DELETE, _post_delete)
    ids: dict[str, Any] = {}
    recorded: list[dict[str, Any]] = []
    for step in STEPS:
        LOG.clear()
        async with sessions() as session:
            repo = BaseRepository(session, model=WrProduct)
            try:
                result: Any = {"ok": await _call(repo, step, ids)}
            except AppException as error:
                result = {"error": error.code, "status": error.status_code, "message": error.message}
            except ValueError:
                result = {"error": "ValueError"}
        recorded.append({"step": step, **result, "signals": list(LOG), "table": await _table(sessions)})
    clear_signals()
    await engine.dispose()
    return recorded


def record_repository_writes() -> dict[str, Any]:
    """Run the steps.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return {"steps": asyncio.run(_run())}
