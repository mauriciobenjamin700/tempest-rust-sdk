"""Record the memory, the stores and the router of the Python agents.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/agents_storage.json``. Needs
``TEMPEST_TEST_REDIS_URL`` (``scripts/with_redis.sh``); the Redis scenario
flushes database 8. ``time.time`` is frozen where the facts are written.
Sections:

- ``tools``: the scratchpad and fact tools, their specs and a list of calls.
- ``prompts``: ``facts_prompt`` and ``recall_prompt``.
- ``stores``: the same operations on the three fact stores, with the rows and
  the Redis hashes they leave.
- ``runs``: the rows ``DbAgentRunSink`` writes.
- ``http``: the requests to ``make_agent_router`` and their answers, with the
  run ids and the durations replaced.
"""

import asyncio
import json
import logging
import os
import re
import tempfile
from types import SimpleNamespace
from typing import Any
from unittest import mock

import httpx
import redis.asyncio as redis_async
from fastapi import FastAPI, Request
from sqlalchemy import select

from python_agents_fixtures import _call, _draw_tool, _echo_tool, _outcome, _says
from tempest_agents.agents import memory
from tempest_fastapi_sdk import agents
from tempest_fastapi_sdk.agents import fact_stores
from tempest_fastapi_sdk.agents.testing import ScriptedBackend
from tempest_fastapi_sdk.api import register_exception_handlers
from tempest_fastapi_sdk.db import AsyncDatabaseManager
from tempest_fastapi_sdk.exceptions import UnauthorizedException

NOW: float = 1767225600.5
"""What ``time.time`` answers while a fact is written."""

REDIS_DB: int = 8
"""The database the Redis scenario flushes and fills."""

NOTE_CALLS: list[tuple[str, dict[str, Any]]] = [
    ("note_list", {}),
    ("note_read", {"key": "total"}),
    ("note_write", {"key": " total ", "value": " 42 "}),
    ("note_write", {"key": "a", "value": 3}),
    ("note_write", {"key": "b"}),
    ("note_write", {"value": "x"}),
    ("note_read", {"key": "total"}),
    ("note_read", {"key": "it's"}),
    ("note_read", {}),
    ("note_list", {}),
]
"""Calls to the scratchpad tools, on one context."""

FACT_CALLS: list[tuple[str, dict[str, Any]]] = [
    ("fact_list", {}),
    ("fact_recall", {"key": "plan"}),
    ("fact_remember", {"key": " plan ", "value": " pro "}),
    ("fact_remember", {"key": "city", "value": "S\u00e3o Paulo"}),
    ("fact_remember", {"key": "plan", "value": "free"}),
    ("fact_remember", {"key": "plan"}),
    ("fact_remember", {"value": "x"}),
    ("fact_recall", {"key": "plan"}),
    ("fact_recall", {"key": "it's"}),
    ("fact_list", {}),
    ("fact_forget", {"key": "city"}),
    ("fact_forget", {"key": "city"}),
    ("fact_list", {}),
]
"""Calls to the fact tools, on one store."""

OPERATIONS: list[list[Any]] = [
    ["get", "plan", None],
    ["put", "plan", "pro", None],
    ["put", "plan", " free ", "ana"],
    ["put", "city", "S\u00e3o \U0001f600", "ana"],
    ["put", "plan", "team", ""],
    ["put", "plan", "x", "_"],
    ["put", "plan", "y", "~:s:_"],
    ["put", "plan", "z", "a:b/c"],
    ["get", "plan", None],
    ["get", "plan", "ana"],
    ["get", "plan", ""],
    ["get", "plan", "_"],
    ["get", "plan", "bia"],
    ["put", "plan", "gold", "ana"],
    ["all", "ana"],
    ["all", None],
    ["all", "bia"],
    ["forget", "plan", "bia"],
    ["forget", "plan", "ana"],
    ["forget", "plan", "ana"],
    ["all", "ana"],
    ["all", None],
]
"""What is done to every store: ``[operation, *arguments, subject]``."""


