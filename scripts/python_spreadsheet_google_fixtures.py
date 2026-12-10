"""Record the Python Google Sheets reader for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/spreadsheet_google.json``:

- ``links``: ``google_sheet_export_url`` on share links, edit links, bare
  IDs and malformed input, for both formats, with the URL or the
  ``ValueError``;
- ``csv``: ``csv.reader`` over ``TextIOWrapper(encoding="utf-8-sig",
  newline="")``, as ``read_google_sheet`` parses, on quoting, line-ending
  edge cases, with the records or the ``csv.Error``; ``long_fields``
  the same at the field size limit, recorded by length;
- ``calls``: ``read_google_sheet``, ``read_google_sheet_as``,
  ``download_google_sheet_xlsx`` and ``read_google_sheet_xlsx`` against an
  ``httpx.MockTransport`` that answers each request with a canned status,
  headers and body chunks. Each call records the URLs requested and its
  rows, models, bytes (base64) or error.
"""

from __future__ import annotations

import asyncio
import base64
import csv
import io
from collections.abc import AsyncIterator
from typing import Any

import httpx
from pydantic import BaseModel
from python_spreadsheet_reader_fixtures import SALES_SHEET, TYPES_SHEET, encode, xlsx

from tempest_fastapi_sdk.exceptions.base import AppException
from tempest_fastapi_sdk.spreadsheet import (
    download_google_sheet_xlsx,
    google_sheet_export_url,
    read_google_sheet,
    read_google_sheet_as,
    read_google_sheet_xlsx,
)

SHEET: str = "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit#gid=42"
XLSX: str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"

LINKS: list[str] = [
    "1AbC-_9z",
    "  1AbC-_9z  ",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit#gid=42",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit?gid=7&usp=sharing",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit?usp=sharing#gid=8",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit?gid=&x=1#gid=9",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit?gid=%31%32",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit?gid=12%0A",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit?gid=1+2",
    "https://docs.google.com/spreadsheets/d/1AbC-_9z/edit#gid=abc",
    "https://docs.google.com/spreadsheets/u/1/d/1AbC-_9z/edit",
    "https://docs.google.com/spreadsheets/u/x/d/1AbC-_9z/edit",
    "docs.google.com/spreadsheets/d/1AbC-_9z/edit",
    "http://docs.google.com/spreadsheets/d/1AbC-_9z",
    "HTTPS://DOCS.GOOGLE.COM/spreadsheets/d/1AbC-_9z",
    "https://user@docs.google.com:443/spreadsheets/d/1AbC-_9z/",
    "https://docs.goo\tgle.com/spreadsheets/d/1AbC-_9z",
    "https://docs.google.com/spreadsheets/d/e/2PACX-abc/pubhtml",
    "https://docs.google.com/spreadsheets/d/",
    "https://docs.google.com/spreadsheets/d/abc.def/edit",
    "https://docs.google.com.evil.example/spreadsheets/d/1AbC-_9z",
    "https://evil.example/spreadsheets/d/1AbC-_9z",
    "ftp://docs.google.com/spreadsheets/d/1AbC-_9z",
    "https://[docs.google.com/spreadsheets/d/1AbC-_9z",
    "not a link",
    "",
]

CSV_TEXTS: list[bytes] = [
    b"a,b,c\r\n1,2,3\r\n",
    b"\xef\xbb\xbfnome,valor\n\"Silva, Jo\xc3\xa3o\",\"1.234,56\"\n",
    b'a,"multi\r\nline",c\nx,y,z',
    b'a"b,c\n',
    b'"a"b,c\n',
    b'"a""b",c\n',
    b'"unterminated,c\nnext',
    b"a,b,\n,,\n\n\r\nend",
    b"one\rtwo\rthree",
    b"trailing",
    b"",
    b'"",x\n',
]

LONG_FIELDS: list[int] = [131_072, 131_073]
"""Fields of ``n`` times ``a`` then a newline: at and past the field limit.
Recorded by length, so the fixture does not hold the text."""

CSV_BODY: bytes = (
    b"\xef\xbb\xbfproduto,total,quantidade,extra\r\n"
    b"Caf\xc3\xa9,12.5,2,x\r\n"
    b",,,\r\n"
    b"P\xc3\xa3o,3\r\n"
    b'"Leite, integral",4.25,1,y,z\r\n'
)

ERRORS_BODY: bytes = b"produto,total\nLeite,4\n\nQueijo,abc\n"
MISSING_BODY: bytes = b"produto,total\n,1\n"


