"""Record the Python tus server for the Rust ``storage::tus`` contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/storage_tus.json``. Four parts:

- ``models``: ``parse_upload_metadata``, ``encode_upload_metadata``,
  ``sanitize_upload_filename``, ``http_date``, ``valid_upload_id`` and the
  ``TusUpload`` record round trip;
- ``exceptions``: the envelope of every tus exception, raised in a FastAPI app;
- ``local``: every request of :data:`SCRIPT` to ``make_tus_router`` over two
  ``LocalTusStore`` directories (one router with an owner, one anonymous),
  with status, every response header and the body, the files of both
  directories after the step and the ``on_complete`` calls it made;
- ``s3``: the same kind of script over ``S3TusStore`` on the disposable MinIO
  of ``scripts/with_minio.sh``, with every object of the bucket after each
  step.

The clock is scripted (``CLOCK``) and upload ids come from a counter, so the
recording reproduces byte for byte.
"""

import asyncio
import base64
import hashlib
import io
import logging
import os
import pathlib
import tempfile
from collections.abc import Iterator
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest import mock

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import ConflictException, UnauthorizedException, register_exception_handlers
from tempest_fastapi_sdk.exceptions import tus as tus_exceptions
from tempest_fastapi_sdk.storage import AsyncMinIOClient
from tempest_fastapi_sdk.storage.tus import (
    LocalTusStore,
    S3TusStore,
    TusStore,
    TusUpload,
    encode_upload_metadata,
    http_date,
    make_tus_router,
    parse_upload_metadata,
    sanitize_upload_filename,
    valid_upload_id,
)

NOW: datetime = datetime(2026, 1, 2, 3, 4, 5, 678901, tzinfo=UTC)
"""Instant the script starts at."""

CLOCK: list[datetime] = [NOW]
"""The scripted "now" every patched ``datetime.now`` returns."""

BUCKET: str = "tus-fixture"
"""Bucket of the S3 part, created and removed by the recorder."""

V: dict[str, str] = {"Tus-Resumable": "1.0.0"}
"""The version header every valid request carries."""


class FrozenDatetime(datetime):
    """``datetime`` whose ``now`` is the scripted :data:`CLOCK`."""

    @classmethod
    def now(cls, tz: Any = None) -> "FrozenDatetime":  # type: ignore[override]
        """Return the scripted instant.

        Args:
            tz (Any): Ignored; the instant is UTC.

        Returns:
            FrozenDatetime: ``CLOCK[0]``.
        """
        return cls.fromtimestamp(CLOCK[0].timestamp(), UTC)


def counter_ids() -> Iterator[str]:
    """Yield deterministic upload ids, 32 URL-safe characters each.

    Yields:
        str: ``tusupload`` plus a zero-padded counter.
    """
    number = 0
    while True:
        number += 1
        yield f"tusupload{number:023d}"


@contextmanager
def scripted() -> Iterator[None]:
    """Freeze the clocks the tus modules read and number the upload ids.

    Yields:
        None: While the patches hold.
    """
    ids = counter_ids()
    with (
        mock.patch("tempest_fastapi_sdk.storage.tus.router.datetime", FrozenDatetime),
        mock.patch("tempest_fastapi_sdk.storage.tus.models.datetime", FrozenDatetime),
        mock.patch("tempest_fastapi_sdk.storage.tus.router.secrets.token_urlsafe", lambda _n: next(ids)),
    ):
        yield


def b64(text: str) -> str:
    """Standard base64 of UTF-8 text.

    Args:
        text (str): The value.

    Returns:
        str: Its base64.
    """
    return base64.b64encode(text.encode()).decode()


def failure(call: Any) -> dict[str, Any]:
    """Run ``call`` and record its value or its error.

    Args:
        call (Any): A zero-argument callable.

    Returns:
        dict[str, Any]: ``{"ok": value}`` or ``{"error": type, "message": str}``.
    """
    try:
        return {"ok": call()}
    except Exception as exc:  # noqa: BLE001
        details = getattr(exc, "details", None)
        return {"error": type(exc).__name__, "message": str(exc), "details": details}


