"""Record the Python S3 client for the Rust ``minio`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/storage_s3.json``. Three parts:

- ``presign``: clients built offline (MinIO, split endpoint, AWS hosts,
  session token, anonymous, routed buckets) and every presigned ``GET``,
  ``PUT``, ``POST`` policy and ``X-Accel-Redirect`` at a frozen instant,
  plus the constructor and argument errors. Signing is local, so nothing
  touches the network;
- ``operations``: calls against the disposable MinIO of
  ``scripts/with_minio.sh`` (``TEMPEST_TEST_MINIO_*``), in order, with their
  results or the ``S3Error`` fields that do not depend on the run;
- ``download``: requests to a FastAPI route serving ``download_response``
  from that MinIO, with status, headers (``Last-Modified`` left out) and
  body.

The container is fresh on every recording and the payloads are fixed, so
every ``ETag`` (an MD5, or the multipart one) reproduces.
"""

import asyncio
import hashlib
import io
import logging
import os
import pathlib
import tempfile
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from typing import Any
from unittest import mock

from fastapi import FastAPI, Request
from fastapi.testclient import TestClient
from pydantic import SecretStr
from starlette.responses import Response

import minio.datatypes
import minio.time
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.storage import (
    AsyncMinIOClient,
    BucketRoutedMinIOClient,
    PutObjectItem,
    StorageBucketCredential,
)
from tempest_fastapi_sdk.storage.presign import download_overrides

NOW: datetime = datetime(2026, 1, 2, 3, 4, 5, 678901, tzinfo=UTC)
"""Instant every link is signed at."""

MIB: int = 1024 * 1024


class FrozenDatetime(datetime):
    """``datetime`` whose naive ``utcnow`` is :data:`NOW`, for ``PostPolicy``."""

    @classmethod
    def utcnow(cls) -> "FrozenDatetime":  # type: ignore[override]
        """Return the frozen instant, naive.

        Returns:
            FrozenDatetime: :data:`NOW` without ``tzinfo``.
        """
        return cls.fromtimestamp(NOW.timestamp(), UTC).replace(tzinfo=None)  # type: ignore[return-value]


@contextmanager
def frozen() -> Iterator[None]:
    """Freeze the three clocks a presign reads.

    The SDK's ``utcnow`` hands out a :class:`FrozenDatetime` too, so the
    ``PostPolicy`` expiration still passes the ``isinstance`` check against
    the patched ``datetime``.

    Yields:
        None: While ``minio`` and the SDK see :data:`NOW`.
    """
    with (
        mock.patch.object(minio.time, "utcnow", return_value=NOW),
        mock.patch.object(minio.datatypes, "datetime", FrozenDatetime),
        mock.patch(
            "tempest_fastapi_sdk.utils.datetime.utcnow",
            return_value=FrozenDatetime.fromtimestamp(NOW.timestamp(), UTC),
        ),
    ):
        yield


