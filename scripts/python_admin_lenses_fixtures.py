"""Record the Python admin ``lenses`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_lenses.json``.

``ln_tickets`` has three lenses: one with a filter and a descending
ordering, one with an operator filter and an explicit label, and one
whose name needs slugging. The steps draw the plain list (the "All" tab
active), each lens, a lens under a column sort (the user's sort wins), a
lens under a user filter on the same column (the user's value wins), a
lens with a search, and an unknown lens (the plain list).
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
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, Lens
from tempest_fastapi_sdk.db import BaseModel


class LnTicket(BaseModel):
    """A ticket the list shows through lenses."""

    __tablename__ = "ln_tickets"

    title: Mapped[str] = mapped_column(String(80))
    status: Mapped[str] = mapped_column(String(20))
    priority: Mapped[int] = mapped_column(default=0)


LN_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("ln_tickets", LnTicket, ("id", "title", "status", "priority")),
)

TICKETS: list[tuple[str, str, str, int]] = [
    ("e01", "Printer", "open", 1),
    ("e02", "Network", "open", 5),
    ("e03", "Laptop", "closed", 4),
    ("e04", "Badge", "open", 3),
    ("e05", "Chair", "closed", 0),
]


def _ln_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users and five tickets."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "ln_tickets": [
            {
                "id": f"00000000-0000-0000-0000-000000000{suffix}",
                "title": title,
                "status": status,
                "priority": priority,
                "is_active": True,
                "created_at": datetime.datetime(
                    2025, 12, 31, 1, index, tzinfo=datetime.UTC
                ),
            }
            for index, (suffix, title, status, priority) in enumerate(TICKETS)
        ],
    }


def _build_ln_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and the tickets with three lenses."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            LnTicket,
            list_display=["title", "status", "priority"],
            list_filter=["status"],
            search_fields=["title"],
            ordering="title",
            lenses=[
                Lens("Open now", filters={"status": "open"}, order_by="-priority"),
                Lens("Urgent", filters={"priority__gte": 3}, label="Urgent!"),
                Lens("Closed / archived", filters={"status": "closed"}),
            ],
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


TICKETS_URL: str = "/admin/m/ln_tickets/"

LN_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list_all", TICKETS_URL),
    _get("lens_open", f"{TICKETS_URL}?lens=open-now"),
    _get("lens_urgent", f"{TICKETS_URL}?lens=urgent"),
    _get("lens_closed", f"{TICKETS_URL}?lens=closed-archived"),
    _get("lens_open_sorted", f"{TICKETS_URL}?lens=open-now&sort=title&dir=desc"),
    _get("lens_urgent_user_filter", f"{TICKETS_URL}?lens=urgent&filter_status=closed"),
    _get("lens_open_override", f"{TICKETS_URL}?lens=open-now&filter_status=closed"),
    _get("lens_urgent_search", f"{TICKETS_URL}?lens=urgent&q=net"),
    _get("lens_unknown", f"{TICKETS_URL}?lens=nope"),
]

LN_SCENARIO: dict[str, Any] = {
    "name": "lenses",
    "locale": "pt-BR",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "pt-BR", "theme": None},
    "steps": LN_STEPS,
}


def record_admin_lenses() -> dict[str, Any]:
    """Record the lenses scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**LN_SCENARIO, "site": _site_arguments(LN_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=LN_TABLES,
            seed_rows=_ln_seed,
            build_site=_build_ln_site,
            policy=_policy,
        )
    )
    result["site"] = LN_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
