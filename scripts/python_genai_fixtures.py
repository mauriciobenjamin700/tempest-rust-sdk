"""Record the Python generation contracts for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai.json``. Sections:

- ``defaults``: constants and default arguments.
- ``config``: what ``GenerationConfig`` accepts, forwards and layers.
- ``schemas``: ``model_json_schema()`` and its Anthropic form, as text so
  the key order counts.
- ``structured``: what is read out of many completions.
- ``lists``: ``generate_structured_list`` against a scripted backend.
- ``completions`` / ``parts``: the structured outcome and the content parts.
- ``usage`` / ``counts`` / ``truncated``: token accounting.
- ``hosted``: the typed errors, the ``data:`` lines and the status table.
- ``cache``: keys, determinism, LRU eviction and ``cached_generate``.
- ``spans``: what ``genai_span`` exports.
"""

import asyncio
import enum
import inspect
import json
from collections.abc import Callable
from datetime import date, datetime
from typing import Any
from uuid import UUID

import httpx
from opentelemetry import trace
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter
from pydantic import BaseModel, Field, ValidationError

from tempest_fastapi_sdk.genai import batching, completion, generation_cache, hosted, structured, tokens
from tempest_agents.genai.schemas import _layer_config
from tempest_fastapi_sdk.genai.schemas import GenerationConfig
from tempest_fastapi_sdk.genai.tracing import genai_span
from tempest_fastapi_sdk.schemas import BaseSchema


class Color(str, enum.Enum):
    """A string enum of the sample schema."""

    RED = "red"
    BLUE = "blue"


class Line(BaseModel):
    """One line."""

    sku: str = Field(min_length=2, max_length=8)
    amount: float = Field(gt=0, le=10.5)


class Invoice(BaseModel):
    """An invoice.

    With two paragraphs.
    """

    number: str = Field(title="Invoice no.", description="As printed.")
    issued_on: date
    paid_at: datetime | None = None
    owner_id: UUID
    lines: list[Line] = Field(min_length=2, max_length=5)
    first_line: Line
    extra_line: Line | None = None
    tags: list[str] = Field(default_factory=list)
    quantity: int = Field(default=3, ge=1, lt=100)
    paid: bool = False
    note: str | None = Field(default=None, max_length=20)
    color: Color = Color.RED
    label: str = "é"


class Item(BaseSchema):
    """An item."""

    name: str
    score: int = 0


class Node(BaseModel):
    """A tree."""

    name: str
    children: list["Node"] = Field(default_factory=list)


CONFIGS: list[dict[str, Any]] = [
    {},
    {"max_new_tokens": 512, "temperature": 0.2},
    {"max_new_tokens": "7", "temperature": 1, "top_p": 0.9, "top_k": 0, "repetition_penalty": 1.1,
     "do_sample": True, "seed": 42, "stop": ["END"]},
    {"max_new_tokens": 0},
    {"max_new_tokens": -1, "temperature": 2.5, "top_p": -0.1, "top_k": -1, "repetition_penalty": 0},
    {"stop": None},
    {"temperature": "hot"},
]

LAYERS: list[tuple[dict[str, Any] | None, dict[str, Any] | None]] = [
    ({"temperature": 0.7, "max_new_tokens": 100, "stop": ["A"]}, {"temperature": 0.1}),
    ({"temperature": 0.7}, {"top_p": 0.5, "stop": ["B"]}),
    ({"seed": 1, "do_sample": False}, {"seed": 2}),
]

COMPLETIONS: list[str] = [
    '{"name": "a", "score": 1}',
    '```json\n{"name": "a"}\n```',
    '```JSON {"name": "a"}```',
    '```\n[{"name": "a"}]\n```',
    'Here you go:\n```json\n[{"name": "a"}, {"nome": 1}]\n```\nAnything else?',
    'Sure! {"name": "a [sic] }", "score": 2} hope it helps',
    '[{"name": "a"}]]',
    '{"name": "a"}}',
    '{"name": "\\"}{"}',
    '{"name": "a", "score": ',
    '{"name": oops}',
    "nothing here",
    "",
    "   ",
    "[1, 2]",
    '"text"',
    "[]",
    "{}",
    '{"items": [{"name": "a"}]}',
    '[[{"name": "a"}], 1] trailing',
    "```",
    "``````",
    "```json```",
    '```json\n{"name": "a"}',
    '{"name": "a"}\n```',
    'a ``` b ``` c {"name": "a"}',
    '\u00a0{"name": "ação"}\u2003',
    '{"score": "x"}',
    '{"name": "a", "score": "5"}',
]

