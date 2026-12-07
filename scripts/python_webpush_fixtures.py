"""Record the Python SDK's Web Push module for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/webpush.json``:

* ``keys``: the public key ``py_vapid`` derives from each VAPID private key
  text (raw, DER in PKCS#8 and SEC1, a PEM file), or the error it raises.
* ``construction``: the ``ValueError`` of each dispatcher argument refused.
* ``payloads`` / ``subscriptions``: ``WebPushPayloadSchema.to_json()`` and
  ``WebPushSubscriptionSchema`` dumps of each input, or Pydantic's errors.
* ``checks``: ``check_endpoint`` on each endpoint under a scripted resolver.
* ``sends``: ``WebPushDispatcher.send`` against :class:`FakePushServer`. The
  ephemeral key and the salt are fixed (``python_push_support``), and so is
  ``time.time()``, so the encrypted body and the VAPID claims are the same
  bytes the Rust dispatcher must send. The ECDSA signature of the VAPID JWT
  is random in ``cryptography``: the recorder verifies it and writes
  ``SIGNATURE`` in its place.
* ``send_many``: fan-outs with gone, refused and DNS-refused endpoints under a
  scripted clock, returning the pruned endpoints (sorted: the order is the
  order the dispatches finished in).
* ``service``: ``make_web_push_router`` over ``WebPushSubscriptionService`` on
  SQLite in memory: each request's status and body, the rows after it, and
  ``notify_user`` / ``notify_all`` / ``prune`` calls with the requests the
  push server received.
"""

import asyncio
import base64
import json
import os
import tempfile
import types
import uuid
from collections.abc import AsyncIterator
from typing import Any
from unittest import mock

import http_ece
import httpx
import pywebpush
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.asymmetric.utils import encode_dss_signature
from fastapi import FastAPI, Header
from py_vapid import Vapid
from py_vapid.utils import b64urldecode
from pydantic import ValidationError
from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.webpush.dispatcher as dispatcher_module
from python_push_support import (
    AUTH,
    CLIENT_KEY,
    EPHEMERAL,
    P256DH,
    PUBLIC_IP,
    SALT,
    VAPID_KEY,
    VAPID_RAW,
    WALL_CLOCK,
    FakePushServer,
    b64url,
    fake_session,
    fixed_ephemeral,
    fixed_urandom,
    public_point,
)
from tempest_fastapi_sdk import BaseModel, UnauthorizedException, register_exception_handlers
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.db.webpush_subscription_model import make_web_push_subscription_model
from tempest_fastapi_sdk.webpush import (
    WebPushDispatcher,
    WebPushError,
    WebPushKeysSchema,
    WebPushPayloadSchema,
    WebPushSubscriptionSchema,
    WebPushSubscriptionService,
    make_web_push_router,
)

SUBJECT: str = "mailto:ops@example.com"
"""The VAPID ``sub`` every dispatcher signs with."""

RESOLVED: dict[str, list[str]] = {
    "push.example.com": [PUBLIC_IP],
    "updates.push.services.mozilla.com": [PUBLIC_IP],
    "db5p.notify.windows.com": [PUBLIC_IP],
    "fcm.googleapis.com": [PUBLIC_IP],
    "mixed.example.com": [PUBLIC_IP, "10.0.0.7"],
    "internal.example.com": ["10.1.2.3"],
    "rebind.example.com": ["127.0.0.1"],
    "rebind2.example.com": ["192.168.0.9"],
    "empty.example.com": [],
    "v6.example.com": ["2606:4700::6810:84e5", "2001:db8::1"],
}
"""Answers of the scripted resolver; any other name raises ``OSError``."""


async def resolver(host: str) -> list[str]:
    """The scripted resolver.

    Args:
        host (str): The name asked for.

    Returns:
        list[str]: The addresses of :data:`RESOLVED`.

    Raises:
        OSError: For a name that is not listed.
    """
    if host not in RESOLVED:
        raise OSError(f"cannot resolve {host}")
    return list(RESOLVED[host])


