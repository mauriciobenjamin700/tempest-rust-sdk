"""Record the Python hosted generation providers for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai_hosted.json``. Sections:

- ``constants``: the URLs, models, tables and prefixes.
- ``resolved`` / ``documents``: ``resolve_provider`` and
  ``supports_documents``.
- ``translated``: messages, parts, tools and usage in the Anthropic shape.
- ``built``: what ``hosted_generator`` configures for each provider.
- ``calls``: every call against a scripted transport, with the requests it
  sent and what it answered.
- ``settings``: the generators built from ``HostedGenAISettings``.
- ``spans``: what the Anthropic generator exports.

No request leaves the process: the HTTP client runs on a ``MockTransport``.
"""

import asyncio
import json
from collections.abc import Callable
from typing import Any

import httpx
from opentelemetry import trace
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from pydantic import BaseModel, Field

from tempest_fastapi_sdk.genai import anthropic, openai_compat, providers
from tempest_fastapi_sdk.genai.hosted import HostedAPIError
from tempest_fastapi_sdk.genai.schemas import GenerationConfig
from tempest_fastapi_sdk.genai.tool_streaming import StreamTextDelta
from tempest_fastapi_sdk.settings import HostedGenAISettings
from tempest_fastapi_sdk.utils.retry import RetryPolicy

KEY: str = "test-key"
SERVER: str = "http://hosted.local"
SENT_HEADERS: tuple[str, ...] = ("authorization", "x-api-key", "anthropic-version", "content-type", "x-extra")


class Line(BaseModel):
    """One line."""

    sku: str = Field(min_length=2, max_length=8)
    amount: float = Field(gt=0, le=10.5)


class Ação(BaseModel):
    """A schema whose name the wire does not take."""

    nome: str = Field(description="O nome, com acento: é")


SCHEMAS: dict[str, type[BaseModel]] = {"Line": Line, "Ação": Ação}

PNG: str = "data:image/png;base64,iVBORw0="
PDF: str = "data:application/pdf;base64,JVBERi0="
ASK: list[dict[str, Any]] = [{"role": "system", "content": "Be brief."}, {"role": "user", "content": "Olá, ção?"}]
TOOL: dict[str, Any] = {
    "type": "function",
    "function": {
        "name": "weather",
        "description": "The weather.",
        "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]},
    },
}


def _image(url: Any) -> dict[str, Any]:
    """Build an ``image_url`` part.

    Args:
        url (Any): The URL.

    Returns:
        dict[str, Any]: The part.
    """
    return {"type": "image_url", "image_url": {"url": url}}


def _file(**file: Any) -> dict[str, Any]:
    """Build a ``file`` part.

    Args:
        **file (Any): Its fields.

    Returns:
        dict[str, Any]: The part.
    """
    return {"type": "file", "file": file}


def _call(arguments: Any, **changes: Any) -> dict[str, Any]:
    """Build a tool call.

    Args:
        arguments (Any): The arguments.
        **changes (Any): Keys put before the function, the order the Rust
            port writes them in.

    Returns:
        dict[str, Any]: The call.
    """
    return {**changes, "function": {"name": "weather", "arguments": arguments}}


HISTORY: list[dict[str, Any]] = [
    {"role": "user", "content": "weather?"},
    {"role": "assistant", "content": "", "tool_calls": [_call({"city": "São Paulo"}, id="a", type="function")]},
    {"role": "tool", "content": "sunny", "tool_call_id": "a", "name": "weather"},
    {"role": "assistant", "content": "And", "tool_calls": [_call('{"city": "X"}'), _call({}, id="b")]},
    {"role": "tool", "content": "rain"},
]

