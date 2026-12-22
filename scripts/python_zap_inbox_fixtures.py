"""Record the Python SDK's zap-api inbox and routers for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/zap_inbox.json``. The gateway is a
loopback :class:`FakeHttp` and the database an in-memory SQLite.
"""

from __future__ import annotations

import asyncio
import json
from typing import Any
from unittest import mock

from fastapi import FastAPI
from fastapi.testclient import TestClient
from httpx import HTTPStatusError
from pydantic import ValidationError
from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

from python_http_fixtures import FakeHttp
from python_zap_fixtures import API_KEY, PHONE, SECRET, error_items, inbound_body, json_reply, plain, sign, status_body
from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.db import BaseModel, BaseRepository
from tempest_fastapi_sdk.exceptions import AppException, ConflictException
from tempest_fastapi_sdk.integrations.messaging import zap
from tempest_fastapi_sdk.integrations.messaging.zap import http_client as zap_http
from tempest_fastapi_sdk.integrations.messaging.zap import inbox as zap_inbox
from tempest_fastapi_sdk.integrations.messaging.zap.client import ZapClient
from tempest_fastapi_sdk.integrations.messaging.zap.router import make_zap_inbox_router, make_zap_webhook_router


class _ZapMessageModel(zap.ZapInboundMessageMixin, BaseModel):
    """The incoming message table of the scenarios."""

    __tablename__ = "contract_zap_messages"


class _ZapDeliveryModel(zap.ZapDeliveryMixin, BaseModel):
    """The delivery table of the scenarios."""

    __tablename__ = "contract_zap_deliveries"


def _inbox_steps() -> list[dict[str, Any]]:
    """The calls made on one :class:`ZapInbox`, in order.

    Returns:
        list[dict[str, Any]]: Operation, arguments and the gateway's reply.
    """

    def track(status: str, **changes: Any) -> dict[str, Any]:
        """A ``track`` step.

        Args:
            status (str): The status.
            **changes (Any): Fields of the callback.

        Returns:
            dict[str, Any]: The step.
        """
        return {"op": "track", "body": status_body(status, **changes)}

    def send(key: str, reply: dict[str, Any], **changes: Any) -> dict[str, Any]:
        """A ``send_text`` step.

        Args:
            key (str): The idempotency key.
            reply (dict[str, Any]): What the gateway answers.
            **changes (Any): Arguments replaced.

        Returns:
            dict[str, Any]: The step.
        """
        return {"op": "send_text", "to": PHONE, "text": "oi", "key": key, "reply": reply, **changes}

    def accepted(outbound_id: str | None, status: str | None, deduped: bool = False) -> dict[str, Any]:
        """The gateway's ``202``.

        Args:
            outbound_id (str | None): The outbox row id.
            status (str | None): Its status.
            deduped (bool): Whether the key was already used.

        Returns:
            dict[str, Any]: The reply.
        """
        return json_reply({"id": outbound_id, "status": status, "deduped": deduped}, 202)

    return [
        {"op": "claim", "body": inbound_body(messageId="m1", text="  oi  ")},
        {"op": "claim", "body": inbound_body(messageId="m1", text="outra")},
        {"op": "claim", "body": inbound_body(messageId="m2", **{"from": "1@lid"}, chatKey=None, pushName=None)},
        {"op": "claim", "body": inbound_body(messageId="m3", mediaType="image", text=None)},
        {"op": "claim", "body": inbound_body(messageId="m4", mediaType="audio", mediaUrl="http://gw/m4", text=None)},
        {"op": "claim", "body": inbound_body(messageId="m5", **{"from": "1-2@g.us"})},
        {"op": "claim", "body": inbound_body(messageId="m6", **{"from": "sem-arroba"})},
        track("sent", id="early"),
        track("sent", id="early"),
        track("read", id="early"),
        track("delivered", id="early"),
        track("failed", id="early", error="tarde demais"),
        track("queued", id="early", event="message.sent"),
        track("failed", id="lost", error="número inválido"),
        track("sent", id="lost"),
        send("k1", accepted("o1", "queued")),
        send("k1", accepted("o1", "sent", True)),
        track("delivered", id="o1"),
        send("k1", accepted("o1", "queued", True)),
        track("failed", id="o1", error="não regride"),
        send("k2", accepted("early", "queued")),
        send("k3", accepted("o3", "failed", True)),
        send("k4", accepted(None, None)),
        send("k4", accepted(None, None, True)),
        send("k5", accepted("", "sending")),
        track("failed", id="k5", error="sem sinal"),
        send("k6", json_reply({"error": "unauthorized"}, 401)),
        send("k7", accepted("o7", "queued"), to="12", text=""),
        {
            "op": "send_reply",
            "chat_key": PHONE,
            "message_id": "m1",
            "text": "resposta",
            "reply": accepted("o8", "queued"),
        },
        {
            "op": "send_reply",
            "chat_key": PHONE,
            "message_id": "m1",
            "text": "resposta",
            "key_prefix": "auto-",
            "reply": accepted("o9", "queued"),
        },
        *(
            {"op": "send_reply", "chat_key": chat_key, "message_id": message_id, "text": "x", "reply": json_reply({})}
            for chat_key, message_id in [("", "m1"), (" ", ""), ("1@lid", "m1"), (PHONE, ""), (PHONE, " \t")]
        ),
        {"op": "get_message_media", "message_id": "m4", "reply": json_reply("OGG")},
        {"op": "get_message_media", "message_id": "m3", "reply": json_reply({"error": "gone"}, 404)},
    ]


