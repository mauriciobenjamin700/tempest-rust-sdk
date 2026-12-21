"""Record the Python admin ``created_by`` / ``updated_by`` stamps.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_actors.json``.

``ac_notes`` and its inline ``ac_lines`` mix in ``AuditMixin``. The users
admin is registered under a ``row_scope`` that hides Mia. The detail pages
name the authors: Ana by name, Bob (not an admin) and Ina (inactive) by id
since the backend no longer loads them, Mia by id since the scope hides
her. The admin's writes (create, edit, bulk edit, inline formset) stamp
the signed-in operator.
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
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, Inline
from tempest_fastapi_sdk.db import AuditMixin, BaseModel


class AcNote(AuditMixin, BaseModel):
    """A row whose writers are stamped."""

    __tablename__ = "ac_notes"

    title: Mapped[str] = mapped_column(String(80))
    status: Mapped[str] = mapped_column(String(20), default="open")


class AcLine(AuditMixin, BaseModel):
    """A child row edited through the note's formset."""

    __tablename__ = "ac_lines"

    text: Mapped[str] = mapped_column(String(80))
    note_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("ac_notes.id"))


STAMPS: tuple[str, ...] = ("created_by", "updated_by")

AC_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("ac_notes", AcNote, ("id", "title", "status", *STAMPS)),
    ("ac_lines", AcLine, ("id", "text", "note_id", *STAMPS)),
)

ANA: uuid.UUID = uuid.UUID(int=0xA1)
BOB: uuid.UUID = uuid.UUID(int=0xA2)
INA: uuid.UUID = uuid.UUID(int=0xA3)
MIA: uuid.UUID = uuid.UUID(int=0xA4)
NOTE_1: str = "00000000-0000-0000-0000-000000000e01"
NOTE_2: str = "00000000-0000-0000-0000-000000000e02"
NOTE_3: str = "00000000-0000-0000-0000-000000000e03"
LINE_1: str = "00000000-0000-0000-0000-000000000f01"
CREATED: str = "00000000-0000-0000-0000-000000000001"


def _row(identity: str, hour: int, **values: Any) -> dict[str, Any]:
    """One seeded row with the base columns."""
    return {
        "id": identity,
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, hour, tzinfo=datetime.UTC),
        **values,
    }


def _ac_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users, three notes and one line."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "ac_notes": [
            _row(NOTE_1, 1, title="Ana's", status="open", created_by=ANA, updated_by=BOB),
            _row(NOTE_2, 2, title="Mia's", status="open", created_by=MIA, updated_by=INA),
            _row(NOTE_3, 3, title="Nobody's", status="open", created_by=None, updated_by=None),
        ],
        "ac_lines": [
            _row(LINE_1, 4, text="First", note_id=uuid.UUID(NOTE_1), created_by=None, updated_by=None),
        ],
    }


def _users_but_mia(_principal: Any, _admin: AdminModel[Any]) -> Any:
    """Every user but Mia."""
    return ContractUser.email != "mia@example.com"


def _build_ac_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the scoped users, the notes (with the lines inline) and the lines."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"], row_scope=_users_but_mia))
    site.register(
        AdminModel(
            AcNote,
            list_display=["title", "status"],
            bulk_edit_fields=["status"],
            inlines=[Inline(AcLine, "note_id", editable=True)],
        )
    )
    site.register(AdminModel(AcLine, list_display=["text"]))
    return site


def _policy(_principal: Any, _admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything."""
    return True


NOTES: str = "/admin/m/ac_notes"


def _bulk(*pairs: tuple[str, str]) -> list[list[str]]:
    """A bulk-edit post on the first two notes."""
    return [
        ["csrf_token", "{csrf}"],
        ["action", "bulk_edit"],
        ["ids", NOTE_1],
        ["ids", NOTE_2],
        *([name, value] for name, value in pairs),
    ]


AC_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{NOTES}/", save={"csrf": "csrf_token"}),
    _get("detail_named", f"{NOTES}/{NOTE_1}"),
    _get("detail_hidden", f"{NOTES}/{NOTE_2}"),
    _get("detail_nobody", f"{NOTES}/{NOTE_3}"),
    _post(
        "create",
        f"{NOTES}/new",
        [["csrf_token", "{csrf}"], ["title", "Fresh"], ["status", "open"]],
    ),
    _get("detail_created", f"{NOTES}/{CREATED}"),
    _post(
        "edit",
        f"{NOTES}/{NOTE_3}/edit",
        [["csrf_token", "{csrf}"], ["title", "Nobody's, edited"], ["status", "open"]],
    ),
    _get("detail_edited", f"{NOTES}/{NOTE_3}"),
    _post("bulk_value_step", f"{NOTES}/bulk", _bulk(), save={"nonce": "submission_nonce"}),
    _post(
        "bulk_apply",
        f"{NOTES}/bulk",
        _bulk(
            ("bulk_field", "status"),
            ("bulk_input", "1"),
            ("status", "done"),
            ("submission_nonce", "{nonce}"),
        ),
    ),
    _post(
        "formset",
        f"{NOTES}/{NOTE_1}/inlines/ac_lines",
        [
            ["csrf_token", "{csrf}"],
            [f"row.{LINE_1}.text", "First, edited"],
            ["row.new0.text", "Second"],
        ],
    ),
    _get("detail_after", f"{NOTES}/{NOTE_1}"),
]

AC_SCENARIO: dict[str, Any] = {
    "name": "actors",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": AC_STEPS,
}


def record_admin_actors() -> dict[str, Any]:
    """Record the actor-stamp scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**AC_SCENARIO, "site": _site_arguments(AC_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=AC_TABLES,
            seed_rows=_ac_seed,
            build_site=_build_ac_site,
            policy=_policy,
        )
    )
    result["site"] = AC_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
