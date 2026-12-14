"""Record the Python admin export route for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_export.json``.

The scenario reuses the admin recorder (``_run_scenario``: one clock per
step, ids from a counter, tokens pinned) over its own two tables:
``export_entries`` holds one row per awkward cell (comma, quote, line
breaks, unicode, ``None``, datetime with microseconds, UUID, bool, negative
numbers, a JSON column holding text, numbers and containers, and every
character a spreadsheet reads as a formula: ``=``, ``+``, ``-``, ``@``, tab
and carriage return); ``export_prices`` holds a ``Numeric`` column, which
Python reads as ``Decimal`` and Rust as a float (D11). The steps export
CSV, JSON and ``.xlsx`` with and without ``q``/``sort``/filters, under the
``export_max_rows`` cap, and the refusals: no session, unknown admin,
unsupported format and a model the policy hides. An ``.xlsx`` answer is
recorded as ``openpyxl`` reads it back (``xlsx``), not as bytes.
"""

from __future__ import annotations

import asyncio
import datetime
import decimal
import uuid
from typing import Any

import bcrypt
from sqlalchemy import JSON, Float, Numeric, String, Text, Uuid
from sqlalchemy.orm import Mapped, mapped_column

from python_admin_fixtures import (
    BCRYPT_SALT,
    MFA_SECRET,
    PASSWORD,
    SECRET_KEY,
    USER_COLUMNS,
    ContractUser,
    Tables,
    _get,
    _hours_before,
    _login,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk import BaseModel
from tempest_fastapi_sdk.db import UtcDateTime
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite


class ContractEntry(BaseModel):
    """One column of each value the export writes."""

    __tablename__ = "export_entries"

    label: Mapped[str] = mapped_column(String(200))
    note: Mapped[str | None] = mapped_column(Text, nullable=True, default=None)
    reference: Mapped[uuid.UUID | None] = mapped_column(Uuid, nullable=True, default=None)
    flag: Mapped[bool] = mapped_column(default=False)
    happened_at: Mapped[datetime.datetime | None] = mapped_column(UtcDateTime, nullable=True, default=None)
    score: Mapped[float | None] = mapped_column(Float, nullable=True, default=None)
    rank: Mapped[int | None] = mapped_column(nullable=True, default=None)
    meta: Mapped[Any] = mapped_column(JSON, nullable=True, default=None)


class ContractPrice(BaseModel):
    """A ``Numeric`` column: ``Decimal`` in Python, a float in Rust."""

    __tablename__ = "export_prices"

    label: Mapped[str] = mapped_column(String(60))
    amount: Mapped[decimal.Decimal | None] = mapped_column(Numeric(10, 2), nullable=True, default=None)


ENTRY_COLUMNS: tuple[str, ...] = (
    "id",
    "label",
    "note",
    "reference",
    "flag",
    "happened_at",
    "score",
    "rank",
    "meta",
    "is_active",
    "created_at",
    "updated_at",
)
PRICE_COLUMNS: tuple[str, ...] = ("id", "label", "amount", "is_active", "created_at", "updated_at")
EXPORT_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("export_entries", ContractEntry, ENTRY_COLUMNS),
    ("export_prices", ContractPrice, PRICE_COLUMNS),
)
ENTRY_DISPLAY: list[str] = ["label", "note", "reference", "flag", "happened_at", "score", "rank", "meta", "created_at", "id"]
"""The exported columns of ``export_entries``, ``id`` last."""

EXPORT_MAX_ROWS: int = 9
"""The scenario's cap: one row fewer than ``export_entries`` holds."""


def _entry(n: int, label: str, **values: Any) -> dict[str, Any]:
    """An ``export_entries`` row; the first is the newest."""
    row: dict[str, Any] = {
        "id": str(uuid.UUID(int=0xE0 + n)),
        "label": label,
        "note": None,
        "reference": None,
        "flag": False,
        "happened_at": None,
        "score": None,
        "rank": None,
        "meta": None,
        "is_active": True,
        "created_at": _hours_before(n),
    }
    row.update(values)
    return row


