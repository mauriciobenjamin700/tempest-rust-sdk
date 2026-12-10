"""Record the Python chat service for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/chat.json``:

- ``steps``: :data:`STEPS`, in order, over SQLite: each ``ChatService``
  call with the JSON it returned (or the error's status, code, message,
  field and details) and the SSE events it published, as
  ``[channel, event, data]``. A ``bare`` step runs on a service built
  without attachments, reactions or broker. ``$name`` in an argument is
  the id a previous step saved under ``name``;
- ``columns``: the five tables' columns;
- ``indexes``: their composite unique constraints and indexes.

Marked on both sides: an id the database or the service generated becomes
``<id:N>``, numbered by first appearance, and a timestamp ``<ts:SHAPE>``.
"""

from __future__ import annotations

import asyncio
import json
import re
import uuid
from datetime import datetime
from typing import Any

from sqlalchemy import UniqueConstraint
from sqlalchemy.ext.asyncio import AsyncSession, async_sessionmaker, create_async_engine
from sqlalchemy.pool import StaticPool

from tempest_fastapi_sdk import AppException, BaseModel
from tempest_fastapi_sdk.chat import (
    ChatService,
    MessageCreateSchema,
    make_conversation_model,
    make_conversation_participant_model,
    make_message_attachment_model,
    make_message_model,
    make_message_reaction_model,
)
from tempest_fastapi_sdk.db.repository import BaseRepository


class ChUser(BaseModel):
    """The users the chat tables point at."""

    __tablename__ = "ch_users"


ConversationModel = make_conversation_model(user_table="ch_users", tablename="ch_conversations")
ParticipantModel = make_conversation_participant_model(
    conversation_table="ch_conversations", user_table="ch_users", tablename="ch_participants"
)
MessageModel = make_message_model(
    conversation_table="ch_conversations", user_table="ch_users", tablename="ch_messages"
)
AttachmentModel = make_message_attachment_model(message_table="ch_messages", tablename="ch_attachments")
ReactionModel = make_message_reaction_model(
    message_table="ch_messages", user_table="ch_users", tablename="ch_reactions"
)

TABLES: list[Any] = [ConversationModel, ParticipantModel, MessageModel, AttachmentModel, ReactionModel]
"""The five chat tables, in creation order."""

ANA: str = "00000000-0000-4000-8000-0000000000a1"
"""Opens the conversations; owner of the group."""
BIA: str = "00000000-0000-4000-8000-0000000000b2"
"""The other half of the direct thread."""
CAIO: str = "00000000-0000-4000-8000-0000000000c3"
"""A group member, later an admin, later removed."""
DUDA: str = "00000000-0000-4000-8000-0000000000d4"
"""Joins the group late, without its history."""
EDU: str = "00000000-0000-4000-8000-0000000000e5"
"""Joins with the history, then leaves."""
UNKNOWN: str = "00000000-0000-4000-8000-0000000000ff"
"""An id no row has."""

KNOWN: frozenset[str] = frozenset({ANA, BIA, CAIO, DUDA, EDU, UNKNOWN})
"""Ids the steps choose; every other id is generated and marked."""

UUID_PATTERN: re.Pattern[str] = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
"""A UUID in its canonical text form."""

TIMESTAMP_PATTERN: re.Pattern[str] = re.compile(
    r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?"
)
"""A timestamp as a response body writes it."""

MUTED: str = "2030-01-01T00:00:00Z"
"""A fixed ``muted_until``."""

