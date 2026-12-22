"""Record the Python Ollama backend for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai_ollama.json``. Sections:

- ``defaults``: the constants, the default arguments and retry policy.
- ``refused``: the ``ValueError`` of the constructor.
- ``calls``: every method against a scripted daemon, with the requests it
  sent, what it answered and the warnings it logged. ``python_bug`` marks a
  behavior the Rust port does not reproduce.
- ``bands``: which ``prompt_eval_count`` warns in a window.
- ``cache``: the keys and the requests of repeated calls.
- ``attempts``: how many requests a read timeout costs.
- ``schemas``: the ``format`` of hand-written schemas.

No request leaves the process: the HTTP client runs on a ``MockTransport``.
"""

import asyncio
import inspect
import json
import logging
from typing import Any

import httpx
from pydantic import BaseModel, Field, ValidationError

from tempest_fastapi_sdk.genai import GenerationConfig, OllamaEmbedder, OllamaGenerator, StreamTextDelta
from tempest_fastapi_sdk.genai.ollama import DEFAULT_OLLAMA_URL, OllamaError
from tempest_fastapi_sdk.genai.ollama._constants import _THINK_LEVELS, _TRUNCATION_SLACK_TOKENS
from tempest_fastapi_sdk.genai.ollama.schema import _require_every_property
from tempest_fastapi_sdk.utils.retry import RetryPolicy

SERVER: str = "http://ollama.local"
LOGGER: str = "tempest_fastapi_sdk.genai.ollama"


class Line(BaseModel):
    """One line."""

    sku: str
    amount: float = 1.5


class Invoice(BaseModel):
    """An invoice."""

    number: str
    total_cents: int = Field(default=0, ge=0)
    note: str | None = None
    tags: list[str] = Field(default_factory=list)
    lines: list[Line] = Field(default_factory=list)
    main: Line | None = None


INVOICE: str = '{"number": "Ação 7", "total_cents": 990, "note": null, "tags": ["a"], "lines": [{"sku": "x", "amount": 2}], "main": null}'
OVERFLOW: str = json.dumps({"error": {
    "code": 400, "message": "request (18923 tokens) exceeds the available context size (2048 tokens), try increasing it",
    "type": "exceed_context_size_error", "n_prompt_tokens": 18923, "n_ctx": 2048,
}})
CHAT: list[dict[str, Any]] = [{"role": "system", "content": "Você é breve."}, {"role": "user", "content": "O que é Pix?"}]
TOOLS: list[dict[str, Any]] = [{"type": "function", "function": {
    "name": "clock", "description": "Hora atual.", "parameters": {"type": "object", "properties": {"tz": {"type": "string"}}},
}}]
CLOCK: dict[str, Any] = {"function": {"name": "clock", "arguments": {"tz": "America/Fortaleza", "n": 1}}}
CLOCK_ID: dict[str, Any] = {"id": "call_1", "function": {"index": 0, "name": "clock", "arguments": {}}}


def _json(body: Any, status: int = 200) -> dict[str, Any]:
    """Build a reply with a JSON body.

    Args:
        body (Any): The body.
        status (int): The status.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": status, "body": json.dumps(body, ensure_ascii=False)}


def _lines(*lines: Any, end: str = "\n") -> dict[str, Any]:
    """Build an NDJSON reply.

    Args:
        *lines (Any): JSON documents, or text sent as it is.
        end (str): What follows the last line.

    Returns:
        dict[str, Any]: The reply.
    """
    written: list[str] = [line if isinstance(line, str) else json.dumps(line, ensure_ascii=False) for line in lines]
    return {"status": 200, "body": "\n".join(written) + end}


def _said(content: Any, **stats: Any) -> dict[str, Any]:
    """Build a ``/api/chat`` reply.

    Args:
        content (Any): The ``message.content``.
        **stats (Any): More keys of the reply.

    Returns:
        dict[str, Any]: The reply.
    """
    return _json({"model": "m", "message": {"role": "assistant", "content": content}, "done": True, **stats})


OK: dict[str, Any] = _said("Pagamento instantâneo.")
TEXT: dict[str, Any] = _json({"response": "Olá.", "done": True})
INVOICED: dict[str, Any] = _said(INVOICE)
GENERATE: dict[str, Any] = {"call": "generate", "prompt": "Explique Pix."}
TALK: dict[str, Any] = {"call": "chat", "messages": CHAT}
ASK: dict[str, Any] = {"call": "chat_with_tools", "messages": CHAT, "tools": TOOLS}
READ: dict[str, Any] = {"call": "chat_structured", "messages": CHAT}
FILL: dict[str, Any] = {"call": "generate_structured", "prompt": "Nota 7"}
PIECES: dict[str, Any] = {"call": "stream", "prompt": "Oi"}
TALK_PIECES: dict[str, Any] = {"call": "stream_chat", "messages": CHAT}
EVENTS: dict[str, Any] = {"call": "stream_chat_with_tools", "messages": CHAT, "tools": TOOLS}
EMBED: dict[str, Any] = {"call": "embed", "texts": ["um", "dois", "três"]}
FULL: dict[str, Any] = {
    "max_new_tokens": 64, "temperature": 0.5, "top_p": 0.9, "top_k": 40, "repetition_penalty": 1.1,
    "do_sample": True, "seed": 7, "stop": ["###", "fim"],
}
DONE: dict[str, Any] = {"response": "", "done": True, "eval_count": 2}
CHAT_DONE: dict[str, Any] = {"message": {"role": "assistant", "content": ""}, "done": True, "done_reason": "stop"}


def _delta(**message: Any) -> dict[str, Any]:
    """Build a line of a streamed conversation.

    Args:
        **message (Any): The keys of ``message``.

    Returns:
        dict[str, Any]: The line.
    """
    return {"message": {"role": "assistant", **message}, "done": False}


REQUESTS: list[dict[str, Any]] = [
    {"name": "generate", **GENERATE, "replies": [TEXT]},
    {"name": "generate config", **GENERATE, "config": FULL, "replies": [TEXT]},
    {"name": "greedy", **GENERATE, "config": {"do_sample": False}, "replies": [TEXT]},
    {"name": "greedy with a temperature", **GENERATE, "config": {"do_sample": False, "temperature": 0.3}, "replies": [TEXT]},
    {"name": "greedy with a null temperature", **GENERATE, "kwargs": {"do_sample": False, "temperature": None}, "replies": [TEXT]},
    {
        "name": "overrides win", **GENERATE, "config": {"max_new_tokens": 8, "top_k": 3},
        "kwargs": {"max_new_tokens": 9, "mirostat": 2, "top_k": None, "stop": ["x"]}, "replies": [TEXT],
    },
    {
        "name": "every default", **GENERATE,
        "options": {
            "num_ctx": 8192, "options": {"num_thread": 8, "top_k": 1, "temperature": 0.9}, "think": "low", "truncate": False, "keep_alive": "5m",
            "config": {"temperature": 0.1, "max_new_tokens": 10, "stop": ["a"]},
        },
        "config": {"max_new_tokens": 20}, "replies": [TEXT],
    },
    {
        "name": "defaults overridden", **GENERATE, "options": {"num_ctx": 8192, "think": "low", "truncate": False, "keep_alive": 0},
        "kwargs": {"think": False, "truncate": True, "num_ctx": 1024}, "replies": [TEXT],
    },
    {"name": "keep alive seconds", **GENERATE, "options": {"keep_alive": 300}, "replies": [TEXT]},
    {"name": "keep alive forever", **GENERATE, "options": {"keep_alive": -1}, "replies": [TEXT]},
    {"name": "keep alive fraction", **GENERATE, "options": {"keep_alive": 0.5}, "replies": [TEXT]},
    *[{"name": f"think {think}", **GENERATE, "kwargs": {"think": think}, "replies": [TEXT]} for think in (None, True, False, "low", "medium", "high")],
    *[{"name": f"bad think {think!r}", **GENERATE, "kwargs": {"think": think}} for think in ("max", "", "Low", 1, 0.5)],
    *[{"name": f"bad truncate {value!r}", **GENERATE, "kwargs": {"truncate": value}} for value in ("no", 0)],
    {"name": "both bad", **TALK, "kwargs": {"think": "x", "truncate": "y"}},
    *[{"name": f"bad think in {case['call']}", **case, "kwargs": {"think": "x"}} for case in (ASK, READ, FILL, PIECES, TALK_PIECES, EVENTS)],
    {"name": "images", **GENERATE, "kwargs": {"images": ["aGk=", "b2k="]}, "options": {"think": "high"}, "replies": [TEXT]},
    {"name": "no images", **GENERATE, "kwargs": {"images": []}, "replies": [TEXT]},
    {"name": "trailing slash", **GENERATE, "options": {"slashes": "//"}, "replies": [TEXT]},
    {"name": "chat", **TALK, "replies": [OK]},
    {"name": "chat options", **TALK, "config": FULL, "options": {"think": True, "keep_alive": "1h"}, "replies": [OK]},
    {
        "name": "chat history", "call": "chat", "replies": [OK],
        "messages": [
            {"role": "user", "content": "Que horas são?", "images": ["aGk="]},
            {"role": "assistant", "content": "", "tool_calls": [CLOCK, CLOCK_ID]},
            {"role": "tool", "content": "10:00", "tool_name": "clock"},
        ],
    },
    {"name": "tools", **ASK, "options": {"num_ctx": 4096, "think": "medium"}, "replies": [
        _json({"message": {"role": "assistant", "content": "", "thinking": "Preciso da hora.", "tool_calls": [CLOCK, CLOCK_ID]}}),
    ]},
    {"name": "tools unused", **ASK, "replies": [OK]},
    {"name": "no tools", **ASK, "tools": [], "replies": [OK]},
    {"name": "tools without a message", **ASK, "replies": [_json({"done": True})]},
    {"name": "structured chat", **READ, "options": {"num_ctx": 16384}, "config": {"temperature": 0.0}, "replies": [INVOICED]},
    {"name": "structured chat fenced", **READ, "replies": [_said(f"Aqui:\n```json\n{INVOICE}\n```")]},
    {"name": "structured chat empty", **READ, "replies": [_said("")]},
    {"name": "structured chat null", **READ, "replies": [_said(None)]},
    {"name": "structured prose", **READ, "replies": [_said("**Nome:** Ana " + "ç" * 600)]},
    {"name": "structured prose without thinking", **READ, "kwargs": {"think": False}, "replies": [_said("**Nome:** Ana")]},
    {"name": "structured prose, default think", **FILL, "options": {"think": False}, "replies": [_said("**Nome:** Ana")]},
    {"name": "structured invalid", **READ, "replies": [_said('{"number": 7, "total_cents": -1}')]},
    {"name": "structured list", **READ, "replies": [_said("[1]")]},
    {"name": "structured format keyword", **READ, "kwargs": {"format": "json"}},
    {"name": "structured prompt", **FILL, "replies": [INVOICED]},
    {"name": "structured prompt with system", **FILL, "system": "Extraia.", "kwargs": {"max_new_tokens": 9}, "replies": [INVOICED]},
    {"name": "structured prompt with an empty system", **FILL, "system": "", "replies": [INVOICED]},
    {"name": "structured prompt empty", **FILL, "replies": [_said(" \n", eval_count=12)]},
    {"name": "structured prompt empty, uncounted", **FILL, "replies": [_said("")]},
]

ANSWERS: list[dict[str, Any]] = [
    {"name": "no response key", **GENERATE, "replies": [_json({"done": True})]},
    {"name": "null response", **GENERATE, "python_bug": "the text 'None'", "replies": [_json({"response": None})]},
    {"name": "no message", **TALK, "replies": [_json({"done": True})]},
    {"name": "null message", **TALK, "replies": [_json({"message": None})]},
    {"name": "null content", **TALK, "python_bug": "the text 'None'", "replies": [_said(None)]},
    {"name": "thinking stays out", **TALK, "replies": [_json({"message": {"role": "assistant", "content": "391", "thinking": "17 x 23"}})]},
    {"name": "error in a 200", **GENERATE, "replies": [_json({"error": "model 'm' not found"})]},
    {"name": "error in a 200 chat", **TALK, "replies": [_json({"error": {"message": "out of memory"}})]},
    {"name": "error in a 200 with tools", **ASK, "replies": [_json({"error": "runner crashed"})]},
    {"name": "error in a structured 200", **READ, "replies": [_json({"error": "runner crashed"})]},
    {"name": "empty error", **GENERATE, "replies": [_json({"error": "", "response": "ok"})]},
    {"name": "model not found", **TALK, "replies": [_json({"error": "model 'm' not found"}, 404)]},
    {"name": "bad request without a body", **TALK, "replies": [{"status": 400}]},
    {"name": "bad request in html", **TALK, "replies": [{"status": 400, "body": "<html>secret prompt</html>"}]},
    {"name": "bad request, a list", **TALK, "replies": [_json(["x"], 400)]},
    {"name": "bad request, an object", **TALK, "replies": [_json({"error": {"m": 1}}, 400)]},
    {"name": "redirect", **TALK, "replies": [{"status": 302}]},
    *[
        {"name": f"no thinking in {case['call']}", **case, "kwargs": {"think": True}, "replies": [_json({"error": '"m" does not support thinking'}, 400)]}
        for case in (GENERATE, TALK, ASK, READ, FILL, PIECES, TALK_PIECES, EVENTS)
    ],
    *[
        {"name": f"overflow in {case['call']}", **case, "kwargs": {"truncate": False}, "replies": [_json({"error": OVERFLOW}, 400)]}
        for case in (GENERATE, TALK, ASK, READ, FILL, PIECES, TALK_PIECES, EVENTS)
    ],
    *[
        {"name": f"overflow told as {detail}", **TALK, "replies": [_json({"error": detail}, 400)]}
        for detail in (
            "exceed_context_size_error", '{"type": "exceed_context_size_error"}', '{"error": "exceed_context_size_error"}',
            '{"error": {"type": "exceed_context_size_error", "n_ctx": 2048}}',
            '{"error": {"type": "exceed_context_size_error", "message": 5, "n_ctx": true, "n_prompt_tokens": "9"}}',
        )
    ],
    {"name": "retried", **TALK, "replies": [{"status": 503}, {"status": 500}, OK]},
    {"name": "still failing", **TALK, "replies": [_json({"error": "loading"}, 503)] * 3},
    {"name": "stream retried", **PIECES, "replies": [{"status": 503}, _lines({"response": "ok"}, DONE)]},
]

STREAMS: list[dict[str, Any]] = [
    {"name": "stream", **PIECES, "config": {"max_new_tokens": 5}, "options": {"think": False}, "replies": [
        _lines({"response": "O", "done": False}, {"response": "lá", "done": False}, "", "  ", {"response": "", "thinking": "hm"}, DONE),
    ]},
    {"name": "no final newline", **PIECES, "replies": [_lines({"response": "a"}, {"response": "b", "done": True}, end="")]},
    {"name": "carriage returns", **PIECES, "replies": [{"status": 200, "body": '{"response": "a"}\r\n{"response": "b", "done": true}\r\n'}]},
    {"name": "nothing after done", **PIECES, "replies": [_lines({"response": "a", "done": True}, {"response": "b"}, "not json")]},
    {"name": "error in the middle", **PIECES, "replies": [_lines({"response": "a"}, {"error": "runner crashed"}, {"response": "b"})]},
    {"name": "not json in the middle", **PIECES, "replies": [_lines({"response": "a"}, "<html>", DONE)]},
    {"name": "cut json", **PIECES, "replies": [_lines({"response": "a"}, '{"response": "b', end="")]},
    {"name": "ended without done", **PIECES, "python_bug": "an unfinished reply ends as a complete one", "replies": [_lines({"response": "a"})]},
    {"name": "next line character", **PIECES, "python_bug": "a line split inside a string", "replies": [_lines({"response": "a\u0085b"}, DONE)]},
    {"name": "stream model not found", **PIECES, "replies": [_json({"error": "model 'm' not found"}, 404)]},
    {"name": "stream chat", **TALK_PIECES, "options": {"num_ctx": 4096}, "replies": [
        _lines(_delta(content="", thinking="hm"), _delta(content="Pix "), _delta(content=None), _delta(content="é…"), CHAT_DONE),
    ]},
    {"name": "stream chat error", **TALK_PIECES, "replies": [_lines(_delta(content="a"), {"error": "boom"})]},
    {"name": "stream chat null message", **TALK_PIECES, "replies": [_lines({"message": None}, CHAT_DONE)]},
    {"name": "stream tools", **EVENTS, "replies": [
        _lines(_delta(content="Um "), _delta(content="", tool_calls=[CLOCK]), _delta(content="momento", tool_calls=[CLOCK_ID]), CHAT_DONE),
    ]},
    {"name": "stream tools on the last line", **EVENTS, "replies": [
        _lines({"message": {"role": "assistant", "content": "x", "tool_calls": [CLOCK]}, "done": True}),
    ]},
    {"name": "stream tools unused", **EVENTS, "replies": [_lines(_delta(content="oi"), CHAT_DONE)]},
    {"name": "stream tools error", **EVENTS, "replies": [
        _lines(_delta(content="a", tool_calls=[CLOCK]), {"error": "error parsing tool call: raw='{\"tz\": secret', err=unexpected end"}),
    ]},
]

LOADED: list[Any] = [
    None, {"name": "other:1b", "context_length": 512}, {"name": "m:latest", "model": "m:latest", "context_length": 0},
    {"name": "m:latest", "model": "x", "context_length": 4096}, {"name": "m", "context_length": 9},
]
COUNTED: dict[str, Any] = {"prompt_eval_count": 2050, "eval_count": 1}
WARNED: list[dict[str, Any]] = [
    *[
        {"name": f"cut in {case['call']}", **case, "options": {"num_ctx": 4096}, "replies": [reply]}
        for case, reply in (
            (GENERATE, _json({"response": "ok", **COUNTED})), (TALK, _said("ok", **COUNTED)), (ASK, _said("ok", **COUNTED)),
            (READ, _said(INVOICE, **COUNTED)), (FILL, _said(INVOICE, **COUNTED)), (PIECES, _lines({"response": "ok"}, {**DONE, **COUNTED})),
            (TALK_PIECES, _lines(_delta(content="ok"), {**CHAT_DONE, **COUNTED})), (EVENTS, _lines(_delta(content="ok", tool_calls=[CLOCK]), {**CHAT_DONE, **COUNTED})),
        )
    ],
    {"name": "window of the call", **TALK, "options": {"num_ctx": 512}, "kwargs": {"num_ctx": 4096}, "replies": [_said("ok", **COUNTED)]},
    {"name": "window of the loaded model", **TALK, "replies": [_said("ok", **COUNTED), _json({"models": LOADED})]},
    {"name": "window of the loaded model, streamed", **PIECES, "replies": [_lines({**DONE, **COUNTED, "response": "x"}), _json({"models": LOADED})]},
    *[
        {"name": f"lookup answered {reply}", **TALK, "replies": [_said("ok", **COUNTED), reply]}
        for reply in (
            {"status": 404}, {"status": 200, "body": "no"}, _json([]), _json({}), _json({"models": {}}), _json({"models": [{"name": "m", "context_length": "4096"}]}),
        )
    ],
    {"name": "invalid window", **TALK, "options": {"options": {"num_ctx": -1}}, "replies": [_said("ok", **COUNTED), _json({"models": LOADED})]},
    *[
        {"name": f"count {count!r}", **TALK, "replies": [_said("ok", prompt_eval_count=count)]} for count in (None, 0, "2050")
    ],
]

EMBEDDINGS: list[dict[str, Any]] = [
    {"name": "embed", **EMBED, "replies": [_json({"embeddings": [[1, 0.5], [0.1, 1e-9], [-3.25, 0]]})]},
    {"name": "embed in batches", **EMBED, "kwargs": {"batch_size": 2}, "options": {"keep_alive": "10m"}, "replies": [
        _json({"embeddings": [[1.0], [2.0]]}), _json({"embeddings": [[3.0]]}),
    ]},
    {"name": "embed many", "call": "embed", "texts": [str(n) for n in range(33)], "replies": [
        _json({"embeddings": [[n] for n in range(32)]}), _json({"embeddings": [[32]]}),
    ]},
    {"name": "embed nothing", "call": "embed", "texts": []},
    {"name": "embed query", **EMBED, "call": "embed_query", "options": {"query_prefix": "search_query: ", "passage_prefix": "search_document: "}, "replies": [
        _json({"embeddings": [[1], [2], [3]]}),
    ]},
    {"name": "embed passages", **EMBED, "call": "embed_passages", "options": {"query_prefix": "search_query: ", "passage_prefix": "search_document: "},
     "kwargs": {"batch_size": 1}, "replies": [_json({"embeddings": [[n]]}) for n in range(3)]},
    {"name": "embed ignores the prefixes", **EMBED, "options": {"query_prefix": "q ", "passage_prefix": "p "}, "replies": [_json({"embeddings": [[1], [2], [3]]})]},
    {"name": "embed error", **EMBED, "replies": [_json({"error": "model 'm' not found"})]},
    {"name": "embed not found", **EMBED, "replies": [_json({"error": "model 'm' not found"}, 404)]},
    {"name": "embed error in the second batch", **EMBED, "kwargs": {"batch_size": 2}, "replies": [_json({"embeddings": [[1.0], [2.0]]}), _json({"error": "x"})]},
    {"name": "embed too few", **EMBED, "python_bug": "fewer vectors than texts", "replies": [_json({"embeddings": [[1.0]]})]},
    {"name": "embed null", **EMBED, "python_bug": "fewer vectors than texts", "replies": [_json({"embeddings": None})]},
]


def _daemon(replies: list[dict[str, Any]], sent: list[Any]) -> httpx.MockTransport:
    """Build a daemon that answers ``replies`` in order.

    Args:
        replies (list[dict[str, Any]]): The replies.
        sent (list[Any]): Receives every request.

    Returns:
        httpx.MockTransport: The transport.
    """
    left: list[dict[str, Any]] = list(replies)

    def answer(request: httpx.Request) -> httpx.Response:
        """Record a request and answer the next reply.

        Args:
            request (httpx.Request): What the backend sent.

        Returns:
            httpx.Response: The scripted reply.
        """
        sent.append([request.method, request.url.path, request.headers.get("content-type"), request.content.decode()])
        reply: dict[str, Any] = left.pop(0)
        return httpx.Response(reply["status"], content=reply.get("body", "").encode())

    return httpx.MockTransport(answer)


def _backend(options: dict[str, Any], transport: httpx.MockTransport, kind: type[Any] = OllamaGenerator, **extra: Any) -> Any:
    """Build a backend on a scripted daemon, without waiting between retries.

    Args:
        options (dict[str, Any]): The case's constructor arguments.
        transport (httpx.MockTransport): The daemon.
        kind (type[Any]): The class.
        **extra (Any): More constructor arguments.

    Returns:
        Any: The backend.
    """
    given: dict[str, Any] = dict(options)
    slashes: str = given.pop("slashes", "")
    if "config" in given:
        given["config"] = GenerationConfig(**given["config"])
    policy: RetryPolicy = RetryPolicy(backoff_initial_seconds=0.0, retry_on_read_timeout=False)
    return kind("m", base_url=SERVER + slashes, transport=transport, retry_policy=policy, **given, **extra)


def _failure(error: Exception) -> dict[str, Any]:
    """Describe an exception.

    Args:
        error (Exception): What was raised.

    Returns:
        dict[str, Any]: Its type, its message and its attributes.
    """
    found: dict[str, Any] = {"type": type(error).__name__, "message": str(error)}
    if isinstance(error, httpx.HTTPStatusError):
        return {"type": "HTTPStatusError", "status": error.response.status_code}
    if isinstance(error, ValidationError):
        return {"type": "ValidationError", "errors": [[list(item["loc"]), item["type"]] for item in error.errors()]}
    if isinstance(error, OllamaError):
        names: tuple[str, ...] = ("detail", "prompt_tokens", "context_window", "content", "think")
        found.update({name: getattr(error, name) for name in names if hasattr(error, name)})
    return found


async def _answer(backend: Any, case: dict[str, Any], pieces: list[Any]) -> Any:
    """Run the method a case names.

    Args:
        backend (Any): The backend.
        case (dict[str, Any]): The case.
        pieces (list[Any]): Receives the pieces of a stream.

    Returns:
        Any: What it answered, as JSON.
    """
    name: str = case["call"]
    kwargs: dict[str, Any] = dict(case.get("kwargs", {}))
    if "config" in case:
        kwargs["config"] = GenerationConfig(**case["config"])
    if "system" in case:
        kwargs["system"] = case["system"]
    subject: Any = case.get("texts", case.get("messages", case.get("prompt")))
    if name.startswith("stream"):
        given: tuple[Any, ...] = (subject, case["tools"]) if "tools" in case else (subject,)
        async for piece in getattr(backend, name)(*given, **kwargs):
            if isinstance(piece, str):
                pieces.append(piece)
            else:
                pieces.append({"text": piece.text} if isinstance(piece, StreamTextDelta) else {"calls": piece.calls})
        return None
    if name.endswith("structured"):
        return (await getattr(backend, name)(subject, Invoice, **kwargs)).model_dump(mode="json")
    if name == "chat_with_tools":
        return await backend.chat_with_tools(subject, case["tools"], **kwargs)
    return await getattr(backend, name)(subject, **kwargs)


class _Warnings(logging.Handler):
    """Keeps the warnings of the backend's logger."""

    def __init__(self) -> None:
        """Start with none."""
        super().__init__(logging.WARNING)
        self.kept: list[Any] = []

    def emit(self, record: logging.LogRecord) -> None:
        """Keep a record.

        Args:
            record (logging.LogRecord): The record.
        """
        fields: dict[str, Any] = {name: getattr(record, name) for name in ("model", "prompt_eval_count", "num_ctx")}
        self.kept.append({"message": record.getMessage(), **fields})


