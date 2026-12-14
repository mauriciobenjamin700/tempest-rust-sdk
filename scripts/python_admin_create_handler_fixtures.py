"""Record the Python admin ``create_handler`` flow.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_create_handler.json``.

``ck_keys`` (row scope: ``owner`` is the signed-in email) is created by a
handler that takes a ``NewKeySchema`` and may reveal the key once.
``ck_teams`` is scoped the same way, so a ``team_id`` of another owner is
refused like a missing one. The steps cover the "+ New" label, the
generated form, an invalid submission, a foreign key out of scope, a
missing nonce, an ``AppException``, a row written outside the scope, the
secrets page, a replayed nonce and a plain flash.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any

import bcrypt
from pydantic import BaseModel as PydanticModel
from pydantic import Field
from sqlalchemy import ForeignKey, String, func, select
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
from tempest_fastapi_sdk.admin import (
    AdminActionContext,
    AdminActionResult,
    AdminCreateHandler,
    AdminModel,
    AdminPermissionEnum,
    AdminSecret,
    AdminSite,
)
from tempest_fastapi_sdk.db import BaseModel


class CkTeam(BaseModel):
    """A team a key belongs to, scoped by owner."""

    __tablename__ = "ck_teams"

    name: Mapped[str] = mapped_column(String(40))
    owner: Mapped[str] = mapped_column(String(120))


class CkKey(BaseModel):
    """An API key born from a handler, never typed in."""

    __tablename__ = "ck_keys"

    name: Mapped[str] = mapped_column(String(40))
    owner: Mapped[str] = mapped_column(String(120))
    prefix: Mapped[str] = mapped_column(String(20))
    team_id: Mapped[uuid.UUID | None] = mapped_column(
        ForeignKey("ck_teams.id"), nullable=True, default=None
    )


CK_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("ck_teams", CkTeam, ("id", "name", "owner")),
    ("ck_keys", CkKey, ("id", "name", "owner", "prefix", "team_id")),
)

ANA_TEAM: str = str(uuid.UUID(int=0xB01))
BOB_TEAM: str = str(uuid.UUID(int=0xB02))


def _team(identity: str, name: str, owner: str) -> dict[str, Any]:
    """One team."""
    return {
        "id": identity,
        "is_active": True,
        "created_at": datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC),
        "name": name,
        "owner": owner,
    }


def _ck_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users and two teams; no key yet."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "ck_teams": [
            _team(ANA_TEAM, "Ana team", "ana@example.com"),
            _team(BOB_TEAM, "Bob team", "bob@example.com"),
        ],
        "ck_keys": [],
    }


class NewKeySchema(PydanticModel):
    """What the operator types to mint a key."""

    name: str = Field(min_length=2)
    team_id: uuid.UUID | None = None
    owner: str = "ana@example.com"
    reveal: bool = True


async def _create_key(data: NewKeySchema, ctx: AdminActionContext) -> AdminActionResult:
    """Mint a key through the session, refusing the name ``boom``."""
    if data.name == "boom":
        raise AppException(message="Key name taken.")
    taken = await ctx.db_session.scalar(select(func.count()).select_from(CkKey))
    prefix = f"pk{int(taken or 0) + 1}"
    ctx.db_session.add(
        CkKey(
            name=data.name,
            owner=data.owner,
            prefix=prefix,
            team_id=data.team_id,
        )
    )
    await ctx.db_session.flush()
    if data.reveal:
        return AdminActionResult(
            "Key created.", secrets=[AdminSecret("Key", f"sk-{prefix}")]
        )
    return AdminActionResult(f"Key {data.name} created.")


def _build_ck_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the scoped teams and the keys with the handler."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(
            CkTeam,
            list_display=["name", "owner"],
            row_scope=lambda principal, _admin: CkTeam.owner == principal.email,
        )
    )
    site.register(
        AdminModel(
            CkKey,
            list_display=["name", "owner", "prefix"],
            create_handler=AdminCreateHandler(
                schema=NewKeySchema, handler=_create_key, label="New key"
            ),
            row_scope=lambda principal, _admin: CkKey.owner == principal.email,
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


NEW: str = "/admin/m/ck_keys/new"
NONCE: dict[str, str] = {"nonce": "submission_nonce"}


def _submit(*pairs: tuple[str, str], nonce: bool = True) -> list[list[str]]:
    """A post of the handler's form."""
    form = [["csrf_token", "{csrf}"], *([name, value] for name, value in pairs)]
    if nonce:
        form.append(["submission_nonce", "{nonce}"])
    return form


CK_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", "/admin/m/ck_keys/", save={"csrf": "csrf_token"}),
    _get("new_form", NEW, save=NONCE),
    _post("invalid", NEW, _submit(("name", "x"), ("owner", "")), save=NONCE),
    _post("team_out_of_scope", NEW, _submit(("name", "ok"), ("team_id", BOB_TEAM))),
    _post("no_nonce", NEW, _submit(("name", "ok"), nonce=False)),
    _post("refused", NEW, _submit(("name", "boom")), save=NONCE),
    _post(
        "outside_scope",
        NEW,
        _submit(("name", "evil"), ("owner", "bob@example.com"), ("reveal", "true")),
        save=NONCE,
    ),
    _post(
        "revealed",
        NEW,
        _submit(("name", "main"), ("team_id", ANA_TEAM), ("reveal", "true")),
    ),
    _post("replayed", NEW, _submit(("name", "again"), ("reveal", "true"))),
    _get("new_again", NEW, save=NONCE),
    _post("plain", NEW, _submit(("name", "second"))),
    _get("list_after", "/admin/m/ck_keys/"),
]

CK_SCENARIO: dict[str, Any] = {
    "name": "create_handler",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": CK_STEPS,
}


def record_admin_create_handler() -> dict[str, Any]:
    """Record the create-handler scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**CK_SCENARIO, "site": _site_arguments(CK_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=CK_TABLES,
            seed_rows=_ck_seed,
            build_site=_build_ck_site,
            policy=_policy,
        )
    )
    result["site"] = CK_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
