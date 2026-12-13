"""Record the Python admin many-to-many fields for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_m2m.json``.

``m2m_posts`` has three ``m2m_fields``:

- ``tags`` → ``m2m_tags``: registered with a ``row_scope`` (owner ==
  principal.email). Bob's tag is linked to the first post: the form never
  shows it and every save keeps it.
- ``labels`` → ``m2m_labels``: not registered; options and detail items
  come without links.
- ``vaults`` → ``m2m_vaults``: registered, the policy denies ``VIEW``; the
  field is never rendered nor written, so its links stay.

The junction tables have no ``id``; their rows are recorded in
primary-key order, ``(post_id, <target>_id)``.
"""

from __future__ import annotations

import asyncio
import types
import uuid
from typing import Any

import bcrypt
from sqlalchemy import Column, ForeignKey, String, Table, Uuid
from sqlalchemy.orm import Mapped, mapped_column, relationship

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
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseModel


def _junction(name: str, target: str) -> Table:
    """A ``secondary`` table of ``(post_id, <target>_id)``."""
    return Table(
        name,
        BaseModel.metadata,
        Column("post_id", Uuid, ForeignKey("m2m_posts.id"), primary_key=True),
        Column(f"{target}_id", Uuid, ForeignKey(f"m2m_{target}s.id"), primary_key=True),
    )


POST_TAGS: Table = _junction("m2m_post_tags", "tag")
POST_LABELS: Table = _junction("m2m_post_labels", "label")
POST_VAULTS: Table = _junction("m2m_post_vaults", "vault")


class M2mTag(BaseModel):
    """A scoped tag."""

    __tablename__ = "m2m_tags"

    name: Mapped[str] = mapped_column(String(80))
    owner: Mapped[str] = mapped_column(String(120))


class M2mLabel(BaseModel):
    """An unregistered target."""

    __tablename__ = "m2m_labels"

    code: Mapped[str] = mapped_column(String(40))


class M2mVault(BaseModel):
    """A target the policy hides."""

    __tablename__ = "m2m_vaults"

    name: Mapped[str] = mapped_column(String(80))


class M2mPost(BaseModel):
    """The model whose form edits the links."""

    __tablename__ = "m2m_posts"

    title: Mapped[str] = mapped_column(String(120))
    tags: Mapped[list[M2mTag]] = relationship(secondary=POST_TAGS)
    labels: Mapped[list[M2mLabel]] = relationship(secondary=POST_LABELS)
    vaults: Mapped[list[M2mVault]] = relationship(secondary=POST_VAULTS)


STAMPS: tuple[str, ...] = ("is_active", "created_at", "updated_at")
M2M_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("m2m_labels", M2mLabel, ("id", "code", *STAMPS)),
    ("m2m_tags", M2mTag, ("id", "name", "owner", *STAMPS)),
    ("m2m_vaults", M2mVault, ("id", "name", *STAMPS)),
    ("m2m_posts", M2mPost, ("id", "title", *STAMPS)),
    ("m2m_post_labels", types.SimpleNamespace(__table__=POST_LABELS), ("post_id", "label_id")),
    ("m2m_post_tags", types.SimpleNamespace(__table__=POST_TAGS), ("post_id", "tag_id")),
    ("m2m_post_vaults", types.SimpleNamespace(__table__=POST_VAULTS), ("post_id", "vault_id")),
)

POST_1: str = str(uuid.UUID(int=0x101))
POST_2: str = str(uuid.UUID(int=0x102))
TAG_A: str = str(uuid.UUID(int=0x201))
TAG_B: str = str(uuid.UUID(int=0x202))
TAG_BOB: str = str(uuid.UUID(int=0x203))
TAG_C: str = str(uuid.UUID(int=0x204))
LABEL_1: str = str(uuid.UUID(int=0x301))
LABEL_2: str = str(uuid.UUID(int=0x302))
VAULT_1: str = str(uuid.UUID(int=0x401))
MISSING: str = str(uuid.UUID(int=0x999))


def _row(row_id: str, age: int, **values: Any) -> dict[str, Any]:
    """One seeded row."""
    return {"id": row_id, **values, "is_active": True, "created_at": _hours_before(age)}


def _link(post: str, target: str, value: str) -> dict[str, Any]:
    """One junction row."""
    return {"post_id": uuid.UUID(post), f"{target}_id": uuid.UUID(value)}