def _path_of(step: dict[str, Any]) -> str:
    """The gateway path a step calls.

    Args:
        step (dict[str, Any]): The step.

    Returns:
        str: The path.
    """
    if step["op"] == "get_message_media":
        return f"/message/{step['message_id']}/media"
    return "/message/send-text"


async def _run_step(inbox: zap_inbox.ZapInbox[Any, Any], step: dict[str, Any]) -> dict[str, Any]:
    """Run one step.

    Args:
        inbox (zap_inbox.ZapInbox[Any, Any]): The inbox.
        step (dict[str, Any]): The step.

    Returns:
        dict[str, Any]: The outcome.
    """
    try:
        match step["op"]:
            case "claim":
                result: Any = await inbox.claim(zap.ZapInboundMessage.model_validate(step["body"]))
            case "track":
                result = await inbox.track(zap.ZapStatusCallback.model_validate(step["body"]))
            case "send_text":
                result = await inbox.send_text(step["to"], step["text"], idempotency_key=step["key"])
            case "send_reply":
                prefix = {"key_prefix": step["key_prefix"]} if "key_prefix" in step else {}
                result = await inbox.send_reply(step["chat_key"], step["message_id"], step["text"], **prefix)
            case _:
                result = await inbox.get_message_media(step["message_id"])
        return {"ok": plain(result)}
    except AppException as error:
        return {
            "app_error": {
                "status": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
            }
        }
    except HTTPStatusError as error:
        return {"status": error.response.status_code}
    except ValidationError as error:
        return {"invalid": [e["type"] for e in error_items(error)]}
    except ValueError as error:
        return {"value_error": str(error)}


async def _rows(sessions: async_sessionmaker[AsyncSession]) -> dict[str, Any]:
    """Both tables, in key order.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.

    Returns:
        dict[str, Any]: ``messages`` and ``deliveries``, without the ids and
        timestamps of the rows.
    """
    async with sessions() as session:
        messages = (await session.execute(select(_ZapMessageModel).order_by(_ZapMessageModel.message_id))).scalars()
        deliveries = (
            await session.execute(select(_ZapDeliveryModel).order_by(_ZapDeliveryModel.outbound_id))
        ).scalars()
        return {
            "messages": [
                {
                    key: value
                    for key, value in plain(zap.ZapInboundMessageResponseSchema.model_validate(row)).items()
                    if key not in {"id", "created_at", "updated_at"}
                }
                for row in messages
            ],
            "deliveries": [
                {
                    key: value
                    for key, value in plain(zap.ZapDeliveryResponseSchema.model_validate(row)).items()
                    if key not in {"id", "created_at", "updated_at"}
                }
                for row in deliveries
            ],
        }


async def _sessions() -> async_sessionmaker[AsyncSession]:
    """An in-memory database with both tables.

    Returns:
        async_sessionmaker[AsyncSession]: Its session factory.
    """
    engine = create_async_engine(
        "sqlite+aiosqlite://", poolclass=StaticPool, connect_args={"check_same_thread": False}
    )
    async with engine.begin() as connection:
        for model in (_ZapMessageModel, _ZapDeliveryModel):
            await connection.run_sync(model.__table__.create)
    return async_sessionmaker(engine, expire_on_commit=False)


async def _inbox_scenario() -> list[dict[str, Any]]:
    """Run :func:`_inbox_steps`.

    Returns:
        list[dict[str, Any]]: Each step with its outcome, the requests the
        gateway received and the rows after it.
    """
    sessions = await _sessions()
    recorded: list[dict[str, Any]] = []
    for step in _inbox_steps():
        server = FakeHttp({_path_of(step): [step["reply"]]} if "reply" in step else {})
        port = await server.start()
        async with zap_http.zap_http_client(f"http://127.0.0.1:{port}", API_KEY) as http, sessions() as session:
            inbox = zap_inbox.ZapInbox(
                BaseRepository(session, model=_ZapMessageModel),
                BaseRepository(session, model=_ZapDeliveryModel),
                ZapClient(http),
            )
            outcome = await _run_step(inbox, step)
        await server.stop()
        recorded.append({**step, "outcome": outcome, "requests": server.requests, "rows": await _rows(sessions)})
    return recorded