CONVERSATIONS: list[list[dict[str, Any]]] = [
    ASK,
    [],
    [{"role": "system", "content": ""}, {"role": "user", "content": "x"}],
    [{"role": "system", "content": "a"}, {"role": "user", "content": "x"}, {"role": "system", "content": "b"}],
    HISTORY,
    [
        {"role": "assistant", "content": "", "tool_calls": [_call("{", id="1"), _call("[1]", id="2"), _call(" ", id="")]},
        {"role": "tool", "tool_call_id": "2", "content": "two"},
        {"role": "tool", "content": "one"},
        {"role": "tool", "content": "three"},
        {"role": "tool", "content": "nobody asked"},
        {"role": "user", "content": "ok"},
        {"role": "tool", "tool_call_id": "z", "content": [{"type": "text", "text": "p"}, {"type": "text", "text": "q"}]},
    ],
    [{"role": "user", "content": [{"type": "text", "text": "look"}, _image(PNG), _image("https://x.example.com/a.png")]}],
    [{"role": "user", "content": [{"type": "text", "text": "read"}, _file(filename="nf.pdf", file_data=PDF)]}],
    [{"role": "user", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b", "cache_control": {}}]}],
    [{"role": "user", "content": [{"text": "no type"}, {"type": "text", "text": "b"}]}],
    [{"role": "user", "content": [{"type": "image_url", "image_url": PNG}]}],
    [{"role": "user", "content": [_image("")]}],
    [{"role": "user", "content": [_image("data:image/png,abc")]}],
    [{"role": "user", "content": [_image("data:image/png;charset=x;base64,abc")]}],
    [{"role": "user", "content": [_image("data:image/png;base64,")]}],
    [{"role": "user", "content": [_file(file_id="f1")]}],
    [{"role": "user", "content": [_file(file_data="https://x.example.com/a.pdf")]}],
    [{"role": "user", "content": [_file(file_data="data:application/pdf;base64")]}],
]

TOOLS: list[dict[str, Any]] = [
    TOOL,
    TOOL["function"],
    {"name": "kept", "input_schema": {"type": "object"}, "cache_control": {"type": "ephemeral"}},
    {"type": "function", "function": {"name": "bare", "description": "", "parameters": {}}},
    {},
]

USAGES: list[Any] = [
    None,
    {},
    [],
    {"input_tokens": 3, "output_tokens": 4},
    {
        "input_tokens": 3, "output_tokens": 4, "cache_creation_input_tokens": 5, "cache_read_input_tokens": 6,
        "service_tier": "standard",
    },
    {"input_tokens": None, "output_tokens": 2, "cache_read_input_tokens": None},
]


def _json(payload: Any, status: int = 200, **headers: str) -> dict[str, Any]:
    """Build a scripted JSON reply.

    Args:
        payload (Any): The body.
        status (int): The status.
        **headers (str): Headers, with ``_`` for ``-``.

    Returns:
        dict[str, Any]: The reply.
    """
    return {
        "status": status,
        "body": json.dumps(payload),
        "headers": {name.replace("_", "-"): value for name, value in headers.items()},
    }


def _sse(*events: Any, tail: str = "data: [DONE]\n\n") -> dict[str, Any]:
    """Build a scripted event stream.

    Args:
        *events (Any): The payloads; a string goes as it is.
        tail (str): What closes the stream.

    Returns:
        dict[str, Any]: The reply.
    """
    lines = [event if isinstance(event, str) else f"data: {json.dumps(event, ensure_ascii=False)}\n\n" for event in events]
    return {"status": 200, "body": "".join(lines) + tail, "headers": {"content-type": "text/event-stream"}}


def _reply(content: Any = "Oi!", finish: Any = "stop", **message: Any) -> dict[str, Any]:
    """Build an ``OpenAI`` completion.

    Args:
        content (Any): The text.
        finish (Any): The ``finish_reason``.
        **message (Any): More fields of the message.

    Returns:
        dict[str, Any]: The scripted reply.
    """
    return _json({
        "id": "c1",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content, **message}, "finish_reason": finish}],
        "usage": {"prompt_tokens": 9, "completion_tokens": 2, "total_tokens": 11, "prompt_tokens_details": {"cached_tokens": 4}},
    })


def _delta(**delta: Any) -> dict[str, Any]:
    """Build an ``OpenAI`` chunk.

    Args:
        **delta (Any): The fields of the delta.

    Returns:
        dict[str, Any]: The chunk.
    """
    return {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]}


def _piece(**function: Any) -> dict[str, Any]:
    """Build a tool-call fragment.

    Args:
        **function (Any): ``index``, ``id``, ``type`` or fields of ``function``.

    Returns:
        dict[str, Any]: The fragment.
    """
    outer = {name: function.pop(name) for name in ("index", "id", "type") if name in function}
    return {**outer, "function": function}


def _message(*blocks: dict[str, Any], stop: Any = "end_turn", **changes: Any) -> dict[str, Any]:
    """Build an Anthropic message.

    Args:
        *blocks (dict[str, Any]): The content.
        stop (Any): The ``stop_reason``.
        **changes (Any): Fields replaced.

    Returns:
        dict[str, Any]: The scripted reply.
    """
    usage = {"input_tokens": 9, "output_tokens": 2, "cache_read_input_tokens": 4}
    return _json({"type": "message", "content": list(blocks), "stop_reason": stop, "usage": usage, **changes})


def _text(text: str) -> dict[str, Any]:
    """Build an Anthropic text block.

    Args:
        text (str): The text.

    Returns:
        dict[str, Any]: The block.
    """
    return {"type": "text", "text": text}


def _typed(kind: str, **fields: Any) -> str:
    """Build an Anthropic event, with its ``event:`` line.

    Args:
        kind (str): The type.
        **fields (Any): The fields.

    Returns:
        str: The lines.
    """
    return f"event: {kind}\ndata: {json.dumps({'type': kind, **fields}, ensure_ascii=False)}\n\n"