STEPS: list[dict[str, Any]] = [
    {"call": "start", "user": ANA, "with": [BIA], "save": "dm"},
    {"call": "start", "user": ANA, "with": [BIA]},
    {"call": "start", "user": BIA, "with": [ANA], "kind": "direct"},
    {"call": "start", "user": ANA, "with": [BIA, CAIO], "kind": "direct"},
    {"call": "start", "user": ANA, "with": [BIA, CAIO, BIA], "title": "Equipe", "save": "grp"},
    {"call": "start", "user": ANA, "with": []},
    {"call": "start", "user": CAIO, "with": [CAIO], "kind": "group", "description": "Notas", "save": "solo"},
    {"call": "post", "conversation": "$grp", "user": ANA, "data": {"body": "oi", "client_id": "c1"}, "save": "m1"},
    {"call": "post", "conversation": "$grp", "user": ANA, "data": {"body": "de novo", "client_id": "c1"}},
    {"call": "post", "conversation": "$dm", "user": ANA, "data": {"body": "x", "client_id": "c1"}},
    {"call": "post", "conversation": "$grp", "user": BIA, "data": {"body": ""}},
    {"call": "post", "conversation": "$grp", "user": BIA, "data": {"body": "", "kind": "location", "payload": {"lat": 1.5}}},
    {"call": "post", "conversation": "$grp", "user": BIA, "data": {"body": "resposta", "reply_to_id": "$m1"}, "save": "m2"},
    {"call": "post", "conversation": "$grp", "user": EDU, "data": {"body": "de fora", "reply_to_id": "$m1"}},
    {"call": "post", "conversation": "$grp", "user": BIA, "data": {"body": "r", "reply_to_id": UNKNOWN}},
    {"call": "post", "conversation": "$dm", "user": ANA, "data": {"body": "r", "reply_to_id": "$m1"}},
    {"call": "attach", "user": BIA, "attachment": {"storage_key": "k1", "thumbnail_key": "t1", "waveform": [1, 2, 3], "duration_ms": 900}, "save": "a1"},
    {"call": "attach", "user": BIA, "attachment": {"storage_key": "k2", "filename": "doc.pdf", "mime_type": "application/pdf", "size_bytes": 10, "width": 3, "height": 4}, "save": "a2"},
    {"call": "post", "conversation": "$grp", "user": BIA, "data": {"kind": "image", "attachment_ids": ["$a2", "$a1"]}, "save": "m3"},
    {"call": "post", "conversation": "$grp", "user": ANA, "data": {"body": "de novo", "attachment_ids": ["$a1"]}},
    {"call": "attach", "user": CAIO, "attachment": {"storage_key": "k3"}, "save": "a3"},
    {"call": "post", "conversation": "$grp", "user": ANA, "data": {"body": "alheio", "attachment_ids": ["$a3"]}},
    {"call": "edit", "message": "$m1", "user": BIA, "body": "não"},
    {"call": "edit", "message": "$m1", "user": ANA, "body": "editado"},
    {"call": "edit", "message": UNKNOWN, "user": ANA, "body": "x"},
    {"call": "edit", "message": "$m1", "user": DUDA, "body": "x"},
    {"call": "react", "message": "$m1", "user": BIA, "emoji": "👍"},
    {"call": "react", "message": "$m1", "user": CAIO, "emoji": "👍"},
    {"call": "react", "message": "$m1", "user": ANA, "emoji": "❤"},
    {"call": "react", "message": "$m1", "user": BIA, "emoji": "🎉"},
    {"call": "react", "message": "$m1", "user": DUDA, "emoji": "🎉"},
    {"call": "unreact", "message": "$m1", "user": CAIO},
    {"call": "unreact", "message": "$m1", "user": CAIO},
    {"call": "forward", "message": "$m3", "user": BIA, "to": ["$dm"], "save": "f1"},
    {"call": "forward", "message": "$m1", "user": CAIO, "to": ["$grp", "$dm"]},
    {"call": "forward", "message": "$f1", "user": ANA, "to": ["$grp"]},
    {"call": "revoke", "message": "$m3", "user": ANA},
    {"call": "revoke", "message": "$m3", "user": BIA},
    {"call": "revoke", "message": "$f1", "user": BIA},
    {"call": "edit", "message": "$m3", "user": BIA, "body": "volta"},
    {"call": "post", "conversation": "$grp", "user": ANA, "data": {"body": "sobre a foto", "reply_to_id": "$m3"}},
    {"call": "read", "conversation": "$grp", "user": BIA, "message": "$m2"},
    {"call": "read", "conversation": "$grp", "user": BIA, "message": "$m1"},
    {"call": "read", "conversation": "$grp", "user": CAIO},
    {"call": "read", "conversation": "$grp", "user": DUDA},
    {"call": "read", "conversation": "$grp", "user": BIA, "message": UNKNOWN},
    {"call": "delivered", "conversation": "$grp", "user": ANA},
    {"call": "delivered", "conversation": "$dm", "user": CAIO},
    {"call": "receipts", "message": "$m1"},
    {"call": "receipts", "message": "$m2"},
    {"call": "messages", "conversation": "$grp", "user": ANA, "page": 1, "page_size": 3},
    {"call": "messages", "conversation": "$grp", "user": ANA, "page": 2, "page_size": 3, "ascending": False, "with_receipts": True},
    {"call": "messages", "conversation": "$grp", "page": 0},
    {"call": "messages", "conversation": "$grp", "page_size": 0},
    {"call": "add", "conversation": "$grp", "user": ANA, "users": [DUDA]},
    {"call": "messages", "conversation": "$grp", "user": DUDA},
    {"call": "post", "conversation": "$grp", "user": DUDA, "data": {"body": "eu", "reply_to_id": "$m1"}},
    {"call": "react", "message": "$m1", "user": DUDA, "emoji": "👋"},
    {"call": "add", "conversation": "$grp", "user": BIA, "users": [EDU]},
    {"call": "add", "conversation": "$dm", "user": ANA, "users": [EDU]},
    {"call": "add", "conversation": UNKNOWN, "user": ANA, "users": [EDU]},
    {"call": "add", "conversation": "$grp", "user": ANA, "users": [DUDA, EDU, EDU], "share_history": True},
    {"call": "post", "conversation": "$grp", "user": EDU, "data": {"body": "cheguei", "reply_to_id": "$m1"}},
    {"call": "messages", "conversation": "$grp", "user": DUDA, "page_size": 2, "ascending": False},
    {"call": "role", "conversation": "$grp", "user": ANA, "target": BIA, "role": "admin"},
    {"call": "role", "conversation": "$grp", "user": BIA, "target": CAIO, "role": "admin"},
    {"call": "role", "conversation": "$grp", "user": BIA, "target": ANA, "role": "member"},
    {"call": "role", "conversation": "$grp", "user": BIA, "target": DUDA, "role": "owner"},
    {"call": "role", "conversation": "$grp", "user": DUDA, "target": EDU, "role": "admin"},
    {"call": "remove", "conversation": "$grp", "user": BIA, "target": CAIO},
    {"call": "remove", "conversation": "$grp", "user": BIA, "target": ANA},
    {"call": "remove", "conversation": "$grp", "user": DUDA, "target": EDU},
    {"call": "remove", "conversation": "$grp", "user": BIA, "target": CAIO},
    {"call": "leave", "conversation": "$grp", "user": EDU},
    {"call": "leave", "conversation": "$grp", "user": EDU},
    {"call": "add", "conversation": "$grp", "user": ANA, "users": [EDU]},
    {"call": "update", "conversation": "$grp", "user": ANA, "title": "Novo", "description": "Sobre"},
    {"call": "update", "conversation": "$grp", "user": BIA, "description": "Só isso"},
    {"call": "update", "conversation": "$grp", "user": DUDA, "title": "x"},
    {"call": "prefs", "conversation": "$grp", "user": DUDA, "is_pinned": True, "muted_until": MUTED},
    {"call": "prefs", "conversation": "$dm", "user": ANA, "is_archived": True},
    {"call": "prefs", "conversation": "$grp", "user": DUDA},
    {"call": "prefs", "conversation": "$grp", "user": CAIO, "is_pinned": True},
    {"call": "conversations", "user": ANA},
    {"call": "conversations", "user": ANA, "include_archived": True},
    {"call": "conversations", "user": DUDA},
    {"call": "conversations", "user": CAIO},
    {"call": "conversations", "user": UNKNOWN},
    {"call": "is_participant", "conversation": "$grp", "user": CAIO},
    {"call": "is_participant", "conversation": "$grp", "user": DUDA},
    {"call": "get", "conversation": "$solo"},
    {"call": "get", "conversation": UNKNOWN},
    {"call": "attach", "user": ANA, "attachment": {"storage_key": "k9"}, "bare": True},
    {"call": "post", "conversation": "$grp", "user": ANA, "data": {"body": "x", "attachment_ids": [UNKNOWN]}, "bare": True},
    {"call": "post", "conversation": "$grp", "user": ANA, "data": {"body": "sem extras", "reply_to_id": "$m1"}, "bare": True},
    {"call": "react", "message": "$m1", "user": ANA, "emoji": "x", "bare": True},
    {"call": "unreact", "message": "$m1", "user": ANA, "bare": True},
    {"call": "revoke", "message": "$m2", "user": BIA, "bare": True},
    {"call": "messages", "conversation": "$grp", "user": BIA, "page_size": 2, "with_receipts": True, "bare": True},
]
"""The service calls, in order."""