async def _call(case: dict[str, Any]) -> dict[str, Any]:
    """Run one case.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, the requests, the answer or the error, the
        pieces of a stream and the warnings.
    """
    sent: list[Any] = []
    pieces: list[Any] = []
    result: dict[str, Any] = {}
    kind: type[Any] = OllamaEmbedder if case["call"].startswith("embed") else OllamaGenerator
    backend: Any = _backend(case.get("options", {}), _daemon(case.get("replies", []), sent), kind)
    handler: _Warnings = _Warnings()
    logger: logging.Logger = logging.getLogger(LOGGER)
    logger.addHandler(handler)
    try:
        result["ok"] = await _answer(backend, case, pieces)
    except (OllamaError, httpx.HTTPError, ValueError, TypeError) as error:
        result["error"] = _failure(error)
    finally:
        logger.removeHandler(handler)
        await backend.aclose()
    if case["call"].startswith("stream"):
        result["pieces"] = pieces
    if handler.kept:
        result["warnings"] = handler.kept
    return {**case, "sent": sent, **result}


def _refused() -> list[Any]:
    """Collect the refusals of the constructor.

    Returns:
        list[Any]: ``[arguments, message]`` per case.
    """
    found: list[Any] = []
    for arguments in ({"num_ctx": 4096, "options": {"num_ctx": 2048}}, {"num_ctx": 4096, "options": {"num_ctx": None}}):
        try:
            OllamaGenerator("m", **arguments)
        except ValueError as error:
            found.append([arguments, str(error)])
    return found


async def _bands() -> list[Any]:
    """Find which counts warn.

    Returns:
        list[Any]: ``[window, count, warned]`` per case.
    """
    found: list[Any] = []
    for window, counts in ((4096, (1, 2047, 2048, 2050, 2064, 2065, 4095, 4096, 5000)), (3, (1, 2, 3)), (1, (1,)), (40, (19, 20, 36, 37, 40))):
        for count in counts:
            case: dict[str, Any] = {**TALK, "options": {"num_ctx": window}, "replies": [_said("ok", prompt_eval_count=count)]}
            found.append([window, count, "warnings" in await _call(case)])
    return found


class _Cache:
    """A cache that keeps what was stored, in order."""

    def __init__(self) -> None:
        """Start empty."""
        self.stored: dict[str, str] = {}

    def get(self, key: str) -> str | None:
        """Read an entry.

        Args:
            key (str): The key.

        Returns:
            str | None: The completion.
        """
        return self.stored.get(key)

    def set(self, key: str, value: str) -> None:
        """Store an entry.

        Args:
            key (str): The key.
            value (str): The completion.
        """
        self.stored[key] = value


CACHED: list[dict[str, Any]] = [
    {"name": "sampled", **GENERATE},
    {"name": "greedy", **GENERATE, "config": {"temperature": 0.0}},
    {"name": "greedy by flag", **GENERATE, "kwargs": {"do_sample": False}},
    {"name": "integer temperature", **GENERATE, "kwargs": {"temperature": 0}},
    {"name": "greedy taken back", **GENERATE, "config": {"temperature": 0.0}, "kwargs": {"temperature": None}},
    {"name": "defaults", **GENERATE, "options": {
        "config": {"temperature": 0.0, "stop": ["fim"]}, "num_ctx": 4096, "options": {"num_thread": 2}, "think": "low", "truncate": False,
    }, "config": {"seed": 3, "top_p": 0.1}},
    {"name": "think and truncate of the call", **GENERATE, "options": {"think": "low"}, "kwargs": {"temperature": 0, "think": False, "truncate": True}},
    {"name": "images", **GENERATE, "kwargs": {"temperature": 0, "images": ["aGk="]}},
    {"name": "chat", **TALK, "kwargs": {"temperature": 0}},
    {"name": "chat with a call", "call": "chat", "kwargs": {"temperature": 0}, "messages": [
        *CHAT, {"role": "assistant", "content": "", "tool_calls": [CLOCK]}, {"role": "tool", "content": "10:00", "tool_name": "clock"},
    ]},
]


