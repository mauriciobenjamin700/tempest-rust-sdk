"""Record the Python admin ``display_timezone`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_timezone.json``.

The site declares ``America/Sao_Paulo`` (UTC-3), which ``tz_events``
inherits; ``tz_slots`` declares ``Pacific/Kiritimati`` (UTC+14), where the
clock's 2026-01-01 12:00 UTC is already 2 January. The list, the detail
(fields and audit stamps), the edit form and its hint, the parse of a
naive and of an offset value, the date filter and its shortcuts read the
zone; the export and the stored rows stay UTC.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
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
from tempest_fastapi_sdk.db import BaseModel, UtcDateTime


class TzEvent(BaseModel):
    """An event with a start instant, shown in the site's zone."""

    __tablename__ = "tz_events"

    name: Mapped[str] = mapped_column(String(80))
    starts_at: Mapped[datetime.datetime] = mapped_column(UtcDateTime())


class TzSlot(BaseModel):
    """A slot shown in a zone of its own."""

    __tablename__ = "tz_slots"

    label: Mapped[str] = mapped_column(String(80))
    opens_at: Mapped[datetime.datetime | None] = mapped_column(UtcDateTime(), nullable=True)


AUDIT: tuple[str, ...] = ("is_active", "created_at", "updated_at")

TZ_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("tz_events", TzEvent, ("id", "name", "starts_at", *AUDIT)),
    ("tz_slots", TzSlot, ("id", "label", "opens_at", *AUDIT)),
)

EVENT_1: str = str(uuid.UUID(int=0x501))
EVENT_2: str = str(uuid.UUID(int=0x502))
EVENT_3: str = str(uuid.UUID(int=0x503))
SLOT_1: str = str(uuid.UUID(int=0x601))


def _at(text: str) -> datetime.datetime:
    """A UTC instant from ISO text."""
    return datetime.datetime.fromisoformat(text).replace(tzinfo=datetime.UTC)


def _tz_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed events on both sides of the Sao Paulo midnight, and a slot."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "tz_events": [
            {
                "id": EVENT_1,
                "name": "Late UTC",
                "starts_at": _at("2025-12-31T01:30:00"),
                "is_active": True,
                "created_at": _at("2025-12-31T02:59:59.250000"),
            },
            {
                "id": EVENT_2,
                "name": "Local morning",
                "starts_at": _at("2025-12-31T12:00:00"),
                "is_active": True,
                "created_at": _at("2025-12-31T03:00:00"),
            },
            {
                "id": EVENT_3,
                "name": "Local night",
                "starts_at": _at("2026-01-01T02:00:00"),
                "is_active": True,
                "created_at": _at("2026-01-01T02:59:59"),
            },
        ],
        "tz_slots": [
            {
                "id": SLOT_1,
                "label": "Morning",
                "opens_at": _at("2026-01-01T10:00:00"),
                "is_active": True,
                "created_at": _at("2026-01-01T09:00:00"),
            },
        ],
    }


def _build_tz_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users, events (site zone) and slots (own zone)."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            TzEvent,
            list_display=["name", "starts_at", "created_at"],
            list_filter=["created_at"],
            ordering="created_at",
        )
    )
    site.register(
        AdminModel(
            TzSlot,
            list_display=["label", "opens_at"],
            list_filter=["opens_at"],
            display_timezone="Pacific/Kiritimati",
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


EVENTS: str = "/admin/m/tz_events"
SLOTS: str = "/admin/m/tz_slots"


def _form(*pairs: tuple[str, str]) -> list[list[str]]:
    """A form with the session's CSRF token first."""
    return [["csrf_token", "{csrf}"], *[[name, value] for name, value in pairs]]


TZ_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("events_list", f"{EVENTS}/"),
    _get("events_local_day", f"{EVENTS}/?filter_created_at_from=2025-12-31&filter_created_at_to=2025-12-31"),
    _get("events_export", f"{EVENTS}/export.csv"),
    _get("event_detail", f"{EVENTS}/{EVENT_1}"),
    _get("event_edit_form", f"{EVENTS}/{EVENT_1}/edit"),
    _post(
        "event_edit_naive",
        f"{EVENTS}/{EVENT_1}/edit",
        _form(("name", "Late UTC"), ("starts_at", "2026-01-05T09:30"), ("is_active", "true")),
    ),
    _post(
        "event_edit_offset",
        f"{EVENTS}/{EVENT_2}/edit",
        _form(("name", "Local morning"), ("starts_at", "2026-01-05T09:30:00+01:00"), ("is_active", "true")),
    ),
    _post(
        "event_edit_error",
        f"{EVENTS}/{EVENT_3}/edit",
        _form(("name", ""), ("starts_at", "2026-01-06T22:15"), ("is_active", "true")),
    ),
    _get("event_detail_after", f"{EVENTS}/{EVENT_1}"),
    _get("slots_list", f"{SLOTS}/"),
    _get("slots_today", f"{SLOTS}/?filter_opens_at_from=2026-01-02&filter_opens_at_to=2026-01-02"),
    _get("slot_create_form", f"{SLOTS}/new"),
    _post(
        "slot_create",
        f"{SLOTS}/new",
        _form(("label", "Evening"), ("opens_at", "2026-01-02T20:00"), ("is_active", "true")),
        save_location="created",
    ),
    _get("slot_created_detail", f"{SLOTS}/{{created}}"),
    _get("slot_edit_form", f"{SLOTS}/{SLOT_1}/edit"),
]

TZ_SCENARIO: dict[str, Any] = {
    "name": "timezone",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {
        "title": "Contract Admin",
        "locale": "en",
        "theme": None,
        "display_timezone": "America/Sao_Paulo",
    },
    "steps": TZ_STEPS,
}


def record_admin_timezone() -> dict[str, Any]:
    """Record the ``display_timezone`` scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**TZ_SCENARIO, "site": _site_arguments(TZ_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=TZ_TABLES,
            seed_rows=_tz_seed,
            build_site=_build_tz_site,
            policy=_policy,
        )
    )
    result["site"] = TZ_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