class Marker:
    """Number generated ids by first appearance and reduce timestamps."""

    def __init__(self) -> None:
        """Start with no id seen."""
        self.ids: dict[str, str] = {}

    def mark(self, text: str) -> str:
        """Mark ``text``.

        Args:
            text (str): A JSON dump.

        Returns:
            str: The marked text.
        """

        def replace_id(match: re.Match[str]) -> str:
            """Keep a known id; number a generated one."""
            value: str = match.group(0)
            if value in KNOWN:
                return value
            return self.ids.setdefault(value, f"<id:{len(self.ids) + 1}>")

        marked: str = UUID_PATTERN.sub(replace_id, text)
        return TIMESTAMP_PATTERN.sub(lambda match: "<ts:" + re.sub(r"\d", "9", match.group(0)) + ">", marked)


class FakeBroker:
    """Collect what the service publishes."""

    def __init__(self) -> None:
        """Start empty."""
        self.events: list[list[Any]] = []

    async def publish(self, channel: str, *, data: Any, event: str | None = None) -> None:
        """Keep one event.

        Args:
            channel (str): The conversation id.
            data (Any): The JSON payload.
            event (str | None): The event name.
        """
        self.events.append([channel, event, data])


def _dump(value: Any) -> Any:
    """The JSON form of a service result.

    Args:
        value (Any): A schema, a list or tuple of them, a page or a scalar.

    Returns:
        Any: Plain JSON values.
    """
    if hasattr(value, "model_dump"):
        return value.model_dump(mode="json")
    if isinstance(value, (list, tuple)):
        return [_dump(item) for item in value]
    if isinstance(value, dict):
        return {key: _dump(item) for key, item in value.items()}
    return value