REPLIES: list[tuple[str, list[str], dict[str, Any]]] = [
    ("first try", ['[{"name": "a"}]'], {}),
    ("third try", ["no", "still no", '[{"name": "a"}, {"x": 1}]'], {}),
    ("empty is success", ["[]"], {}),
    ("gives up", ["no", "no", "x" * 600], {}),
    ("strict item", ['[{"x": 1}]'], {"skip_invalid": False}),
    ("no attempts", [], {"max_attempts": 0}),
    ("step", ["no", "[]"], {"temperature_step": 0.5, "max_attempts": 2}),
    ("keeps the config", ["[]"], {"config": {"max_new_tokens": 9, "temperature": 1.5}}),
]

USAGES: list[Any] = [
    None,
    "x",
    {},
    {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
    {"prompt_tokens": 10, "completion_tokens": 5},
    {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 99, "prompt_cache_hit_tokens": 4},
    {"prompt_tokens": 10, "completion_tokens": None, "total_tokens": None,
     "prompt_tokens_details": {"cached_tokens": 7}},
    {"prompt_tokens": "12", "prompt_tokens_details": {"cached_tokens": "7"}},
    {"prompt_tokens": 1.9, "prompt_tokens_details": None},
]

HISTORY: list[dict[str, Any]] = [
    {"role": "system", "content": "be brief"},
    {"role": "user", "content": "one two three"},
    {"role": "assistant", "content": "", "tool_calls": [
        {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}},
        {"id": "c2", "type": "function", "function": {"name": "g", "arguments": "{}"}},
    ]},
    {"role": "tool", "tool_call_id": "c1", "content": "four five"},
    {"role": "tool", "tool_call_id": "c2", "content": "six"},
    {"role": "system", "content": "still brief"},
    {"role": "assistant", "content": "seven eight"},
    {"role": "user", "content": [{"type": "text", "text": "nine ten"}]},
]
TOOL_TAIL: list[dict[str, Any]] = HISTORY[:5]
ORPHANS: list[dict[str, Any]] = [
    {"role": "tool", "content": "a b"},
    {"role": "tool", "content": "c"},
    {"role": "user", "content": "d"},
]

BODIES: list[tuple[str, int, dict[str, str], str]] = [
    ("anthropic", 401, {"request-id": "req_1"},
     '{"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}, "request_id": "req_body"}'),
    ("anthropic", 529, {}, '{"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}, "request_id": "req_2"}'),
    ("openai", 429, {"retry-after": "2.5"}, '{"error": {"message": "slow down", "type": "requests", "param": null, "code": null}}'),
    ("openai", 429, {"retry-after": "Wed, 21 Oct 2026 07:28:00 GMT"}, '{"error": {"message": "slow down"}}'),
    ("openai", 403, {}, '{"error": {"message": "no access", "type": null}}'),
    ("openai", 400, {}, '{"error": {"message": "", "type": "bad"}}'),
    ("deepseek", 402, {}, '{"error": "balance"}'),
    ("google", 500, {}, "<html>oops</html>"),
    ("google", 503, {}, ""),
    ("google", 418, {}, "[1]"),
]

LINES: list[str] = [
    'data: {"a": 1}', 'data:{"a": 1}', '  data: {"a": 1}\r', "data: [DONE]", "data:", "event: ping",
    "", ": keep-alive", "data: [1]", "data: {oops", "data: null", 'x data: {"a": 1}',
]

KEYS: list[tuple[str, str, dict[str, Any], dict[str, Any]]] = [
    ("m", "p", {}, {}),
    ("m", "olá 🎉\n", {"temperature": 0.0, "b": 1, "a": [1e-05, 1e16, True, None]}, {}),
    ("m", "p", {"temperature": 0}, {"operation": "chat"}),
    ("m", "p", {}, {"identity": {"revision": "r1", "quantization": None}}),
    ("m", "p", {}, {"identity": {"revision": None}}),
]

