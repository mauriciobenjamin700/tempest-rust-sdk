"""Record the Python admin ``bulk_edit_fields`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_bulk_edit.json``.

``be_items`` sets four columns in bulk; its ``row_scope`` hides the
``hidden`` rows, ``readonly_fields_for`` locks ``priority`` on a closed
row and ``validate_edit`` refuses the ``void`` status. ``be_tags`` sets
one column, so the chooser step is skipped. ``be_owners`` has no bulk
edit. The steps walk the chooser, the value step, every refusal (missing
value, ``validate_edit``, a lock), the write, a replayed nonce, a value
that leaves the scope, one the unique constraint refuses, a foreign-key
widget, the one-field admin, an empty selection and an admin without the
option.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any

import bcrypt
from sqlalchemy import ForeignKey, String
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


class BeOwner(BaseModel):
    """A row an item may point at."""

    __tablename__ = "be_owners"

    name: Mapped[str] = mapped_column(String(80))


class BeItem(BaseModel):
    """A row edited in bulk."""

    __tablename__ = "be_items"

    title: Mapped[str] = mapped_column(String(80))
    status: Mapped[str] = mapped_column(String(20))
    priority: Mapped[int] = mapped_column(default=0)
    code: Mapped[str | None] = mapped_column(
        String(20), unique=True, nullable=True, default=None
    )
    owner_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("be_owners.id"), nullable=True, default=None
    )


class BeTag(BaseModel):
    """A row with one bulk-editable column."""

    __tablename__ = "be_tags"

    label: Mapped[str] = mapped_column(String(80))
    color: Mapped[str] = mapped_column(String(20))


BE_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("be_owners", BeOwner, ("id", "name")),
    ("be_items", BeItem, ("id", "title", "status", "priority", "code", "owner_id")),
    ("be_tags", BeTag, ("id", "label", "color")),
)

OWNER: str = "00000000-0000-0000-0000-000000000a01"
DESK: str = "00000000-0000-0000-0000-000000000a11"
LAMP: str = "00000000-0000-0000-0000-000000000a12"
CHAIR: str = "00000000-0000-0000-0000-000000000a13"
GHOST: str = "00000000-0000-0000-0000-000000000a14"
TAG: str = "00000000-0000-0000-0000-000000000a21"


def _stamp(minute: int) -> datetime.datetime:
    """Return a fixed creation time, ``minute`` past the hour."""
    return datetime.datetime(2025, 12, 31, 1, minute, tzinfo=datetime.UTC)


def _item(key: str, title: str, status: str, priority: int, minute: int) -> dict[str, Any]:
    """One seeded item."""
    return {
        "id": key,
        "title": title,
        "status": status,
        "priority": priority,
        "code": None,
        "owner_id": None,
        "is_active": True,
        "created_at": _stamp(minute),
    }


def _be_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, an owner, four items and a tag."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "be_owners": [
            {"id": OWNER, "name": "Ana", "is_active": True, "created_at": _stamp(0)}
        ],
        "be_items": [
            _item(DESK, "Desk", "open", 1, 1),
            _item(LAMP, "Lamp", "open", 2, 2),
            _item(CHAIR, "Chair", "closed", 3, 3),
            _item(GHOST, "Ghost", "hidden", 4, 4),
        ],
        "be_tags": [
            {
                "id": TAG,
                "label": "Urgent",
                "color": "red",
                "is_active": True,
                "created_at": _stamp(5),
            }
        ],
    }


def _visible_items(_principal: Any, _admin: AdminModel[Any]) -> Any:
    """The items that are not hidden."""
    return BeItem.status != "hidden"


def _priority_locked(row: Any) -> list[str]:
    """Lock ``priority`` on a closed item."""
    return ["priority"] if row.status == "closed" else []


def _void_refused(_row: Any, form: Any) -> dict[str, str]:
    """Refuse the ``void`` status."""
    if form.get("status") == "void":
        return {"status": "Void is not a status."}
    return {}


def _build_be_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users, owners, the items and the tags."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(AdminModel(BeOwner, list_display=["name"]))
    site.register(
        AdminModel(
            BeItem,
            list_display=["title", "status", "priority"],
            ordering="title",
            row_scope=_visible_items,
            readonly_fields_for=_priority_locked,
            validate_edit=_void_refused,
            bulk_edit_fields=["status", "priority", "code", "owner_id"],
        )
    )
    site.register(AdminModel(BeTag, list_display=["label", "color"], bulk_edit_fields=["color"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


BULK: str = "/admin/m/be_items/bulk"


def _form(*pairs: tuple[str, str], ids: tuple[str, ...] = (DESK, LAMP)) -> list[list[str]]:
    """A bulk-edit post: the CSRF token, the action, the ids and ``pairs``."""
    return [
        ["csrf_token", "{csrf}"],
        ["action", "bulk_edit"],
        *(["ids", key] for key in ids),
        *([name, value] for name, value in pairs),
    ]


BE_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", "/admin/m/be_items/", save={"csrf": "csrf_token"}),
    _post("choose", BULK, _form(ids=(DESK, LAMP, GHOST, "junk"))),
    _post("chosen_bad", BULK, _form(("bulk_field", "title"))),
    _post("value_step", BULK, _form(("bulk_field", "status")), save={"nonce": "submission_nonce"}),
    _post(
        "value_missing",
        BULK,
        _form(("bulk_field", "status"), ("bulk_input", "1"), ("status", "")),
        save={"nonce2": "submission_nonce"},
    ),
    _post(
        "value_refused",
        BULK,
        _form(("bulk_field", "status"), ("bulk_input", "1"), ("status", "void")),
        save={"nonce3": "submission_nonce"},
    ),
    _post(
        "value_locked",
        BULK,
        _form(("bulk_field", "priority"), ("bulk_input", "1"), ("priority", "9"), ids=(DESK, CHAIR)),
    ),
    _post(
        "no_nonce",
        BULK,
        _form(("bulk_field", "status"), ("bulk_input", "1"), ("status", "done")),
    ),
    _post(
        "apply",
        BULK,
        _form(
            ("bulk_field", "status"),
            ("bulk_input", "1"),
            ("status", "done"),
            ("submission_nonce", "{nonce}"),
        ),
    ),
    _post(
        "replay",
        BULK,
        _form(
            ("bulk_field", "status"),
            ("bulk_input", "1"),
            ("status", "done"),
            ("submission_nonce", "{nonce}"),
        ),
    ),
    _post(
        "out_of_scope",
        BULK,
        _form(
            ("bulk_field", "status"),
            ("bulk_input", "1"),
            ("status", "hidden"),
            ("submission_nonce", "{nonce2}"),
        ),
    ),
    _post(
        "unique_refused",
        BULK,
        _form(
            ("bulk_field", "code"),
            ("bulk_input", "1"),
            ("code", "X-1"),
            ("submission_nonce", "{nonce3}"),
        ),
    ),
    _post("owner_step", BULK, _form(("bulk_field", "owner_id"))),
    _get("list_after", "/admin/m/be_items/"),
    _post(
        "tags_one_field",
        "/admin/m/be_tags/bulk",
        [["csrf_token", "{csrf}"], ["action", "bulk_edit"], ["ids", TAG]],
    ),
    _post("empty_selection", BULK, _form(("bulk_field", "status"), ids=())),
    _post(
        "owners_disabled",
        "/admin/m/be_owners/bulk",
        [["csrf_token", "{csrf}"], ["action", "bulk_edit"], ["ids", OWNER]],
    ),
]

BE_SCENARIO: dict[str, Any] = {
    "name": "bulk_edit",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": BE_STEPS,
}


def record_admin_bulk_edit() -> dict[str, Any]:
    """Record the bulk-edit scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**BE_SCENARIO, "site": _site_arguments(BE_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=BE_TABLES,
            seed_rows=_be_seed,
            build_site=_build_be_site,
            policy=_policy,
        )
    )
    result["site"] = BE_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
