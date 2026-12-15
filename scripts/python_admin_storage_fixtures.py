"""Record the Python admin storage browser for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_storage.json``.

Three scenarios over a site with no model and a ``StorageBrowserService``
over a ``LocalObjectStorageClient`` in a temporary directory, seeded with
the same objects. The store is wrapped so ``stat_object`` reports one fixed
``last_modified``: the local store reads it off the file's mtime, which no
two runs share. ``storage`` has no access policy and small limits (four
entries per page, 64-byte text preview, 128-byte upload): the steps cover
the listing (pages, folders, an unknown and an invalid folder), the object
page of every preview kind, the raw route (inline, attachment, missing,
invalid), and upload, replace, edit, rename and delete with their CSRF
checks and refusals. ``storage_read_only`` browses a read-only service:
no write form, and every write answers ``403``. ``storage_denied`` has an
access policy and a surface policy allowing only the logs page: every
storage route answers ``403``.

The seeded objects are written into the fixture, so the Rust test seeds the
same store.
"""

from __future__ import annotations

import asyncio
import base64
import dataclasses
import datetime
import pathlib
import tempfile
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
    _upload,
)
from tempest_fastapi_sdk.admin import AdminModel, AdminPermissionEnum, AdminSite, AdminSurfaceEnum
from tempest_fastapi_sdk.admin.storage import StorageBrowserService
from tempest_fastapi_sdk.storage import LocalObjectStorageClient

ST_TABLES: Tables = (("admin_users", ContractUser, USER_COLUMNS),)

WRITTEN: datetime.datetime = datetime.datetime(2026, 1, 1, 9, 30, 15, tzinfo=datetime.UTC)
"""The ``last_modified`` every stat reports."""

PNG: bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89"
"""The start of a PNG: binary bytes for the image preview."""

OBJECTS: list[dict[str, Any]] = [
    {"key": "readme.txt", "content": "Hello <storage> & friends\n", "content_type": "text/plain", "metadata": {}},
    {"key": "notes.md", "content": "# Notes\nfirst line\n", "content_type": "text/markdown", "metadata": {}},
    {"key": "logo.png", "base64": base64.b64encode(PNG).decode(), "content_type": "image/png", "metadata": {}},
    {"key": "page.html", "content": "<h1>hi</h1><script>x()</script>", "content_type": "text/html", "metadata": {}},
    {"key": "blob.bin", "content": "opaque", "content_type": "application/octet-stream", "metadata": {}},
    {"key": "latin1.txt", "base64": base64.b64encode(b"caf\xe9\n").decode(), "content_type": "text/plain", "metadata": {}},
    {"key": "big.txt", "content": "x" * 100, "content_type": "text/plain", "metadata": {}},
    {"key": "untyped.json", "content": '{"a": 1}', "content_type": "application/octet-stream", "metadata": {}},
    {"key": "docs/a.txt", "content": "alpha", "content_type": "text/plain", "metadata": {}},
    {"key": "docs/b.txt", "content": "beta", "content_type": "text/plain", "metadata": {}},
    {"key": "docs/deep/c.txt", "content": "gamma", "content_type": "text/plain", "metadata": {}},
    {
        "key": "data/report.csv",
        "content": "id,name\n1,Ana\n",
        "content_type": "text/csv",
        "metadata": {"owner": "ana", "batch": "7"},
    },
]
"""The objects every scenario's store starts with."""


def _payload(item: dict[str, Any]) -> bytes:
    """The bytes of a seeded object."""
    if "base64" in item:
        return base64.b64decode(item["base64"])
    return str(item["content"]).encode()


class PinnedStore:
    """A local store whose stats all report :data:`WRITTEN`.

    Every other call goes to the wrapped client unchanged.
    """

    def __init__(self, inner: LocalObjectStorageClient) -> None:
        """Wrap ``inner``."""
        self.inner: LocalObjectStorageClient = inner

    async def list_objects(self, prefix: str = "", *, bucket: str | None = None, recursive: bool = True) -> list[str]:
        """List keys, as the local store does."""
        return await self.inner.list_objects(prefix, bucket=bucket, recursive=recursive)

    async def stat_object(self, key: str, *, bucket: str | None = None) -> Any:
        """Stat ``key`` with ``last_modified`` pinned."""
        stat = await self.inner.stat_object(key, bucket=bucket)
        return dataclasses.replace(stat, last_modified=WRITTEN)

    async def stream_object(self, key: str, **kwargs: Any) -> Any:
        """Stream ``key``, as the local store does."""
        return await self.inner.stream_object(key, **kwargs)

    async def put_object(self, key: str, data: Any, **kwargs: Any) -> str:
        """Store ``key``, as the local store does."""
        return await self.inner.put_object(key, data, **kwargs)

    async def remove_object(self, key: str, *, bucket: str | None = None) -> None:
        """Delete ``key``, as the local store does."""
        await self.inner.remove_object(key, bucket=bucket)