class _Memory:
    """A chat memory that answers its question, or fails."""

    def __init__(self, contents: list[str] | None) -> None:
        """Configure the hits.

        Args:
            contents (list[str] | None): The hits; ``None`` fails.
        """
        self.contents = contents

    async def search(self, *, user_id: str, query: str, top_k: int) -> list[Any]:
        """Search."""
        if self.contents is None:
            raise RuntimeError("the index is down")
        asked = f"{user_id}/{query}/{top_k}"
        return [SimpleNamespace(content=content) for content in [asked, *self.contents]]


async def _tools() -> dict[str, Any]:
    """Record the memory tools.

    Returns:
        dict[str, Any]: Their specs, the calls and the notes left.
    """
    context = agents.AgentContext()
    store = agents.InMemoryFactStore()
    notes = {tool.name: tool for tool in agents.scratchpad_tools()}
    facts = {tool.name: tool for tool in agents.fact_tools(store, subject="ana")}
    return {
        "note_specs": [tool.to_spec() for tool in notes.values()],
        "fact_specs": [tool.to_spec() for tool in facts.values()],
        "read_only": [tool.name for tool in agents.fact_tools(store, prefix="fato", allow_forget=False)],
        "note_calls": [
            [name, arguments, await _outcome(notes[name].invoke(arguments, context))] for name, arguments in NOTE_CALLS
        ],
        "notes": agents.scratchpad(context),
        "fact_calls": [
            [name, arguments, await _outcome(facts[name].invoke(arguments, context))] for name, arguments in FACT_CALLS
        ],
    }


async def _prompts() -> dict[str, Any]:
    """Record the two prompt blocks.

    Returns:
        dict[str, Any]: The blocks.
    """
    store = agents.InMemoryFactStore()
    await store.put("plan", "pro", subject="ana")
    await store.put("city", "Recife", subject="ana")
    ask = {"query": "bikes", "user_id": "ana"}
    return {
        "facts": await agents.facts_prompt(store, subject="ana"),
        "facts_heading": await agents.facts_prompt(store, subject="ana", heading="Known"),
        "no_facts": await agents.facts_prompt(store),
        "recall": await agents.recall_prompt(_Memory(["Likes red."]), **ask),
        "recall_down": await agents.recall_prompt(_Memory(None), **ask),
    }


async def _operate(store: Any) -> list[Any]:
    """Run :data:`OPERATIONS`.

    Args:
        store (Any): A fact store.

    Returns:
        list[Any]: Each operation with its answer.
    """
    answers: list[Any] = []
    for name, *arguments, subject in OPERATIONS:
        answer = await getattr(store, name)(*arguments, subject=subject)
        if isinstance(answer, list):
            answer = [fact.model_dump() for fact in answer]
        elif isinstance(answer, agents.Fact):
            answer = answer.model_dump()
        answers.append([[name, *arguments, subject], answer])
    return answers


async def _database(directory: str) -> dict[str, Any]:
    """Record the two tables.

    Args:
        directory (str): Where the SQLite file goes.

    Returns:
        dict[str, Any]: The fact operations with the rows they leave, and the
        rows of three runs.
    """
    fact_model = agents.make_fact_model()
    run_model = agents.make_agent_run_model()
    manager = AsyncDatabaseManager(f"sqlite+aiosqlite:///{directory}/agents.db")
    await manager.connect()
    async with manager.get_session_context() as session:
        connection = await session.connection()
        for model in (fact_model, run_model):
            await connection.run_sync(model.__table__.create)
    operations = await _operate(agents.DbFactStore(manager, fact_model))
    sink = agents.DbAgentRunSink(manager, run_model)
    script = [
        _says("Desenhando.", _call("draw", {}), _call("echo", {"text": "ol\u00e1"})),
        _says("Pronto."),
        _says(""),
    ]
    agent = agents.Agent(ScriptedBackend(script), tools=[_draw_tool(), _echo_tool()], run_sink=sink, name="artist")
    for owner in ("ana", None):
        await agent.run(" Desenhe. ", context=agents.AgentContext(owner=owner))
    async with manager.get_session_context() as session:
        fact_rows = (await session.execute(select(fact_model).order_by(fact_model.created_at))).scalars().all()
        run_rows = (await session.execute(select(run_model).order_by(run_model.created_at))).scalars().all()
        rows = {
            "facts": [_row(row) for row in fact_rows],
            "runs": [_row(row) for row in run_rows],
        }
    await manager.disconnect()
    return {"operations": operations, **rows}


