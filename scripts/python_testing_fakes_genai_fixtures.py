"""Record the ``genai`` fakes of ``tempest_fastapi_sdk.testing`` for the Rust contract tests.

Imported by ``scripts/python_testing_fakes_fixtures.py``, which adds these
sections to ``crates/tempest-rust-sdk/tests/fixtures/testing_fakes.json``.
"""

from __future__ import annotations

from collections.abc import AsyncIterator
from typing import Any

from pydantic import BaseModel
from python_testing_fakes_support import Operation, drive, plain
from tempest_fastapi_sdk.genai.rag.schemas import SearchResult
from tempest_fastapi_sdk.genai.tool_streaming import StreamTextDelta
from tempest_fastapi_sdk.testing.fakes import (
    FakeModerationBackend,
    FakeStructuredBackend,
    FakeTextBackend,
    FakeToolStreamingBackend,
    FakeWebSearchBackend,
)

Messages = list[dict[str, Any]]

TALK: Messages = [
    {"role": "system", "content": "Seja breve."},
    {"role": "user", "content": "Que horas são?"},
]
CALL: dict[str, Any] = {"function": {"name": "hora", "arguments": {"fuso": "BRT"}}}
TOOLS: list[dict[str, Any]] = [{"type": "function", "function": {"name": "hora", "parameters": {}}}]


class Invoice(BaseModel):
    """What one structured call asks for."""

    total: int
    note: str | None = None


class Ticket(BaseModel):
    """What another one asks for."""

    subject: str


SCHEMAS: dict[str, type[BaseModel]] = {"Invoice": Invoice, "Ticket": Ticket}


async def pieces(stream: AsyncIterator[Any]) -> list[Any]:
    """Read a stream to the end.

    Args:
        stream (AsyncIterator[Any]): Text pieces or events.

    Returns:
        list[Any]: Each piece; a request for tools as ``{"calls": [...]}``.
    """
    read: list[Any] = []
    async for event in stream:
        if isinstance(event, str):
            read.append(event)
        elif isinstance(event, StreamTextDelta):
            read.append(event.text)
        else:
            read.append({"calls": list(event.calls)})
    return read


