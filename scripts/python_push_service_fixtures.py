"""The ``service`` section of ``push.json``: ``make_push_router`` and
``DeviceService`` replayed step by step.

Imported by ``scripts/python_push_fixtures.py``. Two services share one SQLite
database: ``main`` delivers with a ``WebPushTransport`` (pinned ephemeral key
and salt, every request sent to :class:`FakePushServer`) and an
``FCMTransport`` whose token endpoint and FCM URL are the same server;
``webonly`` has the Web Push transport alone, so phones are skipped. Each step
records the HTTP answer or the call's result, the paths the server received
and the rows after it.
"""

import datetime
import json
import uuid
from collections.abc import AsyncIterator
from typing import Any
from unittest import mock

import httpx
from fastapi import FastAPI, Header
from firebase_admin import messaging
from sqlalchemy import select
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

import tempest_fastapi_sdk.push.service as push_service_module
import tempest_fastapi_sdk.webpush.dispatcher as dispatcher_module
from python_push_support import AUTH, P256DH, VAPID_RAW, WALL_CLOCK, fake_session
from python_webpush_fixtures import SUBJECT, resolver
from python_webpush_service_steps import USERS
from tempest_fastapi_sdk import BaseModel, UnauthorizedException, register_exception_handlers
from tempest_fastapi_sdk.auth.firebase import FirebaseAuth
from tempest_fastapi_sdk.db.device_token_model import make_device_token_model
from tempest_fastapi_sdk.db.repository import BaseRepository
from tempest_fastapi_sdk.push import (
    DeviceService,
    FCMTransport,
    PushPayloadSchema,
    WebPushTransport,
    make_push_router,
)
from tempest_fastapi_sdk.webpush import WebPushDispatcher

OK: dict[str, Any] = {"status": 200, "body": json.dumps({"name": "projects/tempest-push/messages/1"})}
"""A delivered FCM message."""

TOKEN: dict[str, Any] = {
    "status": 200,
    "body": json.dumps({"access_token": "svc", "expires_in": 3600, "token_type": "Bearer"}),
}
"""The token endpoint's answer."""

FCM_PATH: str = "/v1/projects/tempest-push/messages:send"
"""Where FCM sends land."""

GONE: dict[str, Any] = {
    "status": 404,
    "body": json.dumps(
        {
            "error": {
                "code": 404,
                "message": "gone",
                "status": "NOT_FOUND",
                "details": [{"@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError", "errorCode": "UNREGISTERED"}],
            }
        }
    ),
}
"""FCM disowning a token."""


def _web(user: str, token: str, **extra: Any) -> dict[str, Any]:
    """A ``POST /api/push/register`` of a browser.

    Args:
        user (str): The caller.
        token (str): The endpoint.
        **extra (Any): More body fields.

    Returns:
        dict[str, Any]: The request.
    """
    return {
        "request": {
            "method": "POST",
            "path": "/api/push/register",
            "headers": {"x-user": user},
            "json": {"token": token, "platform": "web", "p256dh": P256DH, "auth": AUTH, **extra},
        }
    }


def _phone(user: str, token: str, platform: str, app: str = "main", **extra: Any) -> dict[str, Any]:
    """A ``POST {prefix}/register`` of a phone.

    Args:
        user (str): The caller.
        token (str): The FCM token.
        platform (str): ``ios`` or ``android``.
        app (str): ``main`` or ``other``.
        **extra (Any): More body fields.

    Returns:
        dict[str, Any]: The request.
    """
    prefix = "/api/push" if app == "main" else "/other"
    return {
        "request": {
            "app": app,
            "method": "POST",
            "path": f"{prefix}/register",
            "headers": {"x-user": user},
            "json": {"token": token, "platform": platform, **extra},
        }
    }


STEPS: list[dict[str, Any]] = [
    {"request": {"method": "GET", "path": "/api/push/vapid-public-key"}},
    {"request": {"method": "POST", "path": "/api/push/register", "json": {"token": "t", "platform": "ios"}}},
    _web("ana", "https://push.example.com/p/ana-web"),
    _web("ana", "https://push.example.com/p/ana-web", app_version="2", expirationTime=9),
    _phone("ana", "fcm-ana-ios", "ios", app_version="1.0"),
    _phone("ana", "fcm-ana-android", "android"),
    _phone("bia", "fcm-ana-ios", "ios"),
    _phone("bia", "fcm-bia-ios", "ios"),
    _web("bia", "https://internal.example.com/p/x"),
    _web("bia", "https://nowhere.example.com/p/bia-unresolved"),
    _phone("bia", "https://internal.example.com/p/y", "android"),
    {
        "request": {
            "method": "POST",
            "path": "/api/push/register",
            "headers": {"x-user": "bia"},
            "json": {"token": "https://push.example.com/p/nokeys", "platform": "web"},
        }
    },
    {
        "request": {
            "method": "POST",
            "path": "/api/push/register",
            "headers": {"x-user": "bia"},
            "json": {"token": "", "platform": "desktop"},
        }
    },
    _phone("caio", "fcm-ana-android", "android", app="other"),
    {
        "replies": {"/token": [TOKEN], FCM_PATH: [OK, GONE], "/p/ana-web": [{"status": 410}]},
        "call": "notify_user",
        "args": {"user": "ana", "payload": {"title": "Hi", "tag": "t", "data": {"k": "v"}}},
    },
    {
        "replies": {FCM_PATH: [OK, OK]},
        "call": "notify_user",
        "args": {"user": "bia", "payload": {"title": "Hi"}, "platforms": ["ios", "web"]},
    },
    {
        "call": "notify_user",
        "args": {"user": "bia", "payload": {"body": "x"}, "service": "webonly", "exclude_tokens": ["fcm-bia-ios"]},
    },
    {
        "replies": {FCM_PATH: [{"status": 500}] * 5},
        "call": "notify_user",
        "args": {"user": "caio", "payload": {"title": "Down"}},
    },
    {"call": "notify_user", "args": {"user": "caio", "payload": {}, "platforms": ["web"]}},
    {"call": "list_for_user", "args": {"user": "bia"}},
    {
        "request": {
            "method": "POST",
            "path": "/api/push/unregister",
            "headers": {"x-user": "ana"},
            "json": {"token": "fcm-bia-ios", "platform": "ios"},
        }
    },
    {
        "request": {
            "method": "POST",
            "path": "/api/push/unregister",
            "headers": {"x-user": "bia"},
            "json": {"token": "fcm-bia-ios", "platform": "ios"},
        }
    },
    {"request": {"method": "POST", "path": "/api/push/unregister", "json": {"token": "x", "platform": "ios"}}},
]
"""The steps, in order."""