METADATA_CASES: list[str | None] = [
    None,
    "",
    "   ",
    f"filename {b64('report.pdf')}",
    f"filename {b64('relatório.pdf')},filetype {b64('application/pdf')}",
    "flag",
    "flag ",
    f" filename {b64('a')} , name {b64('b')} ",
    f"filename {b64('a')},filename {b64('b')}",
    "filename !!!",
    "filename YQ",
    "filename YQ=",
    "filename YQ===",
    "filename Y Q==",
    "filename /w==",
    f"a {b64('x')},,b {b64('y')}",
    ",",
    f"bad\tkey {b64('x')}",
    "k a+b/",
    "k YWJj",
    "k YWJjZA==",
    "k YW\u00e9=",
    f"k {b64('')}",
]

FILENAME_CASES: list[str | None] = [
    None,
    "",
    "report.pdf",
    "../../etc/passwd",
    "C:\\Users\\x\\file.txt",
    "dir/",
    "...hidden",
    ". . .",
    "  spaced name (1).txt  ",
    "Cafe\u0301.txt",
    "relatório final.pdf",
    "a\r\nb.txt",
    "x;rm -rf *.sh",
    "日本語ファイル.png",
    "emoji😀.png",
    "a" * 300 + ".txt",
    "<script>",
    "١٢٣.txt",
    "½.txt",
    "\u2028line.txt",
    "ǅungla.txt",
    "\u0915\u093f\u0924\u093e\u092c.pdf",
]

ID_CASES: list[str] = [
    "tusupload00000000000000000000001",
    "a" * 15,
    "a" * 16,
    "a" * 128,
    "a" * 129,
    "abc_DEF-123456789",
    "../../../etc/passwd",
    "aaaaaaaaaaaaaaaa.json",
    "aaaaaaaaaaaaaaaa\n",
    "ááááááááááááááááá",
    "",
]


def record_models() -> dict[str, Any]:
    """Record the pure functions and the record round trip.

    Returns:
        dict[str, Any]: One list per function.
    """
    upload = TusUpload(
        id="tusupload00000000000000000000001",
        length=50,
        offset=20,
        metadata={"filename": "relatório \"final\".pdf", "name": "x\ny"},
        owner="alice",
        created_at=NOW,
        expires_at=NOW + timedelta(hours=24),
        idempotency_digest=hashlib.sha256(b"alice\x00k1").hexdigest(),
        notified=False,
    )
    bare = TusUpload(id="tusupload00000000000000000000002", length=0, created_at=datetime(2026, 1, 2, tzinfo=UTC))
    foreign = '{"id": "tusupload00000000000000000000003", "length": 7, "offset": 3, "created_at": "2026-01-02T03:04:05.5+00:00", "expires_at": "2026-01-03T03:04:05Z"}'
    rebuilt = TusUpload.from_json(foreign)
    return {
        "metadata": [{"header": header, "result": failure(lambda h=header: parse_upload_metadata(h))} for header in METADATA_CASES],
        "encode": [
            {"metadata": metadata, "header": encode_upload_metadata(metadata)}
            for metadata in [{}, {"filename": "a.pdf"}, {"flag": "", "name": "relatório"}]
        ],
        "filenames": [{"name": name, "result": sanitize_upload_filename(name)} for name in FILENAME_CASES],
        "ids": [{"id": upload_id, "valid": valid_upload_id(upload_id)} for upload_id in ID_CASES],
        "http_date": [
            {"moment": moment.isoformat(), "header": http_date(moment)}
            for moment in [NOW, datetime(2026, 6, 25, 16, 0, tzinfo=UTC), datetime(2026, 1, 1, 21, 0, tzinfo=UTC) + timedelta(hours=3)]
        ],
        "records": [
            {"json": upload.to_json(), "filename": upload.filename, "completed": upload.completed},
            {"json": bare.to_json(), "filename": bare.filename, "completed": bare.completed},
            {"foreign": foreign, "json": rebuilt.to_json(), "completed": rebuilt.completed},
        ],
        "expiry": [
            {"offset": 0, "length": 5, "expires_at": "2026-01-02T00:00:00+00:00", "now": now, "expired": TusUpload(
                id="x" * 16, length=5, expires_at=datetime(2026, 1, 2, tzinfo=UTC)).is_expired(datetime.fromisoformat(now))}
            for now in ["2026-01-01T23:59:59.999999+00:00", "2026-01-02T00:00:00+00:00"]
        ],
    }


