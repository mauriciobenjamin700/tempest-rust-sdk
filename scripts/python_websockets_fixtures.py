"""Record the Python SDK's WebSocket protocol for the Rust ``websocket`` tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/websockets.json``:

- ``resolver``: what ``make_jwt_bearer_resolver`` answers per token.
- ``scenarios``: scripted sessions against ``make_websocket_router`` served
  by ``TestClient``. Each step opens a socket (with its query and
  subprotocols), sends a frame or reads one; the fixture keeps the
  negotiated subprotocol and every frame or close code the client saw.

The heartbeat scenarios run on a scripted clock: the module's
``asyncio.sleep`` waits for a ``tick`` step and ``time.monotonic`` advances
by the slept interval, so a ping or a ``4408`` lands exactly where the
script says and two runs write the same file.
"""

import asyncio
import importlib
import json
import threading
import time
import types
import uuid
from typing import Any

import jwt as pyjwt
from fastapi import FastAPI, WebSocket
from fastapi.testclient import TestClient

from tempest_fastapi_sdk.utils import JWTUtils
from tempest_fastapi_sdk.settings import WebSocketSettings
from tempest_fastapi_sdk.websockets import (
    HEARTBEAT_TIMEOUT_CODE,
    WebSocketConnection,
    WebSocketHub,
    WSEnvelope,
    make_jwt_bearer_resolver,
    make_websocket_router,
)

SECRET: str = "s3cret-key-with-at-least-32-bytes!!"
"""The signing secret of every token."""

FAR: int = 10**10
"""An ``exp`` in 2286."""

PAST: int = 1_000_000_000
"""An ``exp`` in 2001."""

heartbeat_module: types.ModuleType = importlib.import_module("tempest_fastapi_sdk.websockets.heartbeat")
"""The heartbeat module, whose clock the beat scenarios script."""

U1: str = "00000000-0000-0000-0000-000000000001"
U2: str = "00000000-0000-0000-0000-000000000002"


def _token(claims: dict[str, Any], *, exp: int = FAR) -> str:
    """Sign ``claims`` plus ``exp`` with :data:`SECRET`."""
    return pyjwt.encode({**claims, "exp": exp}, SECRET, algorithm="HS256")


T1: str = _token({"sub": U1, "typ": "access"})
T2: str = _token({"sub": U2, "typ": "access"})

RESOLVER_TOKENS: list[str] = [
    T1,
    _token({"sub": U1, "typ": "refresh"}),
    _token({"sub": U1, "typ": "mfa"}),
    _token({"sub": U1, "typ": "stream"}),
    _token({"sub": U1}),
    _token({"sub": U1, "refresh": True}),
    _token({"sub": U1, "typ": "access"}, exp=PAST),
    _token({"typ": "access"}),
    _token({"sub": None, "typ": "access"}),
    _token({"sub": "not-a-uuid", "typ": "access"}),
    _token({"sub": "", "typ": "access"}),
    _token({"sub": 5, "typ": "access"}),
    _token({"sub": U1.upper(), "typ": "access"}),
    _token({"sub": U1.replace("-", ""), "typ": "access"}),
    _token({"sub": f"urn:uuid:{U1}", "typ": "access"}),
    _token({"sub": f"{{{U1}}}", "typ": "access"}),
    _token({"sub": "0000-0000-0000-0000-0000-0000-0000-0001", "typ": "access"}),
    "garbage",
    "",
    pyjwt.encode({"sub": U1, "typ": "access", "exp": FAR}, "another-secret-with-32-bytes-or-more", algorithm="HS256"),
]
"""Tokens handed to the resolver."""

RESOLVER_OPTIONS: list[dict[str, Any]] = [
    {},
    {"strict": False},
    {"accepted": ["access", "stream"]},
]
"""``make_jwt_bearer_resolver`` keyword arguments per run."""


async def _record_resolver() -> list[dict[str, Any]]:
    """Run every token through every resolver.

    Returns:
        list[dict[str, Any]]: Options, token and the resolved user id.
    """
    tokens: JWTUtils = JWTUtils(secret=SECRET)
    cases: list[dict[str, Any]] = []
    for options in RESOLVER_OPTIONS:
        resolve = make_jwt_bearer_resolver(tokens, **options)
        for token in RESOLVER_TOKENS:
            result: uuid.UUID | None = await resolve(token)
            cases.append({"options": options, "token": token, "user_id": None if result is None else str(result)})
    return cases


