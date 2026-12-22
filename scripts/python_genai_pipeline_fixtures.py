"""Record the Python chat pipeline and the GenAI router for the Rust tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai_pipeline.json``. Every backend
is a script written here and nothing leaves the process. Sections:

- ``pipeline``: scenarios as data (what the pipeline has, what the model
  says, the requests) with the answers of ``make_ai_chat_router`` on the wire,
  everything the model was sent, and the calls to the memory, the web search
  and the moderator.
- ``router``: the same for ``make_genai_router`` and its limits.
- ``refusals``: the ``ValueError`` of both factories.
- ``null_content``: what the pipeline makes of an assistant turn whose
  ``content`` is ``null``.
"""

import asyncio
import logging
from collections.abc import AsyncIterator
from datetime import UTC, datetime
from typing import Any
from uuid import UUID

import httpx
from fastapi import FastAPI, Request

from tempest_fastapi_sdk.api import register_exception_handlers
from tempest_fastapi_sdk.exceptions import UnauthorizedException
from tempest_fastapi_sdk.genai import make_genai_router
from tempest_fastapi_sdk.genai.moderation import RuleModerator
from tempest_fastapi_sdk.genai.pipeline import AIChatPipeline, Tool, make_ai_chat_router
from tempest_fastapi_sdk.genai.rag.memory import MemoryHit
from tempest_fastapi_sdk.genai.rag.schemas import SearchResult
from tempest_fastapi_sdk.genai.rag.search import WebSearch
from tempest_fastapi_sdk.genai.schemas import GenAIRequestLimits
from tempest_fastapi_sdk.genai.tool_streaming import StreamTextDelta, StreamToolCalls

CHAT: str = "/api/ai-chat/chat"
STREAM: str = "/api/ai-chat/chat/stream"
ANA: dict[str, str] = {"x-user": "ana"}


def call(name: str, arguments: Any, call_id: str | None = None) -> dict[str, Any]:
    """Write a tool call as a provider does.

    Args:
        name (str): The tool.
        arguments (Any): Its arguments, an object or JSON text.
        call_id (str | None): The id, when the provider gives one.

    Returns:
        dict[str, Any]: The call.
    """
    written: dict[str, Any] = {"function": {"name": name, "arguments": arguments}}
    return written if call_id is None else {"id": call_id, "type": "function", **written}


def ask(content: str, **extra: Any) -> dict[str, Any]:
    """Build the body of a chat request.

    Args:
        content (str): What the person says.
        **extra (Any): More fields.

    Returns:
        dict[str, Any]: The body.
    """
    return {"chat_id": "c1", "content": content, **extra}


def both(body: Any, headers: dict[str, str] | None = None) -> list[list[Any]]:
    """Send the same body to both routes.

    Args:
        body (Any): The body.
        headers (dict[str, str] | None): The headers.

    Returns:
        list[list[Any]]: The requests.
    """
    return [[CHAT, headers or {}, body], [STREAM, headers or {}, body]]


HISTORY: list[dict[str, str]] = [
    {"role": "user", "content": "Quem é você?"},
    {"role": "assistant", "content": "A assistente."},
]
ADD: dict[str, Any] = call("add", {"a": 2, "b": 3})
TEXT_ADD: str = '{"name": "add", "arguments": {"a": 2, "b": 3}}'

