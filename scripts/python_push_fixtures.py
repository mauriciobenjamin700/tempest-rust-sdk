"""Record the Python SDK's unified push module for the Rust contract test.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/push.json``:

* ``masks`` / ``fanouts``: ``mask_push_token`` and ``PushFanoutResult.as_dict``.
* ``payloads`` / ``registrations``: ``PushPayloadSchema`` and
  ``DeviceRegistrationSchema`` dumps of each input, or Pydantic's errors.
* ``fcm``: ``FCMTransport.send`` (``firebase-admin`` 7.5 over
  ``google-auth``) against :class:`FakePushServer`: the service account's
  token endpoint and the FCM URL both point at it, ``utcnow`` is fixed and
  the ``urllib3`` back-off does not sleep. Every request the server got is
  recorded, the RS256 assertion included (PKCS#1 v1.5 is deterministic).
  ``x-goog-api-client`` carries the interpreter version, so it is recorded
  as ``METRICS``.
* ``service``: ``make_push_router`` over ``DeviceService`` with a
  ``WebPushTransport`` and an ``FCMTransport`` (python_push_service_steps).
"""

import asyncio
import datetime
import json
import types
from typing import Any
from unittest import mock

import google.auth._exponential_backoff as google_backoff
import google.auth._helpers as google_helpers
import urllib3.util.retry
from firebase_admin import messaging
from pydantic import ValidationError

from python_push_support import SERVICE_ACCOUNT_KEY, WALL_CLOCK, FakePushServer
from tempest_fastapi_sdk.auth.firebase import FirebaseAuth
from tempest_fastapi_sdk.exceptions import AppException
from tempest_fastapi_sdk.push import (
    DeviceRegistrationSchema,
    FCMTransport,
    PushDevice,
    PushError,
    PushFanoutResult,
    PushPayloadSchema,
    PushPlatformEnum,
    PushResult,
    mask_push_token,
)

PROJECT_ID: str = "tempest-push"
"""The Firebase project of the service account."""

FCM_PATH: str = f"/v1/projects/{PROJECT_ID}/messages:send"
"""Where the fake server takes FCM sends."""


def service_account(port: int) -> dict[str, Any]:
    """The service-account JSON, its token endpoint on the fake server.

    Args:
        port (int): The fake server's port.

    Returns:
        dict[str, Any]: What ``FIREBASE_CREDENTIALS_JSON`` holds.
    """
    return {
        "type": "service_account",
        "project_id": PROJECT_ID,
        "private_key_id": "key-1",
        "private_key": SERVICE_ACCOUNT_KEY,
        "client_email": "push@tempest-push.iam.gserviceaccount.com",
        "client_id": "1",
        "token_uri": f"http://127.0.0.1:{port}/token",
    }


def token_reply(token: str) -> dict[str, Any]:
    """A token endpoint answer.

    Args:
        token (str): The access token.

    Returns:
        dict[str, Any]: The scripted reply.
    """
    return {"status": 200, "body": json.dumps({"access_token": token, "expires_in": 3600, "token_type": "Bearer"})}


def fcm_error(status: int, code: str, fcm_code: str | None = None) -> dict[str, Any]:
    """An FCM v1 error answer.

    Args:
        status (int): HTTP status.
        code (str): The canonical ``error.status``.
        fcm_code (str | None): The ``FcmError`` detail's ``errorCode``.

    Returns:
        dict[str, Any]: The scripted reply.
    """
    error: dict[str, Any] = {"code": status, "message": f"{code} happened", "status": code}
    if fcm_code is not None:
        error["details"] = [{"@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError", "errorCode": fcm_code}]
    return {"status": status, "body": json.dumps({"error": error})}


OK: dict[str, Any] = {"status": 200, "body": json.dumps({"name": f"projects/{PROJECT_ID}/messages/1"})}
"""A delivered FCM message."""

FULL: dict[str, Any] = {"title": "Olá", "body": "b", "image": "https://e.x/i.png", "tag": "chat:1", "data": {"a": "1"}}
"""A payload with every field."""