def _keys_case(kind: str, text: str) -> dict[str, Any]:
    """Load one VAPID private key the way ``pywebpush.webpush`` does.

    Args:
        kind (str): ``"string"`` (the argument as given) or ``"file"`` (a
            path to a file with ``text``).

    Returns:
        dict[str, Any]: The public key, or the error type.
    """
    try:
        if kind == "file":
            with tempfile.NamedTemporaryFile("w", suffix=".pem", delete=False) as handle:
                handle.write(text)
            try:
                vapid = Vapid.from_file(private_key_file=handle.name)
            finally:
                os.unlink(handle.name)
        else:
            vapid = Vapid.from_string(private_key=text)
        if not isinstance(vapid.private_key, ec.EllipticCurvePrivateKey) or not isinstance(
            vapid.private_key.curve, ec.SECP256R1
        ):
            return {"kind": kind, "key": text, "error": "not a P-256 key"}
        return {"kind": kind, "key": text, "public": b64url(public_point(vapid.private_key))}
    except Exception as exc:
        return {"kind": kind, "key": text, "error": type(exc).__name__}


def _record_keys() -> list[dict[str, Any]]:
    """Every VAPID private key text of the fixture.

    Returns:
        list[dict[str, Any]]: One entry per key.
    """
    pkcs8 = VAPID_KEY.private_bytes(
        serialization.Encoding.DER, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    )
    sec1 = VAPID_KEY.private_bytes(
        serialization.Encoding.DER, serialization.PrivateFormat.TraditionalOpenSSL, serialization.NoEncryption()
    )
    pem = VAPID_KEY.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    ).decode()
    other_curve = ec.derive_private_key(5, ec.SECP384R1()).private_bytes(
        serialization.Encoding.DER, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
    )
    padded = VAPID_RAW + "=" * (-len(VAPID_RAW) % 4)
    cases: list[tuple[str, str]] = [
        ("string", VAPID_RAW),
        ("string", padded),
        ("string", VAPID_RAW[:20] + "\n" + VAPID_RAW[20:]),
        ("string", b64url(pkcs8)),
        ("string", b64url(sec1)),
        ("string", pem),
        ("string", b64url(other_curve)),
        ("string", b64url(b"\x01" * 31)),
        ("string", "not a key!"),
        ("string", ""),
        ("file", pem),
        ("file", b64url(pkcs8)),
    ]
    return [_keys_case(kind, text) for kind, text in cases]


def _record_construction() -> list[dict[str, Any]]:
    """Every dispatcher argument the constructor refuses, and one it takes.

    Returns:
        list[dict[str, Any]]: The arguments and the ``ValueError`` message.
    """
    cases: list[dict[str, Any]] = [
        {"vapid_subject": SUBJECT, "prune_after_dns_refusals": 0},
        {"vapid_subject": SUBJECT, "dns_refusal_window_seconds": -1.0},
        {"vapid_subject": "ops@example.com"},
        {"vapid_subject": "http://example.com"},
        {"vapid_subject": ""},
        {"vapid_subject": SUBJECT, "extra_vapid_claims": {"sub": "nobody"}},
        {"vapid_subject": SUBJECT, "extra_vapid_claims": {"sub": "https://example.com"}},
        {"vapid_subject": "https://example.com"},
    ]
    recorded: list[dict[str, Any]] = []
    for kwargs in cases:
        try:
            WebPushDispatcher(VAPID_RAW, **kwargs)
        except ValueError as exc:
            recorded.append({"kwargs": kwargs, "error": str(exc)})
        else:
            recorded.append({"kwargs": kwargs, "error": None})
    return recorded


def _validate(schema: type[Any], data: Any, dump: Any) -> dict[str, Any]:
    """Validate ``data`` and dump the model, or keep Pydantic's errors.

    Args:
        schema (type[Any]): The schema class.
        data (Any): The input.
        dump (Any): ``model -> JSON-safe value``.

    Returns:
        dict[str, Any]: ``{"input", "output"}`` or ``{"input", "errors"}``.
    """
    try:
        model = schema.model_validate(data)
    except ValidationError as exc:
        return {"input": data, "errors": json.loads(exc.json(include_url=False))}
    return {"input": data, "output": dump(model)}


