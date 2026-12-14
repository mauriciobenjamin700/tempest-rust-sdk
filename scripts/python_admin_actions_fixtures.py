"""Record the Python admin custom actions for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_actions.json``.

``act_orders`` (row scope: ``owner`` is the signed-in email) registers four
actions: ``mark_shipped`` writes through the request session and flashes a
count, ``issue_key`` (dangerous) reveals a secret once, ``silent`` returns
nothing and ``restricted`` is refused by the router's ``action_policy``.
The steps cover the menu, the scope and id filtering, the single-use nonce,
the secrets page with and without a nonce, and the refusals.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any

import bcrypt
from sqlalchemy import String, update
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
from tempest_fastapi_sdk.admin import (
    AdminActionContext,
    AdminActionResult,
    AdminModel,
    AdminPermissionEnum,
    AdminSecret,
    AdminSite,
    admin_action,
)
from tempest_fastapi_sdk.db import BaseModel


class ActOrder(BaseModel):
    """An order a custom action ships."""

    __tablename__ = "act_orders"

    code: Mapped[str] = mapped_column(String(40))
    owner: Mapped[str] = mapped_column(String(120))
    status: Mapped[str] = mapped_column(String(20))


ACT_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    (
        "act_orders",
        ActOrder,
        ("id", "code", "owner", "status", "is_active", "created_at", "updated_at"),
    ),
)

ORDER_1: str = str(uuid.UUID(int=0x701))
ORDER_2: str = str(uuid.UUID(int=0x702))
ORDER_BOB: str = str(uuid.UUID(int=0x703))

SHIPPED_AT: datetime.datetime = datetime.datetime(2026, 2, 1, tzinfo=datetime.UTC)
"""The ``updated_at`` ``mark_shipped`` writes, fixed on both sides."""


def _order(identity: str, code: str, owner: str, hours: int) -> dict[str, Any]:
    """One order row."""
    return {
        "id": identity,
        "code": code,
        "owner": owner,
        "status": "new",
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, hours, tzinfo=datetime.UTC),
    }


def _act_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users and three orders, one of them Bob's."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "act_orders": [
            _order(ORDER_1, "A-1", "ana@example.com", 1),
            _order(ORDER_2, "A-2", "ana@example.com", 2),
            _order(ORDER_BOB, "B-1", "bob@example.com", 3),
        ],
    }


@admin_action(label="Mark shipped")
async def mark_shipped(ctx: AdminActionContext) -> AdminActionResult:
    """Ship the selected orders through the request session."""
    await ctx.db_session.execute(
        update(ActOrder)
        .where(ActOrder.id.in_(ctx.ids))
        .values(status="shipped", updated_at=SHIPPED_AT)
    )
    return AdminActionResult(f"Shipped {len(ctx.ids)} order(s).")


@admin_action(label="Issue key", dangerous=True)
async def issue_key(ctx: AdminActionContext) -> AdminActionResult:
    """Reveal one key per selected order."""
    return AdminActionResult(
        f"Issued {len(ctx.ids)} key(s).",
        category="warning",
        secrets=[AdminSecret(f"Key for {identity}", f"sk-<{identity}>") for identity in ctx.ids],
    )


@admin_action(label="Silent")
async def silent(_ctx: AdminActionContext) -> None:
    """Do nothing and say nothing."""


@admin_action(label="Restricted")
async def restricted(_ctx: AdminActionContext) -> AdminActionResult:
    """Never runs: the action policy refuses it."""
    return AdminActionResult("unreachable")


def _build_act_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and the orders with their actions and scope."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    site.register(
        AdminModel(
            ActOrder,
            list_display=["code", "owner", "status"],
            actions=[mark_shipped, issue_key, silent, restricted],
            row_scope=lambda principal, _admin: ActOrder.owner == principal.email,
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


def _action_policy(_principal: Any, _admin: AdminModel[Any], action: Any) -> bool:
    """Refuse ``restricted``."""
    return action.name != "restricted"


ORDERS: str = "/admin/m/act_orders"
BULK: str = f"{ORDERS}/bulk"


def _bulk(action: str, *ids: str, nonce: str | None = None, csrf: str = "{csrf}") -> list[list[str]]:
    """A bulk form: token, action, ids and an optional nonce."""
    form = [["csrf_token", csrf], ["action", action], *[["ids", identity] for identity in ids]]
    if nonce is not None:
        form.append(["submission_nonce", nonce])
    return form


ACT_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{ORDERS}/", save={"csrf": "csrf_token", "nonce": "submission_nonce"}),
    _post(
        "ship_in_scope",
        BULK,
        _bulk("custom:mark_shipped", ORDER_1, ORDER_BOB, "nope", nonce="{nonce}"),
    ),
    _post("ship_again", BULK, _bulk("custom:mark_shipped", ORDER_2, nonce="{nonce}")),
    _post("ship_empty_nonce", BULK, _bulk("custom:mark_shipped", ORDER_2, nonce="")),
    _get("list_after", f"{ORDERS}/", save={"nonce": "submission_nonce"}),
    _post("silent", BULK, _bulk("custom:silent", ORDER_2)),
    _post("issue_with_nonce", BULK, _bulk("custom:issue_key", ORDER_1, ORDER_2, nonce="{nonce}")),
    _post("issue_without_nonce", BULK, _bulk("custom:issue_key", ORDER_2)),
    _post("unknown_action", BULK, _bulk("custom:nope", ORDER_1)),
    _post("restricted_action", BULK, _bulk("custom:restricted", ORDER_1)),
    _post("only_out_of_scope", BULK, _bulk("custom:mark_shipped", ORDER_BOB)),
    _post("no_ids", BULK, _bulk("custom:mark_shipped")),
    _post("bad_csrf", BULK, _bulk("custom:mark_shipped", ORDER_2, csrf="wrong")),
]

ACT_SCENARIO: dict[str, Any] = {
    "name": "actions",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": ACT_STEPS,
}


def record_admin_actions() -> dict[str, Any]:
    """Record the custom-action scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**ACT_SCENARIO, "site": _site_arguments(ACT_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=ACT_TABLES,
            seed_rows=_act_seed,
            build_site=_build_act_site,
            policy=_policy,
            router_extra={"action_policy": _action_policy},
        )
    )
    result["site"] = ACT_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