def pattern(size: int, seed: int = 7) -> bytes:
    """Deterministic payload the Rust test rebuilds.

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


def failure(exc: BaseException) -> dict[str, Any]:
    """Describe an exception the way the Rust test reports one.

    Args:
        exc (BaseException): The raised exception.

    Returns:
        dict[str, Any]: The type name and message, plus the stable
        ``S3Error`` fields.
    """
    name: str = type(exc).__name__
    if name == "S3Error":
        return {
            "error": "S3Error",
            "code": exc.code,  # type: ignore[attr-defined]
            "message": exc.message,  # type: ignore[attr-defined]
            "resource": exc.resource,  # type: ignore[attr-defined]
            "bucket_name": exc.bucket_name,  # type: ignore[attr-defined]
            "object_name": exc.object_name,  # type: ignore[attr-defined]
        }
    return {"error": name, "message": str(exc)}


def outcome(call: Callable[[], Any]) -> dict[str, Any]:
    """Run ``call`` (awaiting a coroutine) and record its result or error.

    Args:
        call (Callable[[], Any]): The operation.

    Returns:
        dict[str, Any]: ``{"ok": value}`` or the :func:`failure` record.
    """
    try:
        value: Any = call()
        if asyncio.iscoroutine(value):
            value = asyncio.run(value)
    except Exception as exc:  # noqa: BLE001
        return failure(exc)
    return {"ok": value}


CLIENTS: dict[str, dict[str, Any]] = {
    "local": {"endpoint": "localhost:9000", "access_key": "minioadmin", "secret_key": "minioadmin"},
    "public": {
        "endpoint": "minio:9000",
        "access_key": "AKIDPUBLIC",
        "secret_key": "s3cr3t/with+chars",
        "default_bucket": "media",
        "public_endpoint": "https://files.example.com/ignored/path",
    },
    "public_override": {
        "endpoint": "minio.internal:9000",
        "access_key": "AKIDOVERRIDE",
        "secret_key": "override-secret",
        "secure": True,
        "public_endpoint": "cdn.example.com:8443",
        "public_secure": False,
    },
    "aws": {
        "endpoint": "s3.amazonaws.com",
        "access_key": "AKIAIOSFODNN7EXAMPLE",
        "secret_key": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        "secure": True,
        "region": "us-west-2",
        "default_bucket": "examplebucket",
    },
    "aws_dualstack": {
        "endpoint": "s3.dualstack.eu-central-1.amazonaws.com",
        "access_key": "AKIADUAL",
        "secret_key": "dual-secret",
        "secure": True,
        "region": "eu-central-1",
    },
    "aliyun": {
        "endpoint": "oss-cn-hangzhou.aliyuncs.com",
        "access_key": "LTAIALIYUN",
        "secret_key": "aliyun-secret",
        "secure": True,
        "region": "cn-hangzhou",
    },
    "session": {
        "endpoint": "storage.example.com:443",
        "access_key": "ASIATEMP",
        "secret_key": "temp-secret",
        "secure": True,
        "session_token": "FQoGZXIvYXdzE//token+value=",
    },
    "anonymous": {"endpoint": "localhost:9000", "access_key": "", "secret_key": ""},
    "accel": {
        "endpoint": "minio:9000",
        "access_key": "AKIDACCEL",
        "secret_key": "accel-secret",
        "public_endpoint": "https://files.example.com",
        "accel_redirect": True,
        "accel_prefix": "/_internal/",
    },
    "routed": {
        "endpoint": "storage.example.com",
        "access_key": "images-key",
        "secret_key": "images-secret",
        "default_bucket": "images",
        "secure": True,
        "bucket_credentials": {"documents": ["documents-key", "documents-secret"]},
    },
}
"""Offline clients, by name; ``bucket_credentials`` builds the routed one."""

BAD_CLIENTS: list[dict[str, Any]] = [
    {"endpoint": "http://localhost:9000", "access_key": "a", "secret_key": "b"},
    {"endpoint": "localhost:99999", "access_key": "a", "secret_key": "b"},
    {"endpoint": "localhost:9x", "access_key": "a", "secret_key": "b"},
    {"endpoint": "user@localhost", "access_key": "a", "secret_key": "b"},
    {"endpoint": "localhost?x=1", "access_key": "a", "secret_key": "b"},
    {"endpoint": "localhost", "access_key": "a", "secret_key": "b", "region": "bad_region_"},
    {"endpoint": "localhost", "access_key": "a", "secret_key": "b", "accel_prefix": "_bucket/"},
    {"endpoint": "foo.amazonaws.com", "access_key": "a", "secret_key": "b"},
    {"endpoint": "s3-accesspoint.us-east-1.amazonaws.com", "access_key": "a", "secret_key": "b"},
    {"endpoint": "localhost", "access_key": "a", "secret_key": "b", "bucket_credentials": {"": ["k", "s"]}},
    {"endpoint": "http://bad", "access_key": "a", "secret_key": "b", "enabled": False},
]
"""Constructor arguments that fail, and one that is disabled before failing."""


def build(spec: dict[str, Any]) -> AsyncMinIOClient:
    """Build the client of ``spec``.

    Args:
        spec (dict[str, Any]): One entry of :data:`CLIENTS` or
            :data:`BAD_CLIENTS`.

    Returns:
        AsyncMinIOClient: The client; routed when ``bucket_credentials`` is
        given.
    """
    kwargs: dict[str, Any] = dict(spec)
    routes: dict[str, list[str]] | None = kwargs.pop("bucket_credentials", None)
    if routes is None:
        return AsyncMinIOClient(**kwargs)
    return BucketRoutedMinIOClient(
        **kwargs,
        bucket_credentials={
            bucket: StorageBucketCredential(access_key=key, secret_key=SecretStr(secret))
            for bucket, (key, secret) in routes.items()
        },
    )


GET_CASES: list[dict[str, Any]] = [
    {"key": "avatar.png"},
    {"key": "dir/naïve file (1).txt", "expires": 120},
    {"key": "a+b=c&d~e.txt", "filename": "relatório final.pdf", "media_type": "application/pdf"},
    {"key": "docs/a.pdf", "media_type": "application/pdf", "as_attachment": False},
    {"key": "page.html", "media_type": "text/html", "as_attachment": False},
    {"key": "x.bin", "as_attachment": True},
    {"key": "x.bin", "bucket": "my.bucket"},
    {"key": "x.bin", "bucket": "documents"},
    {"key": "x.bin", "media_type": "text/html; charset=utf-8"},
    {"key": "x.bin", "expires": 0},
    {"key": "x.bin", "expires": 604801},
    {"key": "a/../b"},
    {"key": "  "},
    {"key": "x.bin", "bucket": "ab"},
    {"key": "x.bin", "bucket": "192.168.1.1"},
    {"key": "x.bin", "bucket": "a..b"},
]
"""``presigned_get_url`` arguments; ``expires`` in seconds."""

POST_CASES: list[dict[str, Any]] = [
    {"key": "uploads/a.png", "max_bytes": 1048576},
    {"key": "u/ç.txt", "max_bytes": 10, "min_bytes": 1, "content_type": "text/plain", "expires": 60},
    {"key": "k", "max_bytes": 5, "bucket": "documents"},
    {"key": "k", "max_bytes": 0},
    {"key": "k", "max_bytes": 5, "min_bytes": 6},
    {"key": "k", "max_bytes": 5, "content_type": "text/plain; charset=utf-8"},
    {"key": "k", "max_bytes": 5, "bucket": "ab"},
]
"""``presigned_post_policy`` arguments; ``expires`` in seconds."""

ACCEL_CASES: list[dict[str, Any]] = [
    {"key": "v/clip.mp4"},
    {"key": "v/clip.mp4", "media_type": "video/mp4", "as_attachment": False, "cache_control": "private, max-age=60"},
    {"key": "r.pdf", "filename": "Relatório.pdf", "internal_prefix": "/_other", "headers": {"x-trace": "1"}},
    {"key": "r.pdf", "internal_prefix": "nope"},
    {"key": "r.pdf", "media_type": "bad"},
]
"""``accel_redirect_response`` arguments."""


def seconds(case: dict[str, Any], default: timedelta) -> timedelta:
    """The ``expires`` of ``case`` as a ``timedelta``.

    Args:
        case (dict[str, Any]): A case with an optional ``expires``.
        default (timedelta): The method's default.

    Returns:
        timedelta: The lifetime.
    """
    return timedelta(seconds=case["expires"]) if "expires" in case else default


def presign_client(client: AsyncMinIOClient) -> dict[str, Any]:
    """Every presign case on one client.

    Args:
        client (AsyncMinIOClient): The client.

    Returns:
        dict[str, Any]: The attributes and each case's outcome.
    """
    record: dict[str, Any] = {
        "attributes": {
            "public_endpoint": client.public_endpoint,
            "public_secure": client.public_secure,
            "routed_buckets": sorted(getattr(client, "routed_buckets", frozenset())),
        },
        "get": [],
        "put": [],
        "post": [],
        "accel": [],
    }
    for case in GET_CASES:
        options = {name: case[name] for name in ("bucket", "filename", "media_type", "as_attachment") if name in case}
        record["get"].append(outcome(lambda: client.presigned_get_url(
            case["key"], expires=seconds(case, timedelta(hours=1)), **options,
        )))
    for key in ("avatar.png", "dir/naïve file (1).txt"):
        record["put"].append(outcome(lambda: client.presigned_put_url(key, expires=timedelta(minutes=15))))
    for case in POST_CASES:
        options = {name: case[name] for name in ("bucket", "min_bytes", "content_type") if name in case}

        async def post() -> dict[str, Any]:
            signed = await client.presigned_post_policy(
                case["key"], max_bytes=case["max_bytes"], expires=seconds(case, timedelta(minutes=15)), **options,
            )
            return {"url": signed.url, "max_bytes": signed.max_bytes, "fields": signed.fields}

        record["post"].append(outcome(post))
    for case in ACCEL_CASES:
        options = {
            name: case[name]
            for name in ("filename", "media_type", "as_attachment", "cache_control", "internal_prefix", "headers")
            if name in case
        }

        async def accel() -> dict[str, Any]:
            response: Response = await client.accel_redirect_response(case["key"], **options)
            return {
                "status": response.status_code,
                "headers": [[name.decode("latin-1"), value.decode("latin-1")] for name, value in response.raw_headers],
            }

        record["accel"].append(outcome(accel))
    record["urls"] = outcome(lambda: client.presigned_get_urls(["b", "a", "b"], expires=timedelta(minutes=5)))
    record["urls_zero"] = outcome(lambda: client.presigned_get_urls(["a"], max_concurrency=0))
    return record


def record_presign() -> dict[str, Any]:
    """Presign every case on every offline client at :data:`NOW`.

    Returns:
        dict[str, Any]: Per client, the cases; the constructor errors; the
        overrides helper; the disabled client.
    """
    clients: dict[str, Any] = {}
    with frozen():
        for name, spec in CLIENTS.items():
            clients[name] = presign_client(build(spec))
        disabled = AsyncMinIOClient("localhost:9000", "a", "b", enabled=False)
        disabled_cases = {
            "get": outcome(lambda: disabled.presigned_get_url("k")),
            "put": outcome(lambda: disabled.presigned_put_url("k")),
            "post": outcome(lambda: disabled.presigned_post_policy("k", max_bytes=1)),
            "accel": outcome(lambda: disabled.accel_redirect_response("k")),
            "stat": outcome(lambda: disabled.stat_object("k")),
            "list_buckets": outcome(disabled.list_buckets),
            "remove_none": outcome(lambda: disabled.remove_objects([])),
        }
    constructors: list[dict[str, Any]] = []
    for spec in BAD_CLIENTS:
        result = outcome(lambda: build(spec))
        if "ok" in result:
            result = {"ok": None}
        constructors.append({"spec": spec, **result})
    overrides = [
        outcome(lambda: download_overrides("dir/a.txt", filename=None, media_type=None, as_attachment=None)),
        outcome(lambda: download_overrides("dir/a.txt", filename="", media_type="text/plain", as_attachment=None)),
        outcome(lambda: download_overrides("dir/a.txt", filename="b c.txt", media_type=None, as_attachment=False)),
        outcome(lambda: download_overrides("a", filename=None, media_type="text", as_attachment=None)),
    ]
    return {
        "now": NOW.isoformat(),
        "clients": {name: CLIENTS[name] for name in CLIENTS},
        "cases": {"get": GET_CASES, "post": POST_CASES, "accel": ACCEL_CASES},
        "results": clients,
        "disabled": disabled_cases,
        "constructors": constructors,
        "overrides": overrides,
    }


def minio_spec() -> tuple[str, str, str]:
    """The disposable MinIO of ``scripts/with_minio.sh``.

    Returns:
        tuple[str, str, str]: Endpoint, access key and secret key.

    Raises:
        KeyError: Without ``TEMPEST_TEST_MINIO_ENDPOINT``: run through
            ``make fixtures``.
    """
    return (
        os.environ["TEMPEST_TEST_MINIO_ENDPOINT"],
        os.environ["TEMPEST_TEST_MINIO_ACCESS_KEY"],
        os.environ["TEMPEST_TEST_MINIO_SECRET_KEY"],
    )


def stat_value(stat: Any) -> dict[str, Any]:
    """The run-independent fields of an ``ObjectStat``.

    Args:
        stat (Any): The stat.

    Returns:
        dict[str, Any]: Everything but ``last_modified`` (only its presence)
        and ``raw``.
    """
    return {
        "bucket": stat.bucket,
        "key": stat.key,
        "size": stat.size,
        "etag": stat.etag,
        "content_type": stat.content_type,
        "metadata": dict(stat.metadata),
        "has_last_modified": stat.last_modified is not None,
    }


async def chunks(client: AsyncMinIOClient, key: str, **options: Any) -> list[int]:
    """The chunk sizes of ``stream_object``.

    Args:
        client (AsyncMinIOClient): The client.
        key (str): Object key.
        **options (Any): ``stream_object`` keyword arguments.

    Returns:
        list[int]: Length of every chunk, then the SHA-256 is in ``sha``.
    """
    stream = await client.stream_object(key, **options)
    return [len(chunk) async for chunk in stream]


def record_operations() -> list[dict[str, Any]]:
    """Run every operation, in order, against the disposable MinIO.

    Returns:
        list[dict[str, Any]]: One ``{"op", "outcome"}`` per call.
    """
    endpoint, access_key, secret_key = minio_spec()
    client = AsyncMinIOClient(endpoint, access_key, secret_key, default_bucket="tempest-ops")
    routed = BucketRoutedMinIOClient(
        endpoint, access_key, secret_key, default_bucket="tempest-ops",
        bucket_credentials={
            "routed-bucket": StorageBucketCredential(access_key=access_key, secret_key=SecretStr(secret_key)),
            "denied-bucket": StorageBucketCredential(access_key="nobody", secret_key=SecretStr("wrong-secret")),
        },
    )
    scratch = pathlib.Path(tempfile.mkdtemp(prefix="trs-s3-"))
    small_file = scratch / "small.bin"
    small_file.write_bytes(pattern(1024, 5))
    big_file = scratch / "big.bin"
    big_file.write_bytes(pattern(7 * MIB, 9))
    steps: list[tuple[str, Callable[[], Any]]] = [
        ("ensure_bucket", client.ensure_bucket),
        ("ensure_bucket", client.ensure_bucket),
        ("bucket_exists missing-bucket", lambda: client.bucket_exists("missing-bucket")),
        ("ensure_bucket other-bucket", lambda: client.ensure_bucket("other-bucket")),
        ("ensure_bucket Bad_Name", lambda: client.ensure_bucket("Bad_Name")),
        ("list_buckets", client.list_buckets),
        ("put a.txt", lambda: client.put_object(
            "a.txt", b"hello", content_type="text/plain",
            metadata={"owner": "ana", "Cache-Control": "no-cache", "x-amz-meta-team": "core"},
        )),
        ("put dir/b.bin", lambda: client.put_object("dir/b.bin", pattern(1000))),
        ("put dir/sub/c.txt", lambda: client.put_object("dir/sub/c.txt", b"c", content_type="text/plain")),
        ("put naïve key", lambda: client.put_object("naïve key+1.txt", "olá".encode(), content_type="text/plain")),
        ("put doc.pdf", lambda: client.put_object("doc.pdf", pattern(2000, 3), content_type="application/pdf")),
        ("put bad metadata", lambda: client.put_object("m.txt", b"m", metadata={"name": "José"})),
        ("put small part_size", lambda: client.put_object("m.txt", b"m", part_size=MIB)),
        ("put empty", lambda: client.put_object("empty.bin", b"")),
        ("put multipart", lambda: client.put_object("big.bin", pattern(11 * MIB + 3, 1), part_size=5 * MIB)),
        ("put unknown length", lambda: client.put_object(
            "stream.bin", io.BytesIO(pattern(6 * MIB, 2)), length=-1, part_size=5 * MIB,
        )),
        ("put unknown length one part", lambda: client.put_object(
            "stream-small.bin", io.BytesIO(pattern(100, 2)), length=-1, part_size=5 * MIB,
        )),
        ("fput small", lambda: client.fput_object("f/small.bin", small_file)),
        ("fput big", lambda: client.fput_object("f/big.bin", big_file, content_type="application/x-big")),
        ("stat a.txt", lambda: stat_value(asyncio.run(client.stat_object("a.txt")))),
        ("stat big.bin", lambda: stat_value(asyncio.run(client.stat_object("big.bin")))),
        ("stat missing", lambda: client.stat_object("missing.txt")),
        ("stat missing bucket", lambda: client.stat_object("x", bucket="missing-bucket")),
        ("list recursive", client.list_objects),
        ("list top", lambda: client.list_objects(recursive=False)),
        ("list dir/", lambda: client.list_objects("dir/", recursive=False)),
        ("list nothing", lambda: client.list_objects("nope/")),
        ("list missing bucket", lambda: client.list_objects(bucket="missing-bucket")),
        ("get a.txt", lambda: asyncio.run(client.get_object_bytes("a.txt")).decode()),
        ("get missing", lambda: client.get_object_bytes("missing.txt")),
        ("stream range", lambda: chunks(client, "dir/b.bin", chunk_size=300, offset=10, length=700)),
        ("stream offset", lambda: chunks(client, "dir/b.bin", chunk_size=256, offset=900)),
        ("stream whole", lambda: chunks(client, "big.bin")),
        ("stream zero length", lambda: chunks(client, "dir/b.bin", length=0)),
        ("stream missing", lambda: chunks(client, "missing.txt")),
        ("copy a.txt", lambda: client.copy_object("a.txt", "copy/a.txt")),
        ("copy to other-bucket", lambda: client.copy_object("a.txt", "a.txt", dest_bucket="other-bucket")),
        ("stat copy", lambda: stat_value(asyncio.run(client.stat_object("a.txt", bucket="other-bucket")))),
        ("copy missing", lambda: client.copy_object("missing.txt", "x.txt")),
        ("fget copy", lambda: asyncio.run(client.fget_object("copy/a.txt", scratch / "out" / "a.txt")).read_bytes().decode()),
        ("put_objects", lambda: client.put_objects([
            PutObjectItem("batch/1.txt", b"one", content_type="text/plain"),
            PutObjectItem("batch/2.txt", b"two"),
            PutObjectItem("batch/3.txt", b"uno"),
        ], max_concurrency=2)),
        ("get_objects_bytes", lambda: {
            key: value.decode() for key, value in asyncio.run(
                client.get_objects_bytes(["batch/2.txt", "batch/1.txt", "batch/2.txt"], max_concurrency=1),
            ).items()
        }),
        ("get_objects_bytes missing", lambda: client.get_objects_bytes(["batch/1.txt", "missing.txt"])),
        ("remove_objects", lambda: [
            [error.key, error.code, error.message]
            for error in asyncio.run(client.remove_objects(["batch/1.txt", "missing.txt", "batch/1.txt"]))
        ]),
        ("remove_objects none", lambda: client.remove_objects([])),
        ("remove dir/b.bin", lambda: client.remove_object("dir/b.bin")),
        ("remove missing", lambda: client.remove_object("missing.txt")),
        ("list after removals", client.list_objects),
        ("remove_bucket not empty", lambda: client.remove_bucket("other-bucket")),
        ("remove a.txt other", lambda: client.remove_object("a.txt", bucket="other-bucket")),
        ("remove_bucket", lambda: client.remove_bucket("other-bucket")),
        ("remove_bucket missing", lambda: client.remove_bucket("other-bucket")),
        ("routed ensure", lambda: routed.ensure_bucket("routed-bucket")),
        ("routed copy across", lambda: routed.copy_object("a.txt", "from-ops.txt", dest_bucket="routed-bucket")),
        ("routed stat copy", lambda: stat_value(asyncio.run(routed.stat_object("from-ops.txt", bucket="routed-bucket")))),
        ("routed copy same", lambda: routed.copy_object("from-ops.txt", "again.txt", source_bucket="routed-bucket", dest_bucket="routed-bucket")),
        ("routed denied exists", lambda: routed.bucket_exists("denied-bucket")),
        ("routed denied put", lambda: routed.put_object("x.txt", b"x", bucket="denied-bucket")),
        ("routed list_buckets", routed.list_buckets),
    ]
    recorded: list[dict[str, Any]] = []
    for name, step in steps:
        recorded.append({"op": name, "outcome": outcome(step)})
    for path in sorted(scratch.rglob("*"), reverse=True):
        path.unlink() if path.is_file() else path.rmdir()
    scratch.rmdir()
    return recorded


DOWNLOAD_REQUESTS: list[dict[str, Any]] = [
    {"key": "copy/a.txt", "headers": {}},
    {"key": "doc.pdf", "headers": {"range": "bytes=0-9"}},
    {"key": "doc.pdf", "headers": {"range": "bytes=-5"}},
    {"key": "doc.pdf", "headers": {"range": "bytes=5000-"}},
    {"key": "doc.pdf", "headers": {"range": "bytes=0-1,4-5"}},
    {"key": "doc.pdf", "query": {"inline": "1"}, "headers": {}},
    {"key": "doc.pdf", "headers": {"if-none-match": "ETAG"}},
    {"key": "doc.pdf", "headers": {"if-range": "\"nope\"", "range": "bytes=0-1"}},
    {"key": "naïve key+1.txt", "query": {"filename": "olá.txt"}, "headers": {}},
    {"key": "missing.txt", "headers": {}},
]
"""Requests to ``GET /files/{key}``; ``ETAG`` is replaced by the stored one."""

DOWNLOAD_HEADERS: tuple[str, ...] = (
    "content-type",
    "content-length",
    "content-range",
    "content-disposition",
    "accept-ranges",
    "etag",
    "cache-control",
    "x-content-type-options",
    "content-security-policy",
    "cross-origin-resource-policy",
)
"""Headers recorded per answer; ``Last-Modified`` is MinIO's clock."""


