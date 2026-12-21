"""Record the Python admin ``related_counts`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_related.json``.

``rc_owners`` counts two kinds of children: ``rc_tasks``, registered, so
the count links to the tasks list filtered by the owner, and ``rc_notes``,
not registered, so the count has no link and the heading is the child's
plural name. The steps list the owners, follow a count link (the tasks
list honours ``filter_owner_id`` outside ``list_filter`` and shows the
chip with the owner's label and a clear link that keeps the other query
parameters), filter by an id no owner has (the chip shows the raw id),
and export the filtered tasks.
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
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import (
    AdminModel,
    AdminPermissionEnum,
    AdminSite,
    RelatedCount,
)
from tempest_fastapi_sdk.db import BaseModel


class RcOwner(BaseModel):
    """A parent whose list counts its children."""

    __tablename__ = "rc_owners"

    name: Mapped[str] = mapped_column(String(80))


class RcTask(BaseModel):
    """A registered child."""

    __tablename__ = "rc_tasks"

    title: Mapped[str] = mapped_column(String(80))
    owner_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("rc_owners.id"))


class RcNote(BaseModel):
    """A child without an admin of its own."""

    __tablename__ = "rc_notes"

    body: Mapped[str] = mapped_column(String(80))
    owner_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("rc_owners.id"))


RC_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("rc_owners", RcOwner, ("id", "name")),
    ("rc_tasks", RcTask, ("id", "title", "owner_id")),
    ("rc_notes", RcNote, ("id", "body", "owner_id")),
)

ANA: str = "00000000-0000-0000-0000-000000000d01"
BIA: str = "00000000-0000-0000-0000-000000000d02"
CAIO: str = "00000000-0000-0000-0000-000000000d03"


def _stamp(minute: int) -> datetime.datetime:
    """Return a fixed creation time, ``minute`` past the hour."""
    return datetime.datetime(2025, 12, 31, 1, minute, tzinfo=datetime.UTC)


def _rc_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, three owners, their tasks and notes."""
    owners = [(ANA, "Ana"), (BIA, "Bia"), (CAIO, "Caio")]
    tasks = [("e01", "Write", ANA), ("e02", "Read", ANA), ("e03", "Ship", BIA)]
    notes = [("f01", "Hello", BIA), ("f02", "Bye", BIA), ("f03", "Hi", CAIO)]
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "rc_owners": [
            {"id": key, "name": name, "is_active": True, "created_at": _stamp(index)}
            for index, (key, name) in enumerate(owners)
        ],
        "rc_tasks": [
            {
                "id": f"00000000-0000-0000-0000-000000000{suffix}",
                "title": title,
                "owner_id": uuid.UUID(owner),
                "is_active": True,
                "created_at": _stamp(10 + index),
            }
            for index, (suffix, title, owner) in enumerate(tasks)
        ],
        "rc_notes": [
            {
                "id": f"00000000-0000-0000-0000-000000000{suffix}",
                "body": body,
                "owner_id": uuid.UUID(owner),
                "is_active": True,
                "created_at": _stamp(20 + index),
            }
            for index, (suffix, body, owner) in enumerate(notes)
        ],
    }


def _build_rc_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users, the owners with two counts, and the tasks."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            RcOwner,
            list_display=["name"],
            ordering="name",
            related_counts=[
                RelatedCount(RcTask.owner_id, label="Tasks"),
                RelatedCount(RcNote.owner_id),
            ],
        )
    )
    site.register(AdminModel(RcTask, list_display=["title"], ordering="title"))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


TASKS: str = "/admin/m/rc_tasks"

RC_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("owners", "/admin/m/rc_owners/"),
    _get("tasks_of_ana", f"{TASKS}/?filter_owner_id={ANA}"),
    _get("tasks_of_ana_searched", f"{TASKS}/?q=r&filter_owner_id={ANA}&page=1&sort=title"),
    _get("tasks_of_nobody", f"{TASKS}/?filter_owner_id=00000000-0000-0000-0000-000000000dff"),
    _get("tasks_export", f"{TASKS}/export.csv?filter_owner_id={ANA}"),
]

RC_SCENARIO: dict[str, Any] = {
    "name": "related",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": RC_STEPS,
}


def record_admin_related() -> dict[str, Any]:
    """Record the related-count scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**RC_SCENARIO, "site": _site_arguments(RC_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=RC_TABLES,
            seed_rows=_rc_seed,
            build_site=_build_rc_site,
            policy=_policy,
        )
    )
    result["site"] = RC_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