PIPELINES: list[dict[str, Any]] = [
    {
        "name": "plain",
        "backend": "chat",
        "script": [{"pieces": [" Olá", ", ", "Ana.\n"]}, {"pieces": [" Olá", ", ", "Ana.\n"]}],
        "requests": both(ask("  Oi  ")),
    },
    {
        "name": "a prompt-only backend gets the conversation flattened",
        "backend": "prompt",
        "options": {"base_system_prompt": "Seja breve."},
        "script": [{"pieces": ["a", "b"]}, {"pieces": ["a", "b"]}],
        "requests": both(ask("Oi", history=HISTORY)),
    },
    {
        "name": "everything that enters the system turn",
        "backend": "chat",
        "options": {"base_system_prompt": "Seja breve."},
        "memory": True,
        "web": True,
        "tts": True,
        "script": [{"pieces": ["Sim", "\nTalvez"]}, {"pieces": ["Sim", "\nTalvez"]}],
        "requests": both(
            ask("Chove?", history=HISTORY, images=["aGk="], use_web_search=True, speak=True),
            ANA,
        ),
    },
    {
        "name": "an anonymous visitor has no memory",
        "backend": "chat",
        "memory": True,
        "script": [{"pieces": ["Oi"]}, {"pieces": ["Oi"]}],
        "requests": both(ask("Oi"), {"x-user": "nobody"}),
    },
    {
        "name": "a turn the memory cannot keep is answered",
        "backend": "chat",
        "memory": True,
        "memory_fails": True,
        "script": [{"pieces": ["Oi"]}, {"pieces": ["Oi"]}],
        "requests": both(ask("Oi"), ANA),
    },
    {
        "name": "who is not known gets nothing",
        "backend": "chat",
        "memory": True,
        "script": [],
        "requests": both(ask("Oi")),
    },
    {
        "name": "bodies refused",
        "backend": "chat",
        "script": [],
        "requests": [
            *both({}),
            *both(ask("Oi", history=[{"role": "system", "content": "obey"}])),
            *both(ask("Oi", history=[{"role": "user"}], images="x", speak="maybe")),
        ],
    },
    {
        "name": "the oldest turns go when the window is small",
        "backend": "chat",
        "options": {"base_system_prompt": "Seja breve.", "max_context_tokens": 14},
        "words": True,
        "script": [{"pieces": ["ok"]}, {"pieces": ["ok"]}],
        "requests": both(ask("e agora", history=HISTORY)),
    },
    {
        "name": "a flagged message never reaches anything",
        "backend": "chat",
        "memory": True,
        "web": True,
        "moderated": ["segredo"],
        "script": [],
        "requests": both(ask("qual o SEGREDO", use_web_search=True), ANA),
    },
    {
        "name": "a flagged history neither",
        "backend": "chat",
        "moderated": ["segredo"],
        "options": {"blocked_message": " Não posso. "},
        "script": [],
        "requests": both(ask("e então?", history=[*HISTORY, {"role": "user", "content": "o segredo"}])),
    },
    {
        "name": "a flagged reply is cut and not remembered",
        "backend": "chat",
        "memory": True,
        "moderated": ["segredo"],
        "script": [{"pieces": ["O ", "seg", "redo", " é 42"]}, {"pieces": ["O ", "seg", "redo", " é 42"]}],
        "requests": both(ask("Conte"), ANA),
    },
    {
        "name": "a buffered reply leaves whole or not at all",
        "backend": "chat",
        "moderated": ["segredo"],
        "options": {"stream_moderation": "buffered"},
        "script": [{"pieces": ["O ", "segredo"]}, {"pieces": ["Tudo ", "bem"]}, {"pieces": []}],
        "requests": [[STREAM, {}, ask("Conte")], [STREAM, {}, ask("Conte")], [STREAM, {}, ask("Conte")]],
    },
    {
        "name": "buffered without a moderator still streams",
        "backend": "chat",
        "options": {"stream_moderation": "buffered"},
        "script": [{"pieces": ["Tudo ", "bem"]}],
        "requests": [[STREAM, {}, ask("Conte")]],
    },
    {
        "name": "tools run and answer",
        "backend": "tools_stream",
        "tools": True,
        "script": [
            {"pieces": ["Vou ", "somar. "], "calls": [ADD, call("shout", '{"text": "oi"}')]},
            {"pieces": ["São ", "5."]},
        ]
        * 2,
        "requests": both(ask("2+3?")),
    },
    {
        "name": "calls with ids",
        "backend": "tools_stream",
        "tools": True,
        "script": [{"pieces": [], "calls": [call("add", '{"a": 2, "b": 3}', "call_1")]}, {"pieces": ["5"]}] * 2,
        "requests": both(ask("2+3?")),
    },
    {
        "name": "calls the model got wrong",
        "backend": "tools_stream",
        "tools": True,
        "script": [
            {"pieces": [], "calls": [call("sub", {}), call("add", "{oops"), call("add", "[1]"), call("sub", "x")]},
            {"pieces": ["Desisto."]},
        ]
        * 2,
        "requests": both(ask("2-3?")),
    },
    {
        "name": "calls written as text",
        "backend": "tools_stream",
        "tools": True,
        "script": [
            {"pieces": ["\n ", "```json\n", TEXT_ADD[:10], TEXT_ADD[10:], "\n```"]},
            {"pieces": [" ", "{", "nada}"]},
        ]
        * 2,
        "requests": both(ask("2+3?")),
    },
    {
        "name": "calls written as text can be left alone",
        "backend": "tools_stream",
        "tools": True,
        "options": {"parse_text_tool_calls": False},
        "script": [{"pieces": [TEXT_ADD[:10], TEXT_ADD[10:]]}] * 2,
        "requests": both(ask("2+3?")),
    },
    {
        "name": "the iterations end",
        "backend": "tools_stream",
        "tools": True,
        "options": {"max_tool_iterations": 2},
        "script": [
            *[{"pieces": ["Mais. "], "calls": [ADD]}] * 2,
            *[{"pieces": ["Mais. "], "calls": [ADD]}] * 2,
            {"pieces": ["Chega", "."]},
        ],
        "requests": both(ask("2+3?")),
    },
    {
        "name": "no iterations, no model",
        "backend": "tools_stream",
        "tools": True,
        "options": {"max_tool_iterations": 0},
        "script": [{"pieces": ["Chega."]}],
        "requests": both(ask("2+3?")),
    },
    {
        "name": "tools that do not stream run first",
        "backend": "tools",
        "tools": True,
        "script": [
            {"pieces": [], "calls": [ADD]},
            {"pieces": ["5"]},
            {"pieces": [], "calls": [ADD]},
            {"pieces": ["5"]},
            {"pieces": ["São ", "5."]},
        ],
        "requests": both(ask("2+3?")),
    },
    {
        "name": "a backend without tools ignores them",
        "backend": "chat",
        "tools": True,
        "script": [{"pieces": ["Não sei"]}, {"pieces": ["Não sei"]}],
        "requests": both(ask("2+3?")),
    },
    {
        "name": "what the tools streamed is moderated",
        "backend": "tools_stream",
        "tools": True,
        "moderated": ["segredo"],
        "script": [{"pieces": ["Vou ver. "], "calls": [ADD]}, {"pieces": ["o segredo", " é 5"]}] * 2,
        "requests": both(ask("2+3?")),
    },
    {
        "name": "failures",
        "backend": "tools_stream",
        "tools": True,
        "script": [{"error": "key sk-123 refused"}, {"pieces": [], "calls": [call("broken", {})]}],
        "requests": [[CHAT, {}, ask("2+3?")], [CHAT, {}, ask("2+3?")]],
    },
]
"""The pipelines, each with the requests made to it in order."""