def _export_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Return the users of the admin recorder and the export rows."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "export_entries": [
            _entry(
                1,
                "Plain, with comma",
                note='Say "hi"',
                reference=str(uuid.UUID(int=0xF1)),
                flag=True,
                happened_at=datetime.datetime(2025, 6, 1, 8, 30, 0, 123456, tzinfo=datetime.UTC),
                score=0.1,
                rank=3,
                meta={"a": [1, "b"], "ü": None},
            ),
            _entry(2, "=SUM(A1:A2)", note="line one\nline two", score=-3.5, rank=-5, meta='=HYPERLINK("http://evil")'),
            _entry(
                3,
                "+1 555",
                note="\r\nCRLF",
                flag=True,
                happened_at=datetime.datetime(2024, 2, 29, 23, 59, 59, tzinfo=datetime.UTC),
                score=1e16,
                rank=0,
                meta=-4,
            ),
            _entry(4, "-2", score=2.0, rank=7, meta=True),
            _entry(5, "@SUM(1)", note="x,y", score=-0.0001, rank=11, meta=[]),
            _entry(6, "\tTabbed", note="in tab", flag=True, score=5.25, rank=13, meta=2.5),
            _entry(7, "\rCarriage", score=6.0, rank=17, meta="plain"),
            _entry(8, "Café ☕ 日本", note="ação, \"q\"", score=7.5, rank=19, meta={"k": "=1+1"}),
            _entry(9, " =spaced", note="", flag=True, score=8.0, rank=23, meta=None),
            _entry(10, "Zed", score=9.0, rank=29),
        ],
        "export_prices": [
            {"id": str(uuid.UUID(int=0xD1)), "label": "Refund", "amount": decimal.Decimal("-7.25"), "is_active": True, "created_at": _hours_before(3)},
            {"id": str(uuid.UUID(int=0xD2)), "label": "Fee;=1+1", "amount": decimal.Decimal("12.50"), "is_active": True, "created_at": _hours_before(2)},
            {"id": str(uuid.UUID(int=0xD3)), "label": "Free", "amount": None, "is_active": True, "created_at": _hours_before(1)},
        ],
    }


def _seed_for_insert(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """The seed with UUID columns as ``uuid.UUID``, as the insert takes them."""
    rows = _export_seed(hashed)
    for row in rows["export_entries"]:
        if row["reference"] is not None:
            row["reference"] = uuid.UUID(row["reference"])
    return rows


def _build_export_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the users (hidden by the policy), the entries and the prices."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            ContractEntry,
            list_display=ENTRY_DISPLAY,
            search_fields=["label", "note"],
            list_filter=["flag"],
        )
    )
    site.register(AdminModel(ContractPrice))
    return site


def _hide_users(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``; allow everything else."""
    return admin.get_slug() != "admin_users"


ENTRIES: str = "/admin/m/export_entries"

EXPORT_STEPS: list[dict[str, Any]] = [
    _get("anonymous_export", f"{ENTRIES}/export.csv"),
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list_with_query", f"{ENTRIES}/?q=in&sort=score&dir=desc&filter_flag=true"),
    _get("export_csv", f"{ENTRIES}/export.csv"),
    _get("export_json", f"{ENTRIES}/export.json"),
    _get("export_csv_search_sort", f"{ENTRIES}/export.csv?q=in&sort=score&dir=desc"),
    _get("export_json_search_sort", f"{ENTRIES}/export.json?q=in&sort=score&dir=desc"),
    _get("export_csv_two_words", f"{ENTRIES}/export.csv?q=LINE+two"),
    _get("export_csv_rank", f"{ENTRIES}/export.csv?sort=rank"),
    _get("export_json_filtered", f"{ENTRIES}/export.json?filter_flag=true&sort=label"),
    _get("export_csv_sort_unknown", f"{ENTRIES}/export.csv?sort=nope&dir=desc"),
    _get("export_csv_empty", f"{ENTRIES}/export.csv?q=zzz"),
    _get("export_json_empty", f"{ENTRIES}/export.json?q=zzz"),
    _get("export_xlsx", f"{ENTRIES}/export.xlsx?q=in"),
    _get("export_xlsx_all", f"{ENTRIES}/export.xlsx?sort=rank"),
    _get("export_xlsx_empty", f"{ENTRIES}/export.xlsx?q=zzz"),
    _get("export_unsupported", f"{ENTRIES}/export.pdf"),
    _get("export_upper_case", f"{ENTRIES}/export.CSV"),
    _get("export_unknown_admin", "/admin/m/nope/export.csv"),
    _get("export_unknown_admin_bad_format", "/admin/m/nope/export.pdf"),
    _get("export_denied", "/admin/m/admin_users/export.csv"),
    _get("export_prices_csv", "/admin/m/export_prices/export.csv?q=zzz"),
    _get("export_prices_json", "/admin/m/export_prices/export.json"),
    _get("export_prices_xlsx", "/admin/m/export_prices/export.xlsx"),
]

EXPORT_SCENARIO: dict[str, Any] = {
    "name": "export",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "export_max_rows": EXPORT_MAX_ROWS,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": EXPORT_STEPS,
}


def record_admin_export() -> dict[str, Any]:
    """Record the export scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**EXPORT_SCENARIO, "site": _site_arguments(EXPORT_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=EXPORT_TABLES,
            seed_rows=_seed_for_insert,
            build_site=_build_export_site,
            policy=_hide_users,
        )
    )
    result["site"] = EXPORT_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }

