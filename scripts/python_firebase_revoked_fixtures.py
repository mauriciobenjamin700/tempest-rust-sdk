"""Record ``FirebaseAuth(check_revoked=True)`` for the Rust contract.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/firebase_revoked.json``.

The real ``firebase_admin`` 7.5 verifies the ID token (signing keys and
clock faked as in ``scripts/python_auth_firebase_fixtures.py``) and then
asks the Identity Toolkit for the user (``accounts:lookup``), with a bearer
token from the service account's ``token_uri``. Both endpoints point at
:class:`FakePushServer`; ``utcnow`` is fixed, so the RS256 assertion is the
same on every run, and neither ``urllib3`` nor ``google-auth`` sleep
between retries. ``x-goog-api-client`` and ``x-client-version`` name the
interpreter and the library, so they are recorded as ``METRICS``.

Each step records the status, the body, and every request the fake server
received.
"""

from __future__ import annotations

import asyncio
import base64
import json
import os
import types
from typing import Any
from unittest import mock

import firebase_admin
import google.auth._exponential_backoff as google_backoff
import google.auth._helpers as google_helpers
import httpx
import urllib3.util.retry
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding
from fastapi import Depends, FastAPI
from firebase_admin import _token_gen, _user_mgt
from python_auth_firebase_fixtures import (
    FIXED_NOW,
    NOW,
    PROJECT_ID,
    _certificate,
    _claims,
    _identity,
    _jwk,
    _key,
    _segment,
)
from python_push_support import SERVICE_ACCOUNT_KEY, FakePushServer

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.auth.firebase import FirebaseAuth, FirebaseIdentity

LOOKUP: str = f"/v1/projects/{PROJECT_ID}/accounts:lookup"
"""Where the fake server takes ``accounts:lookup``."""

IAT: int = NOW - 60
"""The ``iat`` of the valid token."""

REDACTED: frozenset[str] = frozenset({"x-goog-api-client", "x-client-version"})
"""Headers that name the runtime, recorded as ``METRICS``."""


def service_account(port: int) -> dict[str, Any]:
    """The service account, its token endpoint on the fake server."""
    return {
        "type": "service_account",
        "project_id": PROJECT_ID,
        "private_key_id": "key-1",
        "private_key": SERVICE_ACCOUNT_KEY,
        "client_email": f"firebase-adminsdk@{PROJECT_ID}.iam.gserviceaccount.com",
        "client_id": "1",
        "token_uri": f"http://127.0.0.1:{port}/token",
    }


def token_reply(token: str) -> dict[str, Any]:
    """A token endpoint answer."""
    return {"status": 200, "body": json.dumps({"access_token": token, "expires_in": 3600, "token_type": "Bearer"})}


def user(**fields: Any) -> dict[str, Any]:
    """An ``accounts:lookup`` answer with one user."""
    record = {"localId": "user-1", "email": "ada@example.com", **fields}
    return {"status": 200, "body": json.dumps({"kind": "identitytoolkit#GetAccountInfoResponse", "users": [record]})}


def error(status: int, message: str) -> dict[str, Any]:
    """An Identity Toolkit error answer."""
    return {"status": status, "body": json.dumps({"error": {"code": status, "message": message}})}


NO_USER: dict[str, Any] = {"status": 200, "body": json.dumps({"kind": "identitytoolkit#GetAccountInfoResponse"})}

STEPS: list[dict[str, Any]] = [
    {"path": "/identity", "token": "valid", "replies": {"/token": [token_reply("t1")], LOOKUP: [user(validSince=str(IAT - 100))]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user()]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(validSince=str(IAT))]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(validSince=str(IAT + 1))]}},
    {"path": "/optional", "token": "valid", "replies": {LOOKUP: [user(validSince=str(IAT + 1))]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(disabled=True)]}},
    {"path": "/optional", "token": "valid", "replies": {LOOKUP: [user(disabled=True)]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(disabled=False, validSince=str(IAT + 1))]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(disabled=True, validSince=str(IAT + 1))]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(validSince="soon")]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(disabled="false")]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [{**user(), "status": 404}]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [user(validSince=IAT + 1)]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [NO_USER]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [error(400, "USER_NOT_FOUND")]}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [error(503, "UNAVAILABLE")] * 5}},
    {"path": "/identity", "token": "valid", "replies": {LOOKUP: [error(503, "UNAVAILABLE"), user()]}},
    {"path": "/optional", "token": "valid", "replies": {LOOKUP: [NO_USER]}},
    {
        "path": "/identity",
        "token": "valid",
        "replies": {LOOKUP: [error(401, "INVALID_CREDENTIALS"), user()], "/token": [token_reply("t2")]},
    },
    {"path": "/identity", "token": "expired", "replies": {}},
    {"path": "/identity", "token": "wrong_aud", "replies": {}},
    {"path": "/cold/identity", "token": "valid", "replies": {"/token": [error(400, "invalid_grant")]}},
    {"path": "/cold/identity", "token": "valid", "replies": {"/token": [token_reply("t3")], LOOKUP: [user()]}},
]
"""Every request, with what the fake server answers to it."""


