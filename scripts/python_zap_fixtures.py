"""Record the Python SDK's zap-api integration for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/zap.json``: the client, the schemas,
the webhook deliveries and the WebSocket frames. The inbox and the routers are
in ``scripts/python_zap_inbox_fixtures.py``. Every request goes to a loopback
:class:`FakeHttp`; keys and secrets are made up here.
"""

from __future__ import annotations

import asyncio
import hashlib
import hmac
import json
from enum import Enum
from typing import Any

from fastapi import Depends, FastAPI
from fastapi.testclient import TestClient
from httpx import HTTPStatusError
from pydantic import BaseModel as PydanticModel
from pydantic import ValidationError

from python_http_fixtures import FakeHttp
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.integrations.messaging import zap
from tempest_fastapi_sdk.integrations.messaging.zap import http_client as zap_http
from tempest_fastapi_sdk.integrations.messaging.zap import inbox as zap_inbox
from tempest_fastapi_sdk.integrations.messaging.zap import schemas, webhooks
from tempest_fastapi_sdk.integrations.messaging.zap.client import DEFAULT_BASE_URL, ZapClient
from tempest_fastapi_sdk.integrations.messaging.zap_ws import schemas as ws
from tempest_fastapi_sdk.integrations.messaging.zap_ws import stream
from tempest_fastapi_sdk.utils.retry import RetryPolicy

API_KEY: str = "fixture-api-key"
"""Made-up consumer key."""

SECRET: str = "fixture-webhook-secret"
"""Made-up webhook secret."""

PHONE: str = "5583999990000"
"""A made-up recipient."""

ACCEPTED: dict[str, Any] = {"id": "out-1", "status": "queued", "deduped": False}
"""The gateway's usual ``202``."""

BODIES: dict[str, type[PydanticModel]] = {
    "react": schemas.ReactionRequest,
    "mark_read": schemas.ReadRequest,
    "set_typing": schemas.TypingRequest,
    "send_text": schemas.SendTextRequest,
    "send_audio": schemas.SendAudioRequest,
    "send_audio_base64": schemas.SendAudioBase64Request,
    "send_document": schemas.SendDocumentRequest,
    "send_document_base64": schemas.SendDocumentBase64Request,
    "send_image": schemas.SendImageRequest,
    "send_image_base64": schemas.SendImageBase64Request,
    "send_video": schemas.SendVideoRequest,
    "send_video_base64": schemas.SendVideoBase64Request,
}
"""The methods taking a JSON body."""


def plain(value: Any) -> Any:
    """A return value as JSON.

    Args:
        value (Any): A schema, bytes, an enum member or ``None``.

    Returns:
        Any: Its JSON form; bytes become ``{"bytes": text}``.
    """
    if isinstance(value, PydanticModel):
        return value.model_dump(mode="json", by_alias=True)
    if isinstance(value, bytes):
        return {"bytes": value.decode("latin-1")}
    if isinstance(value, Enum):
        return value.value
    return value


def error_items(error: ValidationError) -> list[dict[str, Any]]:
    """A ``ValidationError`` as the ``422`` body carries it.

    Args:
        error (ValidationError): The error.

    Returns:
        list[dict[str, Any]]: Its items, without the ``url`` key.
    """
    return json.loads(error.json(include_url=False))


def sign(body: bytes, secret: str = SECRET) -> str:
    """Sign a body as the gateway does.

    Args:
        body (bytes): The raw body.
        secret (str): The secret.

    Returns:
        str: The header value.
    """
    return "sha256=" + hmac.new(secret.encode(), body, hashlib.sha256).hexdigest()


def json_reply(body: Any, status: int = 200) -> dict[str, Any]:
    """A scripted JSON reply.

    Args:
        body (Any): The JSON body, or a ``str`` sent as it is.
        status (int): The status code.

    Returns:
        dict[str, Any]: The reply.
    """
    text = body if isinstance(body, str) else json.dumps(body)
    return {"status": status, "headers": [["content-type", "application/json"]], "body": text}