def _resolve(value: Any, saved: dict[str, str]) -> Any:
    """Replace each ``$name`` with the id saved under it.

    Args:
        value (Any): A step argument.
        saved (dict[str, str]): Saved ids.

    Returns:
        Any: The argument with ids in place.
    """
    if isinstance(value, str) and value.startswith("$"):
        return saved[value[1:]]
    if isinstance(value, list):
        return [_resolve(item, saved) for item in value]
    if isinstance(value, dict):
        return {key: _resolve(item, saved) for key, item in value.items()}
    return value


async def _invoke(service: ChatService, session: AsyncSession, step: dict[str, Any]) -> Any:
    """Run one step's call.

    Args:
        service (ChatService): The service.
        session (AsyncSession): Its session, for ``receipts``.
        step (dict[str, Any]): The resolved step.

    Returns:
        Any: What the service returned.
    """
    call: str = step["call"]
    user: uuid.UUID | None = uuid.UUID(step["user"]) if "user" in step else None
    conversation: uuid.UUID | None = uuid.UUID(step["conversation"]) if "conversation" in step else None
    message: uuid.UUID | None = uuid.UUID(step["message"]) if "message" in step else None
    if call == "start":
        return await service.start_conversation(
            user,
            [uuid.UUID(item) for item in step["with"]],
            kind=step.get("kind"),
            title=step.get("title"),
            description=step.get("description"),
        )
    if call == "post":
        return await service.post_message(conversation, user, MessageCreateSchema(**step["data"]))
    if call == "attach":
        return await service.add_attachment(user, **step["attachment"])
    if call == "edit":
        return await service.edit_message(message, user, step["body"])
    if call == "revoke":
        return await service.revoke_message(message, user)
    if call == "react":
        return await service.react(message, user, step["emoji"])
    if call == "unreact":
        return await service.unreact(message, user)
    if call == "forward":
        return await service.forward(message, user, [uuid.UUID(item) for item in step["to"]])
    if call == "read":
        target: uuid.UUID | None = uuid.UUID(step["message"]) if "message" in step else None
        return await service.mark_read(conversation, user, message_id=target)
    if call == "delivered":
        return await service.mark_delivered(conversation, user)
    if call == "receipts":
        row = await BaseRepository(session, model=MessageModel).get_by_id(message)
        return await service.receipt_counts(row)
    if call == "messages":
        return await service.list_messages(
            conversation,
            user_id=user,
            page=step.get("page", 1),
            page_size=step.get("page_size", 20),
            ascending=step.get("ascending", True),
            with_receipts=step.get("with_receipts", False),
        )
    if call == "add":
        return await service.add_participants(
            conversation, user, [uuid.UUID(item) for item in step["users"]], share_history=step.get("share_history", False)
        )
    if call == "role":
        return await service.set_role(conversation, user, uuid.UUID(step["target"]), step["role"])
    if call == "remove":
        return await service.remove_participant(conversation, user, uuid.UUID(step["target"]))
    if call == "leave":
        return await service.leave(conversation, user)
    if call == "update":
        return await service.update_conversation(
            conversation, user, title=step.get("title"), description=step.get("description")
        )
    if call == "prefs":
        muted: Any = step.get("muted_until")
        return await service.set_preferences(
            conversation,
            user,
            is_pinned=step.get("is_pinned"),
            is_archived=step.get("is_archived"),
            muted_until=None if muted is None else datetime.fromisoformat(muted.replace("Z", "+00:00")),
        )
    if call == "conversations":
        return await service.list_conversations(user, include_archived=step.get("include_archived", False))
    if call == "is_participant":
        return await service.is_participant(conversation, user)
    if call == "get":
        return await service.get_conversation(conversation)
    raise ValueError(f"unknown call {call}")