async def record_push_service(server: Any, port: int, account: dict[str, Any]) -> dict[str, Any]:
    """Replay :data:`STEPS`.

    Args:
        server (Any): The :class:`FakePushServer`.
        port (int): Its port.
        account (dict[str, Any]): The service account, token endpoint on it.

    Returns:
        dict[str, Any]: The fixed ``last_seen_at`` and the recorded steps.
    """
    model = make_device_token_model(user_table="push_device_users", class_name="PushContractDevice")

    class PushDeviceUser(BaseModel):
        __tablename__ = "push_device_users"

    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(BaseModel.metadata.create_all, tables=[PushDeviceUser.__table__, model.__table__])
    factory = async_sessionmaker(engine, expire_on_commit=False)
    web = WebPushTransport(WebPushDispatcher(VAPID_RAW, vapid_subject=SUBJECT, resolver=resolver))
    fcm = FCMTransport(auth=FirebaseAuth(credentials_json=json.dumps(account), app_name="push-service"))
    transports: dict[str, list[Any]] = {"main": [web, fcm], "webonly": [web]}

    async def session_factory() -> AsyncIterator[AsyncSession]:
        async with factory() as session:
            yield session
            await session.commit()

    def service_for(session: AsyncSession, name: str = "main") -> DeviceService[Any]:
        return DeviceService(BaseRepository(session, model=model), transports[name])

    async def current_user_id(x_user: str | None = Header(default=None)) -> uuid.UUID:
        if x_user is None:
            raise UnauthorizedException()
        return uuid.UUID(USERS[x_user])

    apps: dict[str, FastAPI] = {}
    for name, options in {"main": {"vapid_public_key": "BPUBLIC"}, "other": {"prefix": "/other", "transfer_ownership": True}}.items():
        app = FastAPI()
        register_exception_handlers(app)
        app.include_router(
            make_push_router(
                service_factory=service_for, session_factory=session_factory, current_user_id=current_user_id, **options
            )
        )
        apps[name] = app

    async def rows() -> list[dict[str, Any]]:
        async with factory() as session:
            result = await session.execute(select(model).order_by(model.token))
            return [
                {
                    "user": next(name for name, value in USERS.items() if value == str(row.user_id)),
                    "token": row.token,
                    "platform": row.platform,
                    "p256dh": row.p256dh,
                    "auth": row.auth,
                    "expiration_time": row.expiration_time,
                    "app_version": row.app_version,
                    "last_seen_at": row.last_seen_at.isoformat() if row.last_seen_at else None,
                }
                for row in result.scalars().all()
            ]

    seen = datetime.datetime.fromtimestamp(WALL_CLOCK, datetime.UTC)
    recorded: list[dict[str, Any]] = []
    fcm_url = f"http://127.0.0.1:{port}/v1/projects/{{0}}/messages:send"
    with (
        mock.patch.object(dispatcher_module, "_egress_session", fake_session(port, [])),
        mock.patch.object(messaging._MessagingService, "FCM_URL", fcm_url),
        mock.patch.object(push_service_module, "utcnow", lambda: seen),
    ):
        for step in STEPS:
            for path, replies in step.get("replies", {}).items():
                server.script[path] = list(replies)
            if "request" in step:
                request = step["request"]
                transport = httpx.ASGITransport(app=apps[request.get("app", "main")], raise_app_exceptions=False)
                async with httpx.AsyncClient(transport=transport, base_url="http://testserver") as client:
                    response = await client.request(
                        request["method"], request["path"], headers=request.get("headers", {}), json=request.get("json")
                    )
                outcome: dict[str, Any] = {"status": response.status_code, "body": response.text}
            else:
                args = step["args"]
                async with factory() as session:
                    service = service_for(session, args.get("service", "main"))
                    user = uuid.UUID(USERS[args["user"]])
                    if step["call"] == "notify_user":
                        result = await service.notify_user(
                            user,
                            PushPayloadSchema.model_validate(args["payload"]),
                            exclude_tokens=args.get("exclude_tokens", ()),
                            platforms=args.get("platforms", ()),
                        )
                        value: Any = result.as_dict()
                    else:
                        value = sorted(row.token for row in await service.list_for_user(user))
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
    return {"last_seen_at": seen.isoformat(), "steps": recorded}