def _call_specs() -> list[dict[str, Any]]:
    """The client calls recorded.

    Returns:
        list[dict[str, Any]]: Method, path, arguments and scripted reply.
    """
    accepted = json_reply(ACCEPTED, 202)
    history = {
        "chat": PHONE,
        "messages": [
            {
                "messageId": "A1",
                "direction": "incoming",
                "text": " oi ",
                "mediaType": None,
                "timestamp": "2026-01-02T03:04:05.678Z",
                "starred": True,
            },
            {"messageId": "A2", "direction": "outgoing", "text": None, "mediaType": "image", "timestamp": 1767323045},
        ],
        "cursor": "next",
    }
    media = {"to": PHONE, "media": "https://files.example.com/a"}
    encoded = {"to": PHONE, "data": "aGVsbG8="}
    specs: list[dict[str, Any]] = [
        {"method": "health", "path": "/health", "reply": json_reply({"status": "ok"})},
        {"method": "ready", "path": "/ready", "reply": json_reply({"status": "ready"})},
        {"method": "ready", "path": "/ready", "reply": json_reply({"error": "whatsapp not connected"}, 503)},
        {"method": "metrics", "path": "/metrics", "reply": json_reply("zap_up 1\n")},
        {
            "method": "check_number",
            "arg": PHONE,
            "path": f"/message/check-number/{PHONE}",
            "reply": json_reply({"number": PHONE, "exists": True, "jid": f"{PHONE}@s.whatsapp.net", "lid": "1@lid"}),
        },
        {
            "method": "check_number",
            "arg": "55/83#9 é",
            "path": "/message/check-number/55%2F83%239%20%C3%A9",
            "reply": json_reply({"number": " 55 ", "exists": "false", "jid": None}),
        },
        {
            "method": "check_number",
            "arg": PHONE,
            "path": f"/message/check-number/{PHONE}",
            "reply": json_reply({"number": PHONE, "exists": False}),
        },
        {"method": "check_number", "arg": "", "path": "/", "reply": json_reply({})},
        {"method": "check_number", "arg": ".", "path": "/", "reply": json_reply({})},
        {"method": "get_history", "arg": "..", "path": "/", "reply": json_reply({})},
        {"method": "get_history", "arg": PHONE, "path": f"/message/history/{PHONE}", "reply": json_reply(history)},
        {
            "method": "get_history",
            "arg": f"{PHONE}@s.whatsapp.net",
            "limit": 5,
            "path": f"/message/history/{PHONE}%40s.whatsapp.net",
            "reply": json_reply({"chat": PHONE, "messages": []}),
        },
        {
            "method": "get_message_media",
            "arg": "3EB0=/+",
            "path": "/message/3EB0%3D%2F%2B/media",
            "reply": json_reply("\x89PNG"),
        },
        {
            "method": "get_message_media",
            "arg": "gone",
            "path": "/message/gone/media",
            "reply": json_reply({"error": "media not found"}, 404),
        },
        {"method": "get_session_qr", "path": "/session/qr", "reply": json_reply({"qr": "/session/qr/image"})},
        {"method": "get_session_qr", "path": "/session/qr", "reply": json_reply({"error": "already connected"}, 409)},
        {"method": "get_session_qr_image", "path": "/session/qr/image", "reply": json_reply("PNG")},
        {"method": "start_session", "path": "/session/start", "reply": json_reply({"status": "connecting", "qr": "/q"})},
        {"method": "start_session", "path": "/session/start", "reply": json_reply({"status": "connected", "qr": None})},
        {"method": "start_session", "path": "/session/start", "reply": json_reply({"status": "connected"})},
        {"method": "get_session_status", "path": "/session/status", "reply": json_reply({"status": "connected"})},
        {"method": "get_session_status", "path": "/session/status", "reply": json_reply({"status": "sleeping"})},
        {"method": "get_session_status", "path": "/session/status", "reply": json_reply("<html>")},
        {
            "method": "disconnect_session",
            "path": "/session/disconnect",
            "reply": json_reply({"status": "disconnected"}),
        },
        {
            "method": "react",
            "body": {"to": f"{PHONE}@s.whatsapp.net", "messageId": "A1", "emoji": "👍"},
            "key": "react-1",
            "path": "/message/react",
            "reply": accepted,
        },
        {
            "method": "react",
            "body": {"to": PHONE, "message_id": " A1 ", "emoji": ""},
            "path": "/message/react",
            "reply": accepted,
        },
        {
            "method": "mark_read",
            "body": {"to": PHONE, "messageIds": ["A1", " A2 "]},
            "path": "/message/read",
            "reply": json_reply({"ok": True}),
        },
        {
            "method": "set_typing",
            "body": {"to": PHONE, "state": "composing"},
            "path": "/message/typing",
            "reply": json_reply({"ok": True}),
        },
        {
            "method": "send_text",
            "body": {"to": f" {PHONE} ", "text": "  Olá, ção 🎉\n", "replyTo": "A1"},
            "key": "text-1",
            "path": "/message/send-text",
            "reply": accepted,
        },
        {
            "method": "send_text",
            "body": {"to": PHONE, "text": "oi"},
            "path": "/message/send-text",
            "reply": json_reply({"id": None, "status": None, "deduped": False}, 202),
        },
        {
            "method": "send_text",
            "body": {"to": PHONE, "text": "oi"},
            "path": "/message/send-text",
            "reply": json_reply({"deduped": False}, 202),
        },
        {
            "method": "send_text",
            "body": {"to": PHONE, "text": "oi"},
            "path": "/message/send-text",
            "reply": json_reply({**ACCEPTED, "status": "teleported"}, 202),
        },
        {
            "method": "send_text",
            "body": {"to": PHONE, "text": "oi"},
            "path": "/message/send-text",
            "reply": json_reply({"error": "invalid api key"}, 401),
        },
        {"method": "send_text", "body": {"to": "123", "text": ""}, "path": "/", "reply": accepted},
        {"method": "send_audio", "body": media, "key": "a", "path": "/message/send-audio", "reply": accepted},
        {"method": "send_audio_base64", "body": encoded, "path": "/message/send-audio-base64", "reply": accepted},
        {
            "method": "send_document",
            "body": {**media, "fileName": "nota fiscal.pdf"},
            "path": "/message/send-document",
            "reply": accepted,
        },
        {
            "method": "send_document_base64",
            "body": {**encoded, "file_name": "nota.pdf", "reply_to": "A1"},
            "path": "/message/send-document-base64",
            "reply": accepted,
        },
        {
            "method": "send_image",
            "body": {**media, "caption": "foto"},
            "path": "/message/send-image",
            "reply": accepted,
        },
        {"method": "send_image_base64", "body": encoded, "path": "/message/send-image-base64", "reply": accepted},
        {"method": "send_video", "body": media, "path": "/message/send-video", "reply": accepted},
        {
            "method": "send_video_base64",
            "body": {**encoded, "caption": ""},
            "path": "/message/send-video-base64",
            "reply": accepted,
        },
        {
            "method": "upload_audio",
            "form": {"to": PHONE, "file": "bytes", "reply_to": "A1"},
            "key": "up-1",
            "path": "/message/upload-audio",
            "reply": accepted,
        },
        {
            "method": "upload_document",
            "form": {"to": PHONE, "file": "bytes", "file_name": "ção.pdf", "reply_to": "A1"},
            "path": "/message/upload-document",
            "reply": accepted,
        },
        {
            "method": "upload_document",
            "form": {"to": " 1 ", "file": "bytes"},
            "path": "/message/upload-document",
            "reply": json_reply({"error": "to"}, 400),
        },
        {
            "method": "upload_image",
            "form": {"to": PHONE, "file": "bytes", "caption": " oi ", "reply_to": "A1"},
            "path": "/message/upload-image",
            "reply": accepted,
        },
        {
            "method": "upload_video",
            "form": {"to": PHONE, "file": "", "caption": ""},
            "path": "/message/upload-video",
            "reply": accepted,
        },
    ]
    return specs


