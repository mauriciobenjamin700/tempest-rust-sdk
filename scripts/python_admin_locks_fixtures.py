"""Record the Python admin ``readonly_fields_for`` and ``validate_edit``.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_locks.json``.

``lk_items`` locks ``reason`` once a row is ``closed``
(``readonly_fields_for``) and refuses a ``note`` on a closed row
(``validate_edit``). The steps draw the edit form of an open and a closed
row, save the closed one with a posted ``reason`` (ignored), refuse a
``note`` on it, and save the open one with a new ``reason``.
"""

from __future__ import annotations

import asyncio
import datetime
from collections.abc import Mapping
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


class LkItem(BaseModel):
    """A row whose reason freezes once closed."""

    __tablename__ = "lk_items"

    title: Mapped[str] = mapped_column(String(80))
    status: Mapped[str] = mapped_column(String(20))
    reason: Mapped[str | None] = mapped_column(String(80), nullable=True, default=None)
    note: Mapped[str | None] = mapped_column(String(80), nullable=True, default=None)


LK_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("lk_items", LkItem, ("id", "title", "status", "reason", "note")),
)

OPEN: str = "00000000-0000-0000-0000-000000000b01"
CLOSED: str = "00000000-0000-0000-0000-000000000b02"


def _item(identity: str, title: str, status: str, reason: str | None, hours: int) -> dict[str, Any]:
    """One item row."""
    return {
        "id": identity,
        "title": title,
        "status": status,
        "reason": reason,
        "note": None,
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, hours, tzinfo=datetime.UTC),
    }


def _lk_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, one open and one closed item."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "lk_items": [
            _item(OPEN, "Lamp", "open", None, 1),
            _item(CLOSED, "Desk", "closed", "duplicate", 2),
        ],
    }


def _reason_locked(row: Any) -> list[str]:
    """Lock ``reason`` on a closed row."""
    return ["reason"] if row.status == "closed" else []


def _note_refused(row: Any, form: Mapping[str, Any]) -> Mapping[str, str]:
    """Refuse a note on a closed row."""
    if row.status == "closed" and (form.get("note") or "").strip():
        return {"note": "Um item fechado não recebe nota."}
    return {}


def _build_lk_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and the items with their row locks."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            LkItem,
            list_display=["title", "status", "reason"],
            readonly_fields_for=_reason_locked,
            validate_edit=_note_refused,
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


ITEMS: str = "/admin/m/lk_items"


def _edit(name: str, identity: str, fields: list[list[str]]) -> dict[str, Any]:
    """An edit submission of ``identity``."""
    return _post(name, f"{ITEMS}/{identity}/edit", [["csrf_token", "{csrf}"], *fields])


LK_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("edit_open", f"{ITEMS}/{OPEN}/edit", save={"csrf": "csrf_token"}),
    _get("edit_closed", f"{ITEMS}/{CLOSED}/edit"),
    _edit(
        "save_closed_reason_ignored",
        CLOSED,
        [["title", "Desk 2"], ["status", "closed"], ["reason", "changed"], ["note", ""], ["is_active", "on"]],
    ),
    _edit(
        "save_closed_note_refused",
        CLOSED,
        [["title", "Desk 3"], ["status", "closed"], ["reason", "again"], ["note", "late"], ["is_active", "on"]],
    ),
    _edit(
        "save_open_reason",
        OPEN,
        [["title", "Lamp"], ["status", "open"], ["reason", "fresh"], ["note", "ok"], ["is_active", "on"]],
    ),
]

LK_SCENARIO: dict[str, Any] = {
    "name": "locks",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": LK_STEPS,
}


def record_admin_locks() -> dict[str, Any]:
    """Record the row-locks scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**LK_SCENARIO, "site": _site_arguments(LK_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=LK_TABLES,
            seed_rows=_lk_seed,
            build_site=_build_lk_site,
            policy=_policy,
        )
    )
    result["site"] = LK_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