def _envelope(kind: str, data: dict[str, Any]) -> WSEnvelope:
    """Build an envelope with no request id."""
    return WSEnvelope(type=kind, data=data, request_id=None)


async def _handler(ws: WebSocket, connection: WebSocketConnection, hub: WebSocketHub) -> None:
    """Answer the JSON commands the scenarios send.

    Args:
        ws (WebSocket): The socket.
        connection (WebSocketConnection): Its hub handle.
        hub (WebSocketHub): The shared hub.
    """
    while True:
        text: str = await ws.receive_text()
        try:
            message: Any = json.loads(text)
        except ValueError:
            await ws.send_json(_envelope("error", {"text": text}).model_dump())
            continue
        action: Any = message.get("action") if isinstance(message, dict) else None
        if action == "echo":
            await ws.send_json(_envelope("echo", {"text": message.get("text")}).model_dump())
        elif action == "whoami":
            await ws.send_json(_envelope("whoami", {"user": str(connection.user_id)}).model_dump())
        elif action == "subscribe":
            await hub.subscribe(connection.connection_id, message["topic"])
            await ws.send_json(_envelope("subscribed", {"topic": message["topic"]}).model_dump())
        elif action == "unsubscribe":
            await hub.unsubscribe(connection.connection_id, message["topic"])
            await ws.send_json(_envelope("unsubscribed", {"topic": message["topic"]}).model_dump())
        elif action == "publish":
            count: int = await hub.broadcast(
                _envelope("published", {"text": message.get("text")}), topic=message.get("topic")
            )
            await ws.send_json(_envelope("delivered", {"count": count}).model_dump())
        elif action == "send_to":
            count = await hub.send_to(
                uuid.UUID(message["user"]), _envelope("direct", {"from": str(connection.user_id)})
            )
            await ws.send_json(_envelope("delivered", {"count": count}).model_dump())
        elif action == "send_many":
            count = await hub.send_many(
                {uuid.UUID(user): _envelope("personal", {"for": user}) for user in message["users"]}
            )
            await ws.send_json(_envelope("delivered", {"count": count}).model_dump())
        elif action == "stats":
            await ws.send_json(
                _envelope(
                    "stats",
                    {
                        "connections": hub.connection_count(),
                        "online": sorted(str(user) for user in hub.online_users()),
                        "topic": hub.topic_count(message.get("topic", "t")),
                    },
                ).model_dump()
            )
        elif action == "close":
            await ws.close(code=4000, reason="done")
            return
        elif action == "bye":
            return
        else:
            await ws.send_json(_envelope("unknown", {}).model_dump())


SETTINGS: dict[str, int] = {
    "WS_HEARTBEAT_SECONDS": 30,
    "WS_HEARTBEAT_TIMEOUT_SECONDS": 60,
    "WS_MAX_MESSAGE_BYTES": 256,
}
"""``WebSocketSettings`` of the plain scenarios."""

BEAT_SETTINGS: dict[str, int] = {
    "WS_HEARTBEAT_SECONDS": 1,
    "WS_HEARTBEAT_TIMEOUT_SECONDS": 2,
    "WS_MAX_MESSAGE_BYTES": 256,
}
"""``WebSocketSettings`` of the heartbeat scenarios."""


def _json(payload: dict[str, Any]) -> str:
    """Encode a client command."""
    return json.dumps(payload)