def _chunk(kind: str, **fields: Any) -> str:
    """Build an Anthropic ``content_block_delta``.

    Args:
        kind (str): The type of the delta.
        **fields (Any): Its fields.

    Returns:
        str: The lines.
    """
    return _typed("content_block_delta", index=0, delta={"type": kind, **fields})


LINE: str = '{"sku": "ab", "amount": 2.5}'
CONFIG: dict[str, Any] = {
    "max_new_tokens": 50, "temperature": 0.5, "top_p": 0.9, "top_k": 5, "repetition_penalty": 1.1,
    "do_sample": True, "seed": 7, "stop": ["END"],
}
ERROR_BODY: dict[str, Any] = {"error": {"message": "slow down", "type": "rate_limit_error", "code": "x"}}
NO_RETRY: dict[str, Any] = {"max_attempts": 1}

OPENAI_CALLS: list[dict[str, Any]] = [
    {"name": "chat", "call": "chat", "messages": ASK, "replies": [_reply()]},
    {"name": "generate", "call": "generate", "prompt": "Olá", "replies": [_reply()]},
    {"name": "generate with system", "call": "generate_with_usage", "prompt": "x", "system": "S", "replies": [_reply()]},
    {"name": "generate, empty system", "call": "generate_with_usage", "prompt": "x", "system": "", "replies": [_reply()]},
    {"name": "every parameter", "call": "chat_with_usage", "messages": ASK, "config": CONFIG, "replies": [_reply()]},
    {
        "name": "overrides win", "call": "chat", "messages": ASK, "config": CONFIG,
        "kwargs": {"temperature": 0.1, "seed": None, "logit_bias": {"5": 1}, "top_k": 3, "stop": []},
        "replies": [_reply()],
    },
    {"name": "greedy", "call": "chat", "messages": ASK, "config": {"do_sample": False}, "replies": [_reply()]},
    {
        "name": "greedy with a temperature", "call": "chat", "messages": ASK,
        "config": {"do_sample": False, "temperature": 0.7}, "replies": [_reply()],
    },
    {
        "name": "forwarded", "call": "chat", "messages": ASK, "config": CONFIG,
        "options": {"forward_params": ["top_k", "do_sample"]}, "replies": [_reply()],
    },
    {
        "name": "extras", "call": "chat", "messages": ASK, "config": {"temperature": 0.2},
        "options": {
            "extra_body": {"temperature": 0.9, "model": "no", "user": "u1"},
            "extra_headers": {"X-Extra": "1", "Authorization": "no"},
            "max_tokens_field": "max_completion_tokens",
        },
        "kwargs": {"max_new_tokens": 5}, "replies": [_reply()],
    },
    {"name": "history", "call": "chat", "messages": HISTORY, "replies": [_reply()]},
    {"name": "reserved", "call": "chat", "messages": ASK, "kwargs": {"stream": True, "model": "x", "seed": 1}},
    {
        "name": "document refused", "call": "chat", "options": {"provider": "google", "accepts_documents": False},
        "messages": [{"role": "user", "content": [_file(filename="a.pdf", file_data=PDF)]}],
    },
    {
        "name": "document", "call": "chat", "replies": [_reply()],
        "messages": [{"role": "user", "content": [_file(filename="a.pdf", file_data=PDF), _image(PNG)]}],
    },
    {"name": "no choices", "call": "chat_with_usage", "messages": ASK, "replies": [_json({"choices": []})]},
    {"name": "empty object", "call": "chat_with_usage", "messages": ASK, "replies": [_json({})]},
    {"name": "null content", "call": "chat", "messages": ASK, "replies": [_reply(None)]},
    {
        "name": "tools", "call": "chat_with_tools", "messages": ASK, "tools": [TOOL],
        "replies": [_reply(
            None, "tool_calls", reasoning_content="hm",
            tool_calls=[{"id": "c1", "type": "function", "function": {"name": "weather", "arguments": '{"city":"X"}'}}],
        )],
    },
    {"name": "no tools", "call": "chat_with_tools", "messages": ASK, "tools": [], "replies": [_reply("done")]},
    {"name": "tools, no choices", "call": "chat_with_tools", "messages": ASK, "tools": [TOOL], "replies": [_json({})]},
    {"name": "structured", "call": "chat_structured", "schema": "Line", "messages": ASK, "replies": [_reply(LINE)]},
    {"name": "structured, odd name", "call": "chat_structured", "schema": "Ação", "messages": ASK, "replies": [_reply('{"nome": "é"}')]},
    {
        "name": "structured, json object", "call": "chat_structured", "schema": "Ação", "messages": ASK,
        "options": {"structured_output": "json_object"}, "replies": [_reply('{"nome": "é"}')],
    },
    {
        "name": "structured, conflict", "call": "chat_structured", "schema": "Line", "messages": ASK,
        "kwargs": {"response_format": {}},
    },
    {
        "name": "complete", "call": "complete_structured", "schema": "Line", "messages": ASK, "effort": "xhigh",
        "max_tokens": 77, "config": {"max_new_tokens": 5}, "cache_system": True, "replies": [_reply(LINE)],
    },
    {
        "name": "complete, translated effort", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "effort": "max", "options": {"effort_values": {"max": "high"}}, "replies": [_reply(LINE, "length")],
    },
    {
        "name": "complete, no effort field", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "effort": "max", "options": {"effort_field": None}, "replies": [_reply("not json", None)],
    },
    {
        "name": "complete, not a line", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "replies": [_reply('{"sku": "a", "amount": 1}')],
    },
    {
        "name": "complete, refusal", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "replies": [_reply(None, "stop", refusal="no")],
    },
    {
        "name": "complete, filtered", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "replies": [_reply("", "content_filter")],
    },
    {
        "name": "complete, unknown stop", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "replies": [_reply('{"sku": "a", "amount": 1}', "paused")],
    },
    {
        "name": "complete, conflict", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "kwargs": {"response_format": {}},
    },
    {
        "name": "retried", "call": "chat", "messages": ASK,
        "replies": [_json(ERROR_BODY, 429), _json({}, 503), _reply()],
    },
    {
        "name": "rate limited", "call": "chat", "messages": ASK, "retry": NO_RETRY, "options": {"provider": "openai"},
        "replies": [_json(ERROR_BODY, 429, retry_after="3", x_request_id="r1")],
    },
    {"name": "refused key", "call": "chat", "messages": ASK, "replies": [_json({"error": {"message": "bad key"}}, 401)]},
    {"name": "bad request", "call": "chat", "messages": ASK, "replies": [_json(ERROR_BODY, 400)]},
    {
        "name": "stream", "call": "stream_chat", "messages": ASK, "config": {"temperature": 0.2},
        "replies": [_sse(
            _delta(role="assistant", content=""), ": keep-alive\n\n", _delta(content="Olá"), _delta(content=", ção"),
            "data: not json\n\n", _delta(content=None), {"choices": [], "usage": {"total_tokens": 3}},
        )],
    },
    {"name": "stream prompt", "call": "stream", "prompt": "x", "replies": [_sse(_delta(content="a"), tail="")]},
    {"name": "stream, crlf", "call": "stream", "prompt": "x", "replies": [
        _sse('data:{"choices":[{"delta":{"content":"a"}}]}\r\n\r\n', 'data: {"choices":[{"delta":{"content":"b"}}]}', tail=""),
    ]},
    {"name": "stream, empty", "call": "stream", "prompt": "x", "replies": [_sse()]},
    {"name": "stream, reserved", "call": "stream", "prompt": "x", "kwargs": {"model": "y"}},
    {
        "name": "stream, refused", "call": "stream", "prompt": "x", "retry": NO_RETRY,
        "replies": [_json(ERROR_BODY, 429, retry_after="2")],
    },
    {
        "name": "stream, retried on open", "call": "stream", "prompt": "x",
        "replies": [_json({}, 503), _sse(_delta(content="a"))],
    },
    {
        "name": "stream tools", "call": "stream_chat_with_tools", "messages": ASK, "tools": [TOOL],
        "replies": [_sse(
            _delta(content="Let me"),
            _delta(tool_calls=[_piece(index=1, id="b", type="function", name="weather", arguments="")]),
            _delta(tool_calls=[_piece(index=0, id="a", name="wea", arguments='{"ci')]),
            _delta(tool_calls=[_piece(index=0, id="", name="ther", arguments='ty": "ção"}')]),
            _delta(tool_calls=[_piece(index=1, name=None, arguments={"city": "ção"})], content=" see"),
            {"choices": [{"delta": {}, "finish_reason": "tool_calls"}]},
            {"choices": [], "usage": {"total_tokens": 3}},
        )],
    },
    {
        "name": "stream tools, no index", "call": "stream_chat_with_tools", "messages": ASK, "tools": [TOOL],
        "replies": [_sse(
            _delta(tool_calls=[_piece(id="a", name="x", arguments="{}")]),
            _delta(tool_calls=[_piece(id="b", name="y", arguments="{}")]),
        )],
    },
    {
        "name": "stream tools, none called", "call": "stream_chat_with_tools", "messages": ASK, "tools": [],
        "replies": [_sse(_delta(content="a"))],
    },
]