PAYLOADS: list[Any] = [
    {},
    {"title": "  Hi  ", "body": "There", "icon": "https://e.x/i.png"},
    {"title": "Olá", "data": {"url": "/inbox", "n": 1, "nested": {"a": [1, 2.5, None, True]}}},
    {"title": "x", "url": "/top", "data": {"url": "/legacy"}},
    {"url": None, "data": {"url": "/legacy"}},
    {"url": "", "data": {"url": "/legacy"}},
    {"data": {"url": 5}},
    {"requireInteraction": True, "silent": False, "renotify": True, "vibrate": 200},
    {"require_interaction": False, "vibrate": [100, 50, 100], "dir": "rtl", "lang": "pt-BR", "timestamp": 1},
    {
        "actions": [{"action": "open", "title": "Open", "url": "/i/42"}, {"action": "dismiss", "title": "No"}],
        "badge": "b",
        "image": "i",
        "tag": "t",
    },
    {"dir": "sideways"},
    {"vibrate": "buzz"},
    {"actions": [{"action": "", "title": "x"}]},
    {"actions": [{"title": "x"}]},
    {"title": 5},
    {"timestamp": "12"},
    {"silent": "yes"},
    {"unknown": 1, "title": "kept"},
    "not an object",
]
"""Inputs of ``WebPushPayloadSchema``."""

SUBSCRIPTIONS: list[Any] = [
    {"endpoint": "https://push.example.com/a", "keys": {"p256dh": "p", "auth": "a"}},
    {"endpoint": "  https://push.example.com/a  ", "keys": {"p256dh": " p ", "auth": "a"}, "expirationTime": 5},
    {"endpoint": "https://push.example.com/a", "keys": {"p256dh": "p", "auth": "a"}, "expiration_time": 7},
    {"endpoint": "https://push.example.com/a", "keys": {"p256dh": "p", "auth": "a"}, "expirationTime": None},
    {"endpoint": "http://push.example.com/a", "keys": {"p256dh": "p", "auth": "a"}},
    {"endpoint": "https://", "keys": {"p256dh": "p", "auth": "a"}},
    {"endpoint": "https://[::1/a", "keys": {"p256dh": "p", "auth": "a"}},
    {"endpoint": "", "keys": {"p256dh": "", "auth": "a"}},
    {"endpoint": "HTTPS://push.example.com/a", "keys": {"p256dh": "p", "auth": "a"}},
    {"endpoint": "https://push.example.com/a"},
    {"endpoint": "https://push.example.com/a", "keys": {"p256dh": "p"}},
    {"endpoint": "https://push.example.com/a", "keys": "k"},
    {"endpoint": 5, "keys": {"p256dh": "p", "auth": "a"}, "expirationTime": "x"},
    {},
]
"""Inputs of ``WebPushSubscriptionSchema``."""


ENDPOINTS: list[tuple[str, bool]] = [
    ("https://push.example.com/a", False),
    ("http://push.example.com/a", False),
    ("ftp://push.example.com/a", False),
    ("https:///a", False),
    ("https://[::1/a", False),
    ("not a url", False),
    ("https://127.0.0.1/a", False),
    ("https://8.8.8.8:8443/a", False),
    ("https://[2606:4700::6810:84e5]/a", False),
    ("https://[::1]/a", False),
    ("https://[::ffff:10.0.0.1]/a", False),
    ("https://internal.example.com/a", False),
    ("https://mixed.example.com/a", False),
    ("https://empty.example.com/a", False),
    ("https://v6.example.com/a", False),
    ("https://nowhere.example.com/a", False),
    ("https://PUSH.example.com/a", False),
    ("https://user:pw@push.example.com:8443/a?x=1", False),
    ("https://internal.example.com/a", True),
    ("http://internal.example.com/a", True),
    ("https://127.0.0.1/a", True),
    ("https://nowhere.example.com/a", True),
]
"""``(endpoint, allow_private_networks)`` pairs of ``check_endpoint``."""


def _error(exc: Exception) -> dict[str, Any]:
    """What a dispatch failure carries.

    Args:
        exc (Exception): The error.

    Returns:
        dict[str, Any]: Class, message, status, endpoint and ``permanent``.
    """
    return {
        "class": type(exc).__name__,
        "message": str(exc),
        "status_code": getattr(exc, "status_code", None),
        "endpoint": getattr(exc, "endpoint", None),
        "permanent": getattr(exc, "permanent", None),
    }


async def _record_checks() -> list[dict[str, Any]]:
    """``check_endpoint`` on every pair of :data:`ENDPOINTS`.

    Returns:
        list[dict[str, Any]]: The endpoint, the switch and the outcome.
    """
    recorded: list[dict[str, Any]] = []
    for endpoint, allow in ENDPOINTS:
        dispatcher = WebPushDispatcher(
            VAPID_RAW, vapid_subject=SUBJECT, resolver=resolver, allow_private_networks=allow
        )
        try:
            await dispatcher.check_endpoint(endpoint)
        except WebPushError as exc:
            recorded.append({"endpoint": endpoint, "allow_private_networks": allow, "error": _error(exc)})
        else:
            recorded.append({"endpoint": endpoint, "allow_private_networks": allow, "error": None})
    return recorded


def _redact_signature(headers: list[list[str]]) -> list[list[str]]:
    """Verify the VAPID signature and write ``SIGNATURE`` in its place.

    Args:
        headers (list[list[str]]): The recorded request headers.

    Returns:
        list[list[str]]: The headers, the signature replaced.
    """
    redacted: list[list[str]] = []
    for name, value in headers:
        if name == "authorization":
            scheme, _, params = value.partition(" ")
            parts = dict(item.split("=", 1) for item in params.split(","))
            signing_input, _, signature = parts["t"].rpartition(".")
            raw = b64urldecode(signature.encode())
            der = encode_dss_signature(int.from_bytes(raw[:32], "big"), int.from_bytes(raw[32:], "big"))
            key = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), b64urldecode(parts["k"].encode()))
            key.verify(der, signing_input.encode(), ec.ECDSA(hashes.SHA256()))
            value = f"{scheme} t={signing_input}.SIGNATURE,k={parts['k']}"
        redacted.append([name, value])
    return redacted


def _redacted(received: dict[str, list[dict[str, Any]]]) -> dict[str, list[dict[str, Any]]]:
    """Redact the signature of every received request.

    Args:
        received (dict[str, list[dict[str, Any]]]): Requests per path.

    Returns:
        dict[str, list[dict[str, Any]]]: The same, signatures redacted.
    """
    return {
        path: [{**request, "headers": _redact_signature(request["headers"])} for request in requests]
        for path, requests in received.items()
    }


def _subscription(endpoint: str, p256dh: str = P256DH, auth: str = AUTH) -> WebPushSubscriptionSchema:
    """A subscription of the fixed browser.

    Args:
        endpoint (str): The endpoint.
        p256dh (str): The browser key.
        auth (str): The auth secret.

    Returns:
        WebPushSubscriptionSchema: The subscription.
    """
    return WebPushSubscriptionSchema.model_construct(
        endpoint=endpoint, keys=WebPushKeysSchema(p256dh=p256dh, auth=auth), expiration_time=None
    )


def _payload(spec: dict[str, Any]) -> Any:
    """Build the payload argument a send case names.

    Args:
        spec (dict[str, Any]): ``{"schema": {...}}``, ``{"json": ...}``,
            ``{"text": ...}`` or ``{"bytes_b64": ...}``.

    Returns:
        Any: The argument.
    """
    if "schema" in spec:
        return WebPushPayloadSchema.model_validate(spec["schema"])
    if "json" in spec:
        return spec["json"]
    if "text" in spec:
        return spec["text"]
    return base64.b64decode(spec["bytes_b64"])


SENDS: list[dict[str, Any]] = [
    {"endpoint": "https://push.example.com/s/1", "payload": {"schema": {"title": "Olá", "body": "b"}}},
    {"endpoint": "https://push.example.com/s/2", "payload": {"json": {"b": "é", "a": [1, 2]}}, "ttl_seconds": 0},
    {"endpoint": "https://push.example.com/s/3", "payload": {"text": "plain ✓"}, "headers": {"Urgency": "high"}},
    {"endpoint": "https://push.example.com/s/4", "payload": {"bytes_b64": "AAEC/w=="}, "ttl_seconds": 30},
    {"endpoint": "https://push.example.com/s/5", "payload": {"text": ""}},
    {"endpoint": "https://push.example.com/s/6", "payload": {"text": "x" * 4079}},
    {"endpoint": "https://push.example.com/s/7", "payload": {"text": "y" * 4080}},
    {"endpoint": "https://push.example.com/s/8", "payload": {"text": "z" * 9000}},
    {
        "endpoint": "https://push.example.com/s/9",
        "payload": {"text": "h"},
        "headers": {"TTL": "5", "Authorization": "mine", "Content-Encoding": "gzip", "Topic": "t"},
        "ttl_seconds": 0,
    },
    {"endpoint": "https://push.example.com/s/10", "payload": {"text": "h"}, "headers": {"ttl": "5"}, "ttl_seconds": 9},
    {"endpoint": "https://push.example.com:8443/s/11?x=1", "payload": {"text": "port"}},
    {"endpoint": "https://push.example.com/s/12", "payload": {"text": "a"}, "reply": {"status": 200}},
    {"endpoint": "https://push.example.com/s/13", "payload": {"text": "a"}, "reply": {"status": 202}},
    {"endpoint": "https://push.example.com/s/14", "payload": {"text": "a"}, "reply": {"status": 203}},
    {"endpoint": "https://push.example.com/s/15", "payload": {"text": "a"}, "reply": {"status": 301}},
    {"endpoint": "https://push.example.com/s/16", "payload": {"text": "a"}, "reply": {"status": 404}},
    {"endpoint": "https://push.example.com/s/17", "payload": {"text": "a"}, "reply": {"status": 410}},
    {"endpoint": "https://push.example.com/s/18", "payload": {"text": "a"}, "reply": {"status": 400}},
    {"endpoint": "https://db5p.notify.windows.com/w/19", "payload": {"text": "a"}, "reply": {"status": 400}},
    {"endpoint": "https://db5p.notify.windows.com/w/20", "payload": {"text": "a"}, "reply": {"status": 401}},
    {"endpoint": "https://push.example.com/s/21", "payload": {"text": "a"}, "reply": {"status": 429}},
    {"endpoint": "https://push.example.com/s/22", "payload": {"text": "a"}, "reply": {"status": 500}},
    {"endpoint": "http://push.example.com/s/23", "payload": {"text": "a"}},
    {"endpoint": "https://internal.example.com/s/24", "payload": {"text": "a"}},
    {"endpoint": "https://nowhere.example.com/s/25", "payload": {"text": "a"}},
    {"endpoint": "https://push.example.com/s/26", "payload": {"text": "a"}, "p256dh": b64url(b"\x04" * 10)},
    {"endpoint": "https://push.example.com/s/27", "payload": {"text": "a"}, "timeout": 0.3, "reply": {"status": 201, "delay": 1.0}},
    {"endpoint": "https://push.example.com/s/28", "payload": {"text": "a"}, "closed": True},
    {
        "endpoint": "https://push.example.com/s/29",
        "payload": {"text": "claims"},
        "extra_vapid_claims": {"aud": "https://other.example.com", "exp": "1900000000", "jti": "ü"},
    },
    {
        "endpoint": "https://push.example.com/s/30",
        "payload": {"text": "claims"},
        "extra_vapid_claims": {"exp": "5"},
    },
    {"endpoint": "https://push.example.com/s/31", "payload": {"text": "auth"}, "auth": b64url(b"tiny")},
    {"endpoint": "https://push.example.com/s/32", "payload": {"text": "a"}, "p256dh": b64url(b"\x04" * 65)},
    {"endpoint": "https://push.example.com/s/33", "payload": {"text": "a"}, "auth": "a"},
    {"endpoint": "https://[2606:4700::6810:84e5]/s/34", "payload": {"text": "a"}},
]
"""Send cases: the endpoint, the payload, the call's options and the reply."""