async def _record_call(spec: dict[str, Any]) -> dict[str, Any]:
    """Run one client call against a server of its own.

    Args:
        spec (dict[str, Any]): An entry of :func:`_call_specs`.

    Returns:
        dict[str, Any]: The entry with ``outcome`` and ``requests``.
    """
    server = FakeHttp({spec["path"]: [spec["reply"]]})
    port = await server.start()
    http = zap_http.zap_http_client(
        f" http://127.0.0.1:{port} ",
        f" {API_KEY} ",
        retry_policy=RetryPolicy(max_attempts=1),
        extra_headers={"x-tenant": "t1"},
    )
    outcome: dict[str, Any]
    async with http:
        client = ZapClient(http)
        method = getattr(client, spec["method"])
        keyed: dict[str, Any] = {"idempotency_key": spec["key"]} if "key" in spec else {}
        sent = False
        try:
            if "body" in spec:
                body = BODIES[spec["method"]].model_validate(spec["body"])
                sent = True
                result = await method(body=body, **keyed)
            elif "form" in spec:
                form = {**spec["form"], "file": spec["form"]["file"].encode()}
                sent = True
                result = await method(**form, **keyed)
            else:
                sent = True
                args = [spec["arg"]] if "arg" in spec else []
                limit = {"limit": spec["limit"]} if "limit" in spec else {}
                result = await method(*args, **limit)
            outcome = {"ok": plain(result)}
        except HTTPStatusError as error:
            outcome = {"status": error.response.status_code}
        except ValidationError as error:
            outcome = {"decode": True} if sent else {"invalid": error_items(error)}
        except json.JSONDecodeError:
            outcome = {"decode": True}
        except ValueError as error:
            outcome = {"value_error": str(error)}
    await server.stop()
    return {**spec, "outcome": outcome, "requests": server.requests}


