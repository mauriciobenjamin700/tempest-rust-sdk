"""Record the Python chat router for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/chat_router.json``:

- ``requests``: every request of :data:`STEPS` to ``make_chat_router``
  over SQLite, without a broker, with the status and the marked body. A
  ``save`` step keeps the response's ``id`` under that name, and
  ``$name`` in a path or body stands for it;
- ``frames``: ``_removed_user_id`` and ``_scope_frame`` over
  :data:`FRAMES`, the per-member filters of the SSE stream.

The tables and ids are those of ``python_chat_fixtures``; marking works
as there.
"""

from __future__ import annotations

import asyncio
import json
import uuid
from collections.abc import AsyncIterator
from datetime import datetime
from typing import Any

from fastapi import FastAPI, Header
from fastapi.testclient import TestClient
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

from python_chat_fixtures import (
    ANA,
    BIA,
    CAIO,
    ChUser,
    DUDA,
    UNKNOWN,
    AttachmentModel,
    ConversationModel,
    Marker,
    MessageModel,
    ParticipantModel,
    ReactionModel,
    TABLES,
)
from tempest_fastapi_sdk import BaseModel, UnauthorizedException, register_exception_handlers
from tempest_fastapi_sdk.chat import ChatService, make_chat_router
from tempest_fastapi_sdk.chat.router import _removed_user_id, _scope_frame
from tempest_fastapi_sdk.db.repository import BaseRepository

API: str = "/api/chat"
"""The router's default prefix."""

CONV: str = f"{API}/conversations"
"""The conversations collection."""