async def _closed_port() -> int:
    """A loopback port nothing listens on.

    Returns:
        int: The port.
    """
    server = await asyncio.start_server(lambda _r, _w: None, "127.0.0.1", 0)
    port = int(server.sockets[0].getsockname()[1])
    server.close()
    await server.wait_closed()
    return port


async def _record_sends(server: FakePushServer, port: int) -> list[dict[str, Any]]:
    """Run every case of :data:`SENDS`.

    Args:
        server (FakePushServer): The push service.
        port (int): Its port.

    Returns:
        list[dict[str, Any]]: Per case: the pinned address, the outcome and
        the requests received.
    """
    recorded: list[dict[str, Any]] = []
    closed = await _closed_port()
    for case in SENDS:
        pinned: list[str | None] = []
        target = closed if case.get("closed") else port
        dispatcher = WebPushDispatcher(
            VAPID_RAW,
            vapid_subject=SUBJECT,
            resolver=resolver,
            timeout=case.get("timeout", 10.0),
            extra_vapid_claims=case.get("extra_vapid_claims"),
        )
        if "reply" in case:
            path = case["endpoint"].split("://", 1)[1].split("/", 1)[1].split("?", 1)[0]
            server.script.setdefault("/" + path, []).append(case["reply"])
        subscription = _subscription(case["endpoint"], case.get("p256dh", P256DH), case.get("auth", AUTH))
        with mock.patch.object(dispatcher_module, "_egress_session", fake_session(target, pinned)):
            try:
                await dispatcher.send(
                    subscription,
                    _payload(case["payload"]),
                    ttl_seconds=case.get("ttl_seconds"),
                    headers=case.get("headers"),
                )
            except WebPushError as exc:
                outcome: dict[str, Any] | None = _error(exc)
            except Exception as exc:
                outcome = {"class": type(exc).__name__, "message": str(exc)}
            else:
                outcome = None
        if case.get("reply", {}).get("delay"):
            await asyncio.sleep(case["reply"]["delay"])
        recorded.append({**case, "pinned": pinned, "error": outcome, "received": _redacted(server.take())})
    return recorded


SEND_MANY: list[dict[str, Any]] = [
    {
        "options": {"prune_after_dns_refusals": 2, "dns_refusal_window_seconds": 10.0},
        "replies": {"/g/404": [{"status": 404}], "/g/410": [{"status": 410}], "/g/500": [{"status": 500}]},
        "calls": [
            {
                "at": 0.0,
                "endpoints": [
                    "https://push.example.com/ok",
                    "https://push.example.com/g/404",
                    "https://push.example.com/g/410",
                    "https://push.example.com/g/500",
                    "http://push.example.com/plain",
                    "https://127.0.0.1/literal",
                    "https://rebind.example.com/r",
                    "https://rebind.example.com/r",
                    "https://fcm.googleapis.com/known",
                    "https://nowhere.example.com/x",
                ],
            },
            {"at": 5.0, "endpoints": ["https://rebind.example.com/r", "https://rebind2.example.com/r2"]},
            {"at": 11.0, "endpoints": ["https://rebind.example.com/r", "https://rebind2.example.com/r2"]},
            {"at": 30.0, "endpoints": ["https://rebind2.example.com/r2", "https://fcm.googleapis.com/known"]},
        ],
    },
    {
        "options": {"prune_after_dns_refusals": None},
        "replies": {},
        "calls": [
            {"at": 0.0, "endpoints": ["https://rebind.example.com/r"]},
            {"at": 99999.0, "endpoints": ["https://rebind.example.com/r", "https://rebind.example.com/r"]},
        ],
    },
    {
        "options": {"prune_after_dns_refusals": 1, "dns_refusal_window_seconds": 0.0},
        "replies": {},
        "max_concurrency": 1,
        "calls": [{"at": 0.0, "endpoints": ["https://rebind.example.com/r", "https://push.example.com/fine"]}],
    },
]
"""Fan-out scenarios: each call runs at a scripted monotonic time."""