def record_exceptions() -> list[dict[str, Any]]:
    """Raise every tus exception with its documented ``details_example``.

    Returns:
        list[dict[str, Any]]: Name, status and raw body.
    """
    app = FastAPI()
    register_exception_handlers(app)
    names = sorted(tus_exceptions.__all__)
    for name in names:
        exception_class = getattr(tus_exceptions, name)

        def endpoint(cls: Any = exception_class) -> None:
            raise cls(details=dict(getattr(cls, "details_example", {})))

        app.add_api_route(f"/{name}", endpoint)
    client = TestClient(app)
    return [
        {"name": name, "status": (response := client.get(f"/{name}")).status_code, "body": response.text}
        for name in names
    ]


async def current_user_id(x_user: str | None = Header(default=None)) -> str:
    """Resolve the caller from ``X-User``; absent answers ``401``.

    Args:
        x_user (str | None): The header.

    Returns:
        str: The caller id.

    Raises:
        UnauthorizedException: Without the header.
    """
    if x_user is None:
        raise UnauthorizedException()
    return x_user


CALLS: list[dict[str, Any]] = []
"""The ``on_complete`` calls of the current step."""


async def on_complete(upload: TusUpload, store: TusStore) -> None:
    """Record the call and act on the ``mode`` metadata.

    Args:
        upload (TusUpload): The complete upload.
        store (TusStore): Its store.

    Raises:
        RuntimeError: For ``mode`` ``fail``.
        ConflictException: For ``mode`` ``refuse``.
    """
    data = b"".join([block async for block in store.stream(upload.id, chunk_size=7)])
    CALLS.append({"id": upload.id, "offset": upload.offset, "notified": upload.notified, "filename": upload.filename, "data": data.decode("latin-1")})
    mode = upload.metadata.get("mode")
    if mode == "fail":
        raise RuntimeError("boom")
    if mode == "refuse":
        raise ConflictException("Refused by the service")
    if mode == "delete":
        await store.delete(upload.id)


def owner(name: str) -> dict[str, str]:
    """Headers of a versioned request by ``name``.

    Args:
        name (str): The caller.

    Returns:
        dict[str, str]: ``Tus-Resumable`` and ``X-User``.
    """
    return {**V, "X-User": name}


def patch(name: str, offset: int | str, extra: dict[str, str] | None = None) -> dict[str, str]:
    """Headers of a chunk ``PATCH`` by ``name``.

    Args:
        name (str): The caller.
        offset (int | str): ``Upload-Offset``.
        extra (dict[str, str] | None): More headers.

    Returns:
        dict[str, str]: The headers.
    """
    return {**owner(name), "Content-Type": "application/offset+octet-stream", "Upload-Offset": str(offset), **(extra or {})}


def body(size: int, seed: int = 1) -> str:
    """A deterministic ASCII chunk.

    Args:
        size (int): Bytes.
        seed (int): Shift of the pattern.

    Returns:
        str: ``size`` letters.
    """
    return "".join(chr(97 + (index * 7 + seed) % 26) for index in range(size))


U = "/api/uploads"
A = "/anon"
ID = "tusupload{:023d}"


def up(number: int, prefix: str = U) -> str:
    """URL of the ``number``-th created upload.

    Args:
        number (int): Creation order.
        prefix (str): Router prefix.

    Returns:
        str: The upload URL.
    """
    return f"{prefix}/{ID.format(number)}"


