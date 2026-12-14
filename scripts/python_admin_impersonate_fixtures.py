"""Record the Python admin ``impersonate`` flow for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_impersonate.json``.

``im_customers`` declares an ``impersonate`` handler that answers a URL
naming the account and the operator, and refuses a ``blocked`` account
with an ``AppException``. The rows cover an ordinary customer, one with
``is_admin`` set, the blocked one and one sharing its ``id`` with an
admin user (refused through ``is_admin_identity``). ``im_plain`` declares
no handler. The steps draw the detail button, the confirmation, the CSRF
and nonce checks, the redirect, a replay, the refusals and the handler's
message.
"""

from __future__ import annotations

import asyncio
import datetime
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
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk import AppException
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseModel


class ImCustomer(BaseModel):
    """An account the operator may enter the app as."""

    __tablename__ = "im_customers"

    email: Mapped[str] = mapped_column(String(120))
    is_admin: Mapped[bool] = mapped_column(default=False)


class ImPlain(BaseModel):
    """A model without an impersonation handler."""

    __tablename__ = "im_plain"

    label: Mapped[str] = mapped_column(String(80))


IM_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("im_customers", ImCustomer, ("id", "email", "is_admin")),
    ("im_plain", ImPlain, ("id", "label")),
)

CORA: str = "00000000-0000-0000-0000-000000000c01"
ROOT: str = "00000000-0000-0000-0000-000000000c02"
BLOCKED: str = "00000000-0000-0000-0000-000000000c03"
TWIN: str = "00000000-0000-0000-0000-0000000000a1"
PLAIN: str = "00000000-0000-0000-0000-000000000d01"


def _row(identity: str, **values: Any) -> dict[str, Any]:
    """One seeded row with the base columns."""
    return {
        "id": identity,
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, 1, tzinfo=datetime.UTC),
        **values,
    }


def _im_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users, the customers and one plain row."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "im_customers": [
            _row(CORA, email="cora@example.com", is_admin=False),
            _row(ROOT, email="root@example.com", is_admin=True),
            _row(BLOCKED, email="blocked@example.com", is_admin=False),
            _row(TWIN, email="twin@example.com", is_admin=False),
        ],
        "im_plain": [_row(PLAIN, label="Plain")],
    }


def _enter(operator: Any, account: Any) -> str:
    """Answer where the browser goes to act as ``account``."""
    if account.email.startswith("blocked"):
        raise AppException(message="This customer is locked.")
    return f"https://app.example.com/as/{account.id}?by={operator.id}"


def _build_im_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the customers with the handler and the plain model."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ImCustomer, list_display=["email", "is_admin"], impersonate=_enter))
    site.register(AdminModel(ImPlain, list_display=["label"]))
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


CUSTOMERS: str = "/admin/m/im_customers"


def _confirm(name: str, identity: str, nonce: str = "{nonce}", csrf: str = "{csrf}") -> dict[str, Any]:
    """Submit the confirmation of ``identity``."""
    return _post(
        name,
        f"{CUSTOMERS}/{identity}/impersonate",
        [["csrf_token", csrf], ["submission_nonce", nonce]],
    )


IM_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{CUSTOMERS}/", save={"csrf": "csrf_token"}),
    _get("detail", f"{CUSTOMERS}/{CORA}"),
    _get("confirm_form", f"{CUSTOMERS}/{CORA}/impersonate", save={"nonce": "submission_nonce"}),
    _post("missing_nonce", f"{CUSTOMERS}/{CORA}/impersonate", [["csrf_token", "{csrf}"]]),
    _confirm("bad_csrf", CORA, csrf="forged"),
    _confirm("enter", CORA),
    _confirm("replay", CORA),
    _get("admin_detail", f"{CUSTOMERS}/{ROOT}"),
    _get("admin_form", f"{CUSTOMERS}/{ROOT}/impersonate"),
    _confirm("admin_submit", ROOT, nonce="any"),
    _get("twin_form", f"{CUSTOMERS}/{TWIN}/impersonate"),
    _get("blocked_form", f"{CUSTOMERS}/{BLOCKED}/impersonate", save={"nonce": "submission_nonce"}),
    _confirm("blocked_submit", BLOCKED),
    _get("missing_row", f"{CUSTOMERS}/00000000-0000-0000-0000-000000000c99/impersonate"),
    _get("no_handler", f"/admin/m/im_plain/{PLAIN}/impersonate"),
    _get("plain_detail", f"/admin/m/im_plain/{PLAIN}"),
]

IM_SCENARIO: dict[str, Any] = {
    "name": "impersonate",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": IM_STEPS,
}


def record_admin_impersonate() -> dict[str, Any]:
    """Record the impersonation scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**IM_SCENARIO, "site": _site_arguments(IM_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=IM_TABLES,
            seed_rows=_im_seed,
            build_site=_build_im_site,
            policy=_policy,
        )
    )
    result["site"] = IM_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
