"""Record the Python admin upload fields for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_upload.json``.

``up_docs`` has two upload fields over an in-memory storage: ``receipt``
(``NOT NULL``, PDF only through ``upload_accept``) and ``photo``
(nullable, any type). The storage mints ``https://files.example/<key>``
as its presigned URL, so the download route answers a ``303`` both SDKs
can compare. The storage key draws its uuid from the scenario's id
counter (``_router_records.uuid4`` patched), as the Rust panel draws it
from its ``uuid_factory``, so keys and row ids interleave the same way.

The steps cover the form (``accept=``, ``enctype``), a create without a
file, a refused declared type, a PDF that does not sniff as one, a create
whose other field fails (the file is stored and then discarded), a clean
create, the detail links and the downloads, the edit form's current-file
hint, an edit keeping the file, an edit replacing it, a refused edit, an
edit whose other field fails (nothing stored), and the list.
"""

from __future__ import annotations

import asyncio
import datetime
import uuid
from collections.abc import AsyncIterator
from typing import Any
from unittest import mock

import bcrypt
from sqlalchemy import String
from sqlalchemy.orm import Mapped, mapped_column

import python_admin_fixtures
from python_admin_fixtures import (
    BCRYPT_SALT,
    MFA_SECRET,
    PASSWORD,
    SECRET_KEY,
    USER_COLUMNS,
    ContractUser,
    Counter,
    Tables,
    _get,
    _login,
    _run_scenario,
    _seed,
    _site_arguments,
    _upload,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite
from tempest_fastapi_sdk.db import BaseModel
from tempest_fastapi_sdk.utils.storage_backends import UploadResult


class UpDoc(BaseModel):
    """A document with a required receipt and an optional photo."""

    __tablename__ = "up_docs"

    title: Mapped[str] = mapped_column(String(40))
    receipt: Mapped[str] = mapped_column(String(255))
    photo: Mapped[str | None] = mapped_column(String(255), nullable=True)


UP_TABLES: Tables = (
    ("admin_users", ContractUser, USER_COLUMNS),
    ("up_docs", UpDoc, ("id", "title", "receipt", "photo")),
)


class MemoryUploadStorage:
    """An ``UploadStorage`` that keeps every object in a dict."""

    def __init__(self) -> None:
        """Start empty."""
        self.objects: dict[str, bytes] = {}

    async def write_stream(
        self,
        key: str,
        chunks: AsyncIterator[bytes],
        *,
        content_type: str = "application/octet-stream",
        metadata: dict[str, str] | None = None,
        max_size_bytes: int | None = None,
        validator: Any = None,
    ) -> UploadResult:
        """Keep the bytes under ``key``."""
        del content_type, metadata, max_size_bytes, validator
        data = b"".join([chunk async for chunk in chunks])
        self.objects[key] = data
        return UploadResult(key=key, size=len(data))

    async def delete(self, key: str) -> bool:
        """Drop ``key``."""
        return self.objects.pop(key, None) is not None

    async def exists(self, key: str) -> bool:
        """Tell whether ``key`` is kept."""
        return key in self.objects

    async def presigned_url(
        self, key: str, *, expires: datetime.timedelta = datetime.timedelta(hours=1)
    ) -> str | None:
        """Mint the fixed fake URL of ``key``."""
        del expires
        return f"https://files.example/{key}"


SEED_ID: str = str(uuid.UUID(int=0xE01))


def _up_seed(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed the users and one document with a stored receipt."""
    return {
        "admin_users": _seed(hashed)["admin_users"],
        "up_docs": [
            {
                "id": SEED_ID,
                "is_active": True,
                "created_at": datetime.datetime(2026, 1, 1, tzinfo=datetime.UTC),
                "title": "Seeded",
                "receipt": "up_docs/receipt/seed.pdf",
                "photo": None,
            }
        ],
    }


def _build_up_site(scenario: dict[str, Any]) -> AdminSite:
    """Register the documents with their upload fields."""
    site = AdminSite(**scenario["site"])
    site.register(
        AdminModel(
            UpDoc,
            list_display=["title", "receipt", "photo"],
            upload_fields=["receipt", "photo"],
            upload_storage=MemoryUploadStorage(),
            upload_accept={"receipt": ["application/pdf"]},
        )
    )
    return site


def _policy(_principal: Any, admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow everything but the users admin."""
    return admin.get_slug() != "admin_users"


NEW: str = "/admin/m/up_docs/new"
EDIT: str = f"/admin/m/up_docs/{SEED_ID}/edit"
CSRF: list[list[str]] = [["csrf_token", "{csrf}"]]
NO_FILES: list[list[str]] = [
    ["receipt", "", "application/octet-stream", ""],
    ["photo", "", "application/octet-stream", ""],
]
PDF: list[str] = ["receipt", "lease.pdf", "application/pdf", "%PDF-1.4 lease"]
PHOTO: list[str] = ["photo", "cat.png", "image/png", "not really a png"]


def _form(title: str) -> list[list[str]]:
    """The CSRF token, the title and the active box."""
    return [*CSRF, ["title", title], ["is_active", "true"]]


UP_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", "/admin/m/up_docs/", save={"csrf": "csrf_token"}),
    _get("create_form", NEW),
    _upload("create_missing", NEW, _form("Lease"), NO_FILES),
    _upload(
        "create_refused_type",
        NEW,
        _form("Lease"),
        [["receipt", "notes.txt", "text/plain", "plain"]],
    ),
    _upload(
        "create_refused_bytes",
        NEW,
        _form("Lease"),
        [["receipt", "fake.pdf", "application/pdf", "hello"]],
    ),
    _upload("create_other_error", NEW, _form(""), [PDF]),
    _upload("create_ok", NEW, _form("Lease"), [PDF, PHOTO], save_location="doc"),
    _get("detail", "/admin/m/up_docs/{doc}"),
    _get("download_receipt", "/admin/m/up_docs/{doc}/upload/receipt"),
    _get("download_photo", "/admin/m/up_docs/{doc}/upload/photo"),
    _get("download_unknown_field", "/admin/m/up_docs/{doc}/upload/title"),
    _get("download_no_file", f"/admin/m/up_docs/{SEED_ID}/upload/photo"),
    _get("detail_seeded", f"/admin/m/up_docs/{SEED_ID}"),
    _get("edit_form", EDIT),
    _upload("edit_keep", EDIT, _form("Seeded again"), NO_FILES),
    _upload(
        "edit_refused",
        EDIT,
        _form("Seeded"),
        [["receipt", "scan.jpg", "image/jpeg", "jpeg"]],
    ),
    _upload(
        "edit_other_error",
        EDIT,
        _form(""),
        [["receipt", "other.pdf", "application/pdf", "%PDF-1.5 other"]],
    ),
    _upload(
        "edit_replace",
        EDIT,
        _form("Seeded"),
        [["receipt", "new.pdf", "application/pdf", "%PDF-1.5 new"]],
    ),
    _get("download_replaced", f"/admin/m/up_docs/{SEED_ID}/upload/receipt"),
    _get("list_after", "/admin/m/up_docs/"),
]

UP_SCENARIO: dict[str, Any] = {
    "name": "upload",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": UP_STEPS,
}


def record_admin_upload() -> dict[str, Any]:
    """Record the upload fields scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**UP_SCENARIO, "site": _site_arguments(UP_SCENARIO["site"])}
    counters: list[Counter] = []

    class SharedCounter(Counter):
        """The scenario's counter, kept where the key patch can draw from it."""

        def __init__(self) -> None:
            """Start both sequences and remember this counter."""
            super().__init__()
            counters.append(self)

    with (
        mock.patch.object(python_admin_fixtures, "Counter", SharedCounter),
        mock.patch(
            "tempest_fastapi_sdk.admin._router_records.uuid4",
            lambda: counters[-1].uuid(),
        ),
    ):
        result = asyncio.run(
            _run_scenario(
                built,
                hashed,
                tables=UP_TABLES,
                seed_rows=_up_seed,
                build_site=_build_up_site,
                policy=_policy,
            )
        )
    result["site"] = UP_SCENARIO["site"]
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