ANTHROPIC_CALLS: list[dict[str, Any]] = [
    {"name": "chat", "call": "chat_with_usage", "messages": ASK, "replies": [_message(_text("O"), {"type": "thinking"}, _text("i"))]},
    {"name": "generate", "call": "generate", "prompt": "Olá", "replies": [_message(_text("Oi"))]},
    {"name": "generate with system", "call": "generate_with_usage", "prompt": "x", "system": "S", "replies": [_message()]},
    {"name": "every parameter", "call": "chat", "messages": ASK, "config": CONFIG, "replies": [_message()]},
    {
        "name": "layers", "call": "chat", "messages": ASK, "config": {"temperature": 0.5},
        "options": {
            "config": {"temperature": 0.9, "top_k": 4, "max_new_tokens": 11}, "max_tokens": 99,
            "extra_body": {"metadata": {"user_id": "u"}, "max_tokens": 1}, "anthropic_version": "2024-01-01",
            "extra_headers": {"X-Extra": "1", "x-api-key": "no", "anthropic-version": "no"},
        },
        "kwargs": {"top_k": 2, "stop": "", "seed": 1, "thinking": {"type": "adaptive"}}, "replies": [_message()],
    },
    {"name": "history", "call": "chat", "messages": HISTORY, "replies": [_message()]},
    {"name": "reserved", "call": "chat", "messages": ASK, "kwargs": {"tools": [], "system": "x", "stream": True}},
    {"name": "bad image", "call": "chat", "messages": [{"role": "user", "content": [_image("")]}]},
    {"name": "no usage", "call": "chat_with_usage", "messages": ASK, "replies": [_message(_text("x"), usage=None)]},
    {
        "name": "tools", "call": "chat_with_tools", "messages": ASK, "tools": [TOOL],
        "replies": [_message(
            _text("Let me"), {"type": "tool_use", "id": "t1", "name": "weather", "input": {"city": "ção"}},
            {"type": "tool_use", "name": "odd", "input": '{"a": 1}'}, {"type": "tool_use", "id": "t3", "name": "none"},
            stop="tool_use",
        )],
    },
    {"name": "no tools", "call": "chat_with_tools", "messages": ASK, "tools": [], "replies": [_message(_text("done"))]},
    {"name": "structured", "call": "chat_structured", "schema": "Line", "messages": ASK, "replies": [_message(_text(LINE))]},
    {
        "name": "structured, conflict", "call": "chat_structured", "schema": "Line", "messages": ASK,
        "kwargs": {"output_config": {}},
    },
    {
        "name": "complete", "call": "complete_structured", "schema": "Line", "messages": ASK, "effort": "xhigh",
        "max_tokens": 77, "config": {"max_new_tokens": 5}, "cache_system": True,
        "options": {"extra_body": {"output_config": {"task_budget": 5, "effort": "low"}}},
        "replies": [_message(_text(LINE))],
    },
    {
        "name": "complete, no system to cache", "call": "complete_structured", "schema": "Line", "cache_system": True,
        "messages": ASK[1:], "replies": [_message(_text("{"), stop="max_tokens")],
    },
    {
        "name": "complete, refusal", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "replies": [_message(stop="refusal")],
    },
    {
        "name": "complete, unknown stop", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "replies": [_message(_text(LINE), stop="pause_turn")],
    },
    {
        "name": "complete, conflict", "call": "complete_structured", "schema": "Line", "messages": ASK,
        "kwargs": {"output_config": {}},
    },
    {"name": "overloaded, retried", "call": "chat", "messages": ASK, "replies": [_json({}, 529), _message(_text("a"))]},
    {
        "name": "overloaded", "call": "chat", "messages": ASK, "retry": NO_RETRY,
        "replies": [_json(
            {"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}, "request_id": "q1"}, 529,
        )],
    },
    {
        "name": "refused key", "call": "chat", "messages": ASK,
        "replies": [_json({"type": "error", "error": {"type": "authentication_error", "message": "no"}}, 401, request_id="q2")],
    },
    {
        "name": "stream", "call": "stream_chat", "messages": ASK, "config": {"temperature": 0.2},
        "replies": [_sse(
            _typed("message_start", message={"usage": {"input_tokens": 3}}), _typed("ping"),
            _chunk("text_delta", text="Olá"), _chunk("thinking_delta", thinking="hm"), _chunk("text_delta", text=""),
            _chunk("text_delta", text=", ção"), _typed("message_delta", delta={"stop_reason": "end_turn"}),
            _typed("message_stop"), _chunk("text_delta", text="after the end"), tail="",
        )],
    },
    {
        "name": "stream, error in the middle", "call": "stream", "prompt": "x",
        "replies": [_sse(
            _chunk("text_delta", text="Par"),
            _typed("error", error={"type": "overloaded_error", "message": "Overloaded"}),
            _chunk("text_delta", text="tial"), tail="",
        )],
    },
    {"name": "stream, bare error", "call": "stream", "prompt": "x", "replies": [_sse(_typed("error"), tail="")]},
    {
        "name": "stream, refused", "call": "stream", "prompt": "x",
        "replies": [_json({"error": {"type": "invalid_request_error", "message": "no"}}, 400)],
    },
]


def _vectors(*indexes: int) -> dict[str, Any]:
    """Build an embeddings reply.

    Args:
        *indexes (int): The index of each vector, in the order sent.

    Returns:
        dict[str, Any]: The scripted reply.
    """
    return _json({"data": [{"index": index, "embedding": [index, index + 0.5]} for index in indexes]})


EMBED_CALLS: list[dict[str, Any]] = [
    {"name": "embed", "call": "embed", "texts": ["a", "ção"], "replies": [_vectors(1, 0)]},
    {"name": "nothing", "call": "embed", "texts": []},
    {"name": "batches", "call": "embed", "texts": ["a", "b", "c"], "batch_size": 2, "replies": [_vectors(0, 1), _vectors(0)]},
    {"name": "batch zero", "call": "embed", "texts": ["a"], "batch_size": 0},
    {"name": "batch too large", "call": "embed", "texts": [], "batch_size": 2049},
    {
        "name": "query", "call": "embed_query", "texts": ["a"], "replies": [_vectors(0)],
        "options": {"query_prefix": "query: ", "passage_prefix": "passage: ", "dimensions": 2, "extra_headers": {"X-Extra": "1"}},
    },
    {
        "name": "passages", "call": "embed_passages", "texts": ["a"], "replies": [_vectors(0)],
        "options": {"query_prefix": "query: ", "passage_prefix": "passage: "},
    },
    {"name": "no data", "call": "embed", "texts": ["a"], "replies": [_json({"data": None})]},
    {"name": "retried", "call": "embed", "texts": ["a"], "replies": [_json({}, 500), _vectors(0)]},
    {"name": "refused", "call": "embed", "texts": ["a"], "replies": [_json(ERROR_BODY, 403)]},
]


def _failure(error: Exception) -> dict[str, Any]:
    """Describe an error.

    Args:
        error (Exception): What was raised.

    Returns:
        dict[str, Any]: Its class and message, plus the fields of a hosted one.
    """
    described: dict[str, Any] = {"class": type(error).__name__, "message": str(error)}
    if isinstance(error, HostedAPIError):
        described.update(
            provider=error.provider, status_code=error.status_code, error_type=error.error_type,
            detail=error.detail, request_id=error.request_id, retry_after=error.retry_after,
        )
    return described


def _plain(value: Any) -> Any:
    """Turn an answer into JSON.

    Args:
        value (Any): The answer.

    Returns:
        Any: Its JSON.
    """
    if isinstance(value, tuple):
        return [_plain(item) for item in value]
    if isinstance(value, BaseModel):
        return value.model_dump(mode="json")
    if hasattr(value, "stop_reason"):
        return {
            "text": value.text, "output": _plain(value.output), "error": value.error is not None,
            "usage": _plain(value.usage), "stop_reason": value.stop_reason,
            "provider_stop_reason": value.provider_stop_reason,
        }
    if hasattr(value, "total_tokens"):
        return {name: getattr(value, name) for name in (
            "input_tokens", "output_tokens", "total_tokens", "cache_hit_tokens", "cache_write_tokens",
        )}
    return value


async def _answer(target: Any, case: dict[str, Any]) -> tuple[list[Any], Any]:
    """Run one call.

    Args:
        target (Any): The generator or the embedder.
        case (dict[str, Any]): The call.

    Returns:
        tuple[list[Any], Any]: The pieces streamed and the answer.
    """
    name: str = case["call"]
    kwargs: dict[str, Any] = dict(case.get("kwargs", {}))
    if name.startswith("embed"):
        if "batch_size" in case:
            kwargs["batch_size"] = case["batch_size"]
        return [], await getattr(target, name)(case["texts"], **kwargs)
    if "config" in case:
        kwargs["config"] = GenerationConfig(**case["config"])
    for option in ("system", "effort", "max_tokens", "cache_system"):
        if option in case:
            kwargs[option] = case[option]
    args: list[Any] = [case["prompt"] if "prompt" in case else case["messages"]]
    if "tools" in case:
        args.append(case["tools"])
    if "schema" in case:
        args.append(SCHEMAS[case["schema"]])
    if not name.startswith("stream"):
        return [], await getattr(target, name)(*args, **kwargs)
    pieces: list[Any] = []
    try:
        async for piece in getattr(target, name)(*args, **kwargs):
            if isinstance(piece, str):
                pieces.append(piece)
            elif isinstance(piece, StreamTextDelta):
                pieces.append({"text": piece.text})
            else:
                pieces.append({"tool_calls": piece.calls})
    except Exception as error:
        error.pieces = pieces  # type: ignore[attr-defined]
        raise
    return pieces, None


async def _run(build: Callable[..., Any], case: dict[str, Any]) -> dict[str, Any]:
    """Run one case against its scripted replies.

    Args:
        build (Callable[..., Any]): Builds the client from its options.
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, the requests it sent and its outcome.
    """
    sent: list[Any] = []
    replies: list[dict[str, Any]] = case.get("replies", [])

    def handler(request: httpx.Request) -> httpx.Response:
        """Answer the next scripted reply.

        Args:
            request (httpx.Request): The request.

        Returns:
            httpx.Response: The reply.
        """
        reply = replies[len(sent)]
        headers = {name: request.headers[name] for name in SENT_HEADERS if name in request.headers}
        sent.append([request.method, request.url.path, headers, request.content.decode()])
        return httpx.Response(reply["status"], content=reply["body"].encode(), headers=reply["headers"])

    options: dict[str, Any] = dict(case.get("options", {}))
    if "config" in options:
        options["config"] = GenerationConfig(**options["config"])
    target = build(api_key=KEY, transport=httpx.MockTransport(handler), **options)
    default = target._http().retry_policy
    target._http().retry_policy = RetryPolicy(
        max_attempts=case.get("retry", {}).get("max_attempts", default.max_attempts),
        backoff_initial_seconds=0.0,
        retry_statuses=default.retry_statuses,
        retry_on_read_timeout=default.retry_on_read_timeout,
    )
    outcome: dict[str, Any]
    try:
        pieces, value = await _answer(target, case)
        outcome = {"ok": _plain(value), "pieces": pieces}
    except (HostedAPIError, TypeError, ValueError) as error:
        outcome = {"error": _failure(error), "pieces": getattr(error, "pieces", [])}
    await target.aclose()
    return {**case, "sent": sent, "outcome": outcome}


def _tried(function: Callable[..., Any], *args: Any, **kwargs: Any) -> dict[str, Any]:
    """Call a function that may refuse its argument.

    Args:
        function (Callable[..., Any]): The function.
        *args (Any): Its arguments.
        **kwargs (Any): Its keyword arguments.

    Returns:
        dict[str, Any]: ``ok`` with the answer, or ``error`` with the message.
    """
    try:
        return {"ok": _plain(function(*args, **kwargs))}
    except ValueError as error:
        return {"error": str(error)}


def _described(generator: Any) -> dict[str, Any]:
    """Describe how a generator is set up.

    Args:
        generator (Any): The generator.

    Returns:
        dict[str, Any]: Its class and attributes.
    """
    policy = generator._http().retry_policy
    described: dict[str, Any] = {
        "class": type(generator).__name__,
        "retry_statuses": sorted(policy.retry_statuses),
        "retry_on_read_timeout": policy.retry_on_read_timeout,
    }
    for name in (
        "model", "base_url", "timeout", "max_tokens", "provider", "max_tokens_field", "structured_output",
        "effort_field", "effort_values", "accepts_documents",
    ):
        if hasattr(generator, name):
            described[name] = getattr(generator, name)
    return described


def _built(**kwargs: Any) -> dict[str, Any]:
    """Describe what ``hosted_generator`` builds.

    Args:
        **kwargs (Any): Its arguments.

    Returns:
        dict[str, Any]: ``ok`` with the generator, or ``error``.
    """
    return _tried(lambda: _described(providers.hosted_generator(**{"api_key": KEY, **kwargs})))


def _settings() -> dict[str, Any]:
    """Build the generators of the settings.

    Returns:
        dict[str, Any]: Each generator described.
    """
    settings = HostedGenAISettings(
        _env_file=None, ANTHROPIC_API_KEY=KEY, OPENAI_API_KEY=KEY, OPENAI_MODEL="gpt-x", DEEPSEEK_API_KEY=KEY,
        GOOGLE_API_KEY=KEY, GOOGLE_MODEL="gemini-x",
    )
    return {
        "anthropic": _described(anthropic.AnthropicGenerator(**settings.anthropic_kwargs())),
        "openai": _described(openai_compat.OpenAICompatGenerator(**settings.openai_kwargs())),
        "deepseek": _described(openai_compat.OpenAICompatGenerator(**settings.deepseek_kwargs())),
        "google": _described(openai_compat.OpenAICompatGenerator(**settings.gemini_kwargs())),
        "hosted": _described(providers.hosted_generator(**settings.hosted_kwargs("gemini-x"))),
    }


async def _spans() -> list[dict[str, Any]]:
    """Export the spans of two Anthropic calls and one ``OpenAI`` call.

    Returns:
        list[dict[str, Any]]: Name, scope and attributes of each.
    """
    exporter = InMemorySpanExporter()
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(exporter))
    original = trace.get_tracer
    trace.get_tracer = provider.get_tracer
    try:
        await _run(_anthropic, ANTHROPIC_CALLS[0])
        await _run(_anthropic, next(case for case in ANTHROPIC_CALLS if case["name"] == "refused key"))
        await _run(_openai, OPENAI_CALLS[0])
    finally:
        trace.get_tracer = original
    return [
        {
            "name": span.name, "scope": span.instrumentation_scope.name, "attributes": dict(span.attributes or {}),
            "error": span.status.status_code.name == "ERROR",
        }
        for span in exporter.get_finished_spans()
        if span.instrumentation_scope.name != "tempest_fastapi_sdk.http_client"
    ]


