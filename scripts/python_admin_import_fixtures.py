"""Record the Python admin CSV import for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_import.json``.

``im_items`` (row scope: ``owner`` is the signed-in email, ``title``
unique) has ``can_import=True``. The steps cover the list link, the
upload page, an ``.xlsx`` without the spreadsheet extra (recorded with
``spreadsheet_available`` patched off, as the Rust port reads CSV only),
an unparseable CSV, a preview with every kind of refused row, a clean
preview, a forged payload, the commit and a replayed nonce. The clean
preview is marked ``payload_varies``: zlib output is not specified byte for
byte, so the Rust test compares that page with the signed payload masked,
and the commit step proves Rust reads the token Python signed.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from typing import Any
from unittest import mock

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
    _upload,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseModel


class ImItem(BaseModel):
    """A row imported from CSV."""

    __tablename__ = "im_items"

    title: Mapped[str] = mapped_column(String(40), unique=True)
    qty: Mapped[int] = mapped_column()
    owner: Mapped[str] = mapped_column(String(120))


IM_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("im_items", ImItem, ("id", "title", "qty", "owner")),
)


def _im_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users and one item whose title is taken."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "im_items": [
            {
                "id": str(uuid.UUID(int=0xD01)),
                "is_active": True,
                "created_at": datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC),
                "title": "Taken",
                "qty": 9,
                "owner": "ana@example.com",
            }
        ],
    }


def _build_im_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the importable items with their scope."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(
            ImItem,
            list_display=["title", "qty", "owner"],
            can_import=True,
            row_scope=lambda principal, _admin: ImItem.owner == principal.email,
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


IMPORT: str = "/admin/m/im_items/import"
CSRF: list[list[str]] = [["csrf_token", "{csrf}"]]

REFUSED_CSV: str = (
    "title,qty,owner\r\n"
    "Alpha,1,ana@example.com\r\n"
    "Beta,x,ana@example.com\r\n"
    "Taken,2,ana@example.com\r\n"
    "Gamma,3,bob@example.com\r\n"
    "\r\n"
    "Delta\r\n"
)
CLEAN_CSV: str = '﻿title,qty,owner\r\n"Alpha, the first",1,ana@example.com\r\nBeta,2,ana@example.com\r\n'


def _file(name: str, text: str, kind: str = "text/csv") -> list[list[str]]:
    """One uploaded file in the ``file`` field."""
    return [["file", name, kind, text]]


IM_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", "/admin/m/im_items/", save={"csrf": "csrf_token"}),
    _get("import_form", IMPORT),
    _upload("xlsx", IMPORT, CSRF, _file("rows.xlsx", "PK", "application/octet-stream")),
    _upload("unreadable", IMPORT, CSRF, _file("rows.csv", "title\rx\n")),
    _upload("refused", IMPORT, CSRF, _file("rows.csv", REFUSED_CSV)),
    _upload(
        "clean",
        IMPORT,
        CSRF,
        _file("rows.csv", CLEAN_CSV),
        save={"payload": "payload", "nonce": "submission_nonce"},
    ),
    _post(
        "forged",
        f"{IMPORT}/confirm",
        [*CSRF, ["payload", "forged"], ["submission_nonce", "{nonce}"]],
    ),
    _post(
        "confirm",
        f"{IMPORT}/confirm",
        [*CSRF, ["payload", "{payload}"], ["submission_nonce", "{nonce}"]],
    ),
    _post(
        "replayed",
        f"{IMPORT}/confirm",
        [*CSRF, ["payload", "{payload}"], ["submission_nonce", "{nonce}"]],
    ),
    _get("list_after", "/admin/m/im_items/"),
]

IM_SCENARIO: dict[str, Any] = {
    "name": "import",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": IM_STEPS,
}


def record_admin_import() -> dict[str, Any]:
    """Record the CSV import scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**IM_SCENARIO, "site": _site_arguments(IM_SCENARIO["site"])}
    with mock.patch(
        "tempest_fastapi_sdk.admin._routes_create.spreadsheet_available",
        return_value=False,
    ):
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
    for step in result["steps"]:
        if step["name"] == "clean":
            step["payload_varies"] = True
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
