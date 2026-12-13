"""Record the Python admin editable inline formset for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_formset.json``.

The detail page of an ``fs_authors`` row lists three inlines:

- ``fs_tasks``: editable with ``can_delete``; the child admin has a
  ``row_scope`` (a task titled ``Hidden`` is out of it), an
  ``autocomplete_fields`` column (dropped from the formset) and an int and
  a bool column (parse errors and checkboxes).
- ``fs_labels``: editable, but its admin has ``can_delete=False`` and the
  policy denies ``CREATE``: no blank row, no delete box, a filled new row
  is refused with ``403`` and a checked delete box is ignored.
- ``fs_notes``: read-only; posting to it answers ``404``.

The steps save a formset (update, add, delete, a blank add row skipped, a
row of another parent and an out-of-scope row ignored, a forged parent key
dropped), then post one with field errors, which re-renders the detail
with ``400`` while the valid row of the same post is written.
"""

from __future__ import annotations

import asyncio
import uuid
from typing import Any

import bcrypt
from sqlalchemy import ForeignKey, Integer, String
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
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, Inline
from tempest_fastapi_sdk.db import BaseModel


class FsAuthor(BaseModel):
    """The parent whose detail page holds the formsets."""

    __tablename__ = "fs_authors"

    name: Mapped[str] = mapped_column(String(80))


class FsLabel(BaseModel):
    """An editable child the policy cannot create nor its admin delete."""

    __tablename__ = "fs_labels"

    text: Mapped[str] = mapped_column(String(80))
    author_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("fs_authors.id"))


class FsNote(BaseModel):
    """A read-only child."""

    __tablename__ = "fs_notes"

    body: Mapped[str] = mapped_column(String(120))
    author_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("fs_authors.id"))


class FsTask(BaseModel):
    """The editable, deletable child."""

    __tablename__ = "fs_tasks"

    title: Mapped[str] = mapped_column(String(120))
    points: Mapped[int] = mapped_column(Integer, default=0)
    author_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("fs_authors.id"))
    reviewer_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("fs_authors.id"), nullable=True, default=None
    )


STAMPS: tuple[str, ...] = ("is_active", "created_at", "updated_at")
FS_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("fs_authors", FsAuthor, ("id", "name", *STAMPS)),
    ("fs_labels", FsLabel, ("id", "text", "author_id", *STAMPS)),
    ("fs_notes", FsNote, ("id", "body", "author_id", *STAMPS)),
    ("fs_tasks", FsTask, ("id", "title", "points", "author_id", "reviewer_id", *STAMPS)),
)

AUTHOR_A: str = str(uuid.UUID(int=0x101))
AUTHOR_B: str = str(uuid.UUID(int=0x102))
TASK_1: str = str(uuid.UUID(int=0x201))
TASK_2: str = str(uuid.UUID(int=0x202))
TASK_3: str = str(uuid.UUID(int=0x203))
TASK_HIDDEN: str = str(uuid.UUID(int=0x204))
TASK_OF_B: str = str(uuid.UUID(int=0x205))
LABEL_1: str = str(uuid.UUID(int=0x301))
NOTE_1: str = str(uuid.UUID(int=0x401))
MISSING: str = str(uuid.UUID(int=0x999))


def _task(task_id: str, title: str, author: str, points: int, age: int) -> dict[str, Any]:
    """One task row."""
    return {
        "id": task_id,
        "title": title,
        "points": points,
        "author_id": uuid.UUID(author),
        "reviewer_id": None,
        "is_active": True,
        "created_at": _hours_before(age),
    }


def _fs_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, two authors and their children."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "fs_authors": [
            {"id": AUTHOR_A, "name": "Ann", "is_active": True, "created_at": _hours_before(50)},
            {"id": AUTHOR_B, "name": "Ben", "is_active": True, "created_at": _hours_before(49)},
        ],
        "fs_labels": [
            {
                "id": LABEL_1,
                "text": "Label <one>",
                "author_id": uuid.UUID(AUTHOR_A),
                "is_active": True,
                "created_at": _hours_before(40),
            },
        ],
        "fs_notes": [
            {
                "id": NOTE_1,
                "body": "A note",
                "author_id": uuid.UUID(AUTHOR_A),
                "is_active": True,
                "created_at": _hours_before(40),
            },
        ],
        "fs_tasks": [
            _task(TASK_1, "First & <one>", AUTHOR_A, 1, 30),
            _task(TASK_2, "Second", AUTHOR_A, 2, 29),
            _task(TASK_3, "Third", AUTHOR_A, 3, 28),
            _task(TASK_HIDDEN, "Hidden", AUTHOR_A, 4, 27),
            _task(TASK_OF_B, "Of Ben", AUTHOR_B, 5, 26),
        ],
    }