def _row(row: Any) -> dict[str, Any]:
    """Dump a row without what differs on every run.

    Args:
        row (Any): The row.

    Returns:
        dict[str, Any]: The columns the model adds; durations are ``0``.
    """
    columns = [column.key for column in type(row).__table__.columns]
    kept = {name: getattr(row, name) for name in columns if name not in {"id", "is_active", "created_at", "updated_at"}}
    return json.loads(_still(json.dumps(kept)))


async def _redis() -> dict[str, Any]:
    """Record the Redis store.

    Returns:
        dict[str, Any]: The operations and the hashes they leave.
    """
    client = redis_async.from_url(f"{os.environ['TEMPEST_TEST_REDIS_URL']}/{REDIS_DB}")
    await client.flushdb()
    operations = await _operate(agents.RedisFactStore(client))
    hashes = {
        key.decode(): {field.decode(): value.decode() for field, value in sorted((await client.hgetall(key)).items())}
        for key in sorted(await client.keys("*"))
    }
    await client.aclose()
    return {"operations": operations, "hashes": hashes}


def _still(text: str) -> str:
    """Replace every duration.

    Args:
        text (str): Some JSON.

    Returns:
        str: The text with ``"seconds"`` always ``0``.
    """
    return re.sub(r'"seconds":( ?)[0-9.e+-]+', r'"seconds":\g<1>0', text)


def _page_tool() -> agents.AgentTool:
    """Build ``page``: three artifacts of types a browser reads.

    Returns:
        agents.AgentTool: The tool.
    """

    async def handler(_arguments: dict[str, Any], _context: agents.AgentContext) -> agents.ToolResult:
        """Write the files."""
        kinds = [("page.html", "text/html"), ("notes.txt", "text/plain"), ("data.csv", "text/csv; charset=latin-1")]
        artifacts = [agents.AgentArtifact(name=name, media_type=kind, data=b"<b>") for name, kind in kinds]
        return agents.ToolResult(text="Wrote.", artifacts=artifacts)

    return agents.AgentTool("page", "Write files.", {"type": "object", "properties": {}}, handler)


async def _current_user(request: Request) -> str:
    """Read the caller from a header.

    Args:
        request (Request): The request.

    Returns:
        str: The user.

    Raises:
        UnauthorizedException: Without the header.
    """
    user = request.headers.get("x-user")
    if user is None:
        raise UnauthorizedException()
    return user