async def _routers() -> list[dict[str, Any]]:
    """Both routers, delivery by delivery.

    Returns:
        list[dict[str, Any]]: Each request with its answer and what the
        handlers received so far.
    """
    sessions = await _sessions()
    calls: list[str] = []

    async def on_inbound(message: zap.ZapInboundMessage) -> None:
        """Keep the message, failing on demand.

        Args:
            message (zap.ZapInboundMessage): The message.

        Raises:
            RuntimeError: For the text ``"explode"``.
            ConflictException: For the text ``"conflito"``.
        """
        calls.append(f"inbound {message.message_id}")
        if message.text == "explode":
            raise RuntimeError("cold database")
        if message.text == "conflito":
            raise ConflictException("já respondida")

    async def on_status(callback: zap.ZapStatusCallback) -> None:
        """Keep the callback.

        Args:
            callback (zap.ZapStatusCallback): The callback.
        """
        calls.append(f"status {callback.id} {callback.status}")

    async def on_reply(message: zap.ZapInboundMessage, inbox: zap_inbox.ZapInbox[Any, Any]) -> None:
        """Keep the message and prove the inbox works.

        Args:
            message (zap.ZapInboundMessage): The message.
            inbox (zap_inbox.ZapInbox[Any, Any]): The background inbox.

        Raises:
            RuntimeError: For the text ``"explode"``.
        """
        stored = await inbox.messages.exists({"message_id": message.message_id})
        calls.append(f"reply {message.message_id} {stored}")
        if message.text == "explode":
            raise RuntimeError("model offline")

    async def session_factory() -> Any:
        """Open a session.

        Yields:
            AsyncSession: The session.
        """
        async with sessions() as session:
            yield session

    http = zap_http.zap_http_client("http://127.0.0.1:9", API_KEY)
    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(make_zap_webhook_router(secret=SECRET, on_inbound=on_inbound, on_status=on_status))
    app.include_router(make_zap_webhook_router(secret=SECRET, path="/webhooks/idle"))
    app.include_router(
        make_zap_inbox_router(
            session_factory=session_factory,
            message_model=_ZapMessageModel,
            delivery_model=_ZapDeliveryModel,
            client_dependency=lambda: ZapClient(http),
            secret=SECRET,
            on_reply=on_reply,
            path="/webhooks/inbox",
        )
    )
    bodies: list[tuple[str, Any]] = [
        ("/webhooks/zap", inbound_body()),
        ("/webhooks/zap", status_body("sent")),
        ("/webhooks/zap", inbound_body(text="explode")),
        ("/webhooks/zap", inbound_body(text="conflito")),
        ("/webhooks/zap", {"event": "message.edited"}),
        ("/webhooks/zap", "not json"),
        ("/webhooks/idle", inbound_body()),
        ("/webhooks/idle", status_body("read")),
        ("/webhooks/inbox", inbound_body(messageId="r1")),
        ("/webhooks/inbox", inbound_body(messageId="r1")),
        ("/webhooks/inbox", inbound_body(messageId="r2", text=None)),
        ("/webhooks/inbox", inbound_body(messageId="r3", chatKey=None)),
        ("/webhooks/inbox", inbound_body(messageId="r4", mediaType="image", text="foto")),
        ("/webhooks/inbox", inbound_body(messageId="r5", text="explode")),
        ("/webhooks/inbox", inbound_body(messageId="r6", **{"from": "1-2@g.us"})),
        ("/webhooks/inbox", status_body("delivered")),
        ("/webhooks/inbox", status_body("sent")),
        ("/webhooks/inbox", {"event": "message.edited"}),
        ("/webhooks/inbox", "not json"),
    ]
    recorded: list[dict[str, Any]] = []
    with TestClient(app, raise_server_exceptions=False) as client, mock.patch(
        "tempest_fastapi_sdk.integrations.messaging.zap.router.logger"
    ):
        for signed in (True, False):
            for path, body in bodies if signed else bodies[:1] + bodies[8:9]:
                raw = body if isinstance(body, str) else json.dumps(body, ensure_ascii=False)
                headers = {"x-zap-signature": sign(raw.encode())} if signed else {}
                calls.clear()
                response = client.post(path, content=raw.encode(), headers=headers)
                recorded.append(
                    {
                        "path": path,
                        "body": raw,
                        "headers": headers,
                        "status": response.status_code,
                        "response": response.text,
                        "calls": list(calls),
                    }
                )
    return recorded


async def _record_zap_inbox() -> dict[str, Any]:
    """Record the inbox and the routers.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "api_key": API_KEY,
        "secret": SECRET,
        "columns": {
            model.__name__: [
                {
                    "name": column.name,
                    "type": str(column.type),
                    "nullable": column.nullable,
                    "unique": bool(column.unique),
                    "index": bool(column.index),
                }
                for column in model.__table__.columns
                if column.name not in {"id", "is_active", "created_at", "updated_at"}
            ]
            for model in (_ZapMessageModel, _ZapDeliveryModel)
        },
        "inbox": await _inbox_scenario(),
        "routers": await _routers(),
    }


def record_zap_inbox() -> dict[str, Any]:
    """Record ``zap_inbox.json``.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record_zap_inbox())
