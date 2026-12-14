"""Record the Python admin ``password_fields`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_passwords.json``.

The users admin takes ``hashed_password`` as a password field under a
ten-character policy; ``pw_devices`` takes a nullable ``pin``. A bcrypt
digest carries a random salt, so the stored hash is not compared: the
proof that it is right is logging in with the typed password, after an
edit that left the box blank (which keeps the hash). The steps draw the
list and both forms, refuse a blank and a short password, create the
user, edit it, create a device without a pin, and log in as the user.

The salt is pinned here so the fixture is the same on every run. The
session cookie of that last login carries ``cfp``, a digest of the stored
hash, which the Rust side (random salt) cannot reproduce: the step is
marked ``credential_varies`` and the Rust test compares its cookie
without ``cfp`` and the signature.
"""

from __future__ import annotations

import asyncio
import datetime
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
    ContractUser,
    Tables,
    _get,
    _login,
    _post,
    _run_scenario,
    _seed,
    _site_arguments,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseModel
from tempest_fastapi_sdk.utils.password import PasswordPolicy


class PwDevice(BaseModel):
    """A device with an optional hashed pin."""

    __tablename__ = "pw_devices"

    label: Mapped[str] = mapped_column(String(80))
    pin: Mapped[str | None] = mapped_column(String(100), nullable=True, default=None)


PW_USER_COLUMNS: tuple[str, ...] = ("id", "email", "name", "is_active", "is_admin")

PW_TABLES: Tables = (
    ("admin_users", ContractUser, PW_USER_COLUMNS),
    ("pw_devices", PwDevice, ("id", "label")),
)

CREATED: str = "00000000-0000-0000-0000-000000000001"
NEW_PASSWORD: str = "LongEnough123"


def _pw_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users and one device."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "pw_devices": [
            {
                "id": "00000000-0000-0000-0000-000000000b01",
                "label": "Kiosk",
                "pin": None,
                "is_active": True,
                "created_at": datetime.datetime(2025, 12, 31, 1, tzinfo=datetime.UTC),
            }
        ],
    }


def _build_pw_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the users with a password field and the devices."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(
            ContractUser,
            list_display=["email", "name", "hashed_password"],
            password_fields=["hashed_password"],
            password_policy=PasswordPolicy(min_length=10),
        )
    )
    site.register(AdminModel(PwDevice, list_display=["label", "pin"], password_fields=["pin"]))
    return site


def _policy(_principal: Any, _admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything."""
    return True


USERS: str = "/admin/m/admin_users"


def _user_form(password: str, name: str = "Neo") -> list[list[str]]:
    """A create-user post."""
    return [
        ["csrf_token", "{csrf}"],
        ["email", "neo@example.com"],
        ["name", name],
        ["is_active", "true"],
        ["is_admin", "true"],
        ["hashed_password", password],
    ]


PW_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{USERS}/", save={"csrf": "csrf_token"}),
    _get("create_form", f"{USERS}/new"),
    _post("create_blank", f"{USERS}/new", _user_form("")),
    _post("create_short", f"{USERS}/new", _user_form("short")),
    _post("create_ok", f"{USERS}/new", _user_form(NEW_PASSWORD)),
    _get("detail", f"{USERS}/{CREATED}"),
    _get("edit_form", f"{USERS}/{CREATED}/edit"),
    _post(
        "edit_blank_keeps",
        f"{USERS}/{CREATED}/edit",
        [
            ["csrf_token", "{csrf}"],
            ["email", "neo@example.com"],
            ["name", "Neo Anderson"],
            ["is_active", "true"],
            ["is_admin", "true"],
            ["hashed_password", ""],
        ],
    ),
    _get("device_form", "/admin/m/pw_devices/new"),
    _post(
        "device_without_pin",
        "/admin/m/pw_devices/new",
        [["csrf_token", "{csrf}"], ["label", "Door"], ["pin", ""]],
    ),
    _post("logout", "/admin/logout", [["csrf_token", "{csrf}"]]),
    _get("login_form_again", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_as_created", "neo@example.com", password=NEW_PASSWORD),
]

PW_SCENARIO: dict[str, Any] = {
    "name": "passwords",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": PW_STEPS,
}


def record_admin_passwords() -> dict[str, Any]:
    """Record the password-field scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**PW_SCENARIO, "site": _site_arguments(PW_SCENARIO["site"])}
    with mock.patch.object(bcrypt, "gensalt", lambda rounds=12, prefix=b"2b": BCRYPT_SALT):
        result = asyncio.run(
            _run_scenario(
                built,
                hashed,
                tables=PW_TABLES,
                seed_rows=_pw_seed,
                build_site=_build_pw_site,
                policy=_policy,
            )
        )
    result["steps"][-1]["credential_varies"] = True
    result["site"] = PW_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
