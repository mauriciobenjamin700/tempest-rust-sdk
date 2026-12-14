"""Record the audit entries the Python admin writes itself.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_audit_writes.json``.

``aw_items`` declares ``audit_model``, ``bulk_edit_fields`` and an
``impersonate`` handler that refuses a ``Blocked`` row. A bulk edit
writes one ``update`` entry per row (``secret`` redacted); an
impersonation writes the attempt before the handler runs, and a refusal
a second, failed entry. The detail pages then show them.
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
from tempest_fastapi_sdk import AppException
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseAuditLogModel, BaseModel


class AwItem(BaseModel):
    """A row edited in bulk and entered as."""

    __tablename__ = "aw_items"
    __audit_redact__ = ("secret",)

    title: Mapped[str] = mapped_column(String(80))
    status: Mapped[str] = mapped_column(String(20))
    secret: Mapped[str | None] = mapped_column(String(80), nullable=True, default=None)


class AwAudit(BaseAuditLogModel):
    """The audit table ``aw_items`` writes to."""

    __tablename__ = "aw_audit"


AW_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("aw_items", AwItem, ("id", "title", "status")),
    ("aw_audit", AwAudit, ("id", "entity", "entity_id", "action", "actor", "changes", "context")),
)

FIRST: str = "00000000-0000-0000-0000-000000000b11"
SECOND: str = "00000000-0000-0000-0000-000000000b12"
BLOCKED: str = "00000000-0000-0000-0000-000000000b13"


def _row(identity: str, hour: int, **values: Any) -> dict[str, Any]:
    """One seeded row with the base columns."""
    return {
        "id": identity,
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, hour, tzinfo=datetime.UTC),
        **values,
    }


def _aw_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users and three items; the audit table starts empty."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "aw_items": [
            _row(FIRST, 1, title="First", status="open", secret="s1"),
            _row(SECOND, 2, title="Second", status="open", secret=None),
            _row(BLOCKED, 3, title="Blocked", status="open", secret=None),
        ],
        "aw_audit": [],
    }


def _enter(operator: Any, account: Any) -> str:
    """Answer where the browser goes, refusing a ``Blocked`` row."""
    if account.title.startswith("Blocked"):
        raise AppException(message="Blocked rows cannot be entered.")
    return f"https://app.example.com/as/{account.id}?by={operator.id}"


def _build_aw_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the audited items."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(
            AwItem,
            list_display=["title", "status"],
            bulk_edit_fields=["status"],
            audit_model=AwAudit,
            impersonate=_enter,
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


ITEMS: str = "/admin/m/aw_items"


def _bulk(*pairs: tuple[str, str]) -> list[list[str]]:
    """A bulk-edit post on the first two items."""
    return [
        ["csrf_token", "{csrf}"],
        ["action", "bulk_edit"],
        ["ids", FIRST],
        ["ids", SECOND],
        *([name, value] for name, value in pairs),
    ]


def _confirm(name: str, identity: str) -> dict[str, Any]:
    """Submit the impersonation confirmation of ``identity``."""
    return _post(
        name,
        f"{ITEMS}/{identity}/impersonate",
        [["csrf_token", "{csrf}"], ["submission_nonce", "{nonce}"]],
    )


AW_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{ITEMS}/", save={"csrf": "csrf_token"}),
    _post("bulk_value_step", f"{ITEMS}/bulk", _bulk(), save={"nonce": "submission_nonce"}),
    _post(
        "bulk_apply",
        f"{ITEMS}/bulk",
        _bulk(
            ("bulk_field", "status"),
            ("bulk_input", "1"),
            ("status", "done"),
            ("submission_nonce", "{nonce}"),
        ),
    ),
    _get("enter_form", f"{ITEMS}/{FIRST}/impersonate", save={"nonce": "submission_nonce"}),
    _confirm("enter", FIRST),
    _get("blocked_form", f"{ITEMS}/{BLOCKED}/impersonate", save={"nonce": "submission_nonce"}),
    _confirm("blocked", BLOCKED),
    _get("detail_first", f"{ITEMS}/{FIRST}"),
    _get("detail_blocked", f"{ITEMS}/{BLOCKED}"),
]

AW_SCENARIO: dict[str, Any] = {
    "name": "audit_writes",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": AW_STEPS,
}


def record_admin_audit_writes() -> dict[str, Any]:
    """Record the audit-writes scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**AW_SCENARIO, "site": _site_arguments(AW_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=AW_TABLES,
            seed_rows=_aw_seed,
            build_site=_build_aw_site,
            policy=_policy,
        )
    )
    result["site"] = AW_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