STEPS: list[dict[str, Any]] = [
    {"method": "POST", "path": CONV, "json": {"participant_ids": [BIA]}},
    {"method": "POST", "path": CONV, "user": ANA, "json": {"participant_ids": [BIA]}, "save": "dm"},
    {"method": "POST", "path": CONV, "user": ANA, "json": {"participant_ids": [BIA, CAIO], "title": "Equipe"}, "save": "grp"},
    {"method": "POST", "path": CONV, "user": ANA, "json": {"participant_ids": [BIA], "kind": "channel"}},
    {"method": "POST", "path": CONV, "user": ANA, "json": {"participant_ids": "x", "title": 3}},
    {"method": "POST", "path": CONV, "user": ANA, "raw": "not json"},
    {"method": "POST", "path": CONV, "user": ANA},
    {"method": "GET", "path": CONV, "user": ANA},
    {"method": "GET", "path": f"{CONV}?include_archived=talvez", "user": ANA},
    {"method": "GET", "path": CONV},
    {"method": "GET", "path": f"{CONV}/$grp", "user": BIA},
    {"method": "GET", "path": f"{CONV}/$grp", "user": DUDA},
    {"method": "GET", "path": f"{CONV}/{UNKNOWN}", "user": ANA},
    {"method": "GET", "path": f"{CONV}/nao-e-uuid", "user": ANA},
    {"method": "PATCH", "path": f"{CONV}/$grp", "user": ANA, "json": {"title": "Time", "description": "Geral"}},
    {"method": "PATCH", "path": f"{CONV}/$grp", "user": BIA, "json": {"title": "Meu"}},
    {"method": "PATCH", "path": f"{CONV}/nao-e-uuid", "user": ANA, "json": {"title": 5}},
    {"method": "PUT", "path": f"{CONV}/$grp/preferences", "user": BIA, "json": {"is_pinned": True, "muted_until": "2030-01-01T00:00:00Z"}},
    {"method": "PUT", "path": f"{CONV}/$grp/preferences", "user": DUDA, "json": {"is_archived": True}},
    {"method": "PUT", "path": f"{CONV}/$grp/preferences", "user": BIA, "json": {"muted_until": "ontem"}},
    {"method": "POST", "path": f"{CONV}/$grp/messages", "user": ANA, "json": {"body": "oi", "client_id": "c1"}, "save": "m1"},
    {"method": "POST", "path": f"{CONV}/$grp/messages", "user": DUDA, "json": {"body": "oi"}},
    {"method": "POST", "path": f"{CONV}/$grp/messages", "user": BIA, "json": {"body": "resposta", "reply_to_id": "$m1"}, "save": "m2"},
    {"method": "POST", "path": f"{CONV}/$grp/messages", "user": BIA, "json": {"body": ""}},
    {"method": "POST", "path": f"{CONV}/$grp/messages", "user": BIA, "json": {"kind": "sticker", "body": 1}},
    {"method": "POST", "path": f"{CONV}/nao-e-uuid/messages", "user": BIA, "json": {"body": 1}},
    {"method": "POST", "path": f"{CONV}/$grp/participants", "user": ANA, "json": {"participant_ids": [DUDA]}},
    {"method": "POST", "path": f"{CONV}/$grp/participants?share_history=sim", "user": ANA, "json": {"participant_ids": [DUDA]}},
    {"method": "POST", "path": f"{CONV}/$grp/participants", "user": BIA, "json": {"participant_ids": [UNKNOWN]}},
    {"method": "POST", "path": f"{CONV}/$grp/messages", "user": DUDA, "json": {"body": "cheguei", "reply_to_id": "$m1"}},
    {"method": "GET", "path": f"{CONV}/$grp/messages", "user": DUDA},
    {"method": "GET", "path": f"{CONV}/$grp/messages?with_receipts=true&page_size=2", "user": ANA},
    {"method": "GET", "path": f"{CONV}/$grp/messages?page=2&page_size=2", "user": ANA},
    {"method": "GET", "path": f"{CONV}/$grp/messages?page=0&page_size=101", "user": ANA},
    {"method": "GET", "path": f"{CONV}/$grp/messages?page_size=101", "user": ANA},
    {"method": "GET", "path": f"{CONV}/$grp/messages?page=x&page_size=y", "user": ANA},
    {"method": "GET", "path": f"{CONV}/$grp/messages", "user": UNKNOWN},
    {"method": "POST", "path": f"{CONV}/$grp/read", "user": BIA, "json": {"message_id": "$m1"}},
    {"method": "POST", "path": f"{CONV}/$grp/read", "user": BIA, "json": {}},
    {"method": "POST", "path": f"{CONV}/$grp/read", "user": BIA, "json": {"message_id": "x"}},
    {"method": "PATCH", "path": f"{API}/messages/$m1", "user": ANA, "json": {"body": "editado"}},
    {"method": "PATCH", "path": f"{API}/messages/$m1", "user": BIA, "json": {"body": "meu"}},
    {"method": "PATCH", "path": f"{API}/messages/$m1", "user": ANA, "json": {}},
    {"method": "PUT", "path": f"{API}/messages/$m1/reaction", "user": BIA, "json": {"emoji": "👍"}},
    {"method": "PUT", "path": f"{API}/messages/$m1/reaction", "user": CAIO, "json": {"emoji": ""}},
    {"method": "DELETE", "path": f"{API}/messages/$m1/reaction", "user": BIA},
    {"method": "DELETE", "path": f"{API}/messages/{UNKNOWN}/reaction", "user": BIA},
    {"method": "POST", "path": f"{API}/messages/$m2/forward", "user": BIA, "json": {"conversation_ids": ["$dm"]}},
    {"method": "POST", "path": f"{API}/messages/$m2/forward", "user": BIA, "json": {"conversation_ids": []}},
    {"method": "POST", "path": f"{API}/messages/$m2/forward", "user": CAIO, "json": {"conversation_ids": ["$dm"]}},
    {"method": "DELETE", "path": f"{API}/messages/$m2", "user": ANA},
    {"method": "DELETE", "path": f"{API}/messages/$m2", "user": BIA},
    {"method": "DELETE", "path": f"{API}/messages/nao-e-uuid", "user": BIA},
    {"method": "DELETE", "path": f"{CONV}/$grp/participants/{CAIO}", "user": BIA},
    {"method": "DELETE", "path": f"{CONV}/$grp/participants/{CAIO}", "user": ANA},
    {"method": "DELETE", "path": f"{CONV}/nao-e-uuid/participants/tambem-nao", "user": ANA},
    {"method": "POST", "path": f"{CONV}/$grp/leave", "user": DUDA},
    {"method": "POST", "path": f"{CONV}/$grp/leave", "user": DUDA},
    {"method": "GET", "path": f"{CONV}/$grp/stream", "user": ANA},
    {"method": "GET", "path": f"{CONV}/$grp/stream", "user": CAIO},
    {"method": "GET", "path": f"{CONV}/nao-e-uuid/stream", "user": ANA},
    {"method": "GET", "path": f"{CONV}/$grp/stream"},
    {"method": "GET", "path": f"{CONV}?include_archived=true", "user": BIA},
    {"method": "PUT", "path": f"{CONV}/$grp", "user": ANA},
]
"""The requests, in order."""