def _m2m_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, targets, two posts and the first post's links."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "m2m_labels": [
            _row(LABEL_1, 40, code="L-1"),
            _row(LABEL_2, 39, code="L-2 <b>"),
        ],
        "m2m_tags": [
            _row(TAG_A, 30, name="Alpha", owner="ana@example.com"),
            _row(TAG_B, 29, name="Beta & Co", owner="ana@example.com"),
            _row(TAG_BOB, 28, name="Bob only", owner="bob@example.com"),
            _row(TAG_C, 30, name="Gamma", owner="ana@example.com"),
        ],
        "m2m_vaults": [_row(VAULT_1, 20, name="Vault")],
        "m2m_posts": [
            _row(POST_1, 10, title="First"),
            _row(POST_2, 9, title="Second"),
        ],
        "m2m_post_labels": [_link(POST_1, "label", LABEL_1)],
        "m2m_post_tags": [
            _link(POST_1, "tag", TAG_A),
            _link(POST_1, "tag", TAG_BOB),
        ],
        "m2m_post_vaults": [_link(POST_1, "vault", VAULT_1)],
    }


def _own_tags(principal: Any, _admin: AdminModel[Any]) -> Any:
    """Tags owned by the signed-in admin."""
    return M2mTag.owner == principal.email


def _build_m2m_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users, posts, tags and vaults; not labels."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(M2mPost, list_display=["title"], m2m_fields=["tags", "labels", "vaults"])
    )
    site.register(AdminModel(M2mTag, list_display=["name"], row_scope=_own_tags))
    site.register(AdminModel(M2mVault, list_display=["name"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users`` and ``m2m_vaults``."""
    return admin.get_slug() not in {"admin_users", "m2m_vaults"}


POSTS: str = "/admin/m/m2m_posts"


def _form(*pairs: tuple[str, str]) -> list[list[str]]:
    """A form with the session's CSRF token first."""
    return [["csrf_token", "{csrf}"], *[[name, value] for name, value in pairs]]


M2M_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("detail_first", f"{POSTS}/{POST_1}"),
    _get("detail_second", f"{POSTS}/{POST_2}"),
    _get("create_form", f"{POSTS}/new"),
    _post(
        "create_out_of_scope_tag",
        f"{POSTS}/new",
        _form(("title", "Bad"), ("tags", TAG_BOB), ("labels", LABEL_1)),
    ),
    _post(
        "create_garbage_tag",
        f"{POSTS}/new",
        _form(("title", "Bad"), ("tags", "nope"), ("labels", MISSING)),
    ),
    _post(
        "create_ok",
        f"{POSTS}/new",
        _form(
            ("title", "Created"),
            ("tags", TAG_B),
            ("tags", TAG_B),
            ("tags", TAG_A),
            ("labels", LABEL_2),
            ("vaults", VAULT_1),
        ),
        save_location="created",
    ),
    _get("detail_created", f"{POSTS}/{{created}}"),
    _get("edit_form_first", f"{POSTS}/{POST_1}/edit"),
    _post(
        "edit_first",
        f"{POSTS}/{POST_1}/edit",
        _form(("title", "First"), ("tags", TAG_B), ("tags", TAG_C), ("is_active", "true")),
    ),
    _get("detail_first_after", f"{POSTS}/{POST_1}"),
    _post(
        "edit_keep_hidden_id",
        f"{POSTS}/{POST_1}/edit",
        _form(("title", "First"), ("tags", TAG_BOB), ("labels", LABEL_1), ("is_active", "true")),
    ),
    _post(
        "edit_errors",
        f"{POSTS}/{POST_1}/edit",
        _form(("title", ""), ("tags", TAG_A), ("tags", MISSING), ("is_active", "true")),
    ),
    _post(
        "edit_title_error_keeps_selection",
        f"{POSTS}/{POST_2}/edit",
        _form(("title", ""), ("tags", TAG_C), ("labels", LABEL_1), ("is_active", "true")),
    ),
    _get("detail_first_final", f"{POSTS}/{POST_1}"),
]

M2M_SCENARIO: dict[str, Any] = {
    "name": "m2m",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": M2M_STEPS,
}


def record_admin_m2m() -> dict[str, Any]:
    """Record the many-to-many scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**M2M_SCENARIO, "site": _site_arguments(M2M_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=M2M_TABLES,
            seed_rows=_m2m_seed,
            build_site=_build_m2m_site,
            policy=_policy,
        )
    )
    result["site"] = M2M_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