async def _record_send_many(server: FakePushServer, port: int) -> list[dict[str, Any]]:
    """Run every scenario of :data:`SEND_MANY`.

    Args:
        server (FakePushServer): The push service.
        port (int): Its port.

    Returns:
        list[dict[str, Any]]: Per scenario, per call: the pruned endpoints.
    """
    recorded: list[dict[str, Any]] = []
    for scenario in SEND_MANY:
        now: list[float] = [0.0]
        dispatcher = WebPushDispatcher(
            VAPID_RAW, vapid_subject=SUBJECT, resolver=resolver, clock=lambda: now[0], **scenario["options"]
        )
        for path, replies in scenario["replies"].items():
            server.script[path] = list(replies)
        calls: list[dict[str, Any]] = []
        for call in scenario["calls"]:
            now[0] = call["at"]
            with mock.patch.object(dispatcher_module, "_egress_session", fake_session(port, [])):
                gone = await dispatcher.send_many(
                    [_subscription(endpoint) for endpoint in call["endpoints"]],
                    "hello",
                    max_concurrency=scenario.get("max_concurrency"),
                )
            calls.append({**call, "gone": sorted(gone), "delivered_to": sorted(server.take())})
        recorded.append({**scenario, "calls": calls})
    return recorded


async def _record_service(server: FakePushServer, port: int) -> dict[str, Any]:
    """Drive the router and the service on SQLite in memory.

    Args:
        server (FakePushServer): The push service.
        port (int): Its port.

    Returns:
        dict[str, Any]: The steps with their outcomes and the rows.
    """
    from python_webpush_service_steps import SERVICE_STEPS, USERS

    model = make_web_push_subscription_model(user_table="push_users", class_name="WebPushContractSubscription")

    class PushUser(BaseModel):
        __tablename__ = "push_users"

    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all, tables=[PushUser.__table__, model.__table__])
    factory = async_sessionmaker(engine, expire_on_commit=False)
    dispatcher = WebPushDispatcher(VAPID_RAW, vapid_subject=SUBJECT, resolver=resolver)

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session
            await session.commit()

    def service_for(session: AsyncSession) -> WebPushSubscriptionService[Any]:
        return WebPushSubscriptionService(BaseRepository(session, model=model), dispatcher)

    async def current_user_id(x_user: str | None = Header(default=None)) -> uuid.UUID:
        if x_user is None:
            raise UnauthorizedException()
        return uuid.UUID(USERS[x_user])

    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_web_push_router(
            service_factory=service_for,
            session_factory=session_factory,
            current_user_id=current_user_id,
            vapid_public_key=lambda: "BPUBLIC",
        )
    )
    other = FastAPI()
    register_exception_handlers(other)
    other.include_router(
        make_web_push_router(
            service_factory=service_for,
            session_factory=session_factory,
            current_user_id=current_user_id,
            prefix="/other",
            store_user_agent=False,
            transfer_ownership=True,
        )
    )
    apps = {"main": app, "other": other}

    async def rows() -> list[dict[str, Any]]:
        async with factory() as session:
            result = await session.execute(select(model).order_by(model.endpoint))
            return [
                {
                    "user": next(name for name, value in USERS.items() if value == str(row.user_id)),
                    "endpoint": row.endpoint,
                    "p256dh": row.p256dh,
                    "auth": row.auth,
                    "expiration_time": row.expiration_time,
                    "user_agent": row.user_agent,
                }
                for row in result.scalars().all()
            ]

    recorded: list[dict[str, Any]] = []
    with mock.patch.object(dispatcher_module, "_egress_session", fake_session(port, [])):
        for step in SERVICE_STEPS:
            for path, replies in step.get("replies", {}).items():
                server.script[path] = list(replies)
            if "request" in step:
                request = step["request"]
                transport = httpx.ASGITransport(app=apps[request.get("app", "main")], raise_app_exceptions=False)
                async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
                    response = await client.request(
                        request["method"],
                        request["path"],
                        headers=request.get("headers", {}),
                        content=request.get("content"),
                        json=request.get("json"),
                    )
                outcome: dict[str, Any] = {"status": response.status_code, "body": response.text}
            else:
                async with factory() as session:
                    service = service_for(session)
                    call = step["call"]
                    args = step.get("args", {})
                    if call == "notify_user":
                        value: Any = await service.notify_user(
                            uuid.UUID(USERS[args["user"]]),
                            _payload(args["payload"]),
                            ttl_seconds=args.get("ttl_seconds"),
                            exclude_endpoints=args.get("exclude_endpoints"),
                        )
                    elif call == "notify_all":
                        value = await service.notify_all(
                            _payload(args["payload"]),
                            exclude_endpoints=args.get("exclude_endpoints"),
                            page_size=args.get("page_size", 500),
                            max_concurrency=args.get("max_concurrency", 32),
                        )
                    elif call == "prune":
                        value = await service.prune(args["endpoints"])
                    elif call == "list_all":
                        value = sorted(row.endpoint for row in await service.list_all())
                    else:
                        value = sorted(
                            row.endpoint for row in await service.list_for_user(uuid.UUID(USERS[args["user"]]))
                        )
                    await session.commit()
                outcome = {"result": value}
            received = server.take()
            recorded.append(
                {
                    **step,
                    **outcome,
                    "delivered_to": sorted(received),
                    "deliveries": sum(len(requests) for requests in received.values()),
                    "rows": await rows(),
                }
            )
    return {"users": USERS, "steps": recorded}


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    server = FakePushServer()
    port = await server.start()
    patches = [
        mock.patch.object(
            pywebpush, "ec", types.SimpleNamespace(generate_private_key=fixed_ephemeral, SECP256R1=ec.SECP256R1)
        ),
        mock.patch.object(http_ece, "os", types.SimpleNamespace(urandom=fixed_urandom)),
        mock.patch.object(pywebpush, "time", types.SimpleNamespace(time=lambda: float(WALL_CLOCK))),
    ]
    for patch in patches:
        patch.start()
    try:
        return {
            "vapid_private_key": VAPID_RAW,
            "vapid_public_key": b64url(public_point(VAPID_KEY)),
            "subject": SUBJECT,
            "p256dh": P256DH,
            "auth": AUTH,
            "browser_private_key": CLIENT_KEY.private_numbers().private_value.to_bytes(32, "big").hex(),
            "ephemeral": EPHEMERAL.hex(),
            "salt": SALT.hex(),
            "wall_clock": WALL_CLOCK,
            "public_ip": PUBLIC_IP,
            "resolved": RESOLVED,
            "keys": _record_keys(),
            "construction": _record_construction(),
            "payloads": [
                _validate(WebPushPayloadSchema, data, lambda model: model.to_json()) for data in PAYLOADS
            ],
            "subscriptions": [
                _validate(
                    WebPushSubscriptionSchema, data, lambda model: model.model_dump(mode="json", by_alias=True)
                )
                for data in SUBSCRIPTIONS
            ],
            "checks": await _record_checks(),
            "sends": await _record_sends(server, port),
            "send_many": await _record_send_many(server, port),
            "service": await _record_service(server, port),
        }
    finally:
        for patch in patches:
            patch.stop()
        await server.stop()


def record_webpush() -> dict[str, Any]:
    """Record the Web Push fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
