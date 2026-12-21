"""Record the Python admin ``choices`` option for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_choices.json``.

``ch_tickets`` has two text columns restricted by ``choices``: ``status``
(``(value, label)`` pairs, also a list filter) and the optional
``priority`` (plain strings). The steps draw the list with the choice
filter (none and one active), the create form with both selects, a
submission outside the lists (refused per field), two valid ones, and the
edit form of a seeded row with its value selected.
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


class ChTicket(BaseModel):
    """A ticket whose status and priority come from fixed lists."""

    __tablename__ = "ch_tickets"

    title: Mapped[str] = mapped_column(String(80))
    status: Mapped[str] = mapped_column(String(20))
    priority: Mapped[str | None] = mapped_column(String(20), nullable=True, default=None)


CH_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("ch_tickets", ChTicket, ("id", "title", "status", "priority", "is_active")),
)

FIRST: str = "00000000-0000-0000-0000-000000000a01"
SECOND: str = "00000000-0000-0000-0000-000000000a02"


def _ticket(identity: str, title: str, status: str, priority: str | None, hours: int) -> dict[str, Any]:
    """One ticket row."""
    return {
        "id": identity,
        "title": title,
        "status": status,
        "priority": priority,
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, hours, tzinfo=datetime.UTC),
    }


def _ch_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users and two tickets."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "ch_tickets": [
            _ticket(FIRST, "Printer", "open", "high", 1),
            _ticket(SECOND, "Badge", "closed", None, 2),
        ],
    }


def _build_ch_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and the tickets with their choices."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            ChTicket,
            list_display=["title", "status", "priority"],
            list_filter=["status"],
            choices={
                "status": [("open", "Aberto"), ("closed", "Fechado")],
                ChTicket.priority: ["low", "high"],
            },
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


TICKETS: str = "/admin/m/ch_tickets"

CH_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{TICKETS}/", save={"csrf": "csrf_token"}),
    _get("list_filtered", f"{TICKETS}/?filter_status=closed"),
    _get("create_form", f"{TICKETS}/new"),
    _post(
        "create_outside",
        f"{TICKETS}/new",
        [["csrf_token", "{csrf}"], ["title", "Desk"], ["status", "pending"], ["priority", "urgent"]],
    ),
    _post(
        "create_ok",
        f"{TICKETS}/new",
        [["csrf_token", "{csrf}"], ["title", "Desk"], ["status", " open "], ["priority", "low"]],
    ),
    _post(
        "create_no_priority",
        f"{TICKETS}/new",
        [["csrf_token", "{csrf}"], ["title", "Chair"], ["status", "closed"], ["priority", ""]],
    ),
    _get("edit_form", f"{TICKETS}/{FIRST}/edit"),
]

CH_SCENARIO: dict[str, Any] = {
    "name": "choices",
    "locale": "pt-BR",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "pt-BR", "theme": None},
    "steps": CH_STEPS,
}


def record_admin_choices() -> dict[str, Any]:
    """Record the choices scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**CH_SCENARIO, "site": _site_arguments(CH_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=CH_TABLES,
            seed_rows=_ch_seed,
            build_site=_build_ch_site,
            policy=_policy,
        )
    )
    result["site"] = CH_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
