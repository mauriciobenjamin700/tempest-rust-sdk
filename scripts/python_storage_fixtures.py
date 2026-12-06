"""Record the Python local object store for the Rust ``storage`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/storage.json``. Three parts:

- ``crypto``: the encrypted file format of ``local_crypto`` with a fixed
  nonce prefix, so the Rust encryptor must produce the same bytes, plus the
  integrity reason of every tampered file and the plaintext of byte ranges;
- ``client``: ``LocalObjectStorageClient`` calls on a temporary directory
  (validation, ETag, metadata file, listing, removal, presigned links at a
  fixed instant);
- ``http``: every request to ``make_local_storage_router`` behind the SDK
  exception handlers, in order, with status, headers and body.

Nothing depends on the clock or on randomness: ``utcnow`` of the signed URLs
is frozen, ``os.urandom`` of the cipher returns a fixed prefix, and the
modification time of every object is set with ``os.utime``.
"""

import asyncio
import hashlib
import json
import logging
import os
import pathlib
import tempfile
from collections.abc import Iterator
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest import mock

from fastapi import FastAPI
from fastapi.testclient import TestClient

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.exceptions.storage import StorageIntegrityException
from tempest_fastapi_sdk.storage import (
    LocalObjectCipher,
    LocalObjectStorageClient,
    make_local_storage_router,
)
from tempest_fastapi_sdk.storage import local_crypto
from tempest_fastapi_sdk.storage.local_crypto import EncryptedHeader, block_layout, check_encryption_keys

NOW: datetime = datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC)
"""Instant every link is signed and verified at."""

MTIME: int = 1767323045
"""Modification time given to every stored file (2026-01-02T03:04:05Z)."""

PREFIX: bytes = bytes.fromhex("a1b2c3d4e5f607")
"""Nonce prefix ``os.urandom`` returns while recording."""

KEYS: dict[str, bytes] = {
    "k2": bytes(range(32, 64)),
    "k1": bytes(range(32)),
}
"""Key ring of the encrypted cases; ``k2`` writes."""

BLOCK: int = local_crypto.LOCAL_ENCRYPTION_BLOCK_SIZE


def pattern(size: int, seed: int = 7) -> bytes:
    """Deterministic plaintext the Rust test rebuilds.

    Args:
        size (int): Bytes.
        seed (int): Offset of the pattern.

    Returns:
        bytes: ``(i * 31 + seed) % 251`` for every index.
    """
    return bytes((index * 31 + seed) % 251 for index in range(size))


def sha(data: bytes) -> str:
    """Hex SHA-256 of ``data``.

    Args:
        data (bytes): Bytes.

    Returns:
        str: The digest.
    """
    return hashlib.sha256(data).hexdigest()