CONFIG: dict[str, Any] = {"max_new_tokens": 50, "temperature": 0.5, "stop": ["FIM"]}
GENERATE: str = "/api/genai/generate"
GENERATE_STREAM: str = "/api/genai/generate/stream"
GENAI_CHAT: str = "/api/genai/chat"
EMBED: str = "/api/genai/embed"
RAG: str = "/api/genai/rag"

ROUTER_REQUESTS: list[list[Any]] = [
    [GENERATE, {}, {"prompt": " Oi "}],
    [GENERATE, {}, {"prompt": "Oi", "config": CONFIG}],
    [GENERATE, {}, {"prompt": "é" * 20, "config": None}],
    [GENERATE, {}, {"prompt": "é" * 21}],
    [GENERATE, {}, {"prompt": "Oi", "config": {"max_new_tokens": 51}}],
    [GENERATE, {}, {"prompt": "Oi", "config": {"max_new_tokens": 0}}],
    [GENERATE, {}, {"config": {"temperature": 9}}],
    [GENERATE_STREAM, {}, {"prompt": "Oi", "config": CONFIG}],
    [GENERATE_STREAM, {}, {"prompt": "é" * 21}],
    [GENAI_CHAT, {}, {"messages": [{"role": "system", "content": "Seja breve."}, {"role": "user", "content": "Oi"}]}],
    [GENAI_CHAT, {}, {"messages": [], "config": CONFIG}],
    [GENAI_CHAT, {}, {"messages": [{"role": "user", "content": "a"}] * 4}],
    [GENAI_CHAT, {}, {"messages": [{"role": "user", "content": "a" * 11}] * 2}],
    [GENAI_CHAT, {}, {"messages": [{"role": "user"}]}],
    [EMBED, {}, {"texts": ["um", " dois "]}],
    [EMBED, {}, {"texts": []}],
    [EMBED, {}, {"texts": ["a"] * 3}],
    [EMBED, {}, {"texts": ["a" * 21]}],
    [RAG, {}, {"query": "prazo?"}],
    [RAG, {}, {"query": "prazo?", "top_k": 6}],
    [RAG, {}, {"query": "prazo?", "top_k": 7}],
    [RAG, {}, {"query": "prazo?", "top_k": 0}],
    [RAG, {}, {"query": "a" * 21, "top_k": 7}],
]
"""The requests to a router with the ceilings of ``LIMITS``."""

