"""Record ``PgVectorStore`` and ``PgChatMemory`` over a real pgvector.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai_rag_pg.json``. Runs against the
disposable PostgreSQL of ``scripts/with_pgvector.sh``
(``TEMPEST_TEST_PGVECTOR_URL``), in a fresh database. Sections:

- ``targets``: the table names and dimensions the constructors refuse.
- ``store``: per step, the rows of the table and what each search answered.
- ``indexes``: the definitions PostgreSQL reports, and the errors of asking
  for another approximate index.
- ``memory``: per step, the rows and what each search answered, and the
  block ``recall_prompt`` writes from them.
- ``bugs``: what v1.0.0 does where the port chose otherwise.

Scores are rounded to six places: pgvector picks its distance kernel by the
CPU it runs on.
"""

import asyncio
import os
from datetime import UTC, datetime, timedelta
from typing import Any

from python_genai_rag_fixtures import CountingEmbedder, _count
from sqlalchemy import text
from sqlalchemy.engine import make_url
from sqlalchemy.ext.asyncio import create_async_engine

from tempest_fastapi_sdk import AsyncDatabaseManager
from tempest_fastapi_sdk.agents import recall_prompt
from tempest_fastapi_sdk.genai.rag import Chunk, PgChatMemory, PgVectorStore

DATABASE: str = "trs_genai_rag_fixture"
DIM: int = 12
START: datetime = datetime(2026, 1, 1, 9, 30, tzinfo=UTC)

TARGETS: list[tuple[str, int]] = [
    ("rag_chunks", 3), ("app.rag_chunks", 3), ("_t", 1), ("a" * 63, 3), ("a" * 64, 3), ("", 3), ("a.b.c", 3),
    ("1a", 3), ("a-b", 3), ("a; DROP TABLE users", 3), ('a"b', 3), ("a'b", 3), ("não", 3), ("t", 0),
]

BATCHES: list[list[Chunk]] = [
    [
        Chunk(text="O PIX é instantâneo", source="kb", index=0, page=1),
        Chunk(text="Boleto vence em 3 dias", source="kb", index=1),
        Chunk(text="O PIX é instantâneo", source="kb", index=0, page=1),
        Chunk(text="Refunds take 7 days", source="it's; --", index=0),
    ],
    [],
    [Chunk(text="Boleto vence em 5 dias", source="kb", index=0, page=9)],
]

MESSAGES: list[dict[str, Any]] = [
    {"user_id": "ana", "chat_id": "c1", "message_id": "m1", "role": "user", "content": "  gosto de café sem açúcar "},
    {"user_id": "ana", "chat_id": "c1", "message_id": "m2", "role": "assistant", "content": "anotado: café sem açúcar"},
    {"user_id": "ana", "chat_id": "c2", "message_id": "m3", "role": "user", "content": "moro em Teresina"},
    {"user_id": "bia", "chat_id": "c1", "message_id": "m4", "role": "user", "content": "gosto de café com leite"},
    {"user_id": "ana", "chat_id": "c2", "message_id": "m5", "role": "user", "content": " oi  "},
    {"user_id": "ana", "chat_id": "c3", "message_id": "m1", "role": "user", "content": "prefiro chá de camomila"},
    {"user_id": "bia", "chat_id": "c9", "message_id": "m3", "role": "user", "content": "tentando tomar a mensagem"},
    {"user_id": "ana", "chat_id": "c4", "message_id": "m6", "role": "user", "content": "trabalho com logística"},
    {"user_id": "ana", "chat_id": "c4", "message_id": "m2", "role": "assistant", "content": "anotado de novo: café"},
]

SEARCHES: list[dict[str, Any]] = [
    {"user_id": "ana", "query": "café"},
    {"user_id": "ana", "query": " café ", "min_similarity": 0.0, "top_k": 10},
    {"user_id": "ana", "query": "café", "min_similarity": 0.0, "exclude_chat_id": "c1"},
    {"user_id": "bia", "query": "café", "min_similarity": 0.0, "top_k": 1},
    {"user_id": "ana' OR '1'='1", "query": "café", "min_similarity": 0.0},
    {"user_id": "ana", "query": "café", "top_k": 0},
    {"user_id": "ana", "query": "  "},
    {"user_id": "ana", "query": "café", "min_similarity": 0.99},
]