def fixed_urandom(size: int) -> bytes:
    """``os.urandom`` while recording: the fixed prefix.

    Args:
        size (int): Bytes asked for.

    Returns:
        bytes: :data:`PREFIX`, cut or padded to ``size``.
    """
    return (PREFIX * (size // len(PREFIX) + 1))[:size]


def seal(cipher: LocalObjectCipher, object_name: str, plaintext: bytes, chunk: int) -> bytes:
    """Encrypt ``plaintext`` as the store does, in ``chunk``-byte updates.

    Args:
        cipher (LocalObjectCipher): The ring.
        object_name (str): ``<bucket>/<key>``.
        plaintext (bytes): The payload.
        chunk (int): Update size.

    Returns:
        bytes: The whole encrypted file.
    """
    encryptor = cipher.encryptor(object_name)
    out = bytearray(encryptor.header.raw)
    for start in range(0, len(plaintext), chunk):
        out += encryptor.update(plaintext[start : start + chunk])
    out += encryptor.finalize()
    return bytes(out)


def open_range(
    cipher: LocalObjectCipher, data: bytes, object_name: str, offset: int, length: int | None
) -> dict[str, Any]:
    """Decrypt a range of an in-memory encrypted file.

    Args:
        cipher (LocalObjectCipher): The ring.
        data (bytes): The encrypted file.
        object_name (str): Name the file is read as.
        offset (int): First plaintext byte.
        length (int | None): Bytes, or ``None`` to the end.

    Returns:
        dict[str, Any]: ``{"sha256", "size"}`` of the plaintext, ``{"plaintext": None}``
        for a file without the header, or ``{"reason"}``.
    """
    import io

    handle = io.BytesIO(data)
    try:
        header = EncryptedHeader.read(handle)
        if header is None:
            return {"plaintext": None}
        reader = cipher.reader(handle, header, file_size=len(data), object_name=object_name)
        plain = b"".join(reader.iter_range(offset, length))
    except StorageIntegrityException as exc:
        return {"reason": exc.reason}
    return {"sha256": sha(plain), "size": len(plain)}


SEAL_SIZES: list[tuple[int, int]] = [
    (0, 1000),
    (1, 1000),
    (100, 7),
    (BLOCK - 1, 4096),
    (BLOCK, 4096),
    (BLOCK, BLOCK),
    (BLOCK + 1, 65537),
    (2 * BLOCK, 1000),
    (2 * BLOCK + 123, 30000),
]
"""(plaintext size, update size) of each sealed file."""

RANGES: list[tuple[int, int | None]] = [
    (0, None),
    (0, 1),
    (5, 10),
    (BLOCK - 2, 4),
    (BLOCK, 1),
    (BLOCK + 100, None),
    (2 * BLOCK, 123),
    (2 * BLOCK + 122, 10),
    (2 * BLOCK + 123, None),
    (10_000_000, 5),
    (0, 10_000_000),
]
"""(offset, length) read from the largest file."""


def tampered(data: bytes, header_len: int) -> dict[str, bytes]:
    """Every damaged variant of a three-block file.

    Args:
        data (bytes): The intact file.
        header_len (int): Bytes of its header.

    Returns:
        dict[str, bytes]: Case name to file bytes.
    """
    sealed = BLOCK + local_crypto.LOCAL_ENCRYPTION_TAG_BYTES
    body = data[header_len:]
    blocks = [body[index : index + sealed] for index in range(0, len(body), sealed)]
    flipped = bytearray(data)
    flipped[header_len + 5] ^= 1
    flipped_tag = bytearray(data)
    flipped_tag[header_len + sealed - 1] ^= 0x80
    flipped_header = bytearray(data)
    flipped_header[header_len - 1] ^= 1
    return {
        "flip_first_block": bytes(flipped),
        "flip_first_tag": bytes(flipped_tag),
        "flip_nonce_prefix": bytes(flipped_header),
        "swap_blocks": data[:header_len] + blocks[1] + blocks[0] + blocks[2],
        "drop_last_block": data[:header_len] + blocks[0] + blocks[1],
        "cut_inside_tag": data[:-3],
        "cut_to_tag": data[: header_len + 2 * sealed + 10],
        "header_only": data[:header_len],
        "bad_version": data[:8] + b"\x02" + data[9:],
        "zero_key_id": data[:9] + b"\x00" + data[10:],
        "short_header": data[:12],
        "magic_only": data[:8],
        "unknown_key": data[:10] + b"zz" + data[12:],
        "bad_utf8_key_id": data[:10] + b"\xff\xfe" + data[12:],
    }


def record_crypto() -> dict[str, Any]:
    """Record the encrypted format.

    Returns:
        dict[str, Any]: Sealed files, ranges, tamper reasons, layouts and
        key-ring errors.
    """
    cipher = LocalObjectCipher(KEYS)
    sealed_files: list[dict[str, Any]] = []
    largest = b""
    with mock.patch.object(local_crypto.os, "urandom", fixed_urandom):
        for size, chunk in SEAL_SIZES:
            data = seal(cipher, "uploads/docs/report.bin", pattern(size), chunk)
            entry: dict[str, Any] = {
                "object_name": "uploads/docs/report.bin",
                "size": size,
                "chunk": chunk,
                "file_size": len(data),
                "sha256": sha(data),
                "md5": hashlib.md5(data, usedforsecurity=False).hexdigest(),
                "head": data[:48].hex(),
            }
            if size <= 100:
                entry["file"] = data.hex()
            sealed_files.append(entry)
            largest = data
        renamed = seal(cipher, "uploads/a.txt", b"hello", 10)
    header_len = len(EncryptedHeader.build("k2", PREFIX).raw)
    ranges = [
        {"offset": offset, "length": length, **open_range(cipher, largest, "uploads/docs/report.bin", offset, length)}
        for offset, length in RANGES
    ]
    tamper = [
        {"case": name, **open_range(cipher, data, "uploads/docs/report.bin", 0, None)}
        for name, data in tampered(largest, header_len).items()
    ]
    tamper.append({"case": "renamed_object", **open_range(cipher, renamed, "uploads/b.txt", 0, None)})
    tamper.append({"case": "plaintext", **open_range(cipher, b"just text", "uploads/a.txt", 0, None)})
    tamper.append(
        {"case": "read_with_old_key_only", **open_range(LocalObjectCipher({"k1": KEYS["k1"]}), renamed, "uploads/a.txt", 0, None)}
    )
    layouts: list[dict[str, Any]] = []
    sealed_size = BLOCK + 16
    for ciphertext in [0, 15, 16, 17, sealed_size - 1, sealed_size, sealed_size + 15, sealed_size + 16, sealed_size + 17, 3 * sealed_size]:
        try:
            blocks, plain = block_layout(ciphertext)
            layouts.append({"ciphertext": ciphertext, "blocks": blocks, "plaintext": plain})
        except StorageIntegrityException as exc:
            layouts.append({"ciphertext": ciphertext, "reason": exc.reason})
    key_errors: list[dict[str, Any]] = []
    for keys in [
        {"": bytes(32)},
        {"x" * 256: bytes(32)},
        {"ç" * 128: bytes(32)},
        {"ç" * 127 + "x": bytes(32)},
        {"short": bytes(31)},
        {"o'k": bytes(33)},
        {},
    ]:
        try:
            LocalObjectCipher(keys)
            key_errors.append({"keys": {k: len(v) for k, v in keys.items()}, "ok": True})
        except ValueError as exc:
            key_errors.append({"keys": {k: len(v) for k, v in keys.items()}, "error": str(exc)})
    check_encryption_keys({})
    return {
        "keys": {key_id: key.hex() for key_id, key in KEYS.items()},
        "prefix": PREFIX.hex(),
        "header_len": header_len,
        "sealed": sealed_files,
        "renamed_file": renamed.hex(),
        "ranges": ranges,
        "tamper": tamper,
        "layouts": layouts,
        "key_errors": key_errors,
    }


def touch(path: pathlib.Path) -> None:
    """Pin a stored file's modification time.

    Args:
        path (pathlib.Path): The file.
    """
    os.utime(path, (MTIME, MTIME))


def error_of(call: Any) -> dict[str, Any]:
    """Run ``call`` and describe its outcome.

    Args:
        call (Any): A zero-argument callable, sync or returning a coroutine.

    Returns:
        dict[str, Any]: ``{"ok": result}`` or ``{"error": type, "message": str}``.
    """
    try:
        result = call()
        if asyncio.iscoroutine(result):
            result = asyncio.run(result)
    except Exception as exc:
        return {"error": type(exc).__name__, "message": str(exc)}
    return {"ok": result}


def describe_stat(client: LocalObjectStorageClient, key: str, bucket: str | None = None) -> dict[str, Any]:
    """Stat an object, or report the error.

    Args:
        client (LocalObjectStorageClient): The store.
        key (str): Object key.
        bucket (str | None): Bucket.

    Returns:
        dict[str, Any]: The stat fields or the error.
    """
    try:
        stat = asyncio.run(client.stat_object(key, bucket=bucket))
    except Exception as exc:
        return {"error": type(exc).__name__, "message": str(exc)}
    return {
        "bucket": stat.bucket,
        "key": stat.key,
        "size": stat.size,
        "etag": stat.etag,
        "content_type": stat.content_type,
        "metadata": stat.metadata,
        "last_modified": stat.last_modified.isoformat() if stat.last_modified else None,
    }


KEY_CASES: list[str] = [
    "a.txt", "docs/a.txt", "a/b/c/d.bin", "", "/a", "a//b", "a/./b", "a/../b", "..", ".", "a\\b",
    "a\x00b", "x.meta.json", "dir.meta.json/a", "a.meta.jsonx", "ç/ñ é.txt", ".hidden", "a/", " ",
]
BUCKET_CASES: list[str] = ["uploads", "", ".hidden", "a/b", "..", "b\\c", "x.meta.json", "ok-bucket"]
CTOR_CASES: list[dict[str, Any]] = [
    {"public_url": "ftp://x.io"},
    {"public_url": "x.io"},
    {"route_prefix": "storage"},
    {"route_prefix": "/"},
    {"max_upload_bytes": 0},
    {"signing_secret": ""},
    {"signing_secret": "", "enabled": False},
    {"default_bucket": "a/b"},
    {"public_url": "https://api.example.com///", "route_prefix": "/api/storage/"},
]


def record_client(root: pathlib.Path) -> dict[str, Any]:
    """Record client calls on a fresh store under ``root``.

    Args:
        root (pathlib.Path): An empty directory.

    Returns:
        dict[str, Any]: Validation, operations and links.
    """
    base = {"public_url": "https://api.example.com", "signing_secret": "s3cret"}
    client = LocalObjectStorageClient(root / "store", **base)
    ctor = []
    for case in CTOR_CASES:
        outcome = error_of(lambda case=case: LocalObjectStorageClient(root / "ctor", **{**base, **case}))
        if "ok" in outcome:
            built = outcome["ok"]
            outcome = {"ok": {"public_url": built.public_url, "route_prefix": built.route_prefix}}
        ctor.append({"options": case, **outcome})
    keys = [{"key": key, **error_of(lambda key=key: client.check_key(key))} for key in KEY_CASES]
    buckets = [{"bucket": bucket, **error_of(lambda bucket=bucket: client.object_path("a", bucket=bucket) and bucket)} for bucket in BUCKET_CASES]
    puts = [
        ("docs/a.txt", b"hello world", "text/plain", {"owner": "ana", "ç": "ã"}),
        ("docs/sub/b.bin", pattern(70000), "application/octet-stream", None),
        ("img.png", pattern(10, 3), "image/png", None),
        ("empty.bin", b"", "application/x-empty", None),
        ("z/ç é.txt", "olá".encode(), "text/plain", None),
    ]
    put_results = []
    for key, data, content_type, metadata in puts:
        etag = asyncio.run(client.put_object(key, data, content_type=content_type, metadata=metadata))
        touch(client.object_path(key))
        meta_file = root / "store" / "meta" / "uploads" / f"{key}.meta.json"
        put_results.append({"key": key, "etag": etag, "meta_file": meta_file.read_text("utf-8")})
    asyncio.run(client.put_object("o.txt", b"other", bucket="other"))
    touch(client.object_path("o.txt", bucket="other"))
    stats = [{"key": key, **describe_stat(client, key)} for key in ["docs/a.txt", "docs/sub/b.bin", "empty.bin", "missing.txt", "docs"]]
    listings = []
    for prefix, recursive in [("", True), ("docs/", True), ("doc", True), ("", False), ("docs/", False), ("docs", False), ("docs/s", False), ("../", False), ("docs/../", False), ("nope/", False), ("z/", False)]:
        listings.append({"prefix": prefix, "recursive": recursive, "keys": asyncio.run(client.list_objects(prefix, recursive=recursive))})
    ranges = []
    for offset, length in [(0, None), (6, None), (6, 3), (0, 100), (50, None), (-1, None), (0, 0)]:
        def read(offset: int = offset, length: int | None = length) -> str:
            async def collect() -> str:
                stream = await client.stream_object("docs/a.txt", offset=offset, length=length, chunk_size=4)
                return b"|".join([chunk async for chunk in stream]).decode()
            return asyncio.run(collect())
        ranges.append({"offset": offset, "length": length, **error_of(read)})
    buckets_listed = asyncio.run(client.list_buckets())
    removal = asyncio.run(client.remove_objects(["img.png", "img.png", "../x", "missing", "docs/sub/b.bin"]))
    after_remove = {
        "objects": sorted(p.relative_to(root / "store").as_posix() for p in (root / "store").rglob("*") if p.is_file()),
        "dirs": sorted(p.relative_to(root / "store").as_posix() for p in (root / "store").rglob("*") if p.is_dir()),
    }
    with mock.patch("tempest_fastapi_sdk.utils.signed_url.utcnow", return_value=NOW):
        links: dict[str, Any] = {
            "get": error_of(lambda: client.presigned_get_url("docs/a.txt")),
            "get_overrides": error_of(lambda: client.presigned_get_url("docs/a b.txt", filename="r é.pdf", media_type="application/pdf", as_attachment=False, expires=timedelta(minutes=5))),
            "get_attachment": error_of(lambda: client.presigned_get_url("a.txt", bucket="other", as_attachment=True)),
            "get_bad_media": error_of(lambda: client.presigned_get_url("a.txt", media_type="text/html; charset=x")),
            "get_too_long": error_of(lambda: client.presigned_get_url("a.txt", expires=timedelta(days=7, seconds=1))),
            "get_seven_days": error_of(lambda: client.presigned_get_url("a.txt", expires=timedelta(days=7))),
            "get_zero": error_of(lambda: client.presigned_get_url("a.txt", expires=timedelta(0))),
            "get_bad_key": error_of(lambda: client.presigned_get_url("../a.txt")),
            "put": error_of(lambda: client.presigned_put_url("up/new.txt")),
            "post": error_of(lambda: client.presigned_post_policy("up/form.txt", max_bytes=20, min_bytes=2, content_type="text/plain")),
            "post_free": error_of(lambda: client.presigned_post_policy("up/free.txt", max_bytes=10)),
            "post_inverted": error_of(lambda: client.presigned_post_policy("a", max_bytes=1, min_bytes=2)),
            "post_negative": error_of(lambda: client.presigned_post_policy("a", max_bytes=1, min_bytes=-1)),
            "post_zero": error_of(lambda: client.presigned_post_policy("a", max_bytes=0)),
            "post_over_cap": error_of(lambda: client.presigned_post_policy("a", max_bytes=25 * 1024 * 1024 + 1)),
            "post_bad_type": error_of(lambda: client.presigned_post_policy("a", max_bytes=1, content_type="text/")),
        }
    for name, outcome in links.items():
        if "ok" in outcome and not isinstance(outcome["ok"], str):
            post = outcome["ok"]
            outcome["ok"] = {"url": post.url, "max_bytes": post.max_bytes, "fields": post.fields}
    disabled = LocalObjectStorageClient(root / "off", public_url="https://x.io", signing_secret="", enabled=False)
    return {
        "ctor": ctor,
        "keys": keys,
        "buckets": buckets,
        "puts": put_results,
        "stats": stats,
        "listings": listings,
        "ranges": ranges,
        "list_buckets": buckets_listed,
        "remove_objects": [{"key": e.key, "code": e.code, "message": e.message} for e in removal],
        "after_remove": after_remove,
        "links": links,
        "disabled": error_of(lambda: disabled.stat_object("a")),
        "disabled_dir_created": (root / "off").exists(),
    }


def multipart(fields: list[tuple[str, str]], file: tuple[str, str, bytes] | None) -> tuple[str, str]:
    """Build a ``multipart/form-data`` body with a fixed boundary.

    Args:
        fields (list[tuple[str, str]]): Text fields, in order.
        file (tuple[str, str, bytes] | None): Field name, content type and
            bytes of the file part, sent last.

    Returns:
        tuple[str, str]: The content type and the body (Latin-1 text).
    """
    boundary = "tempestboundary"
    parts = [f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n' for name, value in fields]
    if file is not None:
        name, content_type, data = file
        parts.append(
            f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"; filename="f.txt"\r\n'
            f"Content-Type: {content_type}\r\n\r\n{data.decode('latin-1')}\r\n"
        )
    parts.append(f"--{boundary}--\r\n")
    return f"multipart/form-data; boundary={boundary}", "".join(parts)


RECORDED_HEADERS: tuple[str, ...] = (
    "content-type", "content-length", "content-range", "content-disposition", "accept-ranges", "etag",
    "last-modified", "cache-control", "x-content-type-options", "content-security-policy",
    "cross-origin-resource-policy",
)


def build_requests(plain: LocalObjectStorageClient, vault: LocalObjectStorageClient) -> Iterator[dict[str, Any]]:
    """Yield every HTTP case, signing the links at :data:`NOW`.

    Args:
        plain (LocalObjectStorageClient): The plaintext store.
        vault (LocalObjectStorageClient): The encrypted store.

    Yields:
        dict[str, Any]: ``name``, ``method``, ``url``, ``headers`` and an
        optional ``body`` / ``chunks``.
    """
    def get(key: str, client: LocalObjectStorageClient = plain, **kwargs: Any) -> str:
        return asyncio.run(client.presigned_get_url(key, **kwargs)).removeprefix(client.public_url)

    a = get("docs/a.txt")
    etag = '"5eb63bbbe01eeed093cb22bb8f5acdc3"'
    last_modified = "Fri, 02 Jan 2026 03:04:05 GMT"
    yield {"name": "get", "method": "GET", "url": a}
    for header in ["bytes=0-4", "bytes=-3", "bytes=6-", "bytes=6-100", "bytes=100-", "bytes=-0", "bytes=0-1,3-4", "bytes=5-2", "items=0-1", "bytes=x-", "bytes=", "bytes = 1 - 2", "BYTES=1-2", "bytes=-100"]:
        yield {"name": f"range {header}", "method": "GET", "url": a, "headers": {"Range": header}}
    for name, headers in {
        "inm match": {"If-None-Match": etag},
        "inm weak": {"If-None-Match": f"W/{etag}"},
        "inm list": {"If-None-Match": f'"x", {etag}'},
        "inm star": {"If-None-Match": "*"},
        "inm other": {"If-None-Match": '"other"'},
        "ims equal": {"If-Modified-Since": last_modified},
        "ims later": {"If-Modified-Since": "Sat, 03 Jan 2026 00:00:00 GMT"},
        "ims earlier": {"If-Modified-Since": "Thu, 01 Jan 2026 00:00:00 GMT"},
        "ims garbage": {"If-Modified-Since": "yesterday"},
        "ims rfc850": {"If-Modified-Since": "Friday, 02-Jan-26 03:04:05 GMT"},
        "ims asctime": {"If-Modified-Since": "Fri Jan  2 03:04:05 2026"},
        "inm wins over ims": {"If-None-Match": '"other"', "If-Modified-Since": last_modified},
        "if-range etag": {"If-Range": etag, "Range": "bytes=0-1"},
        "if-range other": {"If-Range": '"other"', "Range": "bytes=0-1"},
        "if-range weak": {"If-Range": f"W/{etag}", "Range": "bytes=0-1"},
        "if-range date": {"If-Range": last_modified, "Range": "bytes=0-1"},
        "if-range old date": {"If-Range": "Thu, 01 Jan 2026 00:00:00 GMT", "Range": "bytes=0-1"},
        "if-range garbage": {"If-Range": "soon", "Range": "bytes=0-1"},
        "if-range unsatisfiable": {"If-Range": etag, "Range": "bytes=99-"},
    }.items():
        yield {"name": name, "method": "GET", "url": a, "headers": headers}
    yield {"name": "png inline", "method": "GET", "url": get("img.png")}
    yield {"name": "html forced attachment", "method": "GET", "url": get("page.html")}
    yield {"name": "empty object", "method": "GET", "url": get("empty.bin")}
    yield {"name": "empty object range", "method": "GET", "url": get("empty.bin"), "headers": {"Range": "bytes=0-"}}
    yield {"name": "non-ascii key", "method": "GET", "url": get("z/ç é.txt")}
    overridden = get("docs/a.txt", filename='r "é".pdf', media_type="application/pdf", as_attachment=False)
    yield {"name": "overrides", "method": "GET", "url": overridden}
    yield {"name": "attachment override", "method": "GET", "url": get("img.png", as_attachment=True)}
    yield {"name": "tampered override", "method": "GET", "url": overridden.replace("application%2Fpdf", "text%2Fhtml")}
    yield {"name": "added override", "method": "GET", "url": a + "&disposition=attachment"}
    yield {"name": "missing object", "method": "GET", "url": get("nope.txt")}
    yield {"name": "other bucket", "method": "GET", "url": get("o.txt", bucket="other")}
    yield {"name": "no signature", "method": "GET", "url": "/storage/uploads/docs/a.txt"}
    yield {"name": "bad signature", "method": "GET", "url": a[:-3] + "AAA"}
    yield {"name": "expires not digits", "method": "GET", "url": a.replace("expires=", "expires=x")}
    yield {"name": "tampered path", "method": "GET", "url": a.replace("a.txt", "b.txt")}
    with mock.patch("tempest_fastapi_sdk.utils.signed_url.utcnow", return_value=NOW - timedelta(hours=2)):
        yield {"name": "expired", "method": "GET", "url": get("docs/a.txt")}
    put_url = asyncio.run(plain.presigned_put_url("up/new.txt")).removeprefix(plain.public_url)
    yield {"name": "get with put link", "method": "GET", "url": put_url}
    yield {"name": "put with get link", "method": "PUT", "url": a, "body": "x"}
    yield {"name": "put", "method": "PUT", "url": put_url, "headers": {"Content-Type": "text/csv"}, "body": "a,b\n1,2\n"}
    yield {"name": "get after put", "method": "GET", "url": get("up/new.txt"), "touch": "up/new.txt"}
    yield {"name": "put no content type", "method": "PUT", "url": put_url, "body": "plain"}
    yield {"name": "get after put no type", "method": "GET", "url": get("up/new.txt"), "touch": "up/new.txt"}
    yield {"name": "put declared too large", "method": "PUT", "url": put_url, "headers": {"Content-Length": "65"}, "body": "x" * 65}
    yield {"name": "put streamed too large", "method": "PUT", "url": put_url, "chunks": ["x" * 40, "y" * 40]}
    yield {"name": "put streamed at cap", "method": "PUT", "url": put_url, "chunks": ["x" * 32, "y" * 32]}
    yield {"name": "get after cap", "method": "GET", "url": get("up/new.txt"), "touch": "up/new.txt"}
    post = asyncio.run(plain.presigned_post_policy("up/form.txt", max_bytes=20, min_bytes=2, content_type="text/plain"))
    post_url = post.url.removeprefix(plain.public_url)
    fields = list(post.fields.items())
    for name, form in {
        "post": (fields, ("file", "text/plain", b"form body")),
        "post too large": (fields, ("file", "text/plain", b"x" * 21)),
        "post too small": (fields, ("file", "text/plain", b"x")),
        "post key mismatch": ([("key", "up/other.txt"), ("Content-Type", "text/plain")], ("file", "text/plain", b"abc")),
        "post type mismatch": ([("key", "up/form.txt"), ("Content-Type", "text/html")], ("file", "text/html", b"abc")),
        "post type missing": ([("key", "up/form.txt")], ("file", "text/plain", b"abc")),
        "post no file": (fields, None),
        "post file as text": ([*fields, ("file", "abc")], None),
        "post no key field": ([("Content-Type", "text/plain")], ("file", "text/plain", b"keyless")),
    }.items():
        content_type, body = multipart(*form)
        yield {"name": name, "method": "POST", "url": post_url, "headers": {"Content-Type": content_type}, "body": body}
    yield {"name": "get after post", "method": "GET", "url": get("up/form.txt"), "touch": "up/form.txt"}
    content_type, body = multipart(fields, ("file", "text/plain", b"abc"))
    yield {"name": "post tampered limit", "method": "POST", "url": post_url.replace("max_bytes=20", "max_bytes=99"), "headers": {"Content-Type": content_type}, "body": body}
    yield {"name": "post with get link", "method": "POST", "url": a, "headers": {"Content-Type": content_type}, "body": body}
    yield {"name": "post declared too large", "method": "POST", "url": post_url, "headers": {"Content-Type": content_type, "Content-Length": str(20 + 64 * 1024 + 1)}, "body": body + "x" * (64 * 1024 + 30)}
    yield {"name": "vault get", "method": "GET", "url": get("big.bin", client=vault)}
    yield {"name": "vault range", "method": "GET", "url": get("big.bin", client=vault), "headers": {"Range": "bytes=65530-65545"}}
    yield {"name": "vault suffix", "method": "GET", "url": get("big.bin", client=vault), "headers": {"Range": "bytes=-5"}}
    yield {"name": "vault tampered", "method": "GET", "url": get("bad.bin", client=vault)}
    yield {"name": "vault plaintext", "method": "GET", "url": get("plain.txt", client=vault)}
    yield {"name": "vault renamed", "method": "GET", "url": get("moved.bin", client=vault)}
    vault_put = asyncio.run(vault.presigned_put_url("new.txt")).removeprefix(vault.public_url)
    yield {"name": "vault put", "method": "PUT", "url": vault_put, "headers": {"Content-Type": "text/plain"}, "body": "secret text", "random_etag": True}
    yield {"name": "vault get after put", "method": "GET", "url": get("new.txt", client=vault), "random_etag": True, "touch_vault": "new.txt"}


def record_http(root: pathlib.Path, crypto: dict[str, Any]) -> dict[str, Any]:
    """Run every request of :func:`build_requests` against a FastAPI app.

    Args:
        root (pathlib.Path): An empty directory.
        crypto (dict[str, Any]): The crypto part, for the vault files.

    Returns:
        dict[str, Any]: Seeded objects and the recorded requests.
    """
    plain = LocalObjectStorageClient(root / "plain", public_url="https://api.example.com", signing_secret="s3cret", max_upload_bytes=64)
    vault = LocalObjectStorageClient(
        root / "vault", public_url="https://api.example.com", signing_secret="v4ult", route_prefix="/vault",
        encryption_keys=KEYS,
    )
    seeds = [
        ("docs/a.txt", b"hello world", "text/plain"),
        ("img.png", pattern(10, 3), "image/png"),
        ("page.html", b"<script>alert(1)</script>", "text/html"),
        ("empty.bin", b"", "application/octet-stream"),
        ("z/ç é.txt", "olá".encode(), "text/plain; charset=utf-8"),
    ]
    for key, data, content_type in seeds:
        asyncio.run(plain.put_object(key, data, content_type=content_type))
        touch(plain.object_path(key))
    asyncio.run(plain.put_object("o.txt", b"other bucket", bucket="other"))
    touch(plain.object_path("o.txt", bucket="other"))
    big = pattern(BLOCK + 10, 11)
    with mock.patch.object(local_crypto.os, "urandom", fixed_urandom):
        asyncio.run(vault.put_object("big.bin", big, content_type="application/octet-stream"))
        asyncio.run(vault.put_object("bad.bin", b"tamper me", content_type="text/plain"))
        asyncio.run(vault.put_object("moved.bin", b"moved", content_type="text/plain"))
    bad = bytearray(vault.object_path("bad.bin").read_bytes())
    bad[crypto["header_len"] + 2] ^= 1
    vault.object_path("bad.bin").write_bytes(bytes(bad))
    vault.object_path("moved.bin").write_bytes(seal_named(vault, "vault/other.bin", b"moved"))
    vault.object_path("plain.txt").write_bytes(b"not encrypted")
    vault_files = {}
    for key in ["big.bin", "bad.bin", "moved.bin", "plain.txt"]:
        touch(vault.object_path(key))
        meta = root / "vault" / "meta" / "uploads" / f"{key}.meta.json"
        vault_files[key] = {
            "file_sha256": sha(vault.object_path(key).read_bytes()),
            "file_size": vault.object_path(key).stat().st_size,
            "meta_file": meta.read_text("utf-8") if meta.exists() else None,
        }
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(make_local_storage_router(plain))
    app.include_router(make_local_storage_router(vault))
    recorded: list[dict[str, Any]] = []
    logging.disable(logging.CRITICAL)
    with mock.patch("tempest_fastapi_sdk.utils.signed_url.utcnow", return_value=NOW):
        requests = list(build_requests(plain, vault))
        test_client = TestClient(app, raise_server_exceptions=False)
        for case in requests:
            if "touch" in case:
                touch(plain.object_path(case["touch"]))
            if "touch_vault" in case:
                touch(vault.object_path(case["touch_vault"]))
            content: Any = case.get("body")
            if "chunks" in case:
                chunks = [chunk.encode() for chunk in case["chunks"]]
                content = iter(chunks)
            elif content is not None:
                content = content.encode("latin-1") if case["method"] == "POST" else content.encode()
            response = test_client.request(case["method"], case["url"], headers=case.get("headers", {}), content=content)
            headers = {name: response.headers.get(name) for name in RECORDED_HEADERS if name in response.headers}
            body = response.content
            entry = {**case, "status": response.status_code, "response_headers": headers}
            if case.get("random_etag"):
                entry["response_headers"].pop("etag", None)
            entry["body"] = body.decode("latin-1") if len(body) < 2048 else {"sha256": sha(body), "size": len(body)}
            if content is not None and "chunks" not in case:
                entry["request_body"] = case["body"]
            recorded.append(entry)
    logging.disable(logging.NOTSET)
    stored = {
        key: {"meta_file": (root / "plain" / "meta" / "uploads" / f"{key}.meta.json").read_text("utf-8")}
        for key in ["up/new.txt", "up/form.txt"]
    }
    return {"seeds": [{"key": k, "size": len(d), "content_type": c} for k, d, c in seeds], "vault_files": vault_files, "stored": stored, "requests": recorded}


def seal_named(client: LocalObjectStorageClient, object_name: str, data: bytes) -> bytes:
    """Encrypt ``data`` bound to another object name (a renamed file).

    Args:
        client (LocalObjectStorageClient): The encrypted store.
        object_name (str): The name the blocks are bound to.
        data (bytes): Plaintext.

    Returns:
        bytes: The encrypted file.
    """
    with mock.patch.object(local_crypto.os, "urandom", fixed_urandom):
        return seal(LocalObjectCipher(KEYS), object_name, data, 4096)


def record_storage() -> dict[str, Any]:
    """Record the whole storage fixture.

    Returns:
        dict[str, Any]: ``crypto``, ``client`` and ``http``.
    """
    from importlib.metadata import version

    crypto = record_crypto()
    with tempfile.TemporaryDirectory() as directory:
        client = record_client(pathlib.Path(directory) / "client")
        http = record_http(pathlib.Path(directory) / "http", crypto)
    return {"python_sdk_version": version("tempest-fastapi-sdk"), "crypto": crypto, "client": client, "http": http}


if __name__ == "__main__":
    print(json.dumps(record_storage(), ensure_ascii=False, indent=2)[:3000])
