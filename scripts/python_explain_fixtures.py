"""Record the Python ``explain_queries`` over SQLite.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/explain.json``:

- ``backend``: the report's backend name.
- ``cases``: per statement of :data:`CASES`, run alone inside
  ``explain_queries`` on an ``ex_items`` table (index on ``sku``, none on
  ``name``), the plans' ``detail`` and ``plan_text`` and the report's
  ``slowest`` / ``total_duration_ms``. The SQL text is SQLAlchemy's and
  is not recorded.
- ``empty_report``: ``report()`` of a block that runs nothing.
"""

from __future__ import annotations

import asyncio
from typing import Any
from uuid import uuid4

from sqlalchemy import Index, Integer, String, insert, select, update
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.orm import Mapped, mapped_column
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import BaseModel
from tempest_fastapi_sdk.db.explain import explain_queries


class ExItem(BaseModel):
    """An item with an indexed SKU."""

    __tablename__ = "ex_items"
    __table_args__ = (Index("ix_ex_items_sku", "sku"),)

    sku: Mapped[str] = mapped_column(String(20))
    name: Mapped[str] = mapped_column(String(40))
    stock: Mapped[int] = mapped_column(Integer, default=0)


CASES: list[str] = [
    "select_by_indexed_sku",
    "select_by_name",
    "select_ordered_by_sku",
    "update_by_sku",
]
"""The statements, by name; the Rust test runs the same ones."""


async def _statement(session: AsyncSession, case: str) -> None:
    """Run one case's statement.

    Args:
        session (AsyncSession): The session.
        case (str): The case name.
    """
    if case == "select_by_indexed_sku":
        await session.execute(select(ExItem).where(ExItem.sku == "a1"))
    elif case == "select_by_name":
        await session.execute(select(ExItem).where(ExItem.name == "Alfa"))
    elif case == "select_ordered_by_sku":
        await session.execute(select(ExItem).order_by(ExItem.sku))
    elif case == "update_by_sku":
        await session.execute(update(ExItem).where(ExItem.sku == "a1").values(stock=2))
    else:
        raise AssertionError(case)


async def _run() -> dict[str, Any]:
    """Explain every case.

    Returns:
        dict[str, Any]: The fixture document.
    """
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all, tables=[ExItem.__table__])
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    async with sessions() as session:
        await session.execute(insert(ExItem).values(id=uuid4(), sku="a1", name="Alfa"))
        await session.commit()
    cases: dict[str, Any] = {}
    backend: str = ""
    for case in CASES:
        async with sessions() as session:
            async with explain_queries(session) as report:
                await _statement(session, case)
            backend = report.backend
            cases[case] = {
                "plans": [
                    {"detail": plan.detail.value, "plan_text": plan.plan_text} for plan in report.plans
                ],
                "slowest": report.slowest,
                "total_duration_ms": report.total_duration_ms,
            }
    async with sessions() as session:
        async with explain_queries(session) as empty:
            pass
    await engine.dispose()
    return {"backend": backend, "cases": cases, "empty_report": empty.report()}


def record_explain() -> dict[str, Any]:
    """Run the recorder.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return asyncio.run(_run())