SCENARIOS: list[dict[str, Any]] = [
    {"name": "no_token", "steps": [{"open": "a", "query": ""}, {"receive": "a"}]},
    {"name": "bad_token", "steps": [{"open": "a", "query": "?token=garbage"}, {"receive": "a"}]},
    {"name": "refresh_token", "steps": [{"open": "a", "query": f"?token={RESOLVER_TOKENS[1]}"}, {"receive": "a"}]},
    {
        "name": "query_token",
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "echo", "text": "olá"})},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "whoami"})},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "bye"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "repeated_query_token",
        "steps": [
            {"open": "a", "query": f"?token=garbage&token={T2}"},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "whoami"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "subprotocol_token",
        "steps": [
            {"open": "a", "query": "", "subprotocols": ["bearer", T1]},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "whoami"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "subprotocol_wins_over_query",
        "steps": [
            {"open": "a", "query": f"?token={T1}", "subprotocols": ["bearer", T2]},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "whoami"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "bad_subprotocol_token_beats_good_query",
        "steps": [
            {"open": "a", "query": f"?token={T1}", "subprotocols": ["bearer", "garbage"]},
            {"receive": "a"},
        ],
    },
    {
        "name": "bearer_alone_falls_back_to_query",
        "steps": [
            {"open": "a", "query": f"?token={T1}", "subprotocols": ["bearer"]},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "whoami"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "pong_is_swallowed",
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"send": "a", "text": _json({"type": "pong"})},
            {"send": "a", "text": _json({"type": "pong", "data": {}, "request_id": None})},
            {"send": "a", "text": _json({"type": "PONG"})},
            {"receive": "a"},
            {"send": "a", "text": "pong"},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "echo", "text": "after"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "oversized_text",
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "echo", "text": "x" * 200})},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "echo", "text": "é" * 120})},
            {"receive": "a"},
        ],
    },
    {
        "name": "oversized_binary",
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"send": "a", "bytes": "x" * 257},
            {"receive": "a"},
        ],
    },
    {
        "name": "custom_close",
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "close"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "eviction",
        "hub": {"max_per_user": 2},
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"open": "b", "query": f"?token={T1}"},
            {"receive": "b"},
            {"send": "b", "text": _json({"action": "stats"})},
            {"receive": "b"},
            {"open": "c", "query": f"?token={T1}"},
            {"receive": "c"},
            {"receive": "a"},
            {"send": "c", "text": _json({"action": "stats"})},
            {"receive": "c"},
        ],
    },
    {
        "name": "fan_out",
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"open": "b", "query": f"?token={T2}"},
            {"receive": "b"},
            {"open": "c", "query": f"?token={T2}"},
            {"receive": "c"},
            {"send": "a", "text": _json({"action": "subscribe", "topic": "news"})},
            {"receive": "a"},
            {"send": "b", "text": _json({"action": "subscribe", "topic": "news"})},
            {"receive": "b"},
            {"send": "a", "text": _json({"action": "stats", "topic": "news"})},
            {"receive": "a"},
            {"send": "c", "text": _json({"action": "publish", "topic": "news", "text": "hi"})},
            {"receive": "c"},
            {"receive": "a"},
            {"receive": "b"},
            {"send": "a", "text": _json({"action": "unsubscribe", "topic": "news"})},
            {"receive": "a"},
            {"send": "c", "text": _json({"action": "publish", "topic": "news", "text": "again"})},
            {"receive": "c"},
            {"receive": "b"},
            {"send": "a", "text": _json({"action": "send_to", "user": U2})},
            {"receive": "b"},
            {"receive": "c"},
            {"receive": "a"},
            {"send": "b", "text": _json({"action": "send_many", "users": [U1, U2, "00000000-0000-0000-0000-000000000009"]})},
            {"receive": "a"},
            {"receive": "b"},
            {"receive": "c"},
            {"receive": "b"},
            {"send": "c", "text": _json({"action": "publish", "text": "everyone"})},
            {"receive": "a"},
            {"receive": "b"},
            {"receive": "c"},
            {"receive": "c"},
            {"send": "b", "text": _json({"action": "bye"})},
            {"receive": "b"},
            {"send": "a", "text": _json({"action": "stats", "topic": "news"})},
            {"receive": "a"},
        ],
    },
    {
        "name": "heartbeat_timeout",
        "beat": True,
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
        ],
    },
    {
        "name": "heartbeat_touch",
        "beat": True,
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"send": "a", "text": _json({"action": "echo", "text": "alive"})},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
        ],
    },
    {
        "name": "heartbeat_pong_counts",
        "beat": True,
        "steps": [
            {"open": "a", "query": f"?token={T1}"},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"send": "a", "text": _json({"type": "pong"})},
            {"send": "a", "text": _json({"action": "echo", "text": "sync"})},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
            {"tick": 1},
            {"receive": "a"},
        ],
    },
]
"""Scripted sessions; ``tick`` releases one heartbeat sleep."""


