"""Record the Python admin date-range list filters for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_dates.json``.

``date_events`` filters on a ``datetime`` column (``created_at``: the
upper bound is the next midnight, exclusive) and a ``date`` column
(``happened_on``: both bounds inclusive). The list draws two date inputs
per field plus five shortcuts (today, last 7 and 30 days, this and last
month) computed from the clock, each keeping the rest of the query.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any

import bcrypt
from sqlalchemy import Date, String
from sqlalchemy.orm import Mapped, mapped_column

from python_admin_fixtures import (
    BCRYPT_SALT,
    FIXED_NOW,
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
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseModel


class DateEvent(BaseModel):
    """A row with a timestamp and a calendar date to filter on."""

    __tablename__ = "date_events"

    name: Mapped[str] = mapped_column(String(80))
    happened_on: Mapped[datetime.date] = mapped_column(Date)


DATE_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    (
        "date_events",
        DateEvent,
        ("id", "name", "happened_on", "is_active", "created_at", "updated_at"),
    ),
)


def _event(number: int, created: datetime.datetime, happened: str) -> dict[str, Any]:
    """One event row."""
    return {
        "id": str(uuid.UUID(int=0x100 + number)),
        "name": f"Event {number}",
        "happened_on": datetime.date.fromisoformat(happened),
        "is_active": True,
        "created_at": created,
    }


def _at(text: str) -> datetime.datetime:
    """A UTC instant from ISO text."""
    return datetime.datetime.fromisoformat(text).replace(tzinfo=datetime.UTC)


def _dates_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users and events around the clock's day (2026-01-01)."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "date_events": [
            _event(1, _at("2025-11-30T23:59:59.500000"), "2025-11-30"),
            _event(2, _at("2025-12-01T00:00:00"), "2025-12-01"),
            _event(3, _at("2025-12-25T10:00:00"), "2025-12-25"),
            _event(4, _at("2025-12-31T23:59:59.900000"), "2025-12-31"),
            _event(5, _at("2026-01-01T00:00:00"), "2026-01-01"),
            _event(6, FIXED_NOW - datetime.timedelta(minutes=1), "2026-01-02"),
        ],
    }


def _build_dates_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and events."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            DateEvent,
            list_display=["name", "happened_on", "created_at"],
            list_filter=["created_at", "happened_on", "is_active"],
            search_fields=["name"],
            page_size=2,
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


EVENTS: str = "/admin/m/date_events"

DATE_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{EVENTS}/"),
    _get("created_december", f"{EVENTS}/?filter_created_at_from=2025-12-01&filter_created_at_to=2025-12-31"),
    _get("created_from", f"{EVENTS}/?filter_created_at_from=2026-01-01"),
    _get("created_to", f"{EVENTS}/?filter_created_at_to=2025-11-30"),
    _get("happened_december", f"{EVENTS}/?filter_happened_on_from=2025-12-01&filter_happened_on_to=2025-12-31"),
    _get("happened_to_inclusive", f"{EVENTS}/?filter_happened_on_to=2025-12-01"),
    _get("bad_bounds_ignored", f"{EVENTS}/?filter_created_at_from=yesterday&filter_happened_on_to=2025-13-40"),
    _get(
        "shortcut_today_active",
        f"{EVENTS}/?q=Event&sort=name&dir=desc&filter_is_active=true&page=2"
        "&filter_created_at_from=2026-01-01&filter_created_at_to=2026-01-01",
    ),
    _get("paged_with_range", f"{EVENTS}/?filter_happened_on_from=2025-12-01&page=2"),
    _get("export_with_range", f"{EVENTS}/export.csv?filter_created_at_from=2025-12-01&filter_created_at_to=2025-12-31"),
]

DATE_SCENARIO: dict[str, Any] = {
    "name": "dates",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": DATE_STEPS,
}


def record_admin_dates() -> dict[str, Any]:
    """Record the date-range filter scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**DATE_SCENARIO, "site": _site_arguments(DATE_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=DATE_TABLES,
            seed_rows=_dates_seed,
            build_site=_build_dates_site,
            policy=_policy,
        )
    )
    result["site"] = DATE_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
