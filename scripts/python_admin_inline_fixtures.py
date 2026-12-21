"""Record the Python admin read-only inlines for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_inline.json``.

The detail page of an ``inline_authors`` row lists four inlines:

- ``inline_tasks`` by ``owner_id``: a registered child with a ``row_scope``
  (a task titled ``Hidden`` is out of it) and 52 rows in scope, so the
  table stops at the first 50 and says how many there are; each row links
  to the child admin and the block has the "Add" link.
- ``inline_tasks`` by ``reviewer_id``, with ``list_display`` and ``label``.
- ``inline_notes``: a child with no registered admin; rows render without
  links, no "Add", and ``hashed_password`` stays hidden.
- ``inline_vaults``: a registered child the policy denies ``VIEW``, left out.

A second owner has no children: every visible inline shows its empty
message.
"""

from __future__ import annotations

import asyncio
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
    _hours_before,
    _login,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, Inline
from tempest_fastapi_sdk.db import BaseModel


class InlineAuthor(BaseModel):
    """The parent whose detail page lists the inlines."""

    __tablename__ = "inline_authors"

    name: Mapped[str] = mapped_column(String(80))


class InlineTask(BaseModel):
    """A registered child pointing at its owner twice."""

    __tablename__ = "inline_tasks"

    title: Mapped[str] = mapped_column(String(120))
    owner_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("inline_authors.id"))
    reviewer_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("inline_authors.id"), nullable=True, default=None
    )


class InlineNote(BaseModel):
    """A child with no registered admin and a hidden column."""

    __tablename__ = "inline_notes"

    body: Mapped[str] = mapped_column(String(200))
    hashed_password: Mapped[str] = mapped_column(String(120))
    owner_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("inline_authors.id"))


class InlineVault(BaseModel):
    """A registered child the policy denies ``VIEW`` on."""

    __tablename__ = "inline_vaults"

    secret: Mapped[str] = mapped_column(String(80))
    owner_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("inline_authors.id"))


STAMPS: tuple[str, ...] = ("is_active", "created_at", "updated_at")
INLINE_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("inline_authors", InlineAuthor, ("id", "name", *STAMPS)),
    ("inline_notes", InlineNote, ("id", "body", "hashed_password", "owner_id", *STAMPS)),
    ("inline_tasks", InlineTask, ("id", "title", "owner_id", "reviewer_id", *STAMPS)),
    ("inline_vaults", InlineVault, ("id", "secret", "owner_id", *STAMPS)),
)

OWNER_FULL: str = str(uuid.UUID(int=0x101))
OWNER_EMPTY: str = str(uuid.UUID(int=0x102))
TASK_COUNT: int = 52


def _task(index: int) -> dict[str, Any]:
    """One task of the full owner; the third is reviewed by the same owner."""
    return {
        "id": str(uuid.UUID(int=0x1000 + index)),
        "title": f"Task {index:02d} <b>",
        "owner_id": uuid.UUID(OWNER_FULL),
        "reviewer_id": uuid.UUID(OWNER_FULL) if index in {3, 7} else None,
        "is_active": index % 5 != 0,
        "created_at": _hours_before(200 - index),
    }


def _inline_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, two owners and the children of the first."""
    hidden = {
        "id": str(uuid.UUID(int=0x1FFF)),
        "title": "Hidden",
        "owner_id": uuid.UUID(OWNER_FULL),
        "reviewer_id": uuid.UUID(OWNER_FULL),
        "is_active": True,
        "created_at": _hours_before(300),
    }
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "inline_authors": [
            {"id": OWNER_FULL, "name": "Full", "is_active": True, "created_at": _hours_before(400)},
            {"id": OWNER_EMPTY, "name": "Empty", "is_active": True, "created_at": _hours_before(399)},
        ],
        "inline_tasks": [hidden, *(_task(index) for index in range(1, TASK_COUNT + 1))],
        "inline_notes": [
            {
                "id": str(uuid.UUID(int=0x2001)),
                "body": "First & <note>",
                "hashed_password": "never-shown",
                "owner_id": uuid.UUID(OWNER_FULL),
                "is_active": True,
                "created_at": _hours_before(10),
            },
        ],
        "inline_vaults": [
            {
                "id": str(uuid.UUID(int=0x3001)),
                "secret": "vault secret",
                "owner_id": uuid.UUID(OWNER_FULL),
                "is_active": True,
                "created_at": _hours_before(10),
            },
        ],
    }


def _visible_tasks(_principal: Any, _admin: AdminModel[Any]) -> Any:
    """Every task but the one titled ``Hidden``."""
    return InlineTask.title != "Hidden"


def _build_inline_site(scenario: dict[str, Any]) -> AdminSite:
    """Register owners (with the inlines), tasks and vaults; not notes."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            InlineAuthor,
            list_display=["name"],
            inlines=[
                Inline(InlineTask, "owner_id"),
                Inline(InlineTask, "reviewer_id", list_display=["title", "is_active"], label="Reviews"),
                Inline(InlineNote, InlineNote.owner_id),
                Inline(InlineVault, "owner_id"),
            ],
        )
    )
    site.register(
        AdminModel(InlineTask, list_display=["title", "owner_id", "is_active"], row_scope=_visible_tasks)
    )
    site.register(AdminModel(InlineVault, list_display=["secret"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users`` and ``inline_vaults``; allow everything else."""
    return admin.get_slug() not in {"admin_users", "inline_vaults"}


AUTHORS: str = "/admin/m/inline_authors"

INLINE_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("detail_full", f"{AUTHORS}/{OWNER_FULL}"),
    _get("detail_empty", f"{AUTHORS}/{OWNER_EMPTY}"),
    _get("add_link_target", f"/admin/m/inline_tasks/new?owner_id={OWNER_FULL}"),
]

INLINE_SCENARIO: dict[str, Any] = {
    "name": "inline",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": INLINE_STEPS,
}


def record_admin_inline() -> dict[str, Any]:
    """Record the read-only inline scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**INLINE_SCENARIO, "site": _site_arguments(INLINE_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=INLINE_TABLES,
            seed_rows=_inline_seed,
            build_site=_build_inline_site,
            policy=_policy,
        )
    )
    result["site"] = INLINE_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