async def _store(directory: pathlib.Path) -> PinnedStore:
    """A fresh store in ``directory`` holding :data:`OBJECTS`."""
    client = LocalObjectStorageClient(directory, public_url="http://testserver", signing_secret=SECRET_KEY)
    for item in OBJECTS:
        await client.put_object(
            item["key"], _payload(item), content_type=item["content_type"], metadata=dict(item["metadata"])
        )
    return PinnedStore(client)


def _policy(_principal: Any, _admin: AdminModel[Any], _action: AdminPermissionEnum) -> bool:
    """Allow every model action."""
    return True


def _logs_only(_principal: Any, surface: AdminSurfaceEnum) -> bool:
    """Open the logs page and nothing else."""
    return surface is AdminSurfaceEnum.LOGS


def _empty_site(scenario: dict[str, Any]) -> AdminSite:
    """A site with no model: the pages under test are not about one."""
    return AdminSite(**scenario["site"])


def _users_only(hashed: str) -> dict[str, list[dict[str, Any]]]:
    """Seed only the accounts."""
    return {"admin_users": _seed(hashed)["admin_users"]}


CSRF: list[str] = ["csrf_token", "{csrf}"]
S: str = "/admin/storage"


def _file(content: str, filename: str = "upload.txt", kind: str = "text/plain") -> list[list[Any]]:
    """One ``file`` part."""
    return [["file", filename, kind, content]]