def _http_client_errors() -> list[dict[str, Any]]:
    """The arguments ``zap_http_client`` refuses.

    Returns:
        list[dict[str, Any]]: Arguments and message.
    """
    cases: list[tuple[str, str, float]] = [
        ("", "", 0.0),
        ("  ", API_KEY, 10.0),
        ("http://gateway", "", -1.0),
        ("http://gateway", " \t", 10.0),
        ("http://gateway", API_KEY, 0.0),
        ("http://gateway", API_KEY, -1.0),
        ("http://gateway", API_KEY, float("nan")),
        ("http://gateway", API_KEY, float("inf")),
    ]
    recorded: list[dict[str, Any]] = []
    for base_url, api_key, timeout in cases:
        try:
            zap_http.zap_http_client(base_url, api_key, timeout=timeout)
        except ValueError as error:
            recorded.append(
                {"base_url": base_url, "api_key": api_key, "timeout": str(timeout), "error": str(error)}
            )
    return recorded


def _validations() -> list[dict[str, Any]]:
    """Request bodies through their schema.

    Returns:
        list[dict[str, Any]]: Schema, input, and the errors (empty when valid).
        A repeated text is written ``{"repeat": [text, times]}`` in ``input``.
    """
    long_id = {"repeat": ["x", 129]}
    cases: list[tuple[str, dict[str, Any]]] = [
        ("ReactionRequest", {"to": PHONE, "messageId": {"repeat": ["x", 128]}, "emoji": {"repeat": ["é", 16]}}),
        ("ReactionRequest", {"to": f"{PHONE}@lid", "messageId": "", "emoji": {"repeat": ["é", 17]}}),
        ("ReactionRequest", {"to": "", "messageId": long_id, "emoji": ""}),
        ("ReadRequest", {"to": f"{PHONE}@s.whatsapp.net", "messageIds": []}),
        ("ReadRequest", {"to": PHONE, "messageIds": {"repeat": ["A", 101]}}),
        ("ReadRequest", {"to": {"repeat": ["1", 129]}, "messageIds": [""]}),
        ("TypingRequest", {"to": "abc", "state": "paused"}),
        ("SendTextRequest", {"to": "123456789", "text": "   "}),
        ("SendTextRequest", {"to": "1234567890", "text": {"repeat": ["ã", 4096]}}),
        ("SendTextRequest", {"to": "1234567890123456", "text": {"repeat": ["a", 4097]}, "replyTo": " "}),
        ("SendTextRequest", {"to": f"{PHONE}@s.whatsapp.net", "text": "oi", "replyTo": long_id}),
        ("SendTextRequest", {"to": "٠١٢٣٤٥٦٧٨٩", "text": "oi"}),
        ("SendAudioRequest", {"to": PHONE, "media": ""}),
        ("SendAudioBase64Request", {"to": PHONE, "data": ""}),
        ("SendDocumentRequest", {"to": PHONE, "media": {"repeat": ["m", 8193]}, "fileName": "a/b"}),
        ("SendDocumentRequest", {"to": PHONE, "media": "m", "fileName": "a\\b"}),
        ("SendDocumentRequest", {"to": PHONE, "media": "m", "fileName": "a\x00b"}),
        ("SendDocumentBase64Request", {"to": PHONE, "data": "d", "fileName": {"repeat": ["n", 256]}}),
        ("SendImageRequest", {"to": PHONE, "media": "m", "caption": {"repeat": ["c", 4097]}}),
        ("SendImageBase64Request", {"to": "x", "data": "d", "replyTo": "", "caption": "c"}),
        ("SendVideoRequest", {"to": PHONE, "media": "m", "caption": ""}),
        ("SendVideoBase64Request", {"to": PHONE, "data": "", "caption": {"repeat": ["c", 4097]}}),
        ("UploadAudioForm", {"to": "x", "file": "b", "replyTo": long_id}),
        ("UploadAudioForm", {"to": PHONE, "file": "", "replyTo": ""}),
        ("UploadDocumentForm", {"to": PHONE, "file": "b", "fileName": {"repeat": ["n", 256]}, "replyTo": long_id}),
        ("UploadImageForm", {"to": PHONE, "file": "b", "caption": {"repeat": ["c", 4097]}, "replyTo": "A"}),
        ("UploadVideoForm", {"to": "", "file": "b", "caption": {"repeat": ["c", 4097]}}),
    ]
    recorded: list[dict[str, Any]] = []
    for name, body in cases:
        listed = name == "ReadRequest"
        value = {key: _expand(item, listed) for key, item in body.items()}
        errors: list[dict[str, Any]] = []
        try:
            getattr(schemas, name).model_validate(value)
        except ValidationError as error:
            errors = [{"type": e["type"], "loc": e["loc"], "msg": e["msg"], "ctx": e.get("ctx")} for e in error_items(error)]
        recorded.append({"schema": name, "input": body, "errors": errors})
    return recorded