class Sale(BaseModel):
    """The row schema of ``read_google_sheet_as``; ``Sale`` in the Rust test."""

    produto: str
    total: float
    quantidade: int = 0


class Chunks(httpx.AsyncByteStream):
    """A body sent in the given chunks, as the Rust fake sends it."""

    def __init__(self, chunks: list[bytes]) -> None:
        """Keep the chunks."""
        self.chunks: list[bytes] = chunks

    async def __aiter__(self) -> AsyncIterator[bytes]:
        """Yield each chunk."""
        for chunk in self.chunks:
            yield chunk


def answer(status: int, content_type: str | None, chunks: list[bytes], length: str | None = None) -> dict[str, Any]:
    """A canned answer: status, headers and body chunks (base64)."""
    headers: dict[str, str] = {}
    if content_type is not None:
        headers["content-type"] = content_type
    if length is not None:
        headers["content-length"] = length
    return {"status": status, "headers": headers, "chunks": [base64.b64encode(chunk).decode() for chunk in chunks]}


WORKBOOK: bytes = xlsx([("Vendas", SALES_SHEET), ("Tipos", TYPES_SHEET)])

CALLS: list[dict[str, Any]] = [
    {"call": "read_google_sheet", "url": SHEET, "answer": answer(200, "text/csv; charset=utf-8", [CSV_BODY[:20], CSV_BODY[20:]])},
    {"call": "read_google_sheet", "url": "1AbC-_9z", "answer": answer(200, " Text/CSV ", [CSV_BODY])},
    {"call": "read_google_sheet", "url": SHEET, "answer": answer(200, "text/html; charset=utf-8", [b"<html>sign in</html>"])},
    {"call": "read_google_sheet", "url": SHEET, "answer": answer(404, "text/csv", [b"nope"])},
    {"call": "read_google_sheet", "url": SHEET, "answer": answer(200, None, [CSV_BODY])},
    {"call": "read_google_sheet", "url": SHEET, "max_bytes": 50, "answer": answer(200, "text/csv", [CSV_BODY], length="999")},
    {"call": "read_google_sheet", "url": SHEET, "max_bytes": 50, "answer": answer(200, "text/csv", [CSV_BODY[:30], CSV_BODY[30:60], CSV_BODY[60:]], length="1x")},
    {"call": "read_google_sheet", "url": SHEET, "max_bytes": 1000, "answer": answer(200, "text/csv", [CSV_BODY], length="10")},
    {"call": "read_google_sheet", "url": SHEET, "max_bytes": None, "answer": answer(200, "text/csv", [CSV_BODY[:5], CSV_BODY[5:]])},
    {"call": "read_google_sheet", "url": SHEET, "max_rows": 1, "answer": answer(200, "text/csv", [CSV_BODY])},
    {"call": "read_google_sheet", "url": SHEET, "max_rows": 0, "answer": answer(200, "text/csv", [CSV_BODY])},
    {"call": "read_google_sheet", "url": SHEET, "max_bytes": 0, "answer": answer(200, "text/csv", [CSV_BODY])},
    {"call": "read_google_sheet", "url": "https://evil.example/x", "answer": answer(200, "text/csv", [CSV_BODY])},
    {"call": "read_google_sheet", "url": SHEET, "answer": answer(200, "text/csv", [b""])},
    {"call": "read_google_sheet_as", "url": SHEET, "answer": answer(200, "text/csv", [CSV_BODY])},
    {"call": "read_google_sheet_as", "url": SHEET, "omit_blank": False, "answer": answer(200, "text/csv", [CSV_BODY])},
    {"call": "read_google_sheet_as", "url": SHEET, "answer": answer(200, "text/csv", [ERRORS_BODY])},
    {"call": "read_google_sheet_as", "url": SHEET, "answer": answer(200, "text/csv", [MISSING_BODY])},
    {"call": "download_google_sheet_xlsx", "url": SHEET, "answer": answer(200, XLSX, [WORKBOOK[:100], WORKBOOK[100:]])},
    {"call": "download_google_sheet_xlsx", "url": SHEET, "max_bytes": 100, "answer": answer(200, XLSX, [WORKBOOK])},
    {"call": "download_google_sheet_xlsx", "url": SHEET, "answer": answer(200, "text/csv", [WORKBOOK])},
    {"call": "read_google_sheet_xlsx", "url": SHEET, "answer": answer(200, XLSX, [WORKBOOK])},
    {"call": "read_google_sheet_xlsx", "url": SHEET, "max_rows": 1, "answer": answer(200, XLSX, [WORKBOOK])},
    {"call": "read_google_sheet_xlsx", "url": SHEET, "answer": answer(200, XLSX, [b"not a workbook"])},
    {"call": "read_google_sheet_xlsx", "url": SHEET, "max_compression_ratio": 0.0, "answer": answer(200, XLSX, [WORKBOOK])},
]