REQUESTS: list[dict[str, Any]] = [
    {"method": "POST", "path": "/api/agent/run", "user": "ana", "body": {"goal": " Draw. "}},
    {"method": "POST", "path": "/api/agent/run", "body": {"goal": "Draw."}},
    {"method": "POST", "path": "/api/agent/run", "body": {}},
    {"method": "POST", "path": "/api/agent/run", "user": "ana", "body": {}},
    {"method": "POST", "path": "/api/agent/run", "user": "ana", "body": {"goal": 3}},
    {"method": "POST", "path": "/api/agent/run/stream", "user": "ana", "body": {"goal": None}},
    {"method": "POST", "path": "/api/agent/run/stream", "body": {"goal": "Speak."}},
    {"method": "POST", "path": "/api/agent/run/stream", "user": "bia", "body": {"goal": "Speak."}},
    {"method": "POST", "path": "/api/agent/run", "user": "ana", "body": {"goal": "Again."}},
    {"method": "GET", "path": "/api/agent/runs", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs?limit=1", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs", "user": "bia"},
    {"method": "GET", "path": "/api/agent/runs", "user": "eve"},
    {"method": "GET", "path": "/api/agent/runs"},
    {"method": "GET", "path": "/api/agent/runs?limit=0", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs?limit=x", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/chart.png", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/helper/chart.png", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/helper%2Fchart.png", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/page.html", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/notes.txt", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/data.csv", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/none.png", "user": "ana"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/chart.png", "user": "bia"},
    {"method": "GET", "path": "/api/agent/runs/<run 0>/artifacts/chart.png"},
    {"method": "GET", "path": "/api/agent/runs/it's/artifacts/chart.png", "user": "ana"},
    {"method": "POST", "path": "/factory/run", "user": "bia", "body": {"goal": "Hi."}},
    {"method": "POST", "path": "/factory/run", "body": {"goal": "Hi."}},
    {"method": "GET", "path": "/factory/runs", "user": "bia"},
]
"""The requests; ``<run N>`` is the id of the N-th run answered."""

RUN_SCRIPT: list[dict[str, Any]] = [
    _says("", _call("draw", {}), _call("page", {}), _call("ask_helper", {"goal": "Draw too."})),
    _says("Drew."),
    _says("Ol\u00e1.", _call("echo", {"text": "\u00e9\nend"})),
    _says("Fim."),
    _says("Again."),
]
"""What the model of the router answers, run after run."""

HELPER_SCRIPT: list[dict[str, Any]] = [_says("", _call("draw", {})), _says("Done.")]
"""What the delegated model answers."""


def _app(prompted: ScriptedBackend) -> FastAPI:
    """Build the application of the HTTP scenario.

    Args:
        prompted (ScriptedBackend): The model of the per-request agent.

    Returns:
        FastAPI: Both routers.
    """
    store = agents.InMemoryAgentRunSink()
    helper = agents.Agent(ScriptedBackend(HELPER_SCRIPT), tools=[_draw_tool()], name="helper")
    agent = agents.Agent(
        ScriptedBackend(RUN_SCRIPT),
        tools=[_draw_tool(), _page_tool(), _echo_tool(), agents.agent_tool(helper, share_artifacts=True)],
        run_sink=store,
    )

    async def agent_for(request: Request) -> agents.Agent:
        """Build the agent of one caller."""
        return agents.Agent(prompted, system_prompt=f"You serve {await _current_user(request)}.")

    app = FastAPI()
    register_exception_handlers(app)
    app.include_router(agents.make_agent_router(agent, run_store=store, owner=_current_user))
    app.include_router(agents.make_agent_router(agent_for, prefix="/factory"))
    return app


async def _http() -> dict[str, Any]:
    """Send :data:`REQUESTS`.

    Returns:
        dict[str, Any]: The scripts and the requests with their answers.
    """
    prompted = ScriptedBackend([_says("Hello.")])
    runs: list[str] = []
    recorded: list[dict[str, Any]] = []
    transport = httpx.ASGITransport(app=_app(prompted))
    async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
        for request in REQUESTS:
            path = re.sub(r"<run (\d+)>", lambda found: runs[int(found[1])], request["path"])
            headers = {"x-user": request["user"]} if "user" in request else {}
            answer = await client.request(request["method"], path, headers=headers, json=request.get("body"))
            text = _still(answer.content.decode("latin-1"))
            if request["method"] == "POST" and answer.status_code == 200:
                runs.append(re.findall(r'"run_id": ?"([^"]+)"', text)[-1])
            for index, run_id in enumerate(runs):
                text = text.replace(run_id, f"<run {index}>")
            recorded.append(
                {**request, "status": answer.status_code, "type": answer.headers.get("content-type"), "text": text}
            )
    return {
        "script": RUN_SCRIPT,
        "helper_script": HELPER_SCRIPT,
        "requests": recorded,
        "prompted": prompted.messages_seen,
    }


async def record_agents_storage_async() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    clock = SimpleNamespace(time=lambda: NOW)
    with mock.patch.object(memory, "time", clock), mock.patch.object(fact_stores, "time", clock):
        with tempfile.TemporaryDirectory() as directory:
            database = await _database(directory)
        return {
            "now": NOW,
            "tools": await _tools(),
            "prompts": await _prompts(),
            "memory_operations": await _operate(agents.InMemoryFactStore()),
            "database": database,
            "redis": await _redis(),
            "http": await _http(),
        }


def record_agents_storage() -> dict[str, Any]:
    """Run :func:`record_agents_storage_async` on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    logging.disable(logging.CRITICAL)
    try:
        return asyncio.run(record_agents_storage_async())
    finally:
        logging.disable(logging.NOTSET)