class _ScriptedClock:
    """The clock and sleep the heartbeat module sees during a beat scenario."""

    def __init__(self) -> None:
        """Start at the real monotonic time, with no tick released."""
        self.base: float = time.monotonic()
        self.offset: float = 0.0
        self.ticks: threading.Semaphore = threading.Semaphore(0)

    def monotonic(self) -> float:
        """Return the scripted monotonic time."""
        return self.base + self.offset

    async def sleep(self, seconds: float) -> None:
        """Wait for a ``tick`` step, then advance by ``seconds``."""
        while not self.ticks.acquire(blocking=False):
            await asyncio.sleep(0.001)
        self.offset += seconds


def _frame(message: dict[str, Any]) -> dict[str, Any]:
    """Reduce an ASGI message the client received to what the wire carries.

    Args:
        message (dict[str, Any]): The ``websocket.send`` or
            ``websocket.close`` message.

    Returns:
        dict[str, Any]: ``{"text": ...}``, ``{"bytes": ...}`` or
        ``{"close": code, "reason": ...}``.
    """
    if message["type"] == "websocket.close":
        return {"close": message.get("code", 1000), "reason": message.get("reason", "")}
    if message.get("text") is not None:
        return {"text": message["text"]}
    return {"bytes": message["bytes"].decode("latin-1")}


def _run_scenario(scenario: dict[str, Any]) -> list[dict[str, Any]]:
    """Play one scenario and record what the client saw.

    Args:
        scenario (dict[str, Any]): A :data:`SCENARIOS` entry.

    Returns:
        list[dict[str, Any]]: One result per step.
    """
    beat: bool = scenario.get("beat", False)
    settings: WebSocketSettings = WebSocketSettings(**(BEAT_SETTINGS if beat else SETTINGS))
    hub: WebSocketHub = WebSocketHub(**scenario.get("hub", {}))
    app: FastAPI = FastAPI()
    app.include_router(
        make_websocket_router(
            _handler,
            hub=hub,
            bearer_resolver=make_jwt_bearer_resolver(JWTUtils(secret=SECRET)),
            settings=settings,
        )
    )
    clock: _ScriptedClock = _ScriptedClock()
    saved: tuple[Any, Any] = (heartbeat_module.asyncio, heartbeat_module.time)
    if beat:
        heartbeat_module.asyncio = types.SimpleNamespace(sleep=clock.sleep, create_task=asyncio.create_task)
        heartbeat_module.time = types.SimpleNamespace(monotonic=clock.monotonic)
    results: list[dict[str, Any]] = []
    sessions: dict[str, Any] = {}
    try:
        with TestClient(app) as client:
            for step in scenario["steps"]:
                if "open" in step:
                    session: Any = client.websocket_connect(f"/ws{step['query']}", subprotocols=step.get("subprotocols"))
                    sessions[step["open"]] = session.__enter__()
                    results.append({"subprotocol": sessions[step["open"]].accepted_subprotocol})
                elif "send" in step:
                    if "bytes" in step:
                        sessions[step["send"]].send_bytes(step["bytes"].encode("latin-1"))
                    else:
                        sessions[step["send"]].send_text(step["text"])
                    results.append({})
                elif "tick" in step:
                    clock.ticks.release()
                    results.append({})
                else:
                    results.append(_frame(sessions[step["receive"]].receive()))
            for session in sessions.values():
                try:
                    session.__exit__(None, None, None)
                except Exception:
                    pass
    finally:
        heartbeat_module.asyncio, heartbeat_module.time = saved
    return results


def record_websockets() -> dict[str, Any]:
    """Record the resolver and every scenario.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "secret": SECRET,
        "heartbeat_timeout_code": HEARTBEAT_TIMEOUT_CODE,
        "settings": SETTINGS,
        "beat_settings": BEAT_SETTINGS,
        "resolver": asyncio.run(_record_resolver()),
        "scenarios": [{**scenario, "results": _run_scenario(scenario)} for scenario in SCENARIOS],
    }
