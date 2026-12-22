"""Record the Python Google Drive backend for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/google_drive.json``. Sections:

- ``constants`` and ``defaults``: the module constants and the defaults of
  every constructor argument.
- ``credentials``: what a service-account key parses to, or the
  ``ValueError``; ``config``: the refusals of the constructors.
- ``assertions``: the signed JWT, byte for byte (RS256 is deterministic).
- ``tokens``: token exchanges and the cache, against a scripted clock.
- ``escapes``: ``escape_query_value``; ``files``: ``from_resource``.
- ``calls``: every storage and client call against a scripted transport,
  with the requests it sent, the delays it slept and what it answered.

No request leaves the process: ``httpx`` runs on a ``MockTransport``. The
RSA key is the throwaway test key the push fixtures already use, written
once, under ``key``.
"""

import asyncio
import hashlib
import inspect
import json
from collections.abc import AsyncIterator
from datetime import timedelta
from typing import Any
from urllib.parse import parse_qs

import httpx
from python_push_support import SERVICE_ACCOUNT_KEY

from tempest_fastapi_sdk.exceptions.base import AppException
from tempest_fastapi_sdk.integrations.storage import google_drive
from tempest_fastapi_sdk.integrations.storage.google_drive import (
    DRIVE_FILE_SCOPE,
    DRIVE_SCOPE,
    GoogleDriveClient,
    GoogleDriveFile,
    GoogleDriveUploadStorage,
    ServiceAccountCredentials,
    ServiceAccountTokenProvider,
    escape_query_value,
)
from tempest_fastapi_sdk.utils.storage_backends import UploadResult

SERVER: str = "http://drive.local"
"""Stands for the address of the Rust test server, ``{server}`` in a reply."""

EMAIL: str = "uploader@demo-project.iam.gserviceaccount.com"
FOLDER: str = "folder-123"
PIECE: int = 256 * 1024
HEADERS: tuple[str, ...] = (
    "authorization", "accept", "content-type", "content-length", "content-range", "x-upload-content-type",
)
"""The request headers compared; the rest belongs to the HTTP stack."""

INFO: dict[str, Any] = {
    "type": "service_account",
    "project_id": "demo-project",
    "private_key_id": "kid-0001",
    "private_key": SERVICE_ACCOUNT_KEY,
    "client_email": EMAIL,
    "token_uri": f"{SERVER}/token",
}

CONSTANTS: tuple[str, ...] = (
    "APP_PROPERTY_MAX_BYTES", "ASSERTION_LIFETIME_SECONDS", "DEFAULT_HTTP_TIMEOUT_SECONDS", "DEFAULT_MAX_RETRIES",
    "DEFAULT_UPLOAD_CHUNK_SIZE", "DRIVE_API_BASE_URL", "DRIVE_FILE_SCOPE", "DRIVE_SCOPE", "DRIVE_UPLOAD_BASE_URL",
    "FILE_FIELDS", "GOOGLE_DRIVE_BACKEND", "GOOGLE_TOKEN_URI", "JWT_BEARER_GRANT_TYPE", "RESUME_INCOMPLETE",
    "TEMPEST_KEY_PROPERTY", "TOKEN_REFRESH_MARGIN_SECONDS", "UPLOAD_CHUNK_GRANULARITY", "UPLOAD_SESSION_NOT_FOUND_REASON",
)


def _without(name: str) -> dict[str, Any]:
    """The key file without one field.

    Args:
        name (str): The field.

    Returns:
        dict[str, Any]: The remaining fields.
    """
    return {key: value for key, value in INFO.items() if key != name}


CREDENTIALS: list[str] = [
    json.dumps(info) for info in (
        INFO, _without("token_uri"), _without("private_key_id"), _without("client_email"), _without("private_key"),
        _without("type"), {**INFO, "type": "authorized_user"}, {**INFO, "client_email": ""}, {**INFO, "private_key": 3},
        {**INFO, "token_uri": ""}, {**INFO, "token_uri": None, "private_key_id": 7}, {**INFO, "private_key_id": ""},
        [], "text", None,
    )
] + ["", "{", '{"private_key": "-----BEGIN PRIVATE KEY-----abc']