ST_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/"),
    _get("root", S, save={"csrf": "csrf_token"}),
    _get("root_page_2", f"{S}?page=2"),
    _get("root_page_3", f"{S}?page=3"),
    _get("root_page_past", f"{S}?page=99"),
    _get("root_page_zero", f"{S}?page=0"),
    _get("root_page_bad", f"{S}?page=x"),
    _get("folder_docs", f"{S}?prefix=docs%2F"),
    _get("folder_docs_slashes", f"{S}?prefix=%2Fdocs"),
    _get("folder_deep", f"{S}?prefix=docs%2Fdeep%2F"),
    _get("folder_unknown", f"{S}?prefix=nope"),
    _get("folder_invalid", f"{S}?prefix=a%2F..%2Fb"),
    _get("folder_flash", f"{S}?prefix=docs%2F&flash=Done+%3Cok%3E&flash_cat=success"),
    _get("folder_flash_error", f"{S}?flash=Nope&flash_cat=error"),
    _get("folder_flash_other", f"{S}?flash=Hm&flash_cat=weird"),
    _get("object_text", f"{S}/object?key=readme.txt"),
    _get("object_markdown", f"{S}/object?key=notes.md", save={"notes_etag": "etag"}),
    _get("object_image", f"{S}/object?key=logo.png"),
    _get("object_html", f"{S}/object?key=page.html"),
    _get("object_binary", f"{S}/object?key=blob.bin"),
    _get("object_undecodable", f"{S}/object?key=latin1.txt"),
    _get("object_too_large", f"{S}/object?key=big.txt"),
    _get("object_guessed", f"{S}/object?key=untyped.json"),
    _get("object_metadata", f"{S}/object?key=data%2Freport.csv"),
    _get("object_missing", f"{S}/object?key=gone.txt"),
    _get("object_invalid", f"{S}/object?key=a%2F%2Fb"),
    _get("object_empty", f"{S}/object"),
    _get("object_flash", f"{S}/object?key=readme.txt&flash=Saved&flash_cat=success"),
    _get("raw_inline", f"{S}/raw?key=readme.txt"),
    _get("raw_download", f"{S}/raw?key=readme.txt&download=true"),
    _get("raw_html", f"{S}/raw?key=page.html"),
    _get("raw_image", f"{S}/raw?key=logo.png", digest=True),
    _get("raw_nested", f"{S}/raw?key=data%2Freport.csv&download=1"),
    _get("raw_missing", f"{S}/raw?key=gone.txt"),
    _get("raw_invalid", f"{S}/raw?key=..%2Fx"),
    _get("raw_bad_flag", f"{S}/raw?key=readme.txt&download=maybe"),
    _upload("upload_no_csrf", f"{S}/upload", [["prefix", "docs/"]], _file("new")),
    _upload("upload_bad_csrf", f"{S}/upload", [["prefix", "docs/"], ["csrf_token", "wrong"]], _file("new")),
    _post("upload_no_file", f"{S}/upload", [CSRF]),
    _upload("upload_ok", f"{S}/upload", [["prefix", "docs/"], ["name", "new.txt"], CSRF], _file("fresh content")),
    _upload("upload_taken", f"{S}/upload", [["prefix", "docs/"], ["name", "new.txt"], CSRF], _file("again")),
    _upload(
        "upload_overwrite",
        f"{S}/upload",
        [["prefix", "docs/"], ["name", "new.txt"], ["overwrite", "true"], CSRF],
        _file("replaced content"),
    ),
    _upload(
        "upload_own_name",
        f"{S}/upload",
        [["prefix", ""], CSRF],
        _file('{"k": true}', filename="config.json", kind="application/octet-stream"),
    ),
    _upload("upload_subfolders", f"{S}/upload", [["name", " sub/dir/x.txt "], CSRF], _file("nested")),
    _upload("upload_bad_name", f"{S}/upload", [["name", "../x.txt"], CSRF], _file("nope")),
    _upload("upload_too_large", f"{S}/upload", [["name", "huge.txt"], CSRF], _file("y" * 200)),
    _get("object_uploaded", f"{S}/object?key=docs%2Fnew.txt"),
    _get("folder_after_upload", f"{S}?prefix=docs%2F"),
    _upload("replace_no_csrf", f"{S}/object/replace", [["key", "readme.txt"]], _file("r")),
    _upload("replace_ok", f"{S}/object/replace", [["key", "readme.txt"], CSRF], _file("Replaced <body>\n", filename="r.md", kind="application/octet-stream")),
    _upload("replace_missing", f"{S}/object/replace", [["key", "gone.txt"], CSRF], _file("r")),
    _upload("replace_too_large", f"{S}/object/replace", [["key", "readme.txt"], CSRF], _file("z" * 300)),
    _get("object_replaced", f"{S}/object?key=readme.txt"),
    _post("edit_no_csrf", f"{S}/object/edit", [["key", "notes.md"], ["text", "x"]]),
    _post("edit_stale", f"{S}/object/edit", [["key", "notes.md"], ["text", "x"], ["etag", "stale"], CSRF]),
    _post(
        "edit_ok",
        f"{S}/object/edit",
        [["key", "notes.md"], ["text", "# Notes\r\nedited\r\n"], ["etag", "{notes_etag}"], CSRF],
    ),
    _get("object_edited", f"{S}/object?key=notes.md"),
    _post("edit_binary", f"{S}/object/edit", [["key", "blob.bin"], ["text", "x"], CSRF]),
    _post("edit_too_large_object", f"{S}/object/edit", [["key", "big.txt"], ["text", "x"], CSRF]),
    _post("edit_too_long", f"{S}/object/edit", [["key", "notes.md"], ["text", "w" * 80], CSRF]),
    _post("edit_missing", f"{S}/object/edit", [["key", "gone.txt"], ["text", "x"], CSRF]),
    _post("rename_no_csrf", f"{S}/object/rename", [["key", "notes.md"], ["new_key", "archive/notes.md"]]),
    _post("rename_same", f"{S}/object/rename", [["key", "notes.md"], ["new_key", "notes.md"], CSRF]),
    _post("rename_taken", f"{S}/object/rename", [["key", "notes.md"], ["new_key", "readme.txt"], CSRF]),
    _post("rename_invalid", f"{S}/object/rename", [["key", "notes.md"], ["new_key", "a\\b"], CSRF]),
    _post("rename_missing", f"{S}/object/rename", [["key", "gone.txt"], ["new_key", "other.txt"], CSRF]),
    _post("rename_ok", f"{S}/object/rename", [["key", "notes.md"], ["new_key", " /archive/notes.md "], CSRF]),
    _get("object_renamed", f"{S}/object?key=archive%2Fnotes.md"),
    _post("delete_no_csrf", f"{S}/object/delete", [["key", "docs/new.txt"]]),
    _post("delete_bad_csrf", f"{S}/object/delete", [["key", "docs/new.txt"], ["csrf_token", "nope"]]),
    _post("delete_ok", f"{S}/object/delete", [["key", "docs/new.txt"], CSRF]),
    _post("delete_again", f"{S}/object/delete", [["key", "docs/new.txt"], CSRF]),
    _post("delete_invalid", f"{S}/object/delete", [["key", "/x"], CSRF]),
    _get("root_after", S),
]

