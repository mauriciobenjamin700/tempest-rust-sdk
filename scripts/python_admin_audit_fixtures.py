"""Record the Python admin ``audit_model`` timeline for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_audit.json``.

``au_items`` reads its history from ``au_audit``; the entries are seeded
straight into the audit table (the admin only reads it). They cover a
create, an update a restore can put back (with a ``choices`` value the
select no longer offers), an update of a redacted column only, an
impersonation event, a custom event, a hidden column and an entry of
another row. ``au_plain`` has no ``audit_model``. The steps draw the
timeline, the restore form and its refusals.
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
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseAuditLogModel, BaseModel


class AuItem(BaseModel):
    """A row with a change timeline."""

    __tablename__ = "au_items"
    __audit_redact__ = ("secret",)

    title: Mapped[str] = mapped_column(String(80))
    status: Mapped[str] = mapped_column(String(20))
    price: Mapped[int] = mapped_column(default=0)
    featured: Mapped[bool] = mapped_column(default=False)
    secret: Mapped[str | None] = mapped_column(String(80), nullable=True, default=None)


class AuPlain(BaseModel):
    """A model without a timeline."""

    __tablename__ = "au_plain"

    label: Mapped[str] = mapped_column(String(80))


class AuAudit(BaseAuditLogModel):
    """The audit table ``au_items`` reads."""

    __tablename__ = "au_audit"


AU_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("au_items", AuItem, ("id", "title", "status", "price", "featured")),
    ("au_plain", AuPlain, ("id", "label")),
    ("au_audit", AuAudit, ("id", "entity", "entity_id", "action")),
)

ITEM: str = "00000000-0000-0000-0000-000000000a11"
OTHER: str = "00000000-0000-0000-0000-000000000a12"
PLAIN: str = "00000000-0000-0000-0000-000000000a21"
ANA: str = str(uuid.UUID(int=0xA1))
BOB: str = str(uuid.UUID(int=0xA2))
E_CREATE: str = "00000000-0000-0000-0000-00000000e001"
E_UPDATE: str = "00000000-0000-0000-0000-00000000e002"
E_REDACTED: str = "00000000-0000-0000-0000-00000000e003"
E_IMPERSONATE: str = "00000000-0000-0000-0000-00000000e004"
E_CUSTOM: str = "00000000-0000-0000-0000-00000000e005"
E_OTHER: str = "00000000-0000-0000-0000-00000000e006"
E_FOREIGN: str = "00000000-0000-0000-0000-00000000e007"


def _at(hour: int) -> datetime.datetime:
    """An instant on the seed day."""
    return datetime.datetime(2025, 12, 31, hour, tzinfo=datetime.UTC)


def _row(identity: str, hour: int, **values: Any) -> dict[str, Any]:
    """One seeded row with the base columns."""
    return {"id": identity, "is_active": True, "created_at": _at(hour), **values}


def _entry(identity: str, hour: int, entity_id: str, action: str, **values: Any) -> dict[str, Any]:
    """One seeded audit entry."""
    return _row(
        identity,
        hour,
        entity=values.pop("entity", "AuItem"),
        entity_id=entity_id,
        action=action,
        actor=values.pop("actor", None),
        changes=values.pop("changes", {}),
        context=values.pop("context", None),
    )


def _au_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users, the rows and the audit entries."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "au_items": [
            _row(ITEM, 1, title="Lamp & <b>", status="live", price=7, featured=False, secret="s"),
            _row(OTHER, 1, title="Desk", status="draft", price=1, featured=False, secret=None),
        ],
        "au_plain": [_row(PLAIN, 1, label="Plain")],
        "au_audit": [
            _entry(
                E_CREATE, 2, ITEM, "create", actor=ANA,
                changes={"after": {"title": "Lamp", "status": "draft", "price": 5, "featured": True, "secret": "s"}},
            ),
            _entry(
                E_UPDATE, 3, ITEM, "update", actor=BOB,
                changes={
                    "title": {"before": "Lamp", "after": "Lamp & <b>"},
                    "status": {"before": "archived", "after": "live"},
                    "price": {"before": 5, "after": 7},
                    "featured": {"before": True, "after": False},
                    "secret": {"before": "s0", "after": "s"},
                },
            ),
            _entry(
                E_REDACTED, 4, ITEM, "update", actor="system",
                changes={"secret": {"before": "[redacted]", "after": "[redacted]"}},
            ),
            _entry(
                E_IMPERSONATE, 5, ITEM, "event", actor=ANA,
                context={"event": "admin.impersonate", "operator": "Ana"},
            ),
            _entry(E_CUSTOM, 6, ITEM, "event", context={"event": "exported", "rows": [1, 2]}),
            _entry(
                E_OTHER, 7, OTHER, "update", actor=ANA,
                changes={"title": {"before": "Old", "after": "Desk"}},
            ),
            _entry(
                E_FOREIGN, 8, ITEM, "update", entity="AuPlain", actor=ANA,
                changes={"label": {"before": "x", "after": "y"}},
            ),
        ],
    }


def _build_au_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the audited items and the plain model."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(
            AuItem,
            list_display=["title", "status"],
            exclude_fields=["secret"],
            choices={"status": [("draft", "Draft"), ("live", "Live")]},
            audit_model=AuAudit,
        )
    )
    site.register(AdminModel(AuPlain, list_display=["label"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


ITEMS: str = "/admin/m/au_items"

AU_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("detail", f"{ITEMS}/{ITEM}"),
    _get("restore", f"{ITEMS}/{ITEM}/restore/{E_UPDATE}"),
    _get("restore_redacted", f"{ITEMS}/{ITEM}/restore/{E_REDACTED}"),
    _get("restore_create", f"{ITEMS}/{ITEM}/restore/{E_CREATE}"),
    _get("restore_other_row", f"{ITEMS}/{ITEM}/restore/{E_OTHER}"),
    _get("restore_foreign", f"{ITEMS}/{ITEM}/restore/{E_FOREIGN}"),
    _get("restore_not_uuid", f"{ITEMS}/{ITEM}/restore/nope"),
    _get("detail_other", f"{ITEMS}/{OTHER}"),
    _get("plain_detail", f"/admin/m/au_plain/{PLAIN}"),
    _get("plain_restore", f"/admin/m/au_plain/{PLAIN}/restore/{E_FOREIGN}"),
]

AU_SCENARIO: dict[str, Any] = {
    "name": "audit",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": AU_STEPS,
}


def record_admin_audit() -> dict[str, Any]:
    """Record the audit-timeline scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**AU_SCENARIO, "site": _site_arguments(AU_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=AU_TABLES,
            seed_rows=_au_seed,
            build_site=_build_au_site,
            policy=_policy,
        )
    )
    result["site"] = AU_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