FCM_SCENARIOS: list[dict[str, Any]] = [
    {
        "name": "deliveries",
        "sends": [
            {"device": ["ios", "tok-ios"], "payload": FULL, "replies": {"/token": [token_reply("t1")], FCM_PATH: [OK]}},
            {"device": ["android", "tok-and"], "payload": {"data": {"k": "v"}}, "replies": {FCM_PATH: [OK]}},
            {"device": ["android", "tok-and"], "payload": {}, "replies": {FCM_PATH: [OK]}},
            {"device": ["ios", "tok-ios"], "payload": {"body": "only"}, "replies": {FCM_PATH: [OK]}},
            {"device": ["ios", "tok-ios"], "payload": {"tag": "t"}, "replies": {FCM_PATH: [OK]}},
            {
                "device": ["ios", "gone-1"],
                "payload": {"title": "x"},
                "replies": {FCM_PATH: [fcm_error(404, "NOT_FOUND", "UNREGISTERED")]},
            },
            {
                "device": ["android", "gone-2"],
                "payload": {"title": "x"},
                "replies": {FCM_PATH: [fcm_error(403, "PERMISSION_DENIED", "SENDER_ID_MISMATCH")]},
            },
            {
                "device": ["ios", "q"],
                "payload": {"title": "x"},
                "replies": {FCM_PATH: [fcm_error(429, "RESOURCE_EXHAUSTED", "QUOTA_EXCEEDED")]},
            },
            {
                "device": ["ios", "apns"],
                "payload": {"title": "x"},
                "replies": {
                    "/token": [token_reply("a1"), token_reply("a2")],
                    FCM_PATH: [fcm_error(401, "UNAUTHENTICATED", "THIRD_PARTY_AUTH_ERROR")] * 3,
                },
            },
            {"device": ["ios", "bad"], "payload": {"title": "x"}, "replies": {FCM_PATH: [fcm_error(400, "INVALID_ARGUMENT")]}},
            {"device": ["ios", "nf"], "payload": {"title": "x"}, "replies": {FCM_PATH: [fcm_error(400, "NOT_FOUND")]}},
            {"device": ["ios", "plain"], "payload": {"title": "x"}, "replies": {FCM_PATH: [{"status": 403}]}},
            {"device": ["ios", "teapot"], "payload": {"title": "x"}, "replies": {FCM_PATH: [{"status": 418, "body": "nope"}]}},
            {"device": ["ios", "conflict"], "payload": {"title": "x"}, "replies": {FCM_PATH: [{"status": 409}]}},
            {"device": ["ios", "pre"], "payload": {"title": "x"}, "replies": {FCM_PATH: [{"status": 412}]}},
            {"device": ["ios", "down"], "payload": {"title": "x"}, "replies": {FCM_PATH: [{"status": 500}] * 5}},
            {"device": ["ios", "blip"], "payload": {"title": "x"}, "replies": {FCM_PATH: [{"status": 503}, OK]}},
            {
                "device": ["ios", "refresh"],
                "payload": {"title": "x"},
                "replies": {"/token": [token_reply("t2")], FCM_PATH: [{"status": 401}, OK]},
            },
            {
                "device": ["ios", "denied"],
                "payload": {"title": "x"},
                "replies": {
                    "/token": [token_reply("t3"), token_reply("t4")],
                    FCM_PATH: [{"status": 401}, {"status": 401}, {"status": 401}],
                },
            },
            {"device": ["ios", "after"], "payload": {"title": "x"}, "replies": {FCM_PATH: [OK]}},
        ],
    },
    {
        "name": "dry_run",
        "dry_run": True,
        "sends": [
            {"device": ["android", "tok"], "payload": FULL, "replies": {"/token": [token_reply("d1")], FCM_PATH: [OK]}},
        ],
    },
    {
        "name": "token_refused",
        "sends": [
            {
                "device": ["ios", "tok"],
                "payload": {"title": "x"},
                "replies": {
                    "/token": [{"status": 400, "body": json.dumps({"error": "invalid_grant", "error_description": "bad"})}]
                },
            },
        ],
    },
    {
        "name": "fcm_unreachable",
        "closed_fcm": True,
        "sends": [
            {"device": ["ios", "tok"], "payload": {"title": "x"}, "replies": {"/token": [token_reply("u1")]}},
        ],
    },
]
"""``FCMTransport`` scenarios, one Firebase app (and token cache) each."""


def _validate(schema: type[Any], data: Any) -> dict[str, Any]:
    """Validate ``data`` and dump the model, or keep Pydantic's errors.

    Args:
        schema (type[Any]): The schema.
        data (Any): The input.

    Returns:
        dict[str, Any]: ``output`` or ``errors``.
    """
    try:
        model = schema.model_validate(data)
    except ValidationError as exc:
        return {"input": data, "errors": json.loads(exc.json(include_url=False))}
    return {"input": data, "output": model.model_dump(mode="json", by_alias=True)}


PAYLOADS: list[Any] = [
    {},
    {"title": "  Hi  ", "body": "b", "image": "i", "tag": "t", "data": {"a": "1"}, "extra": 1},
    {"data": {"n": 1}},
    {"data": {"a": " x "}},
    {"title": 5},
    {"data": None},
    "x",
]
"""Inputs of ``PushPayloadSchema``."""

REGISTRATIONS: list[Any] = [
    {"token": "tok", "platform": "ios"},
    {"token": "  https://push.example.com/a ", "platform": "web", "p256dh": "p", "auth": "a", "expirationTime": 5},
    {"token": "t", "platform": "android", "expiration_time": 7, "app_version": " 1.0 "},
    {"token": "", "platform": "desktop"},
    {"platform": "web"},
    {"token": "t", "platform": "WEB"},
    {"token": "t", "platform": "ios", "expirationTime": "x"},
]
"""Inputs of ``DeviceRegistrationSchema``."""

FANOUTS: list[dict[str, Any]] = [
    {"results": [], "skipped": []},
    {
        "results": [
            {"platform": "web", "token": "a", "delivered": True},
            {"platform": "ios", "token": "b", "delivered": False, "pruned": True},
            {"platform": "android", "token": "c", "delivered": False, "error": "boom"},
        ],
        "skipped": ["web/abc"],
    },
]
"""``PushFanoutResult`` instances to dump."""