def _expand(value: Any, listed: bool) -> Any:
    """Write out a ``{"repeat": [text, times]}``.

    Args:
        value (Any): The value as recorded.
        listed (bool): Whether a repeated one-letter ``"A"`` is a list.

    Returns:
        Any: The value validated.
    """
    if not isinstance(value, dict):
        return value
    text, times = value["repeat"]
    return [text] * times if listed and text == "A" else text * times


def inbound_body(**changes: Any) -> dict[str, Any]:
    """A ``message.received`` body.

    Args:
        **changes (Any): Fields replaced or added.

    Returns:
        dict[str, Any]: The body.
    """
    return {
        "event": "message.received",
        "messageId": "3EB0A",
        "from": f"{PHONE}@s.whatsapp.net",
        "chatKey": PHONE,
        "pushName": "Ana",
        "text": "oi",
        "mediaType": None,
        "mediaUrl": None,
        "timestamp": "2026-01-02T03:04:05.000Z",
        **changes,
    }


def status_body(status: str, /, **changes: Any) -> dict[str, Any]:
    """A status callback body.

    Args:
        status (str): The status.
        **changes (Any): Fields replaced or added.

    Returns:
        dict[str, Any]: The body.
    """
    return {
        "event": f"message.{status}",
        "id": "out-1",
        "consumer": "svc",
        "to": PHONE,
        "kind": "text",
        "status": status,
        "timestamp": "2026-01-02T03:04:05.000Z",
        **changes,
    }