def _error(status: int, reason: str = "backendError", message: str = "Scripted failure", **headers: str) -> dict[str, Any]:
    """A Google API error answer.

    Args:
        status (int): The HTTP status.
        reason (str): ``error.errors[0].reason``.
        message (str): ``error.message``.
        **headers (str): Reply headers, ``_`` for ``-``.

    Returns:
        dict[str, Any]: The reply.
    """
    body = {"error": {"code": status, "message": message, "errors": [{"domain": "global", "reason": reason, "message": message}]}}
    return {"status": status, "headers": {key.replace("_", "-"): value for key, value in headers.items()}, "body": json.dumps(body)}


def _json(body: Any, status: int = 200) -> dict[str, Any]:
    """A JSON answer.

    Args:
        body (Any): The document.
        status (int): The HTTP status.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": status, "body": json.dumps(body)}


def _held(last: int | str | None) -> dict[str, Any]:
    """A ``308`` naming the last byte held.

    Args:
        last (int | str | None): The last byte, a whole header value, or
            ``None`` for no header.

    Returns:
        dict[str, Any]: The reply.
    """
    if last is None:
        return {"status": 308}
    return {"status": 308, "headers": {"Range": last if isinstance(last, str) else f"bytes=0-{last}"}}


def _file(file_id: str = "file-1", **changes: Any) -> dict[str, Any]:
    """A ``File`` resource.

    Args:
        file_id (str): Its id.
        **changes (Any): Fields to replace; ``None`` removes one.

    Returns:
        dict[str, Any]: The resource.
    """
    fields: dict[str, Any] = {
        "id": file_id, "name": "u1.png", "mimeType": "image/png", "size": "8",
        "webViewLink": f"https://drive.google.com/file/d/{file_id}/view", "appProperties": {"tempest_key": "k"}, **changes,
    }
    return {key: value for key, value in fields.items() if value is not None}


NONE: dict[str, Any] = _json({"files": []})
SESSION: dict[str, Any] = {"status": 200, "headers": {"Location": "{server}/session?uploadType=resumable&upload_id=S1"}}
DONE: dict[str, Any] = _json(_file())
DROP: dict[str, Any] = {"drop": True}
OPENED: list[dict[str, Any]] = [NONE, SESSION]
DATA: dict[str, Any] = {"call": "write_stream", "key": "k", "parts": [["data", 1]]}

RESOURCES: list[dict[str, Any]] = [
    _file(), {"id": "x"}, {}, {"id": ""}, {"id": 3}, _file(size=12), _file(size=""), _file(size="1.5"), _file(size=1.5),
    _file(name=5, mimeType=5, webViewLink=5, appProperties=[1]),
    _file(appProperties={"a": 1, "b": True, "c": None, "d": 1.0, "e": "é", "f": [1, "x"]}),
]

CALLS: list[dict[str, Any]] = [
    {"name": "small file", "call": "write_stream", "key": "avatars/u1.png", "parts": [["\u00e9PNG", 1], ["rest", 1]],
     "kwargs": {"content_type": "image/png"}, "replies": [*OPENED, DONE]},
    {"name": "created is 201", **DATA, "replies": [*OPENED, {**DONE, "status": 201}]},
    {"name": "empty file", **DATA, "parts": [], "replies": [*OPENED, _json(_file(size="0"))]},
    {"name": "empty chunks", **DATA, "parts": [["", 2], ["x", 1]], "replies": [*OPENED, DONE]},
    {"name": "metadata", **DATA, "kwargs": {"metadata": {"owner": "u1", "ação": "é"}}, "replies": [*OPENED, DONE]},
    {"name": "reserved metadata", **DATA, "kwargs": {"metadata": {"tempest_key": "x"}}},
    {"name": "long key", **DATA, "key": "k" * 114},
    {"name": "long unicode key", **DATA, "key": "é" * 57},
    {"name": "longest key", **DATA, "key": "k" * 113, "replies": [*OPENED, DONE]},
    {"name": "long metadata", **DATA, "kwargs": {"metadata": {"it's": "n" * 124}}},
    *[
        {"name": f"file name of {key!r}", **DATA, "key": key, "replies": [*OPENED, DONE]}
        for key in ("a/b/", "/", "", "a//", "docs/it's a\\b & c+d é.txt")
    ],
    {"name": "replaces the first match", **DATA, "replies": [_json({"files": [_file("a/b c"), _file("other")]}), SESSION, DONE]},
    {"name": "missing link is read back", **DATA, "replies": [*OPENED, _json(_file(webViewLink=None)), _json(_file(size=None))]},
    {"name": "no link at all", **DATA, "replies": [*OPENED, _json(_file(webViewLink=None)), _json(_file(webViewLink=None, size=None))]},
    {"name": "link read fails", **DATA, "replies": [*OPENED, _json(_file(webViewLink=None)), _error(404, "notFound")]},
    {"name": "folder missing on search", **DATA, "replies": [_error(404, "notFound", "File not found: folder-123.")]},
    {"name": "folder missing on create", **DATA, "replies": [NONE, _error(404, "notFound")]},
    {"name": "file missing on replace", **DATA, "replies": [_json({"files": [_file()]}), _error(404, "notFound")]},
    {"name": "no principal", **DATA, "principal": None, "replies": [_error(404, "notFound")]},
    {"name": "no location", **DATA, "replies": [NONE, {"status": 200}]},
    {"name": "session refused", **DATA, "replies": [NONE, _error(403, "storageQuotaExceeded", "Quota of a@b.com, Bearer abcdef0123456789")]},
    {"name": "validator accepts", **DATA, "validator": "data", "parts": [["data", 1], ["more", 1]], "replies": [*OPENED, DONE]},
    {"name": "validator rejects", **DATA, "validator": "PNG", "replies": [NONE]},
    {"name": "validator of an empty stream", **DATA, "validator": "PNG", "parts": [], "replies": [*OPENED, DONE]},
    {"name": "too large", **DATA, "parts": [["x", 100 * 1024]] * 6, "kwargs": {"max_size_bytes": 500 * 1024}, "replies": [*OPENED, _held(PIECE - 1)]},
    {"name": "too large at once", **DATA, "kwargs": {"max_size_bytes": 3}, "replies": [NONE]},
    {"name": "exact size", **DATA, "kwargs": {"max_size_bytes": 4}, "replies": [*OPENED, DONE]},
    {"name": "pieces", **DATA, "parts": [["0123456789abcdef", 6400]] * 6, "replies": [*OPENED, _held(PIECE - 1), _held(2 * PIECE - 1), DONE]},
    {"name": "one whole piece", **DATA, "parts": [["a", PIECE]], "replies": [*OPENED, DONE]},
    {"name": "two whole pieces", **DATA, "parts": [["a", PIECE], ["b", PIECE]], "replies": [*OPENED, _held(PIECE - 1), DONE]},
    {"name": "two pieces a chunk", **DATA, "chunk_size": 2 * PIECE, "parts": [["a", PIECE], ["b", PIECE], ["c", 1]], "replies": [*OPENED, _held(2 * PIECE - 1), DONE]},
    {"name": "partial range", **DATA, "parts": [["ab", PIECE], ["c", 1000]], "replies": [*OPENED, _held(99_999), _held(100_000 + PIECE - 1), DONE]},
    {"name": "stalls then goes on", **DATA, "replies": [*OPENED, _held(None), _held(None), DONE]},
    {"name": "stalled", **DATA, "max_retries": 2, "replies": [*OPENED, _held(None), _held(None), _held(None)]},
    {"name": "last piece kept but not closed", **DATA, "replies": [*OPENED, _held(3), DONE]},
    {"name": "regressed", **DATA, "parts": [["x", 3 * PIECE]], "replies": [*OPENED, _held(PIECE - 1), _held(99_999)]},
    {"name": "overrun", **DATA, "python_bug": True, "parts": [["x", PIECE + 10]], "replies": [*OPENED, _held(PIECE + 4), DONE]},
    *[
        {"name": f"range {value!r}", **DATA, "replies": [*OPENED, _held(value)]}
        for value in ("bytes=0-x", "bytes=0-", "0-3", "bytes=3")
    ],
    {"name": "blank range number", **DATA, "parts": [["ab", 2]], "replies": [*OPENED, _held("bytes=0- 1"), DONE]},
    {"name": "503 then resent", **DATA, "parts": [["z", PIECE + 10]], "replies": [*OPENED, _error(503), _held(None), _held(PIECE - 1), DONE]},
    {"name": "503 but some kept", **DATA, "parts": [["z", PIECE]], "replies": [*OPENED, _error(500), _held(99), DONE]},
    {"name": "503 but complete", **DATA, "replies": [*OPENED, _error(502), DONE]},
    {"name": "drop then resent", **DATA, "replies": [*OPENED, DROP, _held(None), DONE]},
    {"name": "drop twice", **DATA, "replies": [*OPENED, DROP, DROP, DONE]},
    {"name": "status query refused softly", **DATA, "replies": [*OPENED, _error(504), _error(429), DONE]},
    {"name": "status query refused", **DATA, "replies": [*OPENED, _error(503), _error(400, "badRequest")]},
    {"name": "session lost on a piece", **DATA, "replies": [*OPENED, _error(404, "notFound")]},
    {"name": "session lost on a query", **DATA, "replies": [*OPENED, _error(503), _error(404, "notFound")]},
    {"name": "piece retries run out", **DATA, "max_retries": 2, "replies": [*OPENED, _error(429), _held(None), _error(429), _held(None), _error(429)]},
    {"name": "piece drops run out", **DATA, "max_retries": 1, "replies": [*OPENED, DROP, DROP, DROP]},
    {"name": "piece refused", **DATA, "replies": [*OPENED, _error(403, "insufficientFilePermissions")]},
    {"name": "piece rate limited", **DATA, "replies": [*OPENED, _error(403, "rateLimitExceeded"), _held(None), DONE]},
    {"name": "retry after", **DATA, "replies": [_error(429, Retry_After="7"), *OPENED, _error(503, Retry_After=" 3.5 "), _held(None), DONE]},
    {"name": "answer without id", **DATA, "replies": [*OPENED, _json({"name": "x"})]},
    *[
        {"name": f"retry after {value!r} of {status}", "call": "exists", "key": "k", "replies": [_error(status, Retry_After=value), NONE]}
        for status, value in ((429, "3600"), (503, "Wed, 21 Oct 2026 07:28:00 GMT"), (500, "7"), (503, "-1"), (503, "0"), (429, "inf"), (429, "nan"))
    ],
    {"name": "backoff", "call": "exists", "key": "k", "max_retries": 7, "replies": [_error(500)] * 8},
    {"name": "no retries", "call": "exists", "key": "k", "max_retries": 0, "replies": [_error(500)]},
    {"name": "drops", "call": "exists", "key": "k", "max_retries": 1, "replies": [DROP, DROP]},
    {"name": "drop once", "call": "exists", "key": "k", "replies": [DROP, NONE]},
    {"name": "user rate limit", "call": "exists", "key": "k", "replies": [_error(403, "userRateLimitExceeded"), NONE]},
    {"name": "second reason is a rate limit", "call": "exists", "key": "k",
     "replies": [_json({"error": {"errors": [{"reason": "x"}, 3, {"reason": "rateLimitExceeded"}]}}, 403), NONE]},
    *[
        {"name": f"error body {body}", "call": "exists", "key": "k", "replies": [{"status": 400, "body": body}]}
        for body in (
            "", "<html>", "[]", "{}", '{"error": "x"}', '{"error": {"status": "INVALID_ARGUMENT", "message": "m"}}',
            '{"error": {"errors": [], "status": "S"}}', '{"error": {"errors": [3], "message": 5}}',
            '{"error": {"errors": [{"reason": 5}], "status": "S"}}', '{"error": {"errors": [{"reason": ""}], "status": "S"}}',
            '{"error": {"message": "token ya29.a0AfH6SMBxxxxxxxxxxxxxxxx for me@example.com"}}',
        )
    ],
    {"name": "exists", "call": "exists", "key": "k", "replies": [_json({"files": [_file()]})]},
    {"name": "exists nowhere", "call": "exists", "key": "k", "replies": [NONE]},
    {"name": "shared drive", "call": "exists", "key": "it's", "drive_id": "0ASharedDrive", "replies": [NONE]},
    {"name": "blank drive", "call": "exists", "key": "k", "drive_id": "", "replies": [NONE]},
    {"name": "odd folder", "call": "exists", "key": "k", "folder_id": "it's\\", "replies": [_error(404, "notFound")]},
    {"name": "delete", "call": "delete", "key": "k", "replies": [_json({"files": [_file("a"), _file("b/ç")]}), {"status": 204}, _error(404, "notFound")]},
    {"name": "delete 200", "call": "delete", "key": "k", "replies": [_json({"files": [_file()]}), {"status": 200}]},
    {"name": "delete gone", "call": "delete", "key": "k", "replies": [_json({"files": [_file()]}), _error(404, "notFound")]},
    {"name": "delete nothing", "call": "delete", "key": "k", "replies": [NONE]},
    {"name": "delete refused", "call": "delete", "key": "k", "replies": [_json({"files": [_file()]}), _error(403, "forbidden")]},
    {"name": "link", "call": "web_view_link", "key": "k", "replies": [_json({"files": [_file("a"), _file("b")]})]},
    {"name": "no link", "call": "web_view_link", "key": "k", "replies": [NONE]},
    {"name": "presigned", "call": "presigned_url", "key": "k"},
    {"name": "find pages", "call": "find", "key": "k", "replies": [
        _json({"files": [_file("a"), 3, None], "nextPageToken": "p 2&"}), _json({"nextPageToken": "p3"}), _json({"files": [_file("c")], "nextPageToken": ""}),
    ]},
    {"name": "find a list", "call": "find", "key": "k", "replies": [_json([])]},
    {"name": "find without id", "call": "find", "key": "k", "replies": [_json({"files": [{}]})]},
    {"name": "get", "call": "get_file", "key": "a/b c~é", "replies": [_json(_file())]},
    {"name": "get missing", "call": "get_file", "key": "x", "replies": [_error(404, "notFound", "File not found: x.")]},
    {"name": "page size", "call": "list_files", "key": "trashed = false", "replies": [NONE]},
]


class StaticToken:
    """An ``AccessTokenProvider`` with a fixed token."""

    async def access_token(self) -> str:
        """Return the token.

        Returns:
            str: ``test-token``.
        """
        return "test-token"


class Script:
    """A transport that answers scripted replies and records requests."""

    def __init__(self, replies: list[dict[str, Any]]) -> None:
        """Keep the replies.

        Args:
            replies (list[dict[str, Any]]): One per expected request.
        """
        self.replies: list[dict[str, Any]] = list(replies)
        self.sent: list[Any] = []

    def __call__(self, request: httpx.Request) -> httpx.Response:
        """Record a request and answer the next reply.

        Args:
            request (httpx.Request): What the backend sent.

        Returns:
            httpx.Response: The scripted reply.

        Raises:
            httpx.TransportError: For a ``drop`` reply.
        """
        body: bytes = request.content
        shown: Any = [len(body), hashlib.sha256(body).hexdigest()] if len(body) > 1000 else body.decode()
        headers = {name: request.headers[name] for name in HEADERS if name in request.headers}
        sent: dict[str, Any] = {"method": request.method, "target": request.url.raw_path.decode(), "headers": headers, "body": shown}
        self.sent.append(sent)
        reply: dict[str, Any] = self.replies.pop(0)
        if reply.get("drop"):
            raise httpx.TransportError("dropped")
        replied = {name: value.replace("{server}", SERVER) for name, value in reply.get("headers", {}).items()}
        return httpx.Response(reply["status"], headers=replied, content=reply.get("body", "").encode())


def _failure(error: Exception) -> dict[str, Any]:
    """Describe what a call raised.

    Args:
        error (Exception): The exception.

    Returns:
        dict[str, Any]: The envelope fields of an ``AppException``, or the
        message of a ``ValueError``.
    """
    if isinstance(error, AppException):
        return {"app": {"status": error.status_code, "code": error.code, "message": error.message, "details": error.details}}
    return {"error": str(error)}


def _dump(value: Any) -> Any:
    """Turn an answer into JSON.

    Args:
        value (Any): A result of the backend.

    Returns:
        Any: Its fields.
    """
    if isinstance(value, UploadResult):
        return {"key": value.key, "size": value.size, "path": value.path, "url": value.url}
    if isinstance(value, GoogleDriveFile):
        return {name: getattr(value, name) for name in ("id", "name", "mime_type", "size", "web_view_link", "app_properties")}
    if isinstance(value, list):
        return [_dump(item) for item in value]
    return value


async def _parts(parts: list[list[Any]]) -> AsyncIterator[bytes]:
    """Yield a payload.

    Args:
        parts (list[list[Any]]): ``[text, repeat]`` per chunk.

    Yields:
        bytes: The chunks.
    """
    for text, repeat in parts:
        yield text.encode() * repeat


async def _call(case: dict[str, Any]) -> dict[str, Any]:
    """Run one call against its scripted replies.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, the requests, the delays and the answer.
    """
    script: Script = Script(case.get("replies", []))
    slept: list[float] = []

    async def sleep(delay: float) -> None:
        """Record a delay instead of waiting.

        Args:
            delay (float): Seconds.
        """
        slept.append(delay)

    result: dict[str, Any] = {}
    async with httpx.AsyncClient(transport=httpx.MockTransport(script)) as http:
        client: GoogleDriveClient = GoogleDriveClient(
            token_provider=StaticToken(), http_client=http, principal_email=case.get("principal", EMAIL),
            chunk_size=case.get("chunk_size", PIECE), max_retries=case.get("max_retries", 3), sleep=sleep,
            api_base_url=f"{SERVER}/drive/v3/", upload_base_url=f"{SERVER}/upload/drive/v3",
        )
        storage: GoogleDriveUploadStorage = GoogleDriveUploadStorage(
            client, folder_id=case.get("folder_id", FOLDER), drive_id=case.get("drive_id")
        )
        key: str = case["key"]
        try:
            if case["call"] == "write_stream":
                prefix: str | None = case.get("validator")
                answer: Any = await storage.write_stream(
                    key, _parts(case["parts"]),
                    validator=None if prefix is None else lambda head: head.startswith(prefix.encode()), **case.get("kwargs", {}),
                )
            elif case["call"] == "get_file":
                answer = await client.get_file(key)
            elif case["call"] == "list_files":
                answer = await client.list_files(key, page_size=7)
            elif case["call"] == "presigned_url":
                answer = await storage.presigned_url(key, expires=timedelta(minutes=5))
            else:
                answer = await getattr(storage, case["call"])(key)
            result["ok"] = _dump(answer)
        except (AppException, ValueError) as error:
            result.update(_failure(error))
    assert not script.replies, case["name"]
    return {**case, "sent": script.sent, "slept": slept, **result}


TOKEN: dict[str, Any] = _json({"access_token": "ya29.one", "expires_in": 3599, "token_type": "Bearer"})
SECOND: dict[str, Any] = _json({"access_token": "ya29.two", "expires_in": 3599})

TOKENS: list[dict[str, Any]] = [
    {"name": "cached to the margin", "at": [1000.75, 4299.7, 4299.75], "replies": [TOKEN, SECOND]},
    {"name": "own margin", "margin": 10.0, "at": [0.0, 3588.0, 3589.0], "replies": [TOKEN, SECOND]},
    {"name": "short lived", "at": [0.0, 49.0, 50.0], "replies": [_json({"access_token": "a", "expires_in": 100}), SECOND]},
    *[
        {"name": f"expires_in {value!r}", "at": [0.0, 3299.0, 3300.0], "replies": [_json({"access_token": "a", "expires_in": value}), SECOND]}
        for value in (None, 0, -5, "60")
    ],
    {"name": "refused then taken", "at": [0.0, 0.0], "replies": [
        _json({"error": "invalid_grant", "error_description": "Invalid JWT Signature."}, 400), TOKEN,
    ]},
    *[
        {"name": f"refused {status} {body}", "at": [0.0], "replies": [{"status": status, "body": body}]}
        for status, body in (
            (401, ""), (500, "<html>"), (400, "[]"), (400, '{"error": 5, "error_description": 5}'), (400, '{"error": ""}'),
            (400, '{"error": "invalid_client", "error_description": "no account me@example.com"}'), (201, '{"access_token": "x"}'),
        )
    ],
    *[
        {"name": f"no token in {body}", "at": [0.0], "replies": [{"status": 200, "body": body}]}
        for body in ("", "[]", "{}", '{"access_token": ""}', '{"access_token": 5}')
    ],
    {"name": "unreachable", "at": [0.0], "replies": [DROP]},
    {"name": "not a key", "info": {"private_key": "not a pem at all"}, "at": [0.0], "replies": []},
    {"name": "bad der", "info": {"private_key": "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"}, "at": [0.0], "replies": []},
    {"name": "no line breaks", "info": {"private_key": SERVICE_ACCOUNT_KEY.replace("\n", "\\n")}, "at": [0.0], "replies": []},
    {"name": "no header", "info": {"private_key": "\n".join(SERVICE_ACCOUNT_KEY.splitlines()[1:-1])}, "at": [0.0], "replies": []},
]


async def _token(case: dict[str, Any]) -> dict[str, Any]:
    """Ask for a token at each scripted time.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, the requests (the assertion cut out: its
        ``aud`` is the server's address) and the answers.
    """
    script: Script = Script(case["replies"])
    now: list[float] = [0.0]
    options: dict[str, Any] = {"refresh_margin_seconds": case["margin"]} if "margin" in case else {}
    answers: list[Any] = []
    async with httpx.AsyncClient(transport=httpx.MockTransport(script)) as http:
        provider: ServiceAccountTokenProvider = ServiceAccountTokenProvider(
            ServiceAccountCredentials.from_info({**INFO, **case.get("info", {})}),
            http_client=http, clock=lambda: now[0], **options,
        )
        for at in case["at"]:
            now[0] = at
            try:
                answers.append({"ok": await provider.access_token()})
            except AppException as error:
                answers.append(_failure(error))
    assert not script.replies, case["name"]
    sent: list[Any] = []
    for request in script.sent:
        request["headers"].pop("content-length")
        assertion: str = parse_qs(request["body"])["assertion"][0]
        sent.append({**request, "body": request["body"].replace(assertion, "ASSERTION")})
    return {**case, "sent": sent, "answers": answers}


def _assertions() -> list[dict[str, Any]]:
    """Sign assertions.

    Returns:
        list[dict[str, Any]]: The input and the JWS.
    """
    cases: list[tuple[dict[str, Any], list[str], int]] = [
        (INFO, [DRIVE_SCOPE], 1_800_000_000),
        (INFO, [DRIVE_FILE_SCOPE, DRIVE_SCOPE], 0),
        ({**INFO, "private_key_id": "", "client_email": "conta-é@x"}, [DRIVE_SCOPE], 1),
        (_without("private_key_id"), ["a/b"], 1_800_000_000),
    ]
    found: list[dict[str, Any]] = []
    for info, scopes, issued_at in cases:
        provider = ServiceAccountTokenProvider(
            ServiceAccountCredentials.from_info(info), http_client=httpx.AsyncClient(), scopes=scopes
        )
        found.append({"info": info, "scopes": scopes, "issued_at": issued_at, "assertion": provider._assertion(issued_at)})
    return found


def _credentials() -> list[Any]:
    """Parse every key document.

    Returns:
        list[Any]: ``[text, fields or error]``.
    """
    found: list[Any] = []
    for text in CREDENTIALS:
        try:
            parsed = ServiceAccountCredentials.from_json(text)
        except ValueError as error:
            found.append([text, _failure(error)])
        else:
            fields = ("client_email", "private_key", "private_key_id", "token_uri")
            found.append([text, {"ok": {name: getattr(parsed, name) for name in fields}}])
    return found


def _config() -> list[Any]:
    """Collect the refusals of the constructors.

    Returns:
        list[Any]: ``[arguments, message]``, the message ``None`` when
        accepted.
    """
    inline: str = json.dumps(INFO)
    cases: list[dict[str, Any]] = [
        {"folder_id": FOLDER, "credentials_json": inline},
        {"folder_id": ""},
        {"folder_id": "", "credentials_json": ""},
        {"folder_id": "", "credentials_json": inline},
        {"folder_id": FOLDER, "credentials_json": "{"},
        {"folder_id": FOLDER, "credentials_json": inline, "scopes": []},
        {"folder_id": FOLDER, "credentials_json": inline, "scopes": [], "chunk_size": 1},
        *[{"folder_id": FOLDER, "credentials_json": inline, "chunk_size": size} for size in (0, 1, 300 * 1024, 512 * 1024)],
    ]
    found: list[Any] = []
    for case in cases:
        try:
            GoogleDriveUploadStorage.from_service_account(**case)
            found.append([case, None])
        except ValueError as error:
            found.append([case, str(error)])
    return found


def _files() -> list[Any]:
    """Parse ``File`` resources.

    Returns:
        list[Any]: ``[resource, fields or error]``.
    """
    found: list[Any] = []
    for resource in RESOURCES:
        try:
            found.append([resource, {"ok": _dump(GoogleDriveFile.from_resource(resource))}])
        except AppException as error:
            found.append([resource, _failure(error)])
    return found


def _masked(value: Any) -> Any:
    """Write the test key as a placeholder, so the fixture holds it once.

    Args:
        value (Any): A JSON value.

    Returns:
        Any: The value with ``{key}`` for the key and ``{escaped_key}`` for
        the key inside a JSON text.
    """
    if isinstance(value, str):
        escaped: str = SERVICE_ACCOUNT_KEY.replace("\n", "\\n")
        return value.replace(SERVICE_ACCOUNT_KEY, "{key}").replace(escaped, "{escaped_key}")
    if isinstance(value, list):
        return [_masked(item) for item in value]
    if isinstance(value, dict):
        return {name: _masked(item) for name, item in value.items()}
    return value


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    client = inspect.signature(GoogleDriveClient.__init__).parameters
    writing = inspect.signature(GoogleDriveUploadStorage.write_stream).parameters
    return {
        "constants": {
            **{name: getattr(google_drive, name) for name in CONSTANTS},
            **{name: sorted(getattr(google_drive, name)) for name in ("RATE_LIMIT_REASONS", "RETRYABLE_STATUSES", "RETRY_AFTER_STATUSES")},
        },
        "defaults": {
            **{name: client[name].default for name in ("chunk_size", "max_retries", "backoff_base_seconds", "backoff_max_seconds", "api_base_url", "upload_base_url")},
            "page_size": inspect.signature(GoogleDriveClient.list_files).parameters["page_size"].default,
            "content_type": writing["content_type"].default,
            "scopes": list(inspect.signature(GoogleDriveUploadStorage.from_service_account).parameters["scopes"].default),
        },
        "key": SERVICE_ACCOUNT_KEY,
        "credentials": _masked(_credentials()),
        "config": _masked(_config()),
        "assertions": _masked(_assertions()),
        "info": _masked(INFO),
        "tokens": _masked([await _token(case) for case in TOKENS]),
        "escapes": [[value, escape_query_value(value)] for value in ("plain.txt", "it's.txt", "a\\b", "\\'", "")],
        "files": _files(),
        "calls": [await _call(case) for case in CALLS],
    }


def record_google_drive() -> dict[str, Any]:
    """Run the recorder on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())


if __name__ == "__main__":
    print(json.dumps(record_google_drive(), ensure_ascii=False, indent=2))