async def _cached(case: dict[str, Any]) -> dict[str, Any]:
    """Run a call twice over one cache.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, the entries stored and how many requests
        went out.
    """
    sent: list[Any] = []
    cache: _Cache = _Cache()
    reply: dict[str, Any] = OK if case["call"] == "chat" else TEXT
    backend: Any = _backend(case.get("options", {}), _daemon([reply] * 2, sent), generation_cache=cache)
    answers: list[Any] = [await _answer(backend, case, []) for _ in range(2)]
    await backend.aclose()
    return {**case, "reply": reply, "answers": answers, "stored": cache.stored, "requests": len(sent)}


async def _attempts() -> dict[str, int]:
    """Count the requests of a read that times out.

    Returns:
        dict[str, int]: The requests by call.
    """
    found: dict[str, int] = {}
    for name, kind, extra in (
        ("generate", OllamaGenerator, {}), ("embed", OllamaEmbedder, {}),
        ("retrying", OllamaGenerator, {"retry_policy": RetryPolicy(backoff_initial_seconds=0.0)}),
    ):
        sent: list[Any] = []

        def give_up(request: httpx.Request, sent: list[Any] = sent) -> httpx.Response:
            """Time out.

            Args:
                request (httpx.Request): What was sent.
                sent (list[Any]): Receives the request.

            Returns:
                httpx.Response: Never.

            Raises:
                httpx.ReadTimeout: Always.
            """
            sent.append(request)
            raise httpx.ReadTimeout("slow", request=request)

        backend: Any = kind("m", transport=httpx.MockTransport(give_up), **extra)
        try:
            await (backend.embed(["x"]) if name == "embed" else backend.generate("x"))
        except httpx.ReadTimeout:
            found[name] = len(sent)
    return found