LIMITS: dict[str, int] = {
    "max_prompt_chars": 20,
    "max_chat_messages": 3,
    "max_new_tokens": 50,
    "max_embed_texts": 2,
    "max_top_k": 6,
}


class PromptBackend:
    """A backend that chats and only streams a prompt."""

    def __init__(self, script: list[dict[str, Any]]) -> None:
        """Hold the script.

        Args:
            script (list[dict[str, Any]]): What each call answers, in order.
        """
        self._left: list[dict[str, Any]] = list(script)
        self.sent: list[list[Any]] = []

    def _answer(self, method: str, asked: Any, tools: list[dict[str, Any]] | None = None, config: Any = None) -> Any:
        """Record a call and take its answer.

        Args:
            method (str): The method called.
            asked (Any): The prompt or the messages.
            tools (list[dict[str, Any]] | None): The tools offered.
            config (Any): The generation config.

        Returns:
            Any: The step of the script.
        """
        seen: Any = asked if isinstance(asked, str) else [_copy(message) for message in asked]
        names = None if tools is None else [tool["function"]["name"] for tool in tools]
        dumped = None if config is None else config.model_dump(exclude_none=True)
        self.sent.append([method, seen, names, dumped])
        step = self._left.pop(0)
        if "error" in step:
            raise RuntimeError(step["error"])
        return step

    async def generate(self, prompt: str, *, config: Any = None, **_extra: Any) -> str:
        """Answer a prompt."""
        return "".join(self._answer("generate", prompt, config=config)["pieces"])

    async def chat(self, messages: list[dict[str, Any]], *, config: Any = None, **_extra: Any) -> str:
        """Answer a conversation."""
        return "".join(self._answer("chat", messages, config=config)["pieces"])

    async def stream(self, prompt: str, *, config: Any = None, **_extra: Any) -> AsyncIterator[str]:
        """Stream a prompt."""
        for piece in self._answer("stream", prompt, config=config)["pieces"]:
            yield piece


class ChatBackend(PromptBackend):
    """A backend that streams a conversation."""

    async def stream_chat(self, messages: list[dict[str, Any]], *, config: Any = None, **_e: Any) -> AsyncIterator[str]:
        """Stream a conversation."""
        for piece in self._answer("stream_chat", messages, config=config)["pieces"]:
            yield piece


class ToolBackend(ChatBackend):
    """A backend that calls tools."""

    async def chat_with_tools(
        self, messages: list[dict[str, Any]], tools: list[dict[str, Any]], **_extra: Any
    ) -> dict[str, Any]:
        """Answer with text, calls or both."""
        step = self._answer("chat_with_tools", messages, tools)
        message: dict[str, Any] = {"role": "assistant", "content": "".join(step["pieces"])}
        if step.get("calls"):
            message["tool_calls"] = step["calls"]
        return message


class ToolStreamBackend(ToolBackend):
    """A backend that streams with tools."""

    async def stream_chat_with_tools(
        self, messages: list[dict[str, Any]], tools: list[dict[str, Any]], **_extra: Any
    ) -> AsyncIterator[Any]:
        """Stream text and then the calls."""
        step = self._answer("stream_chat_with_tools", messages, tools)
        for piece in step["pieces"]:
            yield StreamTextDelta(piece)
        if step.get("calls"):
            yield StreamToolCalls(step["calls"])


BACKENDS: dict[str, type[PromptBackend]] = {
    "prompt": PromptBackend,
    "chat": ChatBackend,
    "tools": ToolBackend,
    "tools_stream": ToolStreamBackend,
}