def _anthropic(**options: Any) -> Any:
    """Build the Anthropic generator of the cases.

    Args:
        **options (Any): Its options.

    Returns:
        Any: The generator.
    """
    return anthropic.AnthropicGenerator("claude-x", base_url=f"{SERVER}/", **options)


def _openai(**options: Any) -> Any:
    """Build the ``OpenAI`` generator of the cases.

    Args:
        **options (Any): Its options.

    Returns:
        Any: The generator.
    """
    return openai_compat.OpenAICompatGenerator("gpt-x", base_url=f"{SERVER}/v1/", **options)


def _embedder(**options: Any) -> Any:
    """Build the embedder of the cases.

    Args:
        **options (Any): Its options.

    Returns:
        Any: The embedder.
    """
    return openai_compat.OpenAICompatEmbedder("embed-x", base_url=f"{SERVER}/v1/", **options)


async def record_genai_hosted_async() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    models = ["claude-x", " GPT-5 ", "chatgpt-4o", "o1-mini", "o3", "o4-mini", "gemini-pro", "DeepSeek-chat", "llama", "", "o2'"]
    return {
        "constants": {
            "urls": [
                anthropic.DEFAULT_ANTHROPIC_URL, openai_compat.DEFAULT_OPENAI_URL, openai_compat.DEFAULT_DEEPSEEK_URL,
                providers.DEFAULT_GOOGLE_OPENAI_URL,
            ],
            "models": [anthropic.DEFAULT_ANTHROPIC_MODEL, openai_compat.DEFAULT_DEEPSEEK_MODEL],
            "anthropic": [anthropic.ANTHROPIC_PROVIDER, anthropic.ANTHROPIC_VERSION, anthropic.DEFAULT_ANTHROPIC_MAX_TOKENS],
            "stop_reasons": [list(anthropic.ANTHROPIC_STOP_REASONS.items()), list(openai_compat.OPENAI_FINISH_REASONS.items())],
            "providers": list(providers.HOSTED_PROVIDERS),
            "prefixes": [list(pair) for pair in providers.MODEL_PREFIXES],
            "google_effort": [list(pair) for pair in providers.GOOGLE_EFFORT_VALUES.items()],
            "openai_max_tokens_field": providers.OPENAI_MAX_TOKENS_FIELD,
        },
        "resolved": [[model, _tried(providers.resolve_provider, model)] for model in models],
        "documents": [[name, providers.supports_documents(name)] for name in (*providers.HOSTED_PROVIDERS, "OpenAI", "")],
        "translated": {
            "messages": [[messages, _tried(anthropic.to_anthropic_messages, messages)] for messages in CONVERSATIONS],
            "tools": [TOOLS, anthropic.to_anthropic_tools(TOOLS)],
            "usage": [[usage, _plain(anthropic.anthropic_usage(usage))] for usage in USAGES],
        },
        "built": [
            [case, _built(**case)]
            for case in (
                {"model": "claude-x"},
                {"model": "gpt-x"},
                {"model": "gemini-x", "timeout": 5.0},
                {"model": "deepseek-x"},
                {"model": "own", "provider": "openai", "base_url": "http://own.local/"},
                {"model": "own", "provider": "anthropic", "base_url": ""},
                {"model": "own"},
                {"model": "claude-x", "api_key": ""},
                {"model": "gpt-x", "api_key": ""},
            )
        ],
        "embedder_without_key": _tried(lambda: openai_compat.OpenAICompatEmbedder("m", api_key="")),
        "calls": {
            "anthropic": [await _run(_anthropic, case) for case in ANTHROPIC_CALLS],
            "openai": [await _run(_openai, case) for case in OPENAI_CALLS],
            "embedder": [await _run(_embedder, case) for case in EMBED_CALLS],
        },
        "settings": _settings(),
        "spans": await _spans(),
    }


def record_genai_hosted() -> dict[str, Any]:
    """Run :func:`record_genai_hosted_async` on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(record_genai_hosted_async())