SCHEMAS: list[dict[str, Any]] = [
    {"type": "string"},
    {"type": "object", "properties": {}},
    {"required": ["a"], "type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "object", "properties": {"c": {}}}}},
    {"type": "object", "properties": {"properties": {"type": "object", "properties": {"x": {}}}, "required": {"type": "string"}, "odd": True}},
    {
        "$defs": {"D": {"properties": {"d": {}}}}, "definitions": {"E": {"properties": {"e": {}}}, "n": 1},
        **{word: [{"properties": {word: {}}}, 1] for word in ("anyOf", "allOf", "oneOf", "prefixItems")},
        **{word: {"properties": {word: {}}} for word in ("items", "additionalProperties", "not")},
    },
    {"additionalProperties": False, "items": [{"properties": {"a": {}}}], "enum": [{"properties": {"a": {}}}]},
]


def _defaults(kind: type[Any]) -> dict[str, Any]:
    """Read the default arguments of a class.

    Args:
        kind (type[Any]): The class.

    Returns:
        dict[str, Any]: The defaults by name.
    """
    parameters: dict[str, inspect.Parameter] = dict(inspect.signature(kind.__init__).parameters)
    return {name: item.default for name, item in parameters.items() if item.default is not inspect.Parameter.empty}


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    cases: list[dict[str, Any]] = [*REQUESTS, *ANSWERS, *STREAMS, *WARNED, *EMBEDDINGS]
    policy: RetryPolicy = OllamaGenerator("m")._http().retry_policy
    return {
        "defaults": {
            "url": DEFAULT_OLLAMA_URL,
            "slack": _TRUNCATION_SLACK_TOKENS,
            "think_levels": sorted(_THINK_LEVELS),
            "generator": _defaults(OllamaGenerator),
            "embedder": _defaults(OllamaEmbedder),
            "batch_size": inspect.signature(OllamaEmbedder.embed).parameters["batch_size"].default,
            "retry_on_read_timeout": policy.retry_on_read_timeout,
        },
        "refused": _refused(),
        "calls": [await _call(case) for case in cases],
        "bands": await _bands(),
        "cache": [await _cached(case) for case in CACHED],
        "attempts": await _attempts(),
        "schemas": [[json.dumps(schema), json.dumps(_require_every_property(schema))] for schema in SCHEMAS],
    }


def record_genai_ollama() -> dict[str, Any]:
    """Record the Ollama backend.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())


if __name__ == "__main__":
    print(json.dumps(record_genai_ollama(), ensure_ascii=False, indent=2))