def _delivery_bodies() -> list[str]:
    """The webhook bodies read.

    Returns:
        list[str]: Raw bodies.
    """
    without_from = inbound_body()
    del without_from["from"]
    bodies: list[Any] = [
        inbound_body(),
        inbound_body(text="  espaços \n", pushName=" Ana ", future={"a": 1}),
        inbound_body(mediaType="image", mediaUrl="http://gw/message/3EB0A/media", text=None),
        inbound_body(mediaType="hologram"),
        {"event": "message.received", "messageId": "1", "from": "x", "timestamp": 1767323045},
        inbound_body(**{"from": "1@lid", "chatKey": None}),
        inbound_body(**{"from": "1-2@g.us"}),
        inbound_body(**{"from": "status@broadcast"}),
        inbound_body(**{"from": "a@b@newsletter"}),
        inbound_body(**{"from": "1@unknown.example"}),
        inbound_body(**{"from": "sem-arroba"}),
        without_from,
        inbound_body(timestamp="ontem"),
        inbound_body(messageId=1),
        status_body("sent"),
        status_body("read", waMessageId=" 3EB0B ", future=True),
        status_body("failed", error=" número inválido "),
        status_body("delivered", kind="poll", waMessageId=None),
        status_body("sent", status="teleported"),
        status_body("sent", id=None),
        {"event": "message.edited", "id": "1"},
        {"event": None},
        {"event": 7},
        {"event": ["message.sent"]},
        {"other": "x"},
        {},
        [1, 2],
        "text",
    ]
    return [*(json.dumps(body, ensure_ascii=False) for body in bodies), "not json", "", '{"event": "message.sent"']


async def _deliveries() -> list[dict[str, Any]]:
    """Every body through the signature dependency.

    Returns:
        list[dict[str, Any]]: Body and what the route received.
    """
    app = FastAPI()
    seen: list[webhooks.ZapWebhookDelivery] = []

    @app.post("/")
    async def receive(
        delivery: webhooks.ZapWebhookDelivery = Depends(webhooks.make_zap_webhook_dependency(secret=SECRET)),
    ) -> None:
        """Keep the delivery.

        Args:
            delivery (webhooks.ZapWebhookDelivery): The verified delivery.
        """
        seen.append(delivery)

    recorded: list[dict[str, Any]] = []
    with TestClient(app) as client:
        for body in _delivery_bodies():
            raw = body.encode()
            assert client.post("/", content=raw, headers={"x-zap-signature": sign(raw)}).status_code == 200
            delivery = seen.pop()
            inbound = delivery.inbound
            recorded.append(
                {
                    "body": body,
                    "event_name": delivery.event_name,
                    "event": plain(delivery.event),
                    "inbound": plain(inbound),
                    "from_server": plain(inbound.from_server) if inbound else None,
                    "status": plain(delivery.status),
                    "payload": delivery.payload,
                }
            )
    return recorded


def _signatures() -> dict[str, Any]:
    """Signature headers through the dependency, and its configuration errors.

    Returns:
        dict[str, Any]: ``requests`` and ``config_errors``.
    """
    app = FastAPI()
    register_exception_handlers(app)
    default = webhooks.make_zap_webhook_dependency(secret=SECRET)
    custom = webhooks.make_zap_webhook_dependency(verifier=webhooks.webhook_verifier("other"), error_message="nope")
    for path, dependency in {"/default": default, "/custom": custom}.items():
        app.add_api_route(path, lambda: None, methods=["POST"], dependencies=[Depends(dependency)])
    body = json.dumps(status_body("sent"))
    good = sign(body.encode())
    cases: list[tuple[str, str | None]] = [
        ("/default", good),
        ("/default", None),
        ("/default", ""),
        ("/default", good.removeprefix("sha256=")),
        ("/default", "sha256="),
        ("/default", good.upper()),
        ("/default", good[:-1] + ("0" if good[-1] != "0" else "1")),
        ("/default", sign(body.encode(), "other")),
        ("/default", sign(b"{}")),
        ("/custom", good),
        ("/custom", sign(body.encode(), "other")),
    ]
    requests: list[dict[str, Any]] = []
    with TestClient(app) as client:
        for path, header in cases:
            headers = {} if header is None else {"x-zap-signature": header}
            response = client.post(path, content=body.encode(), headers=headers)
            requests.append(
                {
                    "path": path,
                    "signature": header,
                    "status": response.status_code,
                    "response": response.json(),
                }
            )
    config_errors: list[dict[str, str]] = []
    for secret in ("", "  "):
        try:
            webhooks.make_zap_webhook_dependency(secret=secret)
        except ValueError as error:
            config_errors.append({"secret": secret, "error": str(error)})
    return {"body": body, "requests": requests, "config_errors": config_errors}