def text_operations(fake: FakeTextBackend) -> dict[str, Operation]:
    """The steps both text fakes take.

    Args:
        fake (FakeTextBackend): The fake.

    Returns:
        dict[str, Operation]: What each ``op`` does.
    """

    async def fail(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def queue(*replies: str) -> None:
        fake.queue(*replies)

    async def generate(prompt: str) -> str:
        return await fake.generate(prompt)

    async def chat(messages: Messages) -> str:
        return await fake.chat(messages)

    async def stream(prompt: str) -> list[Any]:
        return await pieces(fake.stream(prompt))

    async def stream_chat(messages: Messages) -> list[Any]:
        return await pieces(fake.stream_chat(messages))

    return {
        "fail_next": fail,
        "queue": queue,
        "generate": generate,
        "chat": chat,
        "stream": stream,
        "stream_chat": stream_chat,
    }


async def record_text_fake(default: str | None) -> dict[str, Any]:
    """Drive ``FakeTextBackend``.

    Args:
        default (str | None): The reply of an empty queue.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeTextBackend(default=default)
    steps = await drive(
        text_operations(fake),
        [
            ("generate", ["Oi"]),
            ("queue", ["Bom  dia,\ncliente!", "Um.", "Dois três."]),
            ("generate", ["Cumprimente"]),
            ("fail_next", ["model down"]),
            ("chat", [TALK]),
            ("chat", [TALK]),
            ("stream", ["Conte"]),
            ("stream", [" Conte\tde   novo "]),
            ("chat", [[]]),
            ("stream_chat", [TALK]),
            ("fail_next", ["cut"]),
            ("stream_chat", [TALK]),
            ("fail_next", ["cut again"]),
            ("stream", ["Conte"]),
            ("queue", [""]),
            ("stream_chat", [[]]),
        ],
    )
    return {
        "steps": steps,
        "calls": fake.calls,
        "state": {"prompts": fake.prompts, "conversations": fake.conversations},
    }


async def record_tool_fake() -> dict[str, Any]:
    """Drive ``FakeToolStreamingBackend``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeToolStreamingBackend()

    async def queue_tool_calls(calls: list[dict[str, Any]], preface: str) -> None:
        fake.queue_tool_calls(*calls, preface=preface)

    async def chat_with_tools(messages: Messages, tools: list[Any]) -> dict[str, Any]:
        return await fake.chat_with_tools(messages, tools)

    async def stream_chat_with_tools(messages: Messages, tools: list[Any]) -> list[Any]:
        return await pieces(fake.stream_chat_with_tools(messages, tools))

    steps = await drive(
        {
            **text_operations(fake),
            "queue_tool_calls": queue_tool_calls,
            "chat_with_tools": chat_with_tools,
            "stream_chat_with_tools": stream_chat_with_tools,
        },
        [
            ("chat_with_tools", [TALK, TOOLS]),
            ("queue_tool_calls", [[CALL], "Vou ver."]),
            ("queue", ["São 10h.", "Até logo."]),
            ("chat", [TALK]),
            ("chat_with_tools", [TALK, TOOLS]),
            ("chat_with_tools", [TALK, []]),
            ("stream_chat", [TALK]),
            ("fail_next", ["model down"]),
            ("chat_with_tools", [TALK, TOOLS]),
            ("queue_tool_calls", [[CALL, CALL], ""]),
            ("queue_tool_calls", [[CALL], "Já vejo isso."]),
            ("queue_tool_calls", [[], "Nada a chamar."]),
            ("queue", ["Fim da conversa."]),
            ("stream_chat_with_tools", [TALK, TOOLS]),
            ("stream_chat_with_tools", [TALK, TOOLS]),
            ("generate", ["Oi"]),
            ("stream_chat_with_tools", [TALK, TOOLS]),
            ("stream_chat_with_tools", [TALK, TOOLS]),
            ("stream_chat_with_tools", [[], []]),
            ("fail_next", ["cut"]),
            ("stream_chat_with_tools", [TALK, TOOLS]),
        ],
    )
    return {
        "steps": steps,
        "calls": fake.calls,
        "state": {
            "prompts": fake.prompts,
            "conversations": fake.conversations,
            "tool_specs": fake.tool_specs,
        },
    }


async def record_structured_fake() -> dict[str, Any]:
    """Drive ``FakeStructuredBackend``.

    An empty queue is a ``LookupError`` and a reply of another schema a
    ``TypeError``: both are written as ``failed``, with their message.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeStructuredBackend()

    async def fail(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def queue(schema: str, values: dict[str, Any]) -> None:
        fake.queue(SCHEMAS[schema](**values))

    async def chat_structured(messages: Messages, schema: str, options: dict[str, Any]) -> Any:
        return await fake.chat_structured(messages, SCHEMAS[schema], **options)

    async def generate_structured(prompt: str, schema: str, system: str | None, options: dict[str, Any]) -> Any:
        return await fake.generate_structured(prompt, SCHEMAS[schema], system=system, **options)

    steps = await drive(
        {
            "fail_next": fail,
            "queue": queue,
            "chat_structured": chat_structured,
            "generate_structured": generate_structured,
        },
        [
            ("chat_structured", [TALK, "Invoice", {}]),
            ("queue", ["Invoice", {"total": 90, "note": "à vista"}]),
            ("queue", ["Ticket", {"subject": "Troca"}]),
            ("queue", ["Invoice", {"total": 1}]),
            ("fail_next", ["model down"]),
            ("chat_structured", [TALK, "Invoice", {}]),
            ("chat_structured", [TALK, "Invoice", {"seed": 7}]),
            ("chat_structured", [TALK, "Invoice", {}]),
            ("chat_structured", [[], "Invoice", {}]),
            ("chat_structured", [TALK, "Ticket", {}]),
            ("generate_structured", ["Leia", "Ticket", None, {}]),
            ("queue", ["Ticket", {"subject": "Troca"}]),
            ("queue", ["Ticket", {"subject": "Frete"}]),
            ("generate_structured", ["Leia", "Ticket", "Seja breve.", {"seed": 7, "think": False, "truncate": True}]),
            ("generate_structured", ["Leia", "Ticket", "", {}]),
        ],
    )
    return {
        "steps": steps,
        "calls": fake.calls,
        "state": {
            "prompts": fake.prompts,
            "requests": [
                {
                    "method": request.method,
                    "messages": request.messages,
                    "schema": request.schema.__name__,
                    "options": {
                        **request.options,
                        **{
                            name: value
                            for name, value in (("think", request.think), ("truncate", request.truncate))
                            if value is not None
                        },
                    },
                }
                for request in fake.requests
            ],
        },
    }


async def record_search_fake() -> dict[str, Any]:
    """Drive ``FakeWebSearchBackend``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeWebSearchBackend()

    async def fail(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def add_results(query: str, titles: list[str]) -> None:
        fake.add_results(query, [SearchResult(title=title, url=f"https://{title}.test") for title in titles])

    async def search(query: str, max_results: int) -> Any:
        return plain(await fake.search(query, max_results=max_results))

    steps = await drive(
        {"fail_next": fail, "add_results": add_results, "search": search},
        [
            ("search", ["prazo", 3]),
            ("add_results", ["Straße e PRAZO", ["a", "b", "c"]]),
            ("search", ["STRASSE E prazo", 2]),
            ("search", ["straße e prazo", 9]),
            ("search", ["straße e prazo", 0]),
            ("add_results", ["STRASSE e prazo", ["d"]]),
            ("fail_next", ["engine down"]),
            ("search", ["straße e prazo", 3]),
            ("search", ["straße e prazo", 3]),
        ],
    )
    return {"steps": steps, "calls": fake.calls, "state": fake.queries}


async def record_moderation_fake() -> dict[str, Any]:
    """Drive ``FakeModerationBackend``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeModerationBackend()

    async def fail(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def flag(substring: str) -> None:
        fake.flag(substring)

    async def flag_as(substring: str, category: str) -> None:
        fake.flag(substring, category=category)

    async def check(text: str) -> Any:
        return plain(await fake.check(text))

    steps = await drive(
        {"fail_next": fail, "flag": flag, "flag_as": flag_as, "check": check},
        [
            ("check", ["Straße"]),
            ("flag", ["STRASSE"]),
            ("flag_as", ["rua", "place"]),
            ("flag_as", ["ruas", "place"]),
            ("flag_as", ["bobo", "insult"]),
            ("check", ["A straße é bobo e tem ruas"]),
            ("check", ["RUA"]),
            ("fail_next", ["down"]),
            ("check", ["rua"]),
            ("flag_as", ["strasse", "insult"]),
            ("check", ["straße"]),
            ("check", [""]),
        ],
    )
    return {"steps": steps, "calls": fake.calls, "state": fake.checked}


async def record_genai_fakes() -> dict[str, Any]:
    """Record the ``genai`` fakes.

    Returns:
        dict[str, Any]: The sections, by name.
    """
    return {
        "genai_text": await record_text_fake(None),
        "genai_text_default": await record_text_fake("Sempre igual"),
        "genai_tools": await record_tool_fake(),
        "genai_structured": await record_structured_fake(),
        "genai_moderation": await record_moderation_fake(),
        "genai_search": await record_search_fake(),
    }