RECALLS: list[tuple[str, str, int]] = [
    ("ana", "café", 4),
    ("ana", "gosto de café com leite", 1),
    ("bia", "gosto de café sem açúcar", 4),
    ("", "café", 4),
    ("carlos", "café", 4),
]
"""User, query and number of hits of each ``recall_prompt``."""


async def _rows(db: AsyncDatabaseManager, sql: str) -> list[list[Any]]:
    """Run a query.

    Args:
        db (AsyncDatabaseManager): The manager.
        sql (str): A constant query of this script.

    Returns:
        list[list[Any]]: The rows.
    """
    async with db.get_session_context() as session:
        return [list(row) for row in await session.execute(text(sql))]


async def _refused(call: Any) -> str | None:
    """Await ``call`` and return the error it raised.

    Args:
        call (Any): The awaitable.

    Returns:
        str | None: The message, or ``None``.
    """
    try:
        await call
    except (ValueError, RuntimeError) as error:
        return str(error)
    return None


def _targets(db: AsyncDatabaseManager) -> list[dict[str, Any]]:
    """Build a store on each target.

    Args:
        db (AsyncDatabaseManager): The manager.

    Returns:
        list[dict[str, Any]]: Target, index name and error.
    """
    recorded: list[dict[str, Any]] = []
    for table, dim in TARGETS:
        case: dict[str, Any] = {"table": table, "dim": dim}
        try:
            case["ann_index_name"] = PgVectorStore(db, dim=dim, table=table).ann_index_name
        except ValueError as error:
            case["error"] = str(error)
        recorded.append(case)
    return recorded


async def _index_definitions(db: AsyncDatabaseManager, schema: str) -> list[list[Any]]:
    """Read the indexes of a schema.

    Args:
        db (AsyncDatabaseManager): The manager.
        schema (str): The schema, a constant of this script.

    Returns:
        list[list[Any]]: Name and definition, by name.
    """
    return await _rows(
        db, f"SELECT indexname, indexdef FROM pg_indexes WHERE schemaname = '{schema}' ORDER BY indexname"
    )


async def _store(db: AsyncDatabaseManager) -> list[dict[str, Any]]:
    """Run the store steps.

    Args:
        db (AsyncDatabaseManager): The manager.

    Returns:
        list[dict[str, Any]]: Each batch, the rows after it and the searches.
    """
    store = PgVectorStore(db, dim=DIM, table="app.docs")
    recorded: list[dict[str, Any]] = []
    for batch in BATCHES:
        await store.add(batch, _count([chunk.text for chunk in batch]))
        searches: list[dict[str, Any]] = []
        for query, kwargs in [
            ("PIX", {}), ("boleto", {"top_k": 1}), ("boleto", {"top_k": 0}), ("days", {"ef_search": 7, "probes": 3}),
        ]:
            hits = await store.search(_count([query])[0], **kwargs)
            searches.append(
                {
                    "query": query,
                    "kwargs": kwargs,
                    "hits": [{**hit.model_dump(), "score": round(hit.score or 0.0, 6)} for hit in hits],
                }
            )
        recorded.append(
            {
                "batch": [chunk.model_dump() for chunk in batch],
                "rows": await _rows(
                    db, "SELECT text, source, chunk_index, page FROM app.docs ORDER BY source, chunk_index"
                ),
                "searches": searches,
            }
        )
    return recorded


async def _indexes(db: AsyncDatabaseManager) -> dict[str, Any]:
    """Ask for approximate indexes.

    Args:
        db (AsyncDatabaseManager): The manager.

    Returns:
        dict[str, Any]: Per request its error, and the definitions.
    """
    recorded: dict[str, Any] = {"calls": []}
    for table, kwargs in [
        ("ann.graph", {"ann_index": "hnsw", "m": 8, "ef_construction": 32}),
        ("ann.graph", {"ann_index": "hnsw", "m": 8, "ef_construction": 32}),
        ("ann.graph", {"ann_index": "hnsw", "m": 9}),
        ("ann.graph", {"ann_index": "hnsw"}),
        ("ann.graph", {"ann_index": "ivfflat", "lists": 2}),
        ("ann.graph", {}),
        ("ann.lists", {"ann_index": "ivfflat", "lists": 2}),
        ("ann.plain", {"ann_index": "hnsw"}),
    ]:
        store = PgVectorStore(db, dim=DIM, table=table)
        recorded["calls"].append(
            {"table": table, "kwargs": kwargs, "error": await _refused(store.ensure_schema(**kwargs))}
        )
    chat = PgChatMemory(CountingEmbedder(), db, dim=DIM, table="ann.chat")
    await chat.ensure_schema(ann_index="hnsw", m=4)
    recorded["definitions"] = await _index_definitions(db, "ann")
    return recorded