def link_outcome(url: str, export_format: str) -> dict[str, Any]:
    """The export URL of ``url`` or its ``ValueError``."""
    try:
        return {"url": google_sheet_export_url(url, export_format=export_format)}
    except ValueError as error:
        return {"value_error": str(error)}


def csv_outcome(body: bytes) -> dict[str, Any]:
    """The records ``read_google_sheet`` would parse from ``body``."""
    stream: io.TextIOWrapper = io.TextIOWrapper(io.BytesIO(body), encoding="utf-8-sig", newline="")
    try:
        return {"records": list(csv.reader(stream))}
    except csv.Error as error:
        return {"csv_error": str(error)}


def long_outcome(length: int) -> dict[str, Any]:
    """``csv_outcome`` of a ``length``-character field, records as lengths."""
    outcome: dict[str, Any] = csv_outcome(b"a" * length + b"\n")
    if "records" in outcome:
        return {"lengths": [[len(field) for field in record] for record in outcome["records"]]}
    return outcome


def error_outcome(error: AppException) -> dict[str, Any]:
    """An ``AppException`` as the Rust test reads ``AppError``."""
    details: dict[str, Any] = dict(error.details)
    if "reason" in details:
        details["reason"] = "<reason>"
    return {
        "error": {
            "status": error.status_code,
            "code": error.code,
            "message": error.message,
            "details": details,
            "message_params": {key: str(value) for key, value in (error.message_params or {}).items()},
        }
    }


async def run(call: dict[str, Any]) -> dict[str, Any]:
    """Make ``call`` against its canned answer; record requests and outcome."""
    requested: list[str] = []
    canned: dict[str, Any] = call["answer"]

    def handler(request: httpx.Request) -> httpx.Response:
        requested.append(str(request.url))
        chunks: list[bytes] = [base64.b64decode(chunk) for chunk in canned["chunks"]]
        return httpx.Response(canned["status"], headers=canned["headers"], stream=Chunks(chunks))

    limits: dict[str, Any] = {
        key: call[key]
        for key in ("max_bytes", "max_rows", "max_uncompressed_bytes", "max_compression_ratio")
        if key in call
    }
    outcome: dict[str, Any]
    async with httpx.AsyncClient(transport=httpx.MockTransport(handler)) as client:
        try:
            if call["call"] == "read_google_sheet":
                rows = await read_google_sheet(call["url"], client=client, **limits)
                outcome = {"rows": [list(row.items()) for row in rows]}
            elif call["call"] == "read_google_sheet_as":
                models = await read_google_sheet_as(
                    call["url"], Sale, client=client, omit_blank=call.get("omit_blank", True), **limits
                )
                outcome = {"models": [model.model_dump() for model in models]}
            elif call["call"] == "download_google_sheet_xlsx":
                body: bytes = await download_google_sheet_xlsx(call["url"], client=client, **limits)
                outcome = {"bytes": base64.b64encode(body).decode()}
            else:
                sheets = await read_google_sheet_xlsx(call["url"], client=client, **limits)
                outcome = {
                    "sheets": [
                        [title, [[[key, encode(value)] for key, value in row.items()] for row in rows]]
                        for title, rows in sheets.items()
                    ]
                }
        except AppException as error:
            outcome = error_outcome(error)
        except ValueError as error:
            outcome = {"value_error": str(error)}
    return {"requested": requested, **outcome}


async def record_calls() -> list[dict[str, Any]]:
    """Every call, in order."""
    return [{**call, **(await run(call))} for call in CALLS]


def record_spreadsheet_google() -> dict[str, Any]:
    """The links, the CSV records and the calls."""
    return {
        "links": [
            {"input": url, "format": export_format, **link_outcome(url, export_format)}
            for url in LINKS
            for export_format in ("csv", "xlsx")
        ],
        "csv": [{"body": base64.b64encode(body).decode(), **csv_outcome(body)} for body in CSV_TEXTS],
        "long_fields": [{"length": length, **long_outcome(length)} for length in LONG_FIELDS],
        "calls": asyncio.run(record_calls()),
    }