DETERMINISM: list[dict[str, Any]] = [
    {}, {"do_sample": False}, {"do_sample": True}, {"temperature": 0}, {"temperature": 0.0},
    {"temperature": 0.1}, {"do_sample": False, "temperature": 0.9}, {"do_sample": 0}, {"temperature": None},
]


def _failure(error: ValueError) -> dict[str, Any]:
    """Describe a refused value.

    Args:
        error (ValueError): What was raised.

    Returns:
        dict[str, Any]: The validation items, or the message.
    """
    if isinstance(error, ValidationError):
        return {"items": json.loads(error.json(include_url=False))}
    return {"message": str(error)}


def _attempt(call: Callable[[], Any]) -> dict[str, Any]:
    """Run a call that may refuse its input.

    Args:
        call (Callable[[], Any]): The call.

    Returns:
        dict[str, Any]: ``ok`` with the dumped value, or the failure.
    """
    try:
        value: Any = call()
    except ValueError as error:
        return _failure(error)
    if isinstance(value, BaseModel):
        value = value.model_dump(mode="json")
    elif isinstance(value, list):
        value = [item.model_dump(mode="json") if isinstance(item, BaseModel) else item for item in value]
    return {"ok": value}


def _configs() -> list[list[Any]]:
    """Validate every config.

    Returns:
        list[list[Any]]: The input, the outcome and the forwarded keywords.
    """
    out: list[list[Any]] = []
    for payload in CONFIGS:
        outcome = _attempt(lambda payload=payload: GenerationConfig.model_validate(payload))
        kwargs = GenerationConfig.model_validate(payload).to_generate_kwargs() if "ok" in outcome else None
        out.append([payload, outcome, kwargs])
    return out


def _layers() -> list[list[Any]]:
    """Layer every pair of configs.

    Returns:
        list[list[Any]]: The base, the call and the effective config.
    """
    out: list[list[Any]] = []
    for base, call in LAYERS:
        layered = _layer_config(
            GenerationConfig.model_validate(base) if base is not None else None,
            GenerationConfig.model_validate(call) if call is not None else None,
        )
        out.append([base, call, layered.model_dump(mode="json") if layered else None])
    return out


class _Backend:
    """A backend answering from a list.

    Attributes:
        temperatures (list[float | None]): The temperature of each call.
        budgets (list[int | None]): The ``max_new_tokens`` of each call.
    """

    def __init__(self, replies: list[str]) -> None:
        """Keep the replies.

        Args:
            replies (list[str]): One per call.
        """
        self._replies: list[str] = list(replies)
        self.temperatures: list[float | None] = []
        self.budgets: list[int | None] = []

    async def generate(self, prompt: str, *, config: GenerationConfig | None = None, **kwargs: Any) -> str:
        """Answer the next reply.

        Args:
            prompt (str): Ignored.
            config (GenerationConfig | None): Recorded.
            **kwargs (Any): Ignored.

        Returns:
            str: The reply.
        """
        self.temperatures.append(config.temperature if config else None)
        self.budgets.append(config.max_new_tokens if config else None)
        return self._replies.pop(0)


async def _lists() -> list[dict[str, Any]]:
    """Run ``generate_structured_list`` over the scripts.

    Returns:
        list[dict[str, Any]]: One entry per script.
    """
    out: list[dict[str, Any]] = []
    for name, replies, options in REPLIES:
        backend = _Backend(replies)
        kwargs: dict[str, Any] = dict(options)
        if "config" in kwargs:
            kwargs["config"] = GenerationConfig.model_validate(kwargs["config"])
        entry: dict[str, Any] = {"name": name, "replies": replies, "options": options}
        try:
            items = await structured.generate_structured_list(backend, "p", Item, **kwargs)
            entry["ok"] = [item.model_dump(mode="json") for item in items]
        except structured.StructuredFormatError as error:
            entry["format"] = {"attempts": error.attempts, "last_output": error.last_output}
        except ValueError as error:
            entry.update(_failure(error))
        entry["temperatures"] = backend.temperatures
        entry["budgets"] = backend.budgets
        out.append(entry)
    return out


