"""Record the Python admin ``row_scope`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_scope.json``.

The scenario reuses the admin recorder (``_run_scenario``) over two tables
of its own. ``scoped_notes`` is scoped to the signed-in user's e-mail
(``owner == principal.email``): Ana sees her two notes, not Bob's. The
steps read through every surface the scope narrows (dashboard count,
list, count, search, global search, export, detail, edit form) and write
through every one it guards: an edit or a create that keeps the row in
scope saves, one that moves it out is rolled back with
``error.out_of_scope``; a row out of scope answers ``404`` on detail, edit
and delete; the bulk actions skip ids out of scope. ``scoped_flags`` is
scoped to its active rows, so deactivating one takes it out of the scope
and the bulk toggle is rolled back with a flash.
"""

from __future__ import annotations

import asyncio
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
    _hours_before,
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk import BaseModel
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite


class ScopedNote(BaseModel):
    """A note owned by one admin, by e-mail."""

    __tablename__ = "scoped_notes"

    title: Mapped[str] = mapped_column(String(120))
    owner: Mapped[str] = mapped_column(String(120))


class ScopedFlag(BaseModel):
    """A row the scope reaches only while it is active."""

    __tablename__ = "scoped_flags"

    label: Mapped[str] = mapped_column(String(60))


NOTE_COLUMNS: tuple[str, ...] = ("id", "title", "owner", "is_active", "created_at", "updated_at")
FLAG_COLUMNS: tuple[str, ...] = ("id", "label", "is_active", "created_at", "updated_at")
SCOPE_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("scoped_notes", ScopedNote, NOTE_COLUMNS),
    ("scoped_flags", ScopedFlag, FLAG_COLUMNS),
)

ANA_NOTE: str = str(uuid.UUID(int=0x51))
ANA_OTHER: str = str(uuid.UUID(int=0x52))
BOB_NOTE: str = str(uuid.UUID(int=0x53))
BOB_OTHER: str = str(uuid.UUID(int=0x54))
FLAG_ON: str = str(uuid.UUID(int=0x61))
FLAG_OFF: str = str(uuid.UUID(int=0x62))


def _note(identity: str, title: str, owner: str, hours: int) -> dict[str, Any]:
    """A ``scoped_notes`` row."""
    return {
        "id": identity,
        "title": title,
        "owner": owner,
        "is_active": True,
        "created_at": _hours_before(hours),
    }


def _scope_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """The users of the admin recorder, the notes and the flags."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "scoped_notes": [
            _note(ANA_NOTE, "Ana plan", "ana@example.com", 4),
            _note(ANA_OTHER, "Ana draft", "ana@example.com", 3),
            _note(BOB_NOTE, "Bob plan", "bob@example.com", 2),
            _note(BOB_OTHER, "Bob secret", "bob@example.com", 1),
        ],
        "scoped_flags": [
            {"id": FLAG_ON, "label": "On", "is_active": True, "created_at": _hours_before(2)},
            {"id": FLAG_OFF, "label": "Off", "is_active": False, "created_at": _hours_before(1)},
        ],
    }


def _own_notes(principal: Any, _admin: AdminModel[Any]) -> Any:
    """The notes of the signed-in admin."""
    return ScopedNote.owner == principal.email


def _active_flags(_principal: Any, _admin: AdminModel[Any]) -> Any:
    """The active flags."""
    return ScopedFlag.is_active == True  # noqa: E712


def _build_scope_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the users (hidden by the policy), the notes and the flags."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            ScopedNote,
            list_display=["title", "owner", "is_active"],
            search_fields=["title"],
            row_scope=_own_notes,
        )
    )
    site.register(AdminModel(ScopedFlag, list_display=["label", "is_active"], row_scope=_active_flags))
    return site


def _hide_users(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``; allow everything else."""
    return admin.get_slug() != "admin_users"


NOTES: str = "/admin/m/scoped_notes"
FLAGS: str = "/admin/m/scoped_flags"


def _form(*pairs: tuple[str, str]) -> list[list[str]]:
    """A form with the session's CSRF token first."""
    return [["csrf_token", "{csrf}"], *[[name, value] for name, value in pairs]]


SCOPE_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("list", f"{NOTES}/"),
    _get("list_search_other", f"{NOTES}/?q=Bob"),
    _get("list_filter_owner", f"{NOTES}/?filter_owner=bob%40example.com"),
    _get("global_search", "/admin/search?q=plan"),
    _get("export_csv", f"{NOTES}/export.csv"),
    _get("detail_own", f"{NOTES}/{ANA_NOTE}"),
    _get("detail_other", f"{NOTES}/{BOB_NOTE}"),
    _get("edit_form_other", f"{NOTES}/{BOB_NOTE}/edit"),
    _post("edit_other", f"{NOTES}/{BOB_NOTE}/edit", _form(("title", "Hijack"), ("owner", "ana@example.com"))),
    _post("edit_own", f"{NOTES}/{ANA_NOTE}/edit", _form(("title", "Ana plan v2"), ("owner", "ana@example.com"), ("is_active", "true"))),
    _post("edit_own_out_of_scope", f"{NOTES}/{ANA_NOTE}/edit", _form(("title", "Gift"), ("owner", "bob@example.com"), ("is_active", "true"))),
    _get("detail_after_refused_edit", f"{NOTES}/{ANA_NOTE}"),
    _post("create_in_scope", f"{NOTES}/new", _form(("title", "Ana new"), ("owner", "ana@example.com")), save_location="created"),
    _post("create_out_of_scope", f"{NOTES}/new", _form(("title", "For Bob"), ("owner", "bob@example.com"))),
    _post("delete_other", f"{NOTES}/{BOB_NOTE}/delete", _form()),
    _post("bulk_deactivate_mixed", f"{NOTES}/bulk", _form(("action", "deactivate"), ("ids", ANA_NOTE), ("ids", BOB_NOTE))),
    _post("bulk_delete_mixed", f"{NOTES}/bulk", _form(("action", "delete"), ("ids", "{created}"), ("ids", BOB_OTHER))),
    _post("delete_own", f"{NOTES}/{ANA_OTHER}/delete", _form()),
    _get("list_after", f"{NOTES}/"),
    _get("flags_list", f"{FLAGS}/"),
    _post("flags_deactivate_leaves_scope", f"{FLAGS}/bulk", _form(("action", "deactivate"), ("ids", FLAG_ON))),
    _get("flags_detail_out_of_scope", f"{FLAGS}/{FLAG_OFF}"),
    _post("flags_activate_out_of_scope", f"{FLAGS}/bulk", _form(("action", "activate"), ("ids", FLAG_OFF))),
    _get("flags_list_after", f"{FLAGS}/"),
]

SCOPE_SCENARIO: dict[str, Any] = {
    "name": "scope",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": SCOPE_STEPS,
}


def record_admin_scope() -> dict[str, Any]:
    """Record the row scope scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**SCOPE_SCENARIO, "site": _site_arguments(SCOPE_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=SCOPE_TABLES,
            seed_rows=_scope_seed,
            build_site=_build_scope_site,
            policy=_hide_users,
        )
    )
    result["site"] = SCOPE_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