def local_script() -> list[dict[str, Any]]:
    """The requests and actions of the local part, in order.

    Returns:
        list[dict[str, Any]]: Steps.
    """
    meta = f"filename {b64('Relatório ../../x.pdf')},name {b64('other.pdf')}"
    return [
        {"name": "post no version", "method": "POST", "url": U, "headers": {"X-User": "alice", "Upload-Length": "5"}},
        {"name": "post no user", "method": "POST", "url": U, "headers": {**V, "Upload-Length": "5"}},
        {"name": "post old version", "method": "POST", "url": U, "headers": {"Tus-Resumable": "0.2.2", "X-User": "alice", "Upload-Length": "5"}},
        {"name": "post no length", "method": "POST", "url": U, "headers": owner("alice")},
        *[{"name": f"post length {value}", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": value}}
          for value in ["-1", "1e3", "+5", "", "0x10", "5.0", "1" * 21]],
        {"name": "post too large", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "101"}},
        {"name": "post 20 digits", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "9" * 20}},
        {"name": "post bad metadata", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "5", "Upload-Metadata": "filename !!!"}},
        {"name": "post 1", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "50", "Upload-Metadata": meta}},
        {"name": "head 1", "method": "HEAD", "url": up(1), "headers": owner("alice")},
        {"name": "head 1 other owner", "method": "HEAD", "url": up(1), "headers": owner("bob")},
        {"name": "head 1 no version", "method": "HEAD", "url": up(1), "headers": {"X-User": "alice"}},
        {"name": "head unknown", "method": "HEAD", "url": up(99), "headers": owner("alice")},
        {"name": "head malformed id", "method": "HEAD", "url": f"{U}/short", "headers": owner("alice")},
        {"name": "head dotted id", "method": "HEAD", "url": f"{U}/aaaaaaaaaaaaaaaa.json", "headers": owner("alice")},
        {"name": "patch no version", "method": "PATCH", "url": up(1), "headers": {"X-User": "alice", "Content-Type": "application/offset+octet-stream", "Upload-Offset": "0"}, "body": "x"},
        {"name": "patch wrong type", "method": "PATCH", "url": up(1), "headers": {**owner("alice"), "Content-Type": "application/octet-stream", "Upload-Offset": "0"}, "body": "x"},
        {"name": "patch no type", "method": "PATCH", "url": up(1), "headers": {**owner("alice"), "Upload-Offset": "0"}, "body": "x"},
        {"name": "patch type params", "method": "PATCH", "url": up(1), "headers": patch("alice", 0, {"Content-Type": " Application/Offset+Octet-Stream ; x=1"}), "body": ""},
        {"name": "patch no offset", "method": "PATCH", "url": up(1), "headers": {**owner("alice"), "Content-Type": "application/offset+octet-stream"}, "body": "x"},
        {"name": "patch bad offset", "method": "PATCH", "url": up(1), "headers": patch("alice", "-1"), "body": "x"},
        {"name": "patch other owner", "method": "PATCH", "url": up(1), "headers": patch("bob", 0), "body": "x"},
        {"name": "patch offset mismatch", "method": "PATCH", "url": up(1), "headers": patch("alice", 5), "body": "x"},
        {"name": "patch over chunk max", "method": "PATCH", "url": up(1), "headers": patch("alice", 0), "body": body(33)},
        {"name": "patch declared over max", "method": "PATCH", "url": up(1), "headers": patch("alice", 0, {"Content-Length": "40"}), "body": body(40)},
        {"name": "patch streamed over max", "method": "PATCH", "url": up(1), "headers": patch("alice", 0), "chunks": [body(20), body(20, 3)]},
        {"name": "patch streamed one over", "method": "PATCH", "url": up(1), "headers": patch("alice", 0), "chunks": [body(16), body(17, 3)]},
        {"advance": 3600},
        {"name": "patch 1 first", "method": "PATCH", "url": up(1), "headers": patch("alice", 0), "chunks": [body(16), body(16, 3)]},
        {"advance": 60},
        {"name": "patch 1 empty", "method": "PATCH", "url": up(1), "headers": patch("alice", 32), "body": ""},
        {"name": "patch 1 past length", "method": "PATCH", "url": up(1), "headers": patch("alice", 32), "body": body(19, 2)},
        {"name": "patch 1 last", "method": "PATCH", "url": up(1), "headers": patch("alice", 32), "chunks": [body(8, 2), body(10, 4)]},
        {"name": "head 1 complete", "method": "HEAD", "url": up(1), "headers": owner("alice")},
        {"name": "patch 1 complete", "method": "PATCH", "url": up(1), "headers": patch("alice", 50), "body": "x"},
        {"name": "post key", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "10", "Idempotency-Key": "k1"}},
        {"name": "post key replay", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "10", "Idempotency-Key": "k1", "Upload-Metadata": f"filename {b64('ignored')}"}},
        {"name": "post key other length", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "11", "Idempotency-Key": "k1"}},
        {"name": "post key other owner", "method": "POST", "url": U, "headers": {**owner("bob"), "Upload-Length": "10", "Idempotency-Key": "k1"}},
        {"name": "post empty key", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "10", "Idempotency-Key": ""}},
        {"name": "post 5", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "10"}},
        {"name": "post quota uploads", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "10"}},
        {"name": "post quota zero length", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "0", "Upload-Metadata": f"filename {b64('empty.txt')}"}},
        {"name": "post bob big", "method": "POST", "url": U, "headers": {**owner("bob"), "Upload-Length": "100"}},
        {"name": "post quota bytes", "method": "POST", "url": U, "headers": {**owner("bob"), "Upload-Length": "50"}},
        {"name": "post fail", "method": "POST", "url": U, "headers": {**owner("carol"), "Upload-Length": "3", "Upload-Metadata": f"mode {b64('fail')}"}},
        {"name": "patch fail", "method": "PATCH", "url": up(8), "headers": patch("carol", 0), "body": "abc"},
        {"name": "head fail", "method": "HEAD", "url": up(8), "headers": owner("carol")},
        {"name": "post refuse", "method": "POST", "url": U, "headers": {**owner("carol"), "Upload-Length": "3", "Upload-Metadata": f"mode {b64('refuse')}"}},
        {"name": "patch refuse", "method": "PATCH", "url": up(9), "headers": patch("carol", 0), "body": "def"},
        {"name": "post delete", "method": "POST", "url": U, "headers": {**owner("carol"), "Upload-Length": "3", "Upload-Metadata": f"mode {b64('delete')}"}},
        {"name": "patch delete", "method": "PATCH", "url": up(10), "headers": patch("carol", 0), "body": "ghi"},
        {"name": "head deleted", "method": "HEAD", "url": up(10), "headers": owner("carol")},
        {"name": "delete other owner", "method": "DELETE", "url": up(2), "headers": owner("bob")},
        {"name": "delete no version", "method": "DELETE", "url": up(2), "headers": {"X-User": "alice"}},
        {"name": "delete unknown", "method": "DELETE", "url": up(99), "headers": owner("alice")},
        {"advance": 86400},
        {"name": "head expired", "method": "HEAD", "url": up(2), "headers": owner("alice")},
        {"name": "patch expired", "method": "PATCH", "url": up(2), "headers": patch("alice", 0), "body": "x"},
        {"name": "post key after expiry", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "10", "Idempotency-Key": "k1"}},
        {"name": "delete expired", "method": "DELETE", "url": up(3), "headers": owner("bob")},
        {"purge": "owner"},
        {"name": "head purged", "method": "HEAD", "url": up(4), "headers": owner("alice")},
        {"name": "head complete survives", "method": "HEAD", "url": up(1), "headers": owner("alice")},
        {"name": "delete complete", "method": "DELETE", "url": up(1), "headers": owner("alice")},
        {"name": "anon post", "method": "POST", "url": A, "headers": {**V, "Upload-Length": "5", "Idempotency-Key": "k1"}},
        {"name": "anon post same key", "method": "POST", "url": A, "headers": {**V, "Upload-Length": "5", "Idempotency-Key": "k1"}},
        {"name": "anon head", "method": "HEAD", "url": up(12, A), "headers": V},
        {"name": "anon head with user", "method": "HEAD", "url": up(12, A), "headers": owner("alice")},
        {"name": "anon patch", "method": "PATCH", "url": up(12, A), "headers": {**V, "Content-Type": "application/offset+octet-stream", "Upload-Offset": "0"}, "body": "hello"},
        {"name": "anon head complete", "method": "HEAD", "url": up(12, A), "headers": V},
        {"name": "anon empty", "method": "POST", "url": A, "headers": {**V, "Upload-Length": "0"}},
        {"name": "anon delete", "method": "DELETE", "url": up(14, A), "headers": V},
        {"advance": 864000},
        {"purge": "anon"},
        {"name": "anon head after purge", "method": "HEAD", "url": up(12, A), "headers": V},
    ]