def _fanout(spec: dict[str, Any]) -> dict[str, Any]:
    """Build and dump one ``PushFanoutResult``.

    Args:
        spec (dict[str, Any]): Results and skipped tokens.

    Returns:
        dict[str, Any]: The spec and ``as_dict()``.
    """
    results = tuple(
        PushResult(
            platform=PushPlatformEnum(result["platform"]),
            masked_token=PushDevice(platform=PushPlatformEnum(result["platform"]), token=result["token"]).masked_token,
            delivered=result["delivered"],
            pruned=result.get("pruned", False),
            error=result.get("error"),
        )
        for result in spec["results"]
    )
    return {**spec, "as_dict": PushFanoutResult(results=results, skipped=tuple(spec["skipped"])).as_dict()}


def _redact(received: dict[str, list[dict[str, Any]]]) -> dict[str, list[dict[str, Any]]]:
    """Write ``METRICS`` for ``x-goog-api-client``, which names the interpreter.

    Args:
        received (dict[str, list[dict[str, Any]]]): Requests per path.

    Returns:
        dict[str, list[dict[str, Any]]]: The same, redacted.
    """
    for requests in received.values():
        for request in requests:
            request["headers"] = [
                [name, "METRICS" if name == "x-goog-api-client" else value] for name, value in request["headers"]
            ]
    return received


async def _record_fcm(server: FakePushServer, port: int, closed: int) -> list[dict[str, Any]]:
    """Run every :data:`FCM_SCENARIOS` scenario.

    Args:
        server (FakePushServer): The fake Google endpoints.
        port (int): Its port.
        closed (int): A port nothing listens on.

    Returns:
        list[dict[str, Any]]: Per send: the error and the requests.
    """
    recorded: list[dict[str, Any]] = []
    for scenario in FCM_SCENARIOS:
        fcm_port = closed if scenario.get("closed_fcm") else port
        fcm_url = f"http://127.0.0.1:{fcm_port}/v1/projects/{{0}}/messages:send"
        auth = FirebaseAuth(credentials_json=json.dumps(service_account(port)), app_name=f"push-{scenario['name']}")
        transport = FCMTransport(auth=auth, dry_run=scenario.get("dry_run", False))
        sends: list[dict[str, Any]] = []
        with mock.patch.object(messaging._MessagingService, "FCM_URL", fcm_url):
            for send in scenario["sends"]:
                for path, replies in send["replies"].items():
                    server.script[path] = list(replies)
                platform, token = send["device"]
                device = PushDevice(platform=PushPlatformEnum(platform), token=token)
                try:
                    await transport.send(device, PushPayloadSchema.model_validate(send["payload"]))
                except PushError as exc:
                    error: dict[str, Any] | None = {
                        "class": type(exc).__name__,
                        "message": str(exc),
                        "masked_token": exc.masked_token,
                        "status_code": exc.status_code,
                    }
                except Exception as exc:
                    error = {"class": type(exc).__name__, "message": str(exc)}
                else:
                    error = None
                sends.append({**send, "error": error, "received": _redact(server.take())})
        recorded.append({**scenario, "sends": sends})
    disabled = FCMTransport(auth=FirebaseAuth(enabled=False, app_name="push-disabled"))
    try:
        await disabled.send(PushDevice(platform=PushPlatformEnum.IOS, token="t"), PushPayloadSchema())
    except AppException as exc:
        outcome: dict[str, Any] = {"status_code": exc.status_code, "code": exc.code, "message": exc.message}
    recorded.append({"name": "disabled", "platforms": sorted(disabled.platforms), "error": outcome})
    return recorded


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


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    from python_push_service_fixtures import record_push_service

    server = FakePushServer()
    port = await server.start()
    closed = await _closed_port()
    now = datetime.datetime.fromtimestamp(WALL_CLOCK, datetime.UTC).replace(tzinfo=None)
    patches = [
        mock.patch.object(google_helpers, "utcnow", lambda: now),
        mock.patch.object(urllib3.util.retry.Retry, "sleep", lambda self, response=None: None),
        mock.patch.object(google_backoff, "time", types.SimpleNamespace(sleep=lambda _seconds: None)),
    ]
    for patch in patches:
        patch.start()
    try:
        return {
            "wall_clock": WALL_CLOCK,
            "project_id": PROJECT_ID,
            "service_account": service_account(0),
            "masks": {token: mask_push_token(token) for token in ["tok", "", "ação", "https://push.example.com/a"]},
            "fanouts": [_fanout(spec) for spec in FANOUTS],
            "payloads": [_validate(PushPayloadSchema, data) for data in PAYLOADS],
            "registrations": [_validate(DeviceRegistrationSchema, data) for data in REGISTRATIONS],
            "fcm": await _record_fcm(server, port, closed),
            "service": await record_push_service(server, port, service_account(port)),
        }
    finally:
        for patch in patches:
            patch.stop()
        await server.stop()


def record_push() -> dict[str, Any]:
    """Record the push fixture.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())


__all__: list[str] = ["record_push"]
