"""Record the Python admin ``.xlsx`` import for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/admin_import_xlsx.json``.

The site, the model and the seed are the CSV import's (``im_items`` under a
row scope, ``title`` unique). The workbooks are written here with openpyxl
and rewritten with pinned ZIP timestamps and document dates, so recording
twice gives the same bytes; each upload carries its workbook base64-encoded
in the step (``_multipart`` decodes it). The steps cover the upload page
with ``.xlsx`` accepted, a clean workbook whose cells are text, integers, a
whole float, a date, a time, a duration, a boolean, a blank row and a column
the import ignores, a workbook with refused rows (an empty cell, a
fractional float), formulas without a cached value (more than the five the
message names, plus one in a column without a header), a workbook with
only its header, a corrupt file, one past the decompressed-size limit, the
commit of the clean preview and the list after it. The clean preview is
marked ``payload_varies``, as in the CSV scenario.
"""

from __future__ import annotations

import asyncio
import base64
import datetime
import io
import re
import zipfile
from typing import Any

import bcrypt
import openpyxl

from python_admin_fixtures import (
    MFA_SECRET,
    PASSWORD,
    SECRET_KEY,
    BCRYPT_SALT,
    _get,
    _login,
    _post,
    _run_scenario,
    _site_arguments,
    _upload,
)
from python_admin_import_fixtures import (
    IM_TABLES,
    _build_im_site,
    _im_seed,
    _policy,
)

ZIP_TIME: tuple[int, int, int, int, int, int] = (2026, 1, 1, 0, 0, 0)
"""The timestamp every member of a recorded workbook carries."""

CORE_DATE: str = "2026-01-01T00:00:00Z"
"""The created and modified dates written into ``docProps/core.xml``."""

PADDING_BYTES: int = 17 * 1024 * 1024
"""Zeros of the padding member: past the import's 16 MiB decompressed cap."""

XLSX_KIND: str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"


def _pinned(raw: bytes, extra: dict[str, bytes] | None = None) -> bytes:
    """Rewrite a workbook with fixed member timestamps and document dates.

    Args:
        raw (bytes): The workbook openpyxl saved.
        extra (dict[str, bytes] | None): Members to add, by name.

    Returns:
        bytes: The same workbook, byte-for-byte reproducible.
    """
    out = io.BytesIO()
    with zipfile.ZipFile(io.BytesIO(raw)) as source, zipfile.ZipFile(out, "w") as target:
        members = [(info.filename, source.read(info)) for info in source.infolist()]
        members.extend((extra or {}).items())
        for name, data in members:
            if name == "docProps/core.xml":
                data = re.sub(
                    rb"(<dcterms:(created|modified)[^>]*>)[^<]*",
                    rb"\g<1>" + CORE_DATE.encode(),
                    data,
                )
            info = zipfile.ZipInfo(name, date_time=ZIP_TIME)
            info.compress_type = zipfile.ZIP_DEFLATED
            target.writestr(info, data)
    return out.getvalue()


def _workbook(rows: list[list[Any]], extra: dict[str, bytes] | None = None) -> bytes:
    """One sheet holding ``rows``, header first, pinned with :func:`_pinned`.

    Args:
        rows (list[list[Any]]): Cell values per row; ``None`` leaves a row
            or a cell empty.
        extra (dict[str, bytes] | None): Members to add to the archive.

    Returns:
        bytes: The ``.xlsx`` file.
    """
    workbook = openpyxl.Workbook()
    sheet = workbook.active
    sheet.title = "rows"
    for index, values in enumerate(rows, start=1):
        for column, value in enumerate(values, start=1):
            if value is not None:
                sheet.cell(row=index, column=column, value=value)
    buffer = io.BytesIO()
    workbook.save(buffer)
    return _pinned(buffer.getvalue(), extra)


HEADER: list[str] = ["title", "qty", "owner", "note"]