def _enums() -> dict[str, list[str]]:
    """The values of every vocabulary ported.

    Returns:
        dict[str, list[str]]: Values per enum name.
    """
    members: list[type[Enum]] = [
        schemas.AcceptedResponseStatus,
        schemas.HistoryMessageDirection,
        schemas.SessionStatusResponseStatus,
        schemas.TypingRequestState,
        webhooks.ZapWebhookEventEnum,
        webhooks.ZapInboundMediaTypeEnum,
        webhooks.ZapOutboundKindEnum,
        webhooks.ZapJidServerEnum,
        zap_inbox.ZapInboundOutcomeEnum,
        zap_inbox.ZapStatusOutcomeEnum,
        ws.AckFrameEvent,
        ws.ServerMessageFramePayloadDirection,
    ]
    return {enum.__name__: [member.value for member in enum] for enum in members}


def _transitions() -> list[list[Any]]:
    """Every pair through ``is_forward_transition``.

    Returns:
        list[list[Any]]: ``[current, new, forward]``.
    """
    statuses = list(schemas.AcceptedResponseStatus)
    return [
        [plain(current), new.value, webhooks.is_forward_transition(current, new)]
        for current in [None, *statuses]
        for new in statuses
    ]


def _replyable() -> list[list[Any]]:
    """Outcomes and messages through ``is_replyable``.

    Returns:
        list[list[Any]]: ``[outcome, body, require_text, replyable]``.
    """
    bodies = [inbound_body(), inbound_body(chatKey=None), inbound_body(chatKey=""), inbound_body(text=""), inbound_body(text=None)]
    return [
        [
            outcome.value,
            body,
            require_text,
            zap_inbox.is_replyable(outcome, zap.ZapInboundMessage.model_validate(body), require_text=require_text),
        ]
        for outcome in zap_inbox.ZapInboundOutcomeEnum
        for body in bodies
        for require_text in (True, False)
    ]


class _Socket:
    """A socket answering one scripted frame and keeping what is sent."""

    def __init__(self, incoming: str = "") -> None:
        """Initialize.

        Args:
            incoming (str): What :meth:`recv` answers.
        """
        self.incoming: str = incoming
        self.sent: list[str] = []

    async def send(self, text: str) -> None:
        """Keep a frame.

        Args:
            text (str): The frame.
        """
        self.sent.append(text)

    async def recv(self) -> str:
        """Answer the scripted frame.

        Returns:
            str: The frame.
        """
        return self.incoming