def record_download() -> dict[str, Any]:
    """Serve objects left by :func:`record_operations` through FastAPI.

    Returns:
        dict[str, Any]: The ``ETag`` of ``doc.pdf`` and every answer.
    """
    endpoint, access_key, secret_key = minio_spec()
    client = AsyncMinIOClient(endpoint, access_key, secret_key, default_bucket="tempest-ops")
    app = FastAPI()
    register_exception_handlers(app)

    @app.get("/files/{key:path}")
    async def serve(key: str, request: Request, inline: str | None = None, filename: str | None = None) -> Response:
        return await client.download_response(
            key, request=request, filename=filename, as_attachment=inline is None, cache_control="private",
        )

    etag: str = '"' + (asyncio.run(client.stat_object("doc.pdf")).etag or "") + '"'
    answers: list[dict[str, Any]] = []
    logging.disable(logging.CRITICAL)
    with TestClient(app, raise_server_exceptions=False) as http:
        for case in DOWNLOAD_REQUESTS:
            headers = {name: value.replace("ETAG", etag) for name, value in case["headers"].items()}
            response = http.get(f"/files/{case['key']}", params=case.get("query", {}), headers=headers)
            answers.append({
                "status": response.status_code,
                "headers": {name: response.headers[name] for name in DOWNLOAD_HEADERS if name in response.headers},
                "body_sha": sha(response.content),
                "body_len": len(response.content),
            })
    logging.disable(logging.NOTSET)
    return {"etag": etag, "answers": answers}


def record_storage_s3() -> dict[str, Any]:
    """Record the three parts.

    Returns:
        dict[str, Any]: ``presign``, ``operations`` and ``download``.
    """
    presign = record_presign()
    operations = record_operations()
    return {"presign": presign, "operations": operations, "download": record_download()}
