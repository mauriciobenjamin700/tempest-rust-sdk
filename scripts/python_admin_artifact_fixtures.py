"""Record the Python ``make_activate_artifact_action`` for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_artifact.json``.

``aa_versions`` holds three versions of ``detect`` (``1.0.0`` current) and
one of ``classify`` (current). The admin registers the activate action; the
steps select two versions (refused with a warning), then one (activated,
the sibling cleared and ``classify`` untouched), then nothing.
"""

from __future__ import annotations

import asyncio
import datetime
from typing import Any

import bcrypt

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
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.artifacts import ArtifactVersionMixin, make_activate_artifact_action
from tempest_fastapi_sdk.db import BaseModel


class AdminArtifact(ArtifactVersionMixin, BaseModel):
    """A versioned artifact managed from the panel."""

    __tablename__ = "aa_versions"


AA_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    (
        "aa_versions",
        AdminArtifact,
        ("id", "name", "version", "file_key", "is_current", "is_active", "created_at", "updated_at"),
    ),
)

DETECT_1: str = "00000000-0000-0000-0000-000000000801"
DETECT_2: str = "00000000-0000-0000-0000-000000000802"
DETECT_3: str = "00000000-0000-0000-0000-000000000803"
CLASSIFY: str = "00000000-0000-0000-0000-000000000804"


def _version(identity: str, name: str, version: str, current: bool, hours: int) -> dict[str, Any]:
    """One version row."""
    return {
        "id": identity,
        "name": name,
        "version": version,
        "file_key": f"models/{name}/{version}.onnx",
        "is_current": current,
        "is_active": True,
        "created_at": datetime.datetime(2025, 12, 31, hours, tzinfo=datetime.UTC),
    }


def _aa_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed users and four versions."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "aa_versions": [
            _version(DETECT_1, "detect", "1.0.0", True, 1),
            _version(DETECT_2, "detect", "1.1.0", False, 2),
            _version(DETECT_3, "detect", "2.0.0", False, 3),
            _version(CLASSIFY, "classify", "1.0.0", True, 4),
        ],
    }


def _build_aa_site(scenario: dict[str, Any]) -> AdminSite:
    """Register users and the versions with the activate action."""
    site = AdminSite(**scenario["site"])
    site.register(AdminModel(ContractUser, list_display=["email", "name"]))
    action = make_activate_artifact_action()
    site.register(
        AdminModel(
            AdminArtifact,
            list_display=["name", "version", "is_current"],
            actions=[action.handler],
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Hide ``admin_users``."""
    return admin.get_slug() != "admin_users"


VERSIONS: str = "/admin/m/aa_versions"
BULK: str = f"{VERSIONS}/bulk"
ACTION: str = "custom:activate_artifact"


def _bulk(*ids: str) -> list[list[str]]:
    """A bulk form running the activate action on ``ids``."""
    return [["csrf_token", "{csrf}"], ["action", ACTION], *[["ids", identity] for identity in ids]]


AA_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", f"{VERSIONS}/", save={"csrf": "csrf_token"}),
    _post("activate_two", BULK, _bulk(DETECT_2, DETECT_3)),
    _post("activate_one", BULK, _bulk(DETECT_3)),
    _get("list_after", f"{VERSIONS}/"),
    _post("activate_none", BULK, _bulk("nope")),
]

AA_SCENARIO: dict[str, Any] = {
    "name": "artifact",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": AA_STEPS,
}


def record_admin_artifact() -> dict[str, Any]:
    """Record the activate-artifact scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**AA_SCENARIO, "site": _site_arguments(AA_SCENARIO["site"])}
    result = asyncio.run(
        _run_scenario(
            built,
            hashed,
            tables=AA_TABLES,
            seed_rows=_aa_seed,
            build_site=_build_aa_site,
            policy=_policy,
        )
    )
    result["site"] = AA_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