async def _memory(db: AsyncDatabaseManager) -> dict[str, Any]:
    """Run the memory steps.

    Args:
        db (AsyncDatabaseManager): The manager.

    Returns:
        dict[str, Any]: Messages, searches and deletes, with the rows.
    """
    embedder = CountingEmbedder()
    chat = PgChatMemory(embedder, db, dim=DIM, table="app.memory", recency_weight=0.0, max_entries_per_user=3)
    query = "SELECT message_id, user_id, chat_id, role, content, created_at FROM app.memory ORDER BY message_id"

    async def rows() -> list[list[Any]]:
        """Read the table.

        Returns:
            list[list[Any]]: The rows, dates in ISO format.
        """
        return [[*row[:5], row[5].astimezone(UTC).isoformat()] for row in await _rows(db, query)]

    messages: list[dict[str, Any]] = []
    for minute, message in enumerate(MESSAGES):
        created_at = START + timedelta(minutes=minute)
        case: dict[str, Any] = {**message, "created_at": created_at.isoformat()}
        try:
            case["indexed"] = await chat.index(**message, created_at=created_at)
        except ValueError as error:
            case["error"] = str(error)
        messages.append({**case, "rows": await rows()})
    searches: list[dict[str, Any]] = []
    for search in SEARCHES:
        hits = [hit.model_dump(mode="json") for hit in await chat.search(**search)]
        for hit in hits:
            hit["similarity"], hit["score"] = round(hit["similarity"], 6), round(hit["score"], 6)
        searches.append({**search, "hits": hits})
    recalled = [
        [user_id, asked, top_k, await recall_prompt(chat, asked, user_id=user_id, top_k=top_k)]
        for user_id, asked, top_k in RECALLS
    ]
    await chat.delete_for_chat(user_id="ana", chat_id="c4")
    after_chat = await rows()
    await chat.delete_for_user(user_id="ana")
    wrong = PgChatMemory(embedder, db, dim=3, table="app.memory")
    return {
        "messages": messages,
        "searches": searches,
        "recalled": recalled,
        "after_chat": after_chat,
        "after_user": await rows(),
        "wrong_dimension": await _refused(
            wrong.index(
                user_id="u", chat_id="c", message_id="m", role="user", content="long enough", created_at=START
            )
        ),
        "embedder_calls": embedder.calls,
    }


async def _bugs(db: AsyncDatabaseManager) -> dict[str, Any]:
    """Record the v1.0.0 behavior the port does not keep.

    Args:
        db (AsyncDatabaseManager): The manager.

    Returns:
        dict[str, Any]: One entry per bug.
    """
    await PgVectorStore(db, dim=2, table=f"long.{'t' * 63}").ensure_schema()
    return {"source_index_of_a_63_byte_table": [name for name, _ in await _index_definitions(db, "long")]}


async def _run() -> dict[str, Any]:
    """Create the database, run everything, drop it.

    Returns:
        dict[str, Any]: The fixture document.
    """
    url = make_url(os.environ["TEMPEST_TEST_PGVECTOR_URL"]).set(drivername="postgresql+asyncpg")
    admin = create_async_engine(url, isolation_level="AUTOCOMMIT")
    async with admin.connect() as connection:
        await connection.execute(text(f"DROP DATABASE IF EXISTS {DATABASE}"))
        await connection.execute(text(f"CREATE DATABASE {DATABASE}"))
    db = AsyncDatabaseManager(url.set(database=DATABASE).render_as_string(hide_password=False))
    await db.connect()
    async with db.get_session_context() as session:
        for schema in ("app", "ann", "long"):
            await session.execute(text(f"CREATE SCHEMA {schema}"))
    try:
        return {
            "targets": _targets(db),
            "store": await _store(db),
            "store_indexes": await _index_definitions(db, "app"),
            "indexes": await _indexes(db),
            "memory": await _memory(db),
            "bugs": await _bugs(db),
        }
    finally:
        await db.disconnect()
        async with admin.connect() as connection:
            await connection.execute(text(f"DROP DATABASE {DATABASE}"))
        await admin.dispose()


def record_genai_rag_pg() -> dict[str, Any]:
    """Run the recorder.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return asyncio.run(_run())