HISTORY_FROM: str = "2026-03-01T12:00:00+00:00"
"""The history start the scoped frames are fitted to."""

OLD: str = "2026-02-01T00:00:00Z"
"""Before :data:`HISTORY_FROM`."""

NEW: str = "2026-04-01T00:00:00Z"
"""After :data:`HISTORY_FROM`."""


def _frame(event: str | None, data: Any) -> str:
    """Encode one SSE frame as the broker writes it.

    Args:
        event (str | None): The event name, or ``None`` for none.
        data (Any): The payload; a ``str`` is written as is.

    Returns:
        str: The frame.
    """
    text = data if isinstance(data, str) else json.dumps(data)
    head = f"event: {event}\n" if event is not None else ""
    lines = "\n".join(f"data: {line}" for line in text.split("\n"))
    return f"id: 7\n{head}{lines}\n\n"


FRAMES: list[str] = [
    _frame("participant.removed", {"user_id": ANA}),
    _frame("participant.removed", {"user_id": BIA, "by": ANA}),
    _frame("participant.removed", {"user_id": None}),
    _frame("participant.removed", {"user_id": 5}),
    _frame("participant.removed", [ANA]),
    _frame("participant.removed", "{nope"),
    _frame("message", {"user_id": ANA}),
    ": keepalive\n\n",
    _frame("message", {"id": "m", "created_at": OLD, "body": "velha"}),
    _frame("message", {"id": "m", "created_at": NEW, "body": "nova"}),
    _frame("message", {"id": "m", "created_at": "2026-03-01T12:00:00Z"}),
    _frame("message", {"id": "m", "created_at": "2026-03-01T11:59:59"}),
    _frame("message", {"id": "m", "created_at": "2026-02-28"}),
    _frame("message", {"id": "m", "created_at": "nao"}),
    _frame("message", {"id": "m", "created_at": 5}),
    _frame("message.edited", {"created_at": OLD}),
    _frame("message.revoked", {"created_at": OLD}),
    _frame("message.reaction", {"created_at": OLD}),
    _frame("conversation.updated", {"created_at": OLD}),
    _frame("message", {"created_at": NEW, "reply_to": {"id": "p", "excerpt": "olá ✓", "created_at": OLD}, "z": 1}),
    _frame("message", {"created_at": NEW, "reply_to": {"id": "p", "excerpt": "", "created_at": OLD}}),
    _frame("message", {"created_at": NEW, "reply_to": {"id": "p", "excerpt": "ok", "created_at": NEW}}),
    _frame("message", {"created_at": NEW, "reply_to": {"id": "p", "excerpt": "ok"}}),
    _frame("message", {"created_at": NEW, "reply_to": "texto"}),
    _frame("message", {"created_at": NEW, "reply_to": None}),
    _frame("message", {"reply_to": {"excerpt": "x", "created_at": OLD, "n": 1.5}}),
    _frame("message", "[1, 2]"),
    _frame("message", "{quebrado"),
    _frame("message", '{"a":\n1}'),
    "event: message\nevent: participant.removed\ndata: {\"user_id\": \"" + ANA + "\", \"created_at\": \"" + OLD + "\"}\n\n",
]
"""Frames for the two filters, broker-encoded."""


