"""Record the Python admin foreign-key behavior for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_fk.json``.

The scenario reuses ``_run_scenario`` over six tables (parent tables sort
before ``fk_work_items`` so seeding respects SQLite's foreign-key check):

- ``fk_teams``: registered with ``row_scope`` (owner == principal.email),
  used as a required FK ``<select>`` and as a ``list_filter``.
- ``fk_customers``: registered with ``row_scope`` and ``search_fields``,
  used through ``autocomplete_fields``.
- ``fk_tags``: registered without ``row_scope``, used as an optional FK
  ``<select>`` (verifies nullable blank option, ``fk_label`` fallback and
  integrity conflict on missing FK when the target has no ``row_scope``).
- ``fk_vaults``: registered, denied ``VIEW`` by the policy (verifies FK
  stays a plain text input, FK filter options are empty, autocomplete
  ``display_label`` is omitted and the autocomplete route answers ``403``).
- ``fk_externals``: not registered in ``AdminSite`` (verifies unmanaged FK
  stays a plain text input and autocomplete returns empty matches).
- ``fk_work_items``: child model pointing to all five targets.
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
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk import BaseModel
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite


class FkTeam(BaseModel):
    """A scoped team referenced by a required ``<select>``."""

    __tablename__ = "fk_teams"

    name: Mapped[str] = mapped_column(String(80))
    owner: Mapped[str] = mapped_column(String(120))


class FkCustomer(BaseModel):
    """A scoped customer searched through ``autocomplete_fields``."""

    __tablename__ = "fk_customers"

    name: Mapped[str] = mapped_column(String(120))
    email: Mapped[str] = mapped_column(String(120))
    owner: Mapped[str] = mapped_column(String(120))


class FkTag(BaseModel):
    """An unscoped tag testing optional FK select and ``fk_label`` fallback."""

    __tablename__ = "fk_tags"

    code: Mapped[str | None] = mapped_column(String(40), nullable=True, default=None)
    label: Mapped[str | None] = mapped_column(String(80), nullable=True, default=None)


class FkVault(BaseModel):
    """A registered model the policy denies ``VIEW`` on."""

    __tablename__ = "fk_vaults"

    name: Mapped[str] = mapped_column(String(80))


class FkExternal(BaseModel):
    """A table not registered in the ``AdminSite``."""

    __tablename__ = "fk_externals"

    name: Mapped[str] = mapped_column(String(80))


class FkWorkItem(BaseModel):
    """Child row referencing every FK target shape."""

    __tablename__ = "fk_work_items"

    title: Mapped[str] = mapped_column(String(120))
    team_id: Mapped[uuid.UUID] = mapped_column(ForeignKey("fk_teams.id"))
    customer_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("fk_customers.id"), nullable=True, default=None
    )
    tag_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("fk_tags.id"), nullable=True, default=None
    )
    vault_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("fk_vaults.id"), nullable=True, default=None
    )
    denied_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("fk_vaults.id"), nullable=True, default=None
    )
    external_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("fk_externals.id"), nullable=True, default=None
    )
    unmanaged_ac_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("fk_externals.id"), nullable=True, default=None
    )


TEAM_COLUMNS: tuple[str, ...] = ("id", "name", "owner", "is_active", "created_at", "updated_at")
CUSTOMER_COLUMNS: tuple[str, ...] = ("id", "name", "email", "owner", "is_active", "created_at", "updated_at")
TAG_COLUMNS: tuple[str, ...] = ("id", "code", "label", "is_active", "created_at", "updated_at")
VAULT_COLUMNS: tuple[str, ...] = ("id", "name", "is_active", "created_at", "updated_at")
EXTERNAL_COLUMNS: tuple[str, ...] = ("id", "name", "is_active", "created_at", "updated_at")
ITEM_COLUMNS: tuple[str, ...] = (
    "id",
    "title",
    "team_id",
    "customer_id",
    "tag_id",
    "vault_id",
    "denied_id",
    "external_id",
    "unmanaged_ac_id",
    "is_active",
    "created_at",
    "updated_at",
)

FK_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("fk_customers", FkCustomer, CUSTOMER_COLUMNS),
    ("fk_externals", FkExternal, EXTERNAL_COLUMNS),
    ("fk_tags", FkTag, TAG_COLUMNS),
    ("fk_teams", FkTeam, TEAM_COLUMNS),
    ("fk_vaults", FkVault, VAULT_COLUMNS),
    ("fk_work_items", FkWorkItem, ITEM_COLUMNS),
)

TEAM_ANA_A: str = str(uuid.UUID(int=0x101))
TEAM_ANA_B: str = str(uuid.UUID(int=0x102))
TEAM_BOB: str = str(uuid.UUID(int=0x103))

CUST_ANA_1: str = str(uuid.UUID(int=0x201))
CUST_ANA_2: str = str(uuid.UUID(int=0x202))
CUST_BOB: str = str(uuid.UUID(int=0x203))

TAG_CODED: str = str(uuid.UUID(int=0x301))
TAG_LABEL_ONLY: str = str(uuid.UUID(int=0x302))
TAG_ID_ONLY: str = str(uuid.UUID(int=0x303))

VAULT_1: str = str(uuid.UUID(int=0x401))
EXT_1: str = str(uuid.UUID(int=0x501))

ITEM_OWN: str = str(uuid.UUID(int=0x601))
ITEM_BOB_REF: str = str(uuid.UUID(int=0x602))
MISSING_UUID: str = str(uuid.UUID(int=0x999))


def _fk_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users, every FK target and two work items."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "fk_customers": [
            {
                "id": CUST_ANA_1,
                "name": "Alice Smith",
                "email": "alice@ana.test",
                "owner": "ana@example.com",
                "is_active": True,
                "created_at": _hours_before(6),
            },
            {
                "id": CUST_ANA_2,
                "name": 'O\'Brien & <Sons> "Café"',
                "email": "obrien@ana.test",
                "owner": "ana@example.com",
                "is_active": True,
                "created_at": _hours_before(5),
            },
            {
                "id": CUST_BOB,
                "name": "Bob Client",
                "email": "bob@bob.test",
                "owner": "bob@example.com",
                "is_active": True,
                "created_at": _hours_before(4),
            },
        ],
        "fk_externals": [
            {
                "id": EXT_1,
                "name": "Unmanaged",
                "is_active": True,
                "created_at": _hours_before(6),
            },
        ],
        "fk_tags": [
            {
                "id": TAG_CODED,
                "code": "URGENT",
                "label": "Urgent label",
                "is_active": True,
                "created_at": _hours_before(6),
            },
            {
                "id": TAG_LABEL_ONLY,
                "code": None,
                "label": "Fallback Label",
                "is_active": True,
                "created_at": _hours_before(5),
            },
            {
                "id": TAG_ID_ONLY,
                "code": None,
                "label": None,
                "is_active": True,
                "created_at": _hours_before(4),
            },
        ],
        "fk_teams": [
            {
                "id": TEAM_ANA_A,
                "name": "Alpha",
                "owner": "ana@example.com",
                "is_active": True,
                "created_at": _hours_before(6),
            },
            {
                "id": TEAM_ANA_B,
                "name": "Beta & <Co>",
                "owner": "ana@example.com",
                "is_active": True,
                "created_at": _hours_before(5),
            },
            {
                "id": TEAM_BOB,
                "name": "Bob Vault",
                "owner": "bob@example.com",
                "is_active": True,
                "created_at": _hours_before(4),
            },
        ],
        "fk_vaults": [
            {
                "id": VAULT_1,
                "name": "Secret Vault",
                "is_active": True,
                "created_at": _hours_before(6),
            },
        ],
        "fk_work_items": [
            {
                "id": ITEM_OWN,
                "title": "Own item",
                "team_id": uuid.UUID(TEAM_ANA_A),
                "customer_id": uuid.UUID(CUST_ANA_2),
                "tag_id": uuid.UUID(TAG_CODED),
                "vault_id": uuid.UUID(VAULT_1),
                "denied_id": uuid.UUID(VAULT_1),
                "external_id": uuid.UUID(EXT_1),
                "unmanaged_ac_id": uuid.UUID(EXT_1),
                "is_active": True,
                "created_at": _hours_before(3),
            },
            {
                "id": ITEM_BOB_REF,
                "title": "Foreign ref",
                "team_id": uuid.UUID(TEAM_BOB),
                "customer_id": uuid.UUID(CUST_BOB),
                "tag_id": None,
                "vault_id": None,
                "denied_id": None,
                "external_id": None,
                "unmanaged_ac_id": None,
                "is_active": True,
                "created_at": _hours_before(2),
            },
        ],
    }


def _own_teams(principal: Any, _admin: AdminModel[Any]) -> Any:
    """Teams owned by the signed-in admin."""
    return FkTeam.owner == principal.email


def _own_customers(principal: Any, _admin: AdminModel[Any]) -> Any:
    """Customers owned by the signed-in admin."""
    return FkCustomer.owner == principal.email


def _build_fk_site(scenario: dict[str, Any]) -> AdminSite:
    """Register every table except ``fk_externals``."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            FkTeam,
            list_display=["name", "owner"],
            search_fields=["name"],
            row_scope=_own_teams,
        )
    )
    site.register(
        AdminModel(
            FkCustomer,
            list_display=["name", "email"],
            search_fields=["name", "email"],
            row_scope=_own_customers,
        )
    )
    site.register(
        AdminModel(
            FkTag,
            list_display=["code", "label"],
            search_fields=["code"],
        )
    )
    site.register(AdminModel(FkVault, list_display=["name"], search_fields=["name"]))
    site.register(
        AdminModel(
            FkWorkItem,
            list_display=["title", "team_id", "customer_id", "tag_id"],
            list_filter=["team_id", "tag_id", "vault_id"],
            autocomplete_fields=["customer_id", "denied_id", "unmanaged_ac_id"],
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users`` and ``fk_vaults``; allow everything else."""
    return admin.get_slug() not in {"admin_users", "fk_vaults"}


ITEMS: str = "/admin/m/fk_work_items"


def _form(*pairs: tuple[str, str]) -> list[list[str]]:
    """A form with the session's CSRF token first."""
    return [["csrf_token", "{csrf}"], *[[name, value] for name, value in pairs]]


FK_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("list", f"{ITEMS}/"),
    _get("list_filter_team", f"{ITEMS}/?filter_team_id={TEAM_ANA_A}"),
    _get("list_filter_tag", f"{ITEMS}/?filter_tag_id={TAG_CODED}"),
    _get("create_form", f"{ITEMS}/new"),
    _get("create_form_prefill", f"{ITEMS}/new?team_id={TEAM_ANA_B}&customer_id={CUST_ANA_1}"),
    _get("create_form_prefill_out_of_scope", f"{ITEMS}/new?team_id={TEAM_BOB}&customer_id={CUST_BOB}"),
    _post("create_out_of_scope_fk", f"{ITEMS}/new", _form(("title", "Bad team"), ("team_id", TEAM_BOB))),
    _post("create_missing_scoped_fk", f"{ITEMS}/new", _form(("title", "Ghost team"), ("team_id", MISSING_UUID))),
    _post(
        "create_out_of_scope_autocomplete",
        f"{ITEMS}/new",
        _form(("title", "Bad cust"), ("team_id", TEAM_ANA_A), ("customer_id", CUST_BOB)),
    ),
    _post(
        "create_missing_unscoped_fk",
        f"{ITEMS}/new",
        _form(("title", "Bad tag"), ("team_id", TEAM_ANA_A), ("tag_id", MISSING_UUID)),
    ),
    _post(
        "create_ok",
        f"{ITEMS}/new",
        _form(
            ("title", "Created item"),
            ("team_id", TEAM_ANA_A),
            ("customer_id", CUST_ANA_1),
            ("tag_id", TAG_LABEL_ONLY),
            ("vault_id", VAULT_1),
            ("external_id", EXT_1),
        ),
        save_location="created",
    ),
    _get("detail_created", f"{ITEMS}/{{created}}"),
    _get("edit_form_own", f"{ITEMS}/{ITEM_OWN}/edit"),
    _get("edit_form_foreign_ref", f"{ITEMS}/{ITEM_BOB_REF}/edit"),
    _post(
        "edit_keep_out_of_scope_fk",
        f"{ITEMS}/{ITEM_BOB_REF}/edit",
        _form(
            ("title", "Foreign ref renamed"),
            ("team_id", TEAM_BOB),
            ("customer_id", CUST_BOB),
            ("is_active", "true"),
        ),
    ),
    _post(
        "edit_change_to_out_of_scope_fk",
        f"{ITEMS}/{ITEM_OWN}/edit",
        _form(
            ("title", "Hijack team"),
            ("team_id", TEAM_BOB),
            ("customer_id", CUST_ANA_2),
            ("is_active", "true"),
        ),
    ),
    _post(
        "edit_clear_optional_fk",
        f"{ITEMS}/{ITEM_OWN}/edit",
        _form(
            ("title", "Own item updated"),
            ("team_id", TEAM_ANA_B),
            ("customer_id", ""),
            ("tag_id", ""),
            ("vault_id", ""),
            ("denied_id", ""),
            ("external_id", ""),
            ("unmanaged_ac_id", ""),
            ("is_active", "true"),
        ),
    ),
    _get("autocomplete_all", f"{ITEMS}/autocomplete/customer_id"),
    _get("autocomplete_match_name", f"{ITEMS}/autocomplete/customer_id?q=Alice"),
    _get("autocomplete_match_email", f"{ITEMS}/autocomplete/customer_id?q=obrien%40ana"),
    _get("autocomplete_no_tokenize", f"{ITEMS}/autocomplete/customer_id?q=Alice%20ana"),
    _get("autocomplete_out_of_scope", f"{ITEMS}/autocomplete/customer_id?q=Bob"),
    _get("autocomplete_escape_percent", f"{ITEMS}/autocomplete/customer_id?q=%25"),
    _get("autocomplete_not_configured", f"{ITEMS}/autocomplete/team_id"),
    _get("autocomplete_unknown_admin", "/admin/m/missing/autocomplete/customer_id"),
    _get("autocomplete_denied_target", f"{ITEMS}/autocomplete/denied_id"),
    _get("autocomplete_unregistered_target", f"{ITEMS}/autocomplete/unmanaged_ac_id"),
]

FK_SCENARIO: dict[str, Any] = {
    "name": "fk",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": FK_STEPS,
}


def record_admin_fk() -> dict[str, Any]:
    """Record the foreign-key scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**FK_SCENARIO, "site": _site_arguments(FK_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=FK_TABLES,
            seed_rows=_fk_seed,
            build_site=_build_fk_site,
            policy=_policy,
        )
    )
    result["site"] = FK_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