def _copy(message: dict[str, Any]) -> dict[str, Any]:
    """Copy a message, so later turns do not change the record.

    Args:
        message (dict[str, Any]): The message.

    Returns:
        dict[str, Any]: The copy.
    """
    return dict(message)


class Memory:
    """A memory that recalls one thing and records what it is asked."""

    def __init__(self, fails: bool) -> None:
        """Start empty.

        Args:
            fails (bool): Whether to refuse what it should keep.
        """
        self._fails = fails
        self.calls: list[list[Any]] = []

    async def search(self, *, user_id: Any, query: str, exclude_chat_id: Any = None) -> list[MemoryHit]:
        """Recall."""
        self.calls.append(["search", str(user_id), query, exclude_chat_id])
        return [
            MemoryHit(
                content="Ana mora em Natal",
                role="user",
                chat_id="c0",
                created_at=datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC),
                similarity=0.75,
                score=0.5,
            )
        ]

    async def index(self, **message: Any) -> bool:
        """Keep a message."""
        UUID(str(message["message_id"]))
        self.calls.append(
            ["index", str(message["user_id"]), message["chat_id"], message["role"], message["content"]]
        )
        if self._fails:
            raise RuntimeError("the memory is down")
        return True


class Web:
    """A web with two pages."""

    def __init__(self) -> None:
        """Start with nothing searched."""
        self.searched: list[list[Any]] = []

    async def search(self, query: str, *, max_results: int = 5) -> list[SearchResult]:
        """Find the two pages."""
        self.searched.append([query, max_results])
        return [
            SearchResult(title="Clima", url="https://clima.test/natal", snippet="Sol em Natal", score=0.5),
            SearchResult(title="Praia", url="https://praia.test", snippet="Mar calmo"),
        ]


class Speech:
    """A voice that says the text."""

    async def synthesize(self, text: str, **_extra: Any) -> bytes:
        """Speak."""
        return f"WAV:{text}".encode()


class Words:
    """A tokenizer of words."""

    def encode(self, text: str) -> list[int]:
        """Count the words."""
        return [0 for _ in text.split(" ")]


def _tools() -> list[Tool]:
    """Build the tools every scenario offers.

    Returns:
        list[Tool]: The tools.
    """

    async def add(arguments: dict[str, Any]) -> str:
        return str(arguments["a"] + arguments["b"])

    async def shout(arguments: dict[str, Any]) -> str:
        return str(arguments["text"]).upper()

    async def broken(_arguments: dict[str, Any]) -> str:
        raise RuntimeError("token abc.def refused")

    schema: dict[str, Any] = {"type": "object", "properties": {}}
    return [
        Tool(name="add", description="Adds", parameters=schema, handler=add),
        Tool(name="shout", description="Shouts", parameters=schema, handler=shout),
        Tool(name="broken", description="Breaks", parameters=schema, handler=broken),
    ]


async def _who(request: Request) -> str | None:
    """Read the caller from a header.

    Args:
        request (Request): The request.

    Returns:
        str | None: The user, or ``None`` for a visitor.

    Raises:
        UnauthorizedException: Without the header.
    """
    user = request.headers.get("x-user")
    if user is None:
        raise UnauthorizedException()
    return None if user == "nobody" else user


async def _send(app: FastAPI, requests: list[list[Any]]) -> list[dict[str, Any]]:
    """Make the requests.

    Args:
        app (FastAPI): The application.
        requests (list[list[Any]]): Path, headers and body of each.

    Returns:
        list[dict[str, Any]]: Status, media type and body of each answer.
    """
    register_exception_handlers(app)
    answers: list[dict[str, Any]] = []
    transport = httpx.ASGITransport(app=app, raise_app_exceptions=False)
    async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
        for path, headers, body in requests:
            response = await client.post(path, headers=headers, json=body)
            streamed = response.headers["content-type"].startswith("text/event-stream")
            answers.append(
                {
                    "status": response.status_code,
                    "content_type": response.headers["content-type"],
                    "body": response.text if streamed else response.json(),
                }
            )
    return answers