def _redact(received: dict[str, list[dict[str, Any]]]) -> dict[str, list[dict[str, Any]]]:
    """Write ``METRICS`` for the headers that name the runtime."""
    for requests in received.values():
        for request in requests:
            request["headers"] = [[name, "METRICS" if name in REDACTED else value] for name, value in request["headers"]]
    return received


def _mount(app: FastAPI, prefix: str, auth: FirebaseAuth) -> None:
    """``/identity`` and ``/optional`` of ``auth`` under ``prefix``."""

    @app.get(f"{prefix}/identity")
    async def identity(value: FirebaseIdentity = Depends(auth.get_identity)) -> Any:
        return _identity(value)

    @app.get(f"{prefix}/optional")
    async def optional(value: FirebaseIdentity | None = Depends(auth.get_optional_identity)) -> Any:
        return {"identity": _identity(value)}


async def _record() -> dict[str, Any]:
    """Replay :data:`STEPS`."""
    key = _key(1)
    certificates = {"k1": _certificate(key)}
    def sign(claims: dict[str, Any]) -> str:
        signing_input = f"{_segment({'alg': 'RS256', 'typ': 'JWT', 'kid': 'k1'})}.{_segment(claims)}"
        signature = key.sign(signing_input.encode(), padding.PKCS1v15(), hashes.SHA256())
        return f"{signing_input}.{base64.urlsafe_b64encode(signature).rstrip(b'=').decode()}"

    tokens = {"valid": sign(_claims()), "expired": sign(_claims(exp=NOW - 1)), "wrong_aud": sign(_claims(aud="other"))}

    def fetch(_self: Any, url: str, method: str = "GET", **_kwargs: Any) -> Any:
        return type("Response", (), {"status": 200, "data": json.dumps(certificates).encode(), "headers": {}})()

    server = FakePushServer()
    port = await server.start()
    patches = [
        mock.patch.object(_token_gen.CertificateFetchRequest, "__call__", fetch),
        mock.patch.object(google_helpers, "utcnow", lambda: FIXED_NOW),
        mock.patch.object(urllib3.util.retry.Retry, "sleep", lambda self, response=None: None),
        mock.patch.object(google_backoff, "time", types.SimpleNamespace(sleep=lambda _seconds: None)),
        mock.patch.object(_user_mgt.UserManager, "ID_TOOLKIT_URL", f"http://127.0.0.1:{port}/v1"),
        mock.patch.dict(os.environ, {"FIREBASE_AUTH_EMULATOR_HOST": ""}),
    ]
    for patch in patches:
        patch.start()
    app = FastAPI()
    register_exception_handlers(app)
    account = json.dumps(service_account(port))
    _mount(app, "", FirebaseAuth(credentials_json=account, app_name="revoked", check_revoked=True))
    _mount(app, "/cold", FirebaseAuth(credentials_json=account, app_name="revoked-cold", check_revoked=True))
    steps: list[dict[str, Any]] = []
    try:
        transport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
        async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
            for step in STEPS:
                for path, replies in step["replies"].items():
                    server.script[path] = list(replies)
                response = await client.get(step["path"], headers={"authorization": f"Bearer {tokens[step['token']]}"})
                steps.append({**step, "status": response.status_code, "body": response.text, "received": _redact(server.take())})
                server.script = {}
    finally:
        for patch in reversed(patches):
            patch.stop()
        for name in ("revoked", "revoked-cold"):
            firebase_admin.delete_app(firebase_admin.get_app(name))
        await server.stop()
    return {
        "project_id": PROJECT_ID,
        "now": NOW,
        "service_account": service_account(0),
        "jwks": {"keys": [_jwk("k1", key)]},
        "tokens": tokens,
        "steps": steps,
    }


def record_firebase_revoked() -> dict[str, Any]:
    """Record the fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