CLEAN: bytes = _workbook(
    [
        HEADER,
        ["Alpha", 1, "ana@example.com", "ignored"],
        ["Beta", 2.0, "ana@example.com", None],
        [datetime.datetime(2026, 1, 15), 3, "ana@example.com", None],
        [None, None, None, None],
        [datetime.time(9, 30), 4, "ana@example.com", None],
        [datetime.timedelta(days=1, hours=2), 5, "ana@example.com", None],
        [True, 6, "ana@example.com", None],
        ["Pi 3.25", 7, "ana@example.com", 3.25],
    ]
)

REFUSED: bytes = _workbook(
    [
        HEADER[:3],
        ["Gamma", None, "ana@example.com"],
        ["Delta", 2.5, "ana@example.com"],
        ["Epsilon", 8, "ana@example.com"],
    ]
)

FORMULAS: bytes = _workbook(
    [
        HEADER[:3],
        *[[f"F{index}", "=1+1", "ana@example.com", None, "=2+2"] for index in range(6)],
    ]
)

HEADER_ONLY: bytes = _workbook([HEADER[:3]])

TOO_LARGE: bytes = _workbook(
    [HEADER[:3], ["Big", 1, "ana@example.com"]],
    extra={"xl/media/padding.bin": bytes(PADDING_BYTES)},
)

CORRUPT: bytes = b"PK\x03\x04 this is not a workbook"

IMPORT: str = "/admin/m/im_items/import"
CSRF: list[list[str]] = [["csrf_token", "{csrf}"]]


def _xlsx(name: str, raw: bytes) -> list[list[Any]]:
    """One ``.xlsx`` in the ``file`` field, base64 in the step."""
    return [["file", name, XLSX_KIND, {"base64": base64.b64encode(raw).decode()}]]


XLSX_STEPS: list[dict[str, Any]] = [
    _get("login_form", "/admin/login", save={"login_csrf": "csrf_token"}),
    _login("login_ok", "ana@example.com"),
    _get("list", "/admin/m/im_items/", save={"csrf": "csrf_token"}),
    _get("import_form", IMPORT),
    _upload("refused", IMPORT, CSRF, _xlsx("refused.xlsx", REFUSED)),
    _upload("formulas", IMPORT, CSRF, _xlsx("formulas.xlsx", FORMULAS)),
    _upload("header_only", IMPORT, CSRF, _xlsx("header.xlsx", HEADER_ONLY)),
    _upload("corrupt", IMPORT, CSRF, _xlsx("corrupt.xlsx", CORRUPT)),
    _upload("too_large", IMPORT, CSRF, _xlsx("large.xlsx", TOO_LARGE)),
    _upload(
        "clean",
        IMPORT,
        CSRF,
        _xlsx("upload.bin", CLEAN),
        save={"payload": "payload", "nonce": "submission_nonce"},
    ),
    _post(
        "confirm",
        f"{IMPORT}/confirm",
        [*CSRF, ["payload", "{payload}"], ["submission_nonce", "{nonce}"]],
    ),
    _get("list_after", "/admin/m/im_items/"),
]

XLSX_SCENARIO: dict[str, Any] = {
    "name": "import_xlsx",
    "locale": "en",
    "cookie_secure": False,
    "policy": True,
    "site": {"title": "Contract Admin", "locale": "en", "theme": None},
    "steps": XLSX_STEPS,
}


def record_admin_import_xlsx() -> dict[str, Any]:
    """Record the ``.xlsx`` import scenario."""
    hashed = bcrypt.hashpw(PASSWORD.encode(), BCRYPT_SALT).decode()
    built = {**XLSX_SCENARIO, "site": _site_arguments(XLSX_SCENARIO["site"])}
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
    result["site"] = XLSX_SCENARIO["site"]
    for step in result["steps"]:
        if step["name"] == "clean":
            step["payload_varies"] = True
    return {
        "secret_key": SECRET_KEY,
        "password": PASSWORD,
        "mfa_secret": MFA_SECRET,
        "scenarios": [result],
    }
