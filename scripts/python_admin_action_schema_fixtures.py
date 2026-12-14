"""Record a Python admin custom action declared with ``schema=``.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_action_schema.json``.

``si_orders`` registers ``refund``, which asks for a ``RefundSchema``
(a titled, length-checked reason, a bounded amount with a default, a
ticked-by-default checkbox, an optional memo and a password box) before it
runs. The steps cover the generated form, an invalid submission, a missing
nonce, an ``AppException`` from the handler, a valid run and a replayed
nonce.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any

import bcrypt
from pydantic import BaseModel as PydanticModel
from pydantic import Field, SecretStr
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
from tempest_fastapi_sdk import AppException
from tempest_fastapi_sdk.admin import (
    AdminActionContext,
    AdminActionResult,
    AdminModel,
    AdminPermissionEnum,
    AdminSite,
    admin_action,
)
from tempest_fastapi_sdk.db import BaseModel


class SiOrder(BaseModel):
    """An order refunded through an action with input."""

    __tablename__ = "si_orders"

    code: Mapped[str] = mapped_column(String(40))
    status: Mapped[str] = mapped_column(String(20))
    note: Mapped[str | None] = mapped_column(String(120), nullable=True, default=None)


SI_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("si_orders", SiOrder, ("id", "code", "status", "note")),
)

ORDER_1: str = str(uuid.UUID(int=0x901))
ORDER_2: str = str(uuid.UUID(int=0x902))


def _order(identity: str, code: str, hours: int) -> dict[str, Any]:
    """One open order."""
    return {
        "id": identity,
        "is_active": True,
        "created_at": datetime.datetime(2026, 1, 1, hours, tzinfo=datetime.UTC),
        "code": code,
        "status": "open",
        "note": None,
    }


def _si_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users and two orders."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "si_orders": [_order(ORDER_1, "R-1", 1), _order(ORDER_2, "R-2", 2)],
    }


class RefundSchema(PydanticModel):
    """What the operator types before a refund."""

    reason: str = Field(title="Why", min_length=3)
    amount: int = Field(default=1, ge=1)
    notify: bool = True
    memo: str | None = None
    pin: SecretStr | None = None


@admin_action(label="Refund", schema=RefundSchema)
async def refund(data: RefundSchema, ctx: AdminActionContext) -> AdminActionResult:
    """Refund the selected orders, refusing the reason ``fail``."""
    if data.reason == "fail":
        raise AppException(message="Refund refused.")
    await ctx.db_session.execute(
        update(SiOrder)
        .where(SiOrder.id.in_(ctx.ids))
        .values(status="refunded", note=data.reason)
    )
    return AdminActionResult(
        f"Refunded {len(ctx.ids)} order(s) by {data.amount} "
        f"(notify={data.notify}, memo={data.memo}, pin={data.pin is not None})."
    )


def _build_si_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the orders with the action."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(SiOrder, list_display=["code", "status", "note"], actions=[refund])
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


BULK: str = "/admin/m/si_orders/bulk"


def _refund(*pairs: tuple[str, str], marker: bool = True) -> list[list[str]]:
    """A refund post on both orders."""
    form = [
        ["csrf_token", "{csrf}"],
        ["action", "custom:refund"],
        ["ids", ORDER_1],
        ["ids", ORDER_2],
    ]
    if marker:
        form.append(["action_input", "1"])
    return form + [[name, value] for name, value in pairs]


NONCE: dict[str, str] = {"nonce": "submission_nonce"}

SI_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", "/admin/m/si_orders/", save={"csrf": "csrf_token"}),
    _post("pick", BULK, _refund(marker=False), save=NONCE),
    _post(
        "invalid",
        BULK,
        _refund(
            ("reason", "no"),
            ("amount", "0"),
            ("memo", "kept"),
            ("pin", "1234"),
            ("submission_nonce", "{nonce}"),
        ),
        save=NONCE,
    ),
    _post("no_nonce", BULK, _refund(("reason", "valid"), ("amount", "2"))),
    _post(
        "refused",
        BULK,
        _refund(
            ("reason", "fail"),
            ("notify", "true"),
            ("submission_nonce", "{nonce}"),
        ),
        save=NONCE,
    ),
    _post(
        "done",
        BULK,
        _refund(
            ("reason", "damaged item"),
            ("amount", "2"),
            ("memo", ""),
            ("pin", "9"),
            ("submission_nonce", "{nonce}"),
        ),
    ),
    _post(
        "replayed",
        BULK,
        _refund(("reason", "damaged item"), ("submission_nonce", "{nonce}")),
    ),
    _get("list_after", "/admin/m/si_orders/"),
]

SI_SCENARIO: dict[str, Any] = {
    "name": "action_schema",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": SI_STEPS,
}


def record_admin_action_schema() -> dict[str, Any]:
    """Record the action-with-input scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**SI_SCENARIO, "site": _site_arguments(SI_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=SI_TABLES,
            seed_rows=_si_seed,
            build_site=_build_si_site,
            policy=_policy,
        )
    )
    result["site"] = SI_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