async def _frames() -> dict[str, Any]:
    """The WebSocket frames, both ways, over a fake socket.

    Returns:
        dict[str, Any]: ``client`` and ``server`` cases.
    """
    models: dict[str, type[PydanticModel]] = {
        "subscribe": ws.SubscribeFrame,
        "unsubscribe": ws.UnsubscribeFrame,
        "send": ws.SendFrame,
    }
    outgoing: list[dict[str, Any]] = [
        {"action": "subscribe", "room": "*"},
        {"action": "subscribe", "room": PHONE},
        {"action": "subscribe", "room": "a b"},
        {"action": "subscribe", "room": ""},
        {"action": "unsubscribe", "room": " 1@lid "},
        {"action": "unsubscribe", "room": "x" * 129},
        {"action": "send", "room": PHONE, "text": ' ção "1" 🎉 '},
        {"action": "send", "room": "*", "text": ""},
    ]
    client: list[dict[str, Any]] = []
    for body in outgoing:
        socket = _Socket()
        connection = stream.ZapStream(x_api_key=API_KEY)
        connection._socket = socket  # type: ignore[assignment]
        entry: dict[str, Any] = {"frame": body, "sent": None, "errors": []}
        try:
            await connection.send(models[body["action"]].model_validate(body))  # type: ignore[arg-type]
            entry["sent"] = socket.sent[0]
        except ValidationError as error:
            entry["errors"] = [{"type": e["type"], "loc": e["loc"], "msg": e["msg"]} for e in error_items(error)]
        client.append(entry)

    payload = {
        "remoteJid": f"{PHONE}@s.whatsapp.net",
        "messageId": "A1",
        "direction": "incoming",
        "text": " oi ",
        "mediaType": None,
        "timestamp": "2026-01-02T03:04:05.000Z",
    }
    incoming: list[Any] = [
        {"type": "ack", "event": "subscribed", "room": "*"},
        {"type": "ack", "event": "accepted", "room": PHONE, "id": "extra"},
        {"type": "ack", "event": "dropped", "room": "*"},
        {"type": "ack", "event": "subscribed", "room": "a b"},
        {"type": "error", "message": "invalid room"},
        {"type": "error", "message": " "},
        {"type": "message", "payload": payload},
        {"type": "message", "payload": {**payload, "direction": "sideways"}},
        {"type": "message", "payload": {key: value for key, value in payload.items() if key != "text"}},
        {"type": "message"},
        {"type": "presence", "who": 1},
        {"type": None},
        {"type": 3},
        {"room": "*"},
        [1],
        "ack",
    ]
    server: list[dict[str, Any]] = []
    for text in [*(json.dumps(frame) for frame in incoming), "nope"]:
        connection = stream.ZapStream(x_api_key=API_KEY)
        connection._socket = _Socket(text)  # type: ignore[assignment]
        entry = {"text": text}
        try:
            entry["frame"] = plain(await connection.receive())
        except stream.ZapStreamFrameError as error:
            entry["unknown"] = str(error)
        except ValidationError:
            entry["invalid"] = True
        except json.JSONDecodeError:
            entry["json"] = True
        server.append(entry)
    return {"client": client, "server": server}


async def _record_zap() -> dict[str, Any]:
    """Record the client, the schemas, the deliveries and the frames.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "api_key": API_KEY,
        "secret": SECRET,
        "constants": {
            "DEFAULT_BASE_URL": DEFAULT_BASE_URL,
            "ZAP_API_KEY_HEADER": zap_http.ZAP_API_KEY_HEADER,
            "ZAP_WEBHOOK_SIGNATURE_HEADER": webhooks.ZAP_WEBHOOK_SIGNATURE_HEADER,
            "ZAP_WEBHOOK_SIGNATURE_PREFIX": webhooks.ZAP_WEBHOOK_SIGNATURE_PREFIX,
            "ZAP_INBOUND_EVENT": webhooks.ZAP_INBOUND_EVENT,
            "WS_DEFAULT_URL": stream.DEFAULT_URL,
            "DEFAULT_ACCEPTED_SERVERS": sorted(server.value for server in zap_inbox.DEFAULT_ACCEPTED_SERVERS),
            "REPLYABLE_OUTCOMES": sorted(outcome.value for outcome in zap_inbox.REPLYABLE_OUTCOMES),
        },
        "enums": _enums(),
        "http_client_errors": _http_client_errors(),
        "calls": [await _record_call(spec) for spec in _call_specs()],
        "validations": _validations(),
        "deliveries": await _deliveries(),
        "signatures": _signatures(),
        "transitions": _transitions(),
        "replyable": _replyable(),
        "frames": await _frames(),
    }


def record_zap() -> dict[str, Any]:
    """Record ``zap.json``.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record_zap())
