"""Record the Python admin ``can_duplicate`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_duplicate.json``.

``dp_items`` duplicates (``can_duplicate=True``): its detail page shows the
button, and the duplicate form is the create form filled with the row's
values, without the identity, the ``unique`` ``sku`` and the audit columns.
``dp_plain`` does not, so neither the button nor the route exist for it.
The steps draw both detail pages, the duplicate form, an unknown row, the
route of the model that does not duplicate, and submit the copy.
"""

from __future__ import annotations

import asyncio
import datetime
from typing import Any

import bcrypt
from sqlalchemy import String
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
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseModel


class DpItem(BaseModel):
    """A row the panel can copy."""

    __tablename__ = "dp_items"

    name: Mapped[str] = mapped_column(String(80))
    sku: Mapped[str] = mapped_column(String(20), unique=True)
    price: Mapped[float | None] = mapped_column(nullable=True, default=None)
    featured: Mapped[bool] = mapped_column(default=False)


class DpPlain(BaseModel):
    """A row the panel does not copy."""

    __tablename__ = "dp_plain"

    name: Mapped[str] = mapped_column(String(80))


DP_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("dp_items", DpItem, ("id", "name", "sku", "price", "featured", "is_active")),
    ("dp_plain", DpPlain, ("id", "name")),
)

ITEM: str = "00000000-0000-0000-0000-000000000c01"
PLAIN: str = "00000000-0000-0000-0000-000000000c02"
STAMP: datetime.datetime = datetime.datetime(2025, 12, 31, 1, tzinfo=datetime.UTC)


def _dp_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, one item and one plain row."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "dp_items": [
            {
                "id": ITEM,
                "name": "Lamp",
                "sku": "L-1",
                "price": 19.5,
                "featured": True,
                "is_active": True,
                "created_at": STAMP,
            }
        ],
        "dp_plain": [{"id": PLAIN, "name": "Plain", "is_active": True, "created_at": STAMP}],
    }


def _build_dp_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users, the item that duplicates and the plain one."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(AdminModel(DpItem, list_display=["name", "sku", "price"], can_duplicate=True))
    site.register(AdminModel(DpPlain, list_display=["name"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


ITEMS: str = "/admin/m/dp_items"

DP_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("detail", f"{ITEMS}/{ITEM}", save={"csrf": "csrf_token"}),
    _get("detail_plain", f"/admin/m/dp_plain/{PLAIN}"),
    _get("duplicate_form", f"{ITEMS}/{ITEM}/duplicate"),
    _get("duplicate_unknown", f"{ITEMS}/00000000-0000-0000-0000-000000000cff/duplicate"),
    _get("duplicate_plain", f"/admin/m/dp_plain/{PLAIN}/duplicate"),
    _post(
        "duplicate_submit",
        f"{ITEMS}/new",
        [["csrf_token", "{csrf}"], ["name", "Lamp"], ["sku", "L-2"], ["price", "19.5"], ["featured", "true"]],
    ),
]

DP_SCENARIO: dict[str, Any] = {
    "name": "duplicate",
    "locale": "pt-BR",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "pt-BR", "theme": None},
    "steps": DP_STEPS,
}


def record_admin_duplicate() -> dict[str, Any]:
    """Record the duplicate scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**DP_SCENARIO, "site": _site_arguments(DP_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=DP_TABLES,
            seed_rows=_dp_seed,
            build_site=_build_dp_site,
            policy=_policy,
        )
    )
    result["site"] = DP_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