def _completions() -> list[dict[str, Any]]:
    """Assemble a completion for each stop reason and a few texts.

    Returns:
        list[dict[str, Any]]: One entry per pair.
    """
    out: list[dict[str, Any]] = []
    for text in ('{"name": "a"}', '{"score": 1}', "sorry"):
        for stop in ("end", "max_tokens", "refusal", "tool_use", "other"):
            built = completion.build_structured_completion(
                text, Item, usage=None, stop_reason=stop, provider_stop_reason=None,
            )
            out.append({
                "text": text, "stop": stop, "ok": built.ok,
                "output": built.output.model_dump(mode="json") if built.output else None,
                "error": _failure(built.error) if built.error else None,
            })
    return out


def _words(text: str) -> list[str]:
    """Split on spaces, the tokenizer of the tests.

    Args:
        text (str): The text.

    Returns:
        list[str]: The pieces.
    """
    return text.split(" ")


class _Tokenizer:
    """The ``encode`` interface over :func:`_words`."""

    def encode(self, text: str, /) -> list[str]:
        """Encode a text.

        Args:
            text (str): The text.

        Returns:
            list[str]: The pieces.
        """
        return _words(text)


def _truncated() -> list[dict[str, Any]]:
    """Truncate each history to many budgets.

    Returns:
        list[dict[str, Any]]: The kept messages of each case.
    """
    out: list[dict[str, Any]] = []
    for messages in (HISTORY, TOOL_TAIL, ORPHANS, []):
        for keep_system in (True, False):
            for budget in (0, 10, 20, 25, 30, 35, 45, 100):
                kept = tokens.truncate_messages(messages, budget, _Tokenizer(), keep_system=keep_system)
                out.append({"messages": messages, "keep_system": keep_system, "budget": budget,
                            "kept": [messages.index(message) for message in kept]})
    return out


def _error(error: hosted.HostedAPIError) -> dict[str, Any]:
    """Dump a typed error.

    Args:
        error (hosted.HostedAPIError): The error.

    Returns:
        dict[str, Any]: Its fields.
    """
    return {
        "class": type(error).__name__, "message": str(error), "provider": error.provider,
        "status_code": error.status_code, "error_type": error.error_type, "detail": error.detail,
        "request_id": error.request_id, "retry_after": error.retry_after,
    }


def _hosted() -> dict[str, Any]:
    """Record the hosted helpers.

    Returns:
        dict[str, Any]: Errors, stream errors, lines and the table.
    """
    request = httpx.Request("POST", "http://provider.local/v1")
    answers = [
        [provider, status, headers, body,
         _error(hosted.hosted_error(provider, httpx.Response(status, headers=headers, text=body, request=request)))]
        for provider, status, headers, body in BODIES
    ]
    kinds = [*hosted.ANTHROPIC_STREAM_ERROR_STATUS, "brand_new_error"]
    return {
        "errors": answers,
        "stream": [[kind, _error(hosted.stream_error("anthropic", "http://x", kind, "why"))] for kind in kinds],
        "table": list(hosted.ANTHROPIC_STREAM_ERROR_STATUS.items()),
        "lines": [[line, hosted.sse_data(line)] for line in LINES],
    }


async def _cache() -> dict[str, Any]:
    """Record the generation cache.

    Returns:
        dict[str, Any]: Keys, determinism, eviction and hits.
    """
    store = generation_cache.InMemoryGenerationCache(max_entries=2)
    operations: list[list[Any]] = []
    for operation in (("set", "a", "1"), ("set", "b", "2"), ("get", "a"), ("set", "c", "3"), ("get", "b"),
                      ("get", "a"), ("set", "c", "4"), ("set", "d", "5"), ("get", "a"), ("get", "c")):
        result = store.set(*operation[1:]) if operation[0] == "set" else store.get(operation[1])
        operations.append([*operation, result, len(store)])
    calls: list[list[Any]] = []
    memory = generation_cache.InMemoryGenerationCache()
    count = 0

    async def producer() -> str:
        """Count the generations.

        Returns:
            str: The count.
        """
        nonlocal count
        count += 1
        return str(count)

    for params in ({"temperature": 0}, {"temperature": 0}, {"temperature": 0.5}, {"temperature": 0.5}, {}):
        calls.append([params, await generation_cache.cached_generate(memory, "m", "p", params, producer)])
    return {
        "keys": [[*case, generation_cache.make_generation_key(*case[:3], **case[3])] for case in KEYS],
        "determinism": [[params, generation_cache.is_deterministic(params)] for params in DETERMINISM],
        "operations": operations,
        "calls": calls,
    }