def _visible_tasks(_principal: Any, _admin: AdminModel[Any]) -> Any:
    """Every task but the one titled ``Hidden``."""
    return FsTask.title != "Hidden"


def _build_fs_site(scenario: dict[str, Any]) -> AdminSite:
    """Register authors (with the inlines), tasks, labels and notes."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            FsAuthor,
            list_display=["name"],
            inlines=[
                Inline(FsTask, "author_id", editable=True, can_delete=True),
                Inline(FsLabel, "author_id", editable=True, can_delete=True, label="Labels"),
                Inline(FsNote, "author_id"),
            ],
        )
    )
    site.register(
        AdminModel(
            FsTask,
            list_display=["title", "points"],
            search_fields=["title"],
            autocomplete_fields=["reviewer_id"],
            row_scope=_visible_tasks,
        )
    )
    site.register(AdminModel(FsLabel, list_display=["text"], can_delete=False))
    site.register(AdminModel(FsNote, list_display=["body"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``; no ``CREATE`` on labels."""
    slug = admin.get_slug()
    if slug == "admin_users":
        return False
    return not (slug == "fs_labels" and action == AdminPermissionEnum.CREATE)


AUTHORS: str = "/admin/m/fs_authors"
FORMSET: str = f"{AUTHORS}/{AUTHOR_A}/inlines"


def _form(*pairs: tuple[str, str], csrf: str = "{csrf}") -> list[list[str]]:
    """A form with the CSRF token first."""
    return [["csrf_token", csrf], *[[name, value] for name, value in pairs]]


def _row(key: str, **values: str) -> list[tuple[str, str]]:
    """The ``row.<key>.<field>`` inputs of one formset row."""
    return [(f"row.{key}.{name}", value) for name, value in values.items()]


FS_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("detail", f"{AUTHORS}/{AUTHOR_A}"),
    _post(
        "save",
        f"{FORMSET}/fs_tasks",
        _form(
            *_row(TASK_1, title="  Renamed ", points="7", is_active="true"),
            *_row(TASK_2, title="Second", points="2", __delete="on"),
            *_row(TASK_3, title="Third kept", points="3", author_id=AUTHOR_B),
            *_row(TASK_HIDDEN, title="Hijack hidden", points="9"),
            *_row(TASK_OF_B, title="Hijack Ben", points="9", is_active="true"),
            *_row("new0", title="Fresh", points="11", is_active="true"),
            *_row("new1", title=" ", points=""),
        ),
    ),
    _get("detail_after_save", f"{AUTHORS}/{AUTHOR_A}"),
    _post(
        "save_errors",
        f"{FORMSET}/fs_tasks",
        _form(
            *_row(TASK_1, title="", points="abc"),
            *_row(TASK_3, title="Third again", points="4", is_active="true"),
            *_row("new0", title="Broken", points="x"),
            *_row("new1", title="Fine new", points="5"),
        ),
    ),
    _post(
        "labels_add_forbidden",
        f"{FORMSET}/fs_labels",
        _form(*_row(LABEL_1, text="Label one"), *_row("new0", text="New label")),
    ),
    _post(
        "labels_delete_ignored",
        f"{FORMSET}/fs_labels",
        _form(*_row(LABEL_1, text="Label edited", __delete="true", is_active="true")),
    ),
    _post("read_only_inline", f"{FORMSET}/fs_notes", _form(*_row(NOTE_1, body="x"))),
    _post("unknown_inline", f"{FORMSET}/nope", _form()),
    _post("missing_parent", f"{AUTHORS}/{MISSING}/inlines/fs_tasks", _form()),
    _post("bad_csrf", f"{FORMSET}/fs_tasks", _form(csrf="wrong")),
    _get("detail_final", f"{AUTHORS}/{AUTHOR_A}"),
]

FS_SCENARIO: dict[str, Any] = {
    "name": "formset",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": FS_STEPS,
}


def record_admin_formset() -> dict[str, Any]:
    """Record the editable inline formset scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**FS_SCENARIO, "site": _site_arguments(FS_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=FS_TABLES,
            seed_rows=_fs_seed,
            build_site=_build_fs_site,
            policy=_policy,
        )
    )
    result["site"] = FS_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