def s3_script() -> list[dict[str, Any]]:
    """The requests and actions of the S3 part, in order.

    Returns:
        list[dict[str, Any]]: Steps.
    """
    return [
        {"name": "post 1", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "20", "Upload-Metadata": f"filename {b64('s3.bin')}", "Idempotency-Key": "s3-key"}},
        {"name": "patch too small", "method": "PATCH", "url": up(1), "headers": patch("alice", 0), "body": "abc"},
        {"name": "patch empty too small", "method": "PATCH", "url": up(1), "headers": patch("alice", 0), "body": ""},
        {"name": "patch 1 first", "method": "PATCH", "url": up(1), "headers": patch("alice", 0), "body": body(13)},
        {"name": "head 1", "method": "HEAD", "url": up(1), "headers": owner("alice")},
        {"name": "patch 1 short", "method": "PATCH", "url": up(1), "headers": patch("alice", 13), "body": "xyz"},
        {"name": "patch 1 last below minimum", "method": "PATCH", "url": up(1), "headers": patch("alice", 13), "body": body(7, 9)},
        {"name": "head 1 complete", "method": "HEAD", "url": up(1), "headers": owner("alice")},
        {"name": "post empty", "method": "POST", "url": U, "headers": {**owner("alice"), "Upload-Length": "0"}},
        {"name": "post 3", "method": "POST", "url": U, "headers": {**owner("bob"), "Upload-Length": "30", "Idempotency-Key": "s3-other"}},
        {"name": "patch 3", "method": "PATCH", "url": up(3), "headers": patch("bob", 0), "body": body(10, 5)},
        {"name": "post 4", "method": "POST", "url": U, "headers": {**owner("bob"), "Upload-Length": "30"}},
        {"name": "delete 3", "method": "DELETE", "url": up(3), "headers": owner("bob")},
        {"advance": 90000},
        {"purge": "s3"},
        {"name": "head 4 purged", "method": "HEAD", "url": up(4), "headers": owner("bob")},
        {"name": "delete 1", "method": "DELETE", "url": up(1), "headers": owner("alice")},
        {"name": "delete empty", "method": "DELETE", "url": up(2), "headers": owner("alice")},
    ]