async def _run() -> list[dict[str, Any]]:
    """Run :data:`STEPS` over a fresh SQLite database.

    Returns:
        list[dict[str, Any]]: Each step with its marked result and events.
    """
    engine = create_async_engine("sqlite+aiosqlite://", poolclass=StaticPool, connect_args={"check_same_thread": False})
    async with engine.begin() as connection:
        await connection.run_sync(
            BaseModel.metadata.create_all, tables=[ChUser.__table__, *(table.__table__ for table in TABLES)]
        )
    sessions = async_sessionmaker(engine, expire_on_commit=False)
    async with sessions() as session:
        for user in (ANA, BIA, CAIO, DUDA, EDU):
            session.add(ChUser(id=uuid.UUID(user)))
        await session.commit()
    marker: Marker = Marker()
    saved: dict[str, str] = {}
    recorded: list[dict[str, Any]] = []
    for raw in STEPS:
        step: dict[str, Any] = _resolve(raw, saved)
        broker: FakeBroker = FakeBroker()
        bare: bool = bool(step.get("bare"))
        async with sessions() as session:
            service: ChatService = ChatService(
                conversations=BaseRepository(session, model=ConversationModel),
                participants=BaseRepository(session, model=ParticipantModel),
                messages=BaseRepository(session, model=MessageModel),
                attachments=None if bare else BaseRepository(session, model=AttachmentModel),
                reactions=None if bare else BaseRepository(session, model=ReactionModel),
                broker=None if bare else broker,
            )
            entry: dict[str, Any] = {key: value for key, value in raw.items()}
            try:
                result: Any = _dump(await _invoke(service, session, step))
                entry["result"] = json.loads(marker.mark(json.dumps(result, ensure_ascii=False)))
                if "save" in raw:
                    target: Any = result[0] if isinstance(result, list) else result
                    saved[raw["save"]] = target["id"]
            except AppException as error:
                failure: dict[str, Any] = {
                    "status": error.status_code,
                    "code": error.code,
                    "message": error.message,
                    "field": error.field,
                    "details": error.details,
                }
                entry["error"] = json.loads(marker.mark(json.dumps(failure, ensure_ascii=False)))
        entry["events"] = json.loads(marker.mark(json.dumps(broker.events, ensure_ascii=False)))
        recorded.append(entry)
    await engine.dispose()
    return recorded


def _columns() -> list[dict[str, Any]]:
    """The five tables' columns.

    Returns:
        list[dict[str, Any]]: Table, name, nullability and index flag.
    """
    return [
        {
            "table": column.table.name,
            "name": column.name,
            "nullable": column.nullable,
            "index": bool(column.index),
        }
        for table in TABLES
        for column in table.__table__.columns
    ]


def _indexes() -> list[dict[str, Any]]:
    """The composite unique constraints and indexes the factories add.

    Returns:
        list[dict[str, Any]]: Table, name, columns and uniqueness.
    """
    found: list[dict[str, Any]] = []
    for table in TABLES:
        for constraint in table.__table__.constraints:
            if isinstance(constraint, UniqueConstraint):
                found.append(
                    {
                        "table": table.__tablename__,
                        "name": constraint.name,
                        "columns": [column.name for column in constraint.columns],
                        "unique": True,
                    }
                )
        for index in table.__table__.indexes:
            if len(index.columns) > 1:
                found.append(
                    {
                        "table": table.__tablename__,
                        "name": index.name,
                        "columns": [column.name for column in index.columns],
                        "unique": bool(index.unique),
                    }
                )
    return sorted(found, key=lambda item: (item["table"], item["name"]))


def record_chat() -> dict[str, Any]:
    """Record the chat service.

    Returns:
        dict[str, Any]: ``steps``, ``columns`` and ``indexes``.
    """
    return {"steps": asyncio.run(_run()), "columns": _columns(), "indexes": _indexes()}