def _resolve(text: str, saved: dict[str, str]) -> str:
    """Replace every ``$name`` of ``text`` by the id saved under it.

    Args:
        text (str): A path or JSON text.
        saved (dict[str, str]): Name to id.

    Returns:
        str: The text with real ids.
    """
    for name in sorted(saved, key=len, reverse=True):
        text = text.replace(f"${name}", saved[name])
    return text


def _app(sessions: async_sessionmaker[AsyncSession]) -> FastAPI:
    """Mount the router as a service would, without a broker.

    Args:
        sessions (async_sessionmaker[AsyncSession]): The session factory.

    Returns:
        FastAPI: The app.
    """

    async def get_session() -> AsyncIterator[AsyncSession]:
        """Yield one session per request."""
        async with sessions() as session:
            yield session

    def current_user_id(x_user: str | None = Header(default=None)) -> uuid.UUID:
        """Read the caller from ``X-User``.

        Raises:
            UnauthorizedException: Without the header.
        """
        if x_user is None:
            raise UnauthorizedException()
        return uuid.UUID(x_user)

    def service_factory(session: AsyncSession) -> ChatService:
        """Build the request's service."""
        return ChatService(
            conversations=BaseRepository(session, model=ConversationModel),
            participants=BaseRepository(session, model=ParticipantModel),
            messages=BaseRepository(session, model=MessageModel),
            attachments=BaseRepository(session, model=AttachmentModel),
            reactions=BaseRepository(session, model=ReactionModel),
        )

    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(
        make_chat_router(
            service_factory=service_factory,
            session_factory=get_session,
            current_user_id=current_user_id,
        )
    )
    return app


async def _setup() -> tuple[Any, async_sessionmaker[AsyncSession]]:
    """Create the tables on a fresh in-memory SQLite.

    Returns:
        tuple[Any, async_sessionmaker[AsyncSession]]: The engine and its
        session factory.
    """
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool)
    async with engine.begin() as connection:
        await connection.run_sync(
            BaseModel.metadata.create_all, tables=[ChUser.__table__, *(table.__table__ for table in TABLES)]
        )
    return engine, async_sessionmaker(engine, expire_on_commit=False)


def _frames() -> list[dict[str, Any]]:
    """Run both filters over every frame.

    Returns:
        list[dict[str, Any]]: Per frame, the removed id and the scoped frame.
    """
    start = datetime.fromisoformat(HISTORY_FROM)
    results: list[dict[str, Any]] = []
    for frame in FRAMES:
        scoped = _scope_frame(frame.encode(), start)
        results.append(
            {
                "frame": frame,
                "removed": _removed_user_id(frame.encode()),
                "scoped": None if scoped is None else scoped.decode(),
            }
        )
    return results


def record_chat_router() -> dict[str, Any]:
    """Replay every request and run the frame filters.

    Returns:
        dict[str, Any]: The fixture document.
    """
    loop = asyncio.new_event_loop()
    try:
        engine, sessions = loop.run_until_complete(_setup())
        marker = Marker()
        saved: dict[str, str] = {}
        requests: list[dict[str, Any]] = []
        with TestClient(_app(sessions), raise_server_exceptions=False) as client:
            for step in STEPS:
                headers: dict[str, str] = {"X-User": step["user"]} if "user" in step else {}
                kwargs: dict[str, Any] = {"headers": headers}
                if "json" in step:
                    kwargs["json"] = json.loads(_resolve(json.dumps(step["json"]), saved))
                if "raw" in step:
                    kwargs["content"] = step["raw"]
                    headers["Content-Type"] = "application/json"
                response = client.request(step["method"], _resolve(step["path"], saved), **kwargs)
                if "save" in step:
                    saved[step["save"]] = response.json()["id"]
                requests.append({**step, "status": response.status_code, "body": marker.mark(response.text)})
        loop.run_until_complete(engine.dispose())
    finally:
        loop.close()
    return {"requests": requests, "history_from": HISTORY_FROM, "frames": _frames()}