def tree(root: pathlib.Path) -> dict[str, str]:
    """Every file under ``root``, by relative path, as Latin-1 text.

    Args:
        root (pathlib.Path): The store directory.

    Returns:
        dict[str, str]: Relative path to content.
    """
    if not root.exists():
        return {}
    return {
        path.relative_to(root).as_posix(): path.read_bytes().decode("latin-1")
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def objects(client: AsyncMinIOClient) -> dict[str, dict[str, str]]:
    """Every object of :data:`BUCKET` with its content and type.

    Args:
        client (AsyncMinIOClient): The client.

    Returns:
        dict[str, dict[str, str]]: Key to ``content`` (Latin-1) and ``content_type``.
    """

    async def collect() -> dict[str, dict[str, str]]:
        found: dict[str, dict[str, str]] = {}
        for key in sorted(await client.list_objects("", bucket=BUCKET)):
            stat = await client.stat_object(key, bucket=BUCKET)
            data = await client.get_object_bytes(key, bucket=BUCKET)
            found[key] = {"content": data.decode("latin-1"), "content_type": stat.content_type}
        return found

    return asyncio.run(collect())


RESPONSE_SKIP: frozenset[str] = frozenset({"date", "server"})


def run(app: FastAPI, steps: list[dict[str, Any]], stores: dict[str, TusStore], snapshot: Any) -> list[dict[str, Any]]:
    """Play ``steps`` against ``app`` and record each answer and state.

    Args:
        app (FastAPI): The app.
        steps (list[dict[str, Any]]): The script.
        stores (dict[str, TusStore]): Stores ``purge`` steps name.
        snapshot (Any): Zero-argument callable describing the stored state.

    Returns:
        list[dict[str, Any]]: The recorded steps.
    """
    client = TestClient(app, raise_server_exceptions=False)
    recorded: list[dict[str, Any]] = []
    for step in steps:
        CALLS.clear()
        if "advance" in step:
            CLOCK[0] = CLOCK[0] + timedelta(seconds=step["advance"])
            recorded.append(dict(step))
            continue
        if "purge" in step:
            purged = asyncio.run(stores[step["purge"]].purge_expired(now=CLOCK[0]))
            recorded.append({**step, "purged": purged, "state": snapshot()})
            continue
        content: Any = step.get("body")
        if "chunks" in step:
            content = iter([chunk.encode() for chunk in step["chunks"]])
        elif content is not None:
            content = content.encode()
        response = client.request(step["method"], step["url"], headers=step.get("headers", {}), content=content)
        recorded.append({
            **step,
            "status": response.status_code,
            "response_headers": {name: value for name, value in response.headers.items() if name not in RESPONSE_SKIP},
            "response_body": response.content.decode("latin-1"),
            "calls": list(CALLS),
            "state": snapshot(),
        })
    return recorded


def record_local(root: pathlib.Path) -> dict[str, Any]:
    """Play :func:`local_script` over two local stores.

    Args:
        root (pathlib.Path): An empty directory.

    Returns:
        dict[str, Any]: The options and the recorded steps.
    """
    owned = LocalTusStore(root / "owned")
    anonymous = LocalTusStore(root / "anon")
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(make_tus_router(
        owned, max_size=100, max_chunk_size=32, current_user_id=current_user_id, on_complete=on_complete,
        max_uploads_per_owner=3, max_bytes_per_owner=150,
    ))
    app.include_router(make_tus_router(anonymous, prefix=A, expiration=None))

    def snapshot() -> dict[str, Any]:
        return {"owned": tree(root / "owned"), "anon": tree(root / "anon")}

    return {"steps": run(app, local_script(), {"owner": owned, "anon": anonymous}, snapshot)}


def record_store(root: pathlib.Path) -> list[dict[str, Any]]:
    """Call ``LocalTusStore`` directly: rewrites, a short stream, refusals.

    Args:
        root (pathlib.Path): An empty directory.

    Returns:
        list[dict[str, Any]]: One ``{"op", "outcome", "state"}`` per call.
    """
    store = LocalTusStore(root)
    upload = TusUpload(id=ID.format(1), length=10, created_at=NOW)
    recorded: list[dict[str, Any]] = []

    def step(op: str, call: Any) -> None:
        try:
            outcome: dict[str, Any] = {"ok": call()}
        except Exception as exc:  # noqa: BLE001
            outcome = {"error": type(exc).__name__, "message": str(exc) if isinstance(exc, ValueError) else None}
        recorded.append({"op": op, "outcome": outcome, "state": tree(root)})

    async def write(offset: int, data: bytes, size: int) -> None:
        upload.offset = offset
        await store.write(upload, io.BytesIO(data), size)

    async def chunks() -> list[str]:
        return [block.decode("latin-1") async for block in store.stream(upload.id, chunk_size=4)]

    step("create", lambda: asyncio.run(store.create(upload)))
    step("write 10 at 0", lambda: asyncio.run(write(0, b"abcdefghij", 10)))
    step("rewrite 3 at 0", lambda: asyncio.run(write(0, b"xyz", 3)))
    step("write 3 at 2", lambda: asyncio.run(write(2, b"QRSTUV", 3)))
    step("short stream", lambda: asyncio.run(write(5, b"ab", 5)))
    step("create again", lambda: asyncio.run(store.create(upload)))
    step("data_path invalid", lambda: str(store.data_path("../x")))
    step("save invalid", lambda: asyncio.run(store.save(TusUpload(id="bad/id", length=1, created_at=NOW))))
    step("remember invalid digest", lambda: asyncio.run(store.remember_idempotent("abc", upload.id)))
    step("remember", lambda: asyncio.run(store.remember_idempotent("a" * 64, upload.id)))
    step("find invalid digest", lambda: asyncio.run(store.find_idempotent("A" * 64)))
    step("find", lambda: asyncio.run(store.find_idempotent("a" * 64)))
    step("stream by 4", lambda: asyncio.run(chunks()))
    step("list_ids", lambda: asyncio.run(store.list_ids()))
    step("load malformed", lambda: asyncio.run(store.load("../x")))
    step("delete", lambda: asyncio.run(store.delete(upload.id)))
    step("delete again", lambda: asyncio.run(store.delete(upload.id)))
    return recorded


def record_s3() -> dict[str, Any]:
    """Play :func:`s3_script` over ``S3TusStore`` on the disposable MinIO.

    Returns:
        dict[str, Any]: The recorded steps.
    """
    client = AsyncMinIOClient(
        os.environ["TEMPEST_TEST_MINIO_ENDPOINT"],
        os.environ["TEMPEST_TEST_MINIO_ACCESS_KEY"],
        os.environ["TEMPEST_TEST_MINIO_SECRET_KEY"],
        default_bucket=BUCKET,
    )
    asyncio.run(client.ensure_bucket())
    store = S3TusStore(client, prefix="tus", min_chunk_size=8)
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(make_tus_router(store, current_user_id=current_user_id, on_complete=on_complete))
    try:
        steps = run(app, s3_script(), {"s3": store}, lambda: objects(client))
    finally:

        async def clean() -> None:
            for key in await client.list_objects("", bucket=BUCKET):
                await client.remove_object(key, bucket=BUCKET)
            await client.remove_bucket(BUCKET)

        asyncio.run(clean())
    return {"steps": steps}


def record_storage_tus() -> dict[str, Any]:
    """Record the whole tus fixture.

    Returns:
        dict[str, Any]: ``models``, ``exceptions``, ``local`` and ``s3``.
    """
    from importlib.metadata import version

    logging.disable(logging.CRITICAL)
    try:
        with scripted():
            CLOCK[0] = NOW
            models = record_models()
            with tempfile.TemporaryDirectory() as directory:
                local = record_local(pathlib.Path(directory))
            with tempfile.TemporaryDirectory() as directory:
                store_calls = record_store(pathlib.Path(directory))
            CLOCK[0] = NOW
        with scripted():
            s3 = record_s3()
    finally:
        logging.disable(logging.NOTSET)
        CLOCK[0] = NOW
    return {
        "python_sdk_version": version("tempest-fastapi-sdk"),
        "now": NOW.isoformat(),
        "models": models,
        "exceptions": record_exceptions(),
        "local": local,
        "store": store_calls,
        "s3": s3,
    }


if __name__ == "__main__":
    import json

    print(json.dumps(record_storage_tus(), ensure_ascii=False, indent=2)[:4000])