async def _spans() -> list[dict[str, Any]]:
    """Export a few spans in memory.

    Returns:
        list[dict[str, Any]]: Name, scope, attributes, status and events.
    """
    exporter = InMemorySpanExporter()
    provider = TracerProvider()
    provider.add_span_processor(SimpleSpanProcessor(exporter))
    original = trace.get_tracer
    trace.get_tracer = lambda name, *args, **kwargs: provider.get_tracer(name)  # type: ignore[assignment]
    try:
        async with genai_span("chat", "m1") as span:
            span.tokens_in = 12
            span.tokens_out = 3
        async with genai_span("embed", "m2", **{"gen_ai.request.note": "x", "dropped": None}):
            pass
        try:
            async with genai_span("chat", "m3"):
                raise ValueError("boom")
        except ValueError:
            pass
    finally:
        trace.get_tracer = original
    return [
        {
            "name": span.name, "scope": span.instrumentation_scope.name if span.instrumentation_scope else None,
            "attributes": dict(span.attributes or {}), "status": span.status.status_code.name,
            "description": span.status.description, "events": [event.name for event in span.events],
        }
        for span in exporter.get_finished_spans()
    ]


def _defaults() -> dict[str, Any]:
    """Record constants and default arguments.

    Returns:
        dict[str, Any]: The defaults.
    """
    listing = inspect.signature(structured.generate_structured_list).parameters
    batch = inspect.signature(batching.BatchScheduler.__init__).parameters
    redis = inspect.signature(generation_cache.RedisGenerationCache.__init__).parameters
    memory = inspect.signature(generation_cache.InMemoryGenerationCache.__init__).parameters
    truncate = inspect.signature(tokens.truncate_messages).parameters
    return {
        "overhead": tokens.DEFAULT_PER_MESSAGE_OVERHEAD,
        "list": {name: listing[name].default for name in ("max_attempts", "temperature_step", "skip_invalid")},
        "batch": {name: batch[name].default for name in ("max_batch", "max_wait_ms")},
        "redis": {name: redis[name].default for name in ("namespace", "ttl_seconds")},
        "max_entries": memory["max_entries"].default,
        "keep_system": truncate["keep_system"].default,
        "document": [completion.PDF_MEDIA_TYPE, sorted(completion.DOCUMENT_MEDIA_TYPES), completion.DEFAULT_DOCUMENT_FILENAME],
        "effort": list(completion.Effort.__args__),
        "stop": list(completion.StopReason.__args__),
    }


async def record_genai_async() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    models: tuple[type[BaseModel], ...] = (Item, Line, Invoice, Node)
    return {
        "defaults": _defaults(),
        "config": {"validated": _configs(), "layered": _layers()},
        "schemas": {
            model.__name__: [json.dumps(model.model_json_schema()), json.dumps(hosted.strict_json_schema(model.model_json_schema()))]
            for model in models
        },
        "structured": [
            {
                "text": text,
                "parsed": _attempt(lambda text=text: structured.parse_structured(text, Item)),
                "list": structured.extract_json_list(text),
                "object": structured.extract_json_object(text),
                "items": _attempt(lambda text=text: structured.parse_structured_list(text, Item)),
                "valid_items": _attempt(lambda text=text: structured.parse_structured_list(text, Item, skip_invalid=True)),
            }
            for text in COMPLETIONS
        ],
        "lists": await _lists(),
        "completions": _completions(),
        "parts": {
            "image": completion.image_part(b"\x89PNG\xff\x00", "image/png"),
            "document": completion.document_part(b"%PDF-1.7"),
            "named": completion.document_part(b"%PDF-1.7", filename="agenda.pdf"),
            "unnamed": completion.document_part(b"%PDF-1.7", filename=""),
            "refused": _attempt(lambda: completion.document_part(b"x", "text/plain")),
            "empty": _attempt(lambda: completion.document_part(b"")),
        },
        "usage": [
            [payload, usage.__dict__ if (usage := tokens.TokenUsage.from_payload(payload)) else None]
            for payload in USAGES
        ],
        "counts": [[HISTORY, tokens.count_message_tokens(HISTORY, _Tokenizer())]],
        "truncated": _truncated(),
        "hosted": _hosted(),
        "cache": await _cache(),
        "spans": await _spans(),
    }


def record_genai() -> dict[str, Any]:
    """Run :func:`record_genai_async` on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(record_genai_async())