READ_ONLY_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("root", S, save={"csrf": "csrf_token"}),
    _get("object_text", f"{S}/object?key=readme.txt"),
    _upload("upload_bad_csrf", f"{S}/upload", [["csrf_token", "wrong"]], _file("new")),
    _upload("upload", f"{S}/upload", [CSRF], _file("new")),
    _upload("replace", f"{S}/object/replace", [["key", "readme.txt"], CSRF], _file("r")),
    _post("edit", f"{S}/object/edit", [["key", "readme.txt"], ["text", "x"], CSRF]),
    _post("rename", f"{S}/object/rename", [["key", "readme.txt"], ["new_key", "r.txt"], CSRF]),
    _post("delete", f"{S}/object/delete", [["key", "readme.txt"], CSRF]),
    _get("root_after", S),
]

DENIED_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("dashboard", "/admin/", save={"csrf": "csrf_token"}),
    _get("root", S),
    _get("object", f"{S}/object?key=readme.txt"),
    _get("raw", f"{S}/raw?key=readme.txt"),
    _upload("upload", f"{S}/upload", [CSRF], _file("new")),
    _post("delete", f"{S}/object/delete", [["key", "readme.txt"], CSRF]),
    _post("delete_no_csrf", f"{S}/object/delete", [["key", "readme.txt"]]),
]

SITE: dict[str, Any] = {"title": "Contract Admin", "locale": "en", "theme": None}

ST_SCENARIOS: list[dict[str, Any]] = [
    {"name": "storage", "locale": "en", "cookie_secure": False, "policy": False, "site": SITE, "steps": ST_STEPS},
    {
        "name": "storage_read_only",
        "locale": "en",
        "cookie_secure": False,
        "policy": False,
        "site": SITE,
        "steps": READ_ONLY_STEPS,
    },
    {
        "name": "storage_denied",
        "locale": "en",
        "cookie_secure": False,
        "policy": True,
        "site": SITE,
        "steps": DENIED_STEPS,
    },
]

BROWSERS: dict[str, dict[str, Any]] = {
    "storage": {"label": "files", "page_size": 4, "max_text_bytes": 64, "max_upload_bytes": 128},
    "storage_read_only": {"read_only": True},
    "storage_denied": {},
}
"""The ``StorageBrowserService`` keyword arguments of each scenario."""


async def _record_scenario(scenario: dict[str, Any], hashed: str, directory: pathlib.Path) -> dict[str, Any]:
    """Run one scenario over a freshly seeded store."""
    browser = StorageBrowserService(await _store(directory), **BROWSERS[scenario["name"]])
    extra: dict[str, Any] = {"storage": browser}
    if scenario["name"] == "storage_denied":
        extra["surface_policy"] = _logs_only
        extra["show_logs"] = True
    built = {**scenario, "site": _site_arguments(scenario["site"])}
    return await _run_scenario(
        built,
        hashed,
        tables=ST_TABLES,
        seed_rows=_users_only,
        build_site=_empty_site,
        policy=_policy,
        router_extra=extra,
    )


def record_admin_storage() -> dict[str, Any]:
    """Record the storage browser scenarios."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    scenarios: list[dict[str, Any]] = []
    for scenario in ST_SCENARIOS:
        with tempfile.TemporaryDirectory() as directory:
            result = asyncio.run(_record_scenario(scenario, hashed, pathlib.Path(directory)))
        result["site"] = scenario["site"]
        result["objects"] = OBJECTS
        result["written"] = WRITTEN.isoformat()
        result["browser"] = BROWSERS[scenario["name"]]
        scenarios.append(result)
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": scenarios,
    }