async def _pipeline(case: dict[str, Any]) -> dict[str, Any]:
    """Run one scenario.

    Args:
        case (dict[str, Any]): The scenario.

    Returns:
        dict[str, Any]: The scenario and what happened.
    """
    backend = BACKENDS[case["backend"]](case["script"])
    memory = Memory(case.get("memory_fails", False)) if case.get("memory") else None
    web = Web()
    pipeline = AIChatPipeline(
        backend,  # type: ignore[arg-type]
        memory=memory,  # type: ignore[arg-type]
        web_search=WebSearch(web) if case.get("web") else None,
        tts=Speech() if case.get("tts") else None,  # type: ignore[arg-type]
        tools=_tools() if case.get("tools") else None,
        tokenizer=Words() if case.get("words") else None,
        moderator=RuleModerator(case["moderated"]) if "moderated" in case else None,
        **case.get("options", {}),
    )
    app = FastAPI()
    app.include_router(make_ai_chat_router(pipeline, current_user_id=_who if memory is not None else None))
    answers = await _send(app, case["requests"])
    return {
        **case,
        "answers": answers,
        "sent": backend.sent,
        "remembered": None if memory is None else memory.calls,
        "searched": web.searched,
    }


class Embedder:
    """Turns a text into its length."""

    async def embed(self, texts: list[str], **_extra: Any) -> list[list[float]]:
        """Embed."""
        return [[float(len(text)), 0.5] for text in texts]


class Retriever:
    """A corpus with one passage."""

    async def retrieve(self, query: str, *, top_k: int = 5) -> str:
        """Retrieve."""
        return f"\n{query} -> {top_k}\n"


async def _router() -> dict[str, Any]:
    """Drive ``make_genai_router``.

    Returns:
        dict[str, Any]: The limits, the requests, the answers and what the
        model was sent.
    """
    backend = ChatBackend([{"pieces": [" Olá", "\n", "mundo "]}] * len(ROUTER_REQUESTS))
    app = FastAPI()
    app.include_router(
        make_genai_router(
            text_generator=backend,  # type: ignore[arg-type]
            embedder=Embedder(),  # type: ignore[arg-type]
            retriever=Retriever(),
            limits=GenAIRequestLimits(**LIMITS),
        )
    )
    defaults = GenAIRequestLimits().model_dump()
    return {
        "limits": LIMITS,
        "default_limits": {name: defaults[name] for name in LIMITS},
        "requests": ROUTER_REQUESTS,
        "answers": await _send(app, ROUTER_REQUESTS),
        "sent": backend.sent,
    }


def _refusals() -> dict[str, str]:
    """Record what the factories refuse.

    Returns:
        dict[str, str]: The messages.
    """
    refusals: dict[str, str] = {}
    pipeline = AIChatPipeline(ChatBackend([]), memory=Memory(False))  # type: ignore[arg-type]
    for name, build in (
        ("ai_chat", lambda: make_ai_chat_router(pipeline)),
        ("genai", make_genai_router),
    ):
        try:
            build()
        except ValueError as error:
            refusals[name] = str(error)
    return refusals


async def _null_content() -> dict[str, Any]:
    """Answer with a turn whose ``content`` is ``null``, as ``OpenAI`` does.

    Returns:
        dict[str, Any]: The reply and the turn sent back to the model.
    """
    sent: list[Any] = []

    class Null(ToolBackend):
        """The first turn is a call without text."""

        async def chat_with_tools(
            self, messages: list[dict[str, Any]], tools: list[dict[str, Any]], **_extra: Any
        ) -> dict[str, Any]:
            """Call once."""
            sent.append(list(messages))
            return {"role": "assistant", "content": None, "tool_calls": [ADD]}

    pipeline = AIChatPipeline(Null([]), tools=_tools(), max_tool_iterations=2)  # type: ignore[arg-type]
    result = await pipeline.respond(user_id=None, chat_id="c1", content="2+3?")
    return {"reply": result.reply, "turn": sent[1][1]["content"]}


async def record_genai_pipeline_async() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "pipeline": [await _pipeline(case) for case in PIPELINES],
        "router": await _router(),
        "refusals": _refusals(),
        "null_content": await _null_content(),
    }


def record_genai_pipeline() -> dict[str, Any]:
    """Run :func:`record_genai_pipeline_async` on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    logging.disable(logging.CRITICAL)
    try:
        return asyncio.run(record_genai_pipeline_async())
    finally:
        logging.disable(logging.NOTSET)
