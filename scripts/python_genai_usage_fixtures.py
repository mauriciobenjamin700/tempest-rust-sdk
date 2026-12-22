"""Record the usage store and the metrics of ``genai`` for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai_usage.json``. Sections:

- ``columns``: what ``BaseAIUsageModel`` adds to a table.
- ``refused``: the prices the store does not take.
- ``estimates``: ``estimate_cost`` for each price list.
- ``recorded``: what ``record`` and ``record_duration`` store.
- ``rows`` / ``queries``: a table and what every aggregate answers over it.
- ``metrics``: what ``GenAIMetrics`` exposes after a list of calls.
- ``hosted_generator_records``: whether ``OpenAICompatGenerator`` writes to
  the ``metrics`` it takes.
- ``ollama``: what ``OllamaGenerator`` counts, and whether ``OllamaEmbedder``
  counts anything.
"""

import asyncio
import json
import tempfile
from dataclasses import asdict
from datetime import date, datetime, timedelta
from pathlib import Path
from typing import Any
from uuid import UUID

import httpx
import prometheus_client
from python_metrics_fixtures import scripted_clocks

from tempest_fastapi_sdk import AsyncDatabaseManager, BaseModel
from tempest_fastapi_sdk.genai.metrics import GenAIMetrics
from tempest_fastapi_sdk.genai.ollama import OllamaEmbedder, OllamaGenerator
from tempest_fastapi_sdk.genai.openai_compat import OpenAICompatGenerator
from tempest_fastapi_sdk.genai.tokens import TokenUsage
from tempest_fastapi_sdk.genai.usage import AIUsageStore, BaseAIUsageModel, make_ai_usage_model

UsageModel: type[BaseAIUsageModel] = make_ai_usage_model(
    tablename="contract_ai_usage", class_name="ContractUsageModel"
)

ANA: str = "11111111-1111-4111-8111-111111111111"
BIA: str = "22222222-2222-4222-8222-222222222222"
NOBODY_KNOWN: str = "33333333-3333-4333-8333-333333333333"

VALUES: list[str] = [
    "subject_id",
    "service",
    "model",
    "input_tokens",
    "output_tokens",
    "total_tokens",
    "duration_seconds",
    "cache_hit_tokens",
]

ROWS: list[list[Any]] = [
    ["2026-01-09T12:00:00+00:00", ANA, "summary", "m-1", 1200, 300, 1500, None, 0],
    ["2026-01-10T00:00:00+00:00", ANA, "summary", "m-1", 700, 77, 777, None, 512],
    ["2026-01-10T01:30:00+00:00", BIA, "chat", "m-2", 90, 11, 101, None, None],
    ["2026-01-10T23:59:59.999999+00:00", ANA, "chat", "m-2", 333, 33, 400, None, 100],
    ["2026-01-11T00:00:00+00:00", BIA, "summary", "m-1", 5000, 2500, 7500, None, 4096],
    ["2026-01-11T02:00:00+00:00", None, "sweep", None, 40, 2, 42, None, 0],
    ["2026-01-11T03:00:00+00:00", ANA, None, "whisper", 0, 0, 0, 12.5, 0],
    ["2026-01-12T10:00:00+00:00", BIA, None, "whisper", 0, 0, 0, 0.25, None],
    ["2026-01-12T11:00:00+00:00", None, None, None, 0, 0, 0, 3.0, 0],
]

PRICES: list[dict[str, float | None]] = [
    {},
    {"price_input_per_1k": 0.00014, "price_output_per_1k": 0.00028},
    {"price_input_per_1k": 0.00014, "price_output_per_1k": 0.00028, "price_cache_hit_per_1k": 0.000014},
    {"price_input_per_1k": 3.0, "price_cache_hit_per_1k": 0.0},
    {"price_output_per_1k": 0.1},
    {"price_cache_hit_per_1k": 0.5},
]

COUNTS: list[list[int]] = [
    [0, 0, 0],
    [1, 1, 0],
    [1234, 567, 0],
    [1234, 567, 1000],
    [1234, 567, 9999],
    [1234, 567, -5],
    [987654321, 123456789, 987654320],
    [7, 3, 2],
]

WINDOWS: list[list[Any]] = [
    [None, None],
    [None, ANA],
    [None, BIA],
    [None, NOBODY_KNOWN],
    ["2026-01-10T00:00:00+00:00", None],
    ["2026-01-10T00:00:00.000001+00:00", ANA],
    ["2026-01-11T00:00:00+00:00", BIA],
    ["2030-01-01T00:00:00+00:00", None],
    [3153600000, ANA],
    [1, None],
]
"""``[since, subject_id]``: an instant, or how many seconds ago."""


def plain(value: Any) -> Any:
    """Turn a dataclass, or a list of them, into JSON.

    Args:
        value (Any): The answer of an aggregate.

    Returns:
        Any: The JSON value.
    """
    if isinstance(value, list):
        return [plain(item) for item in value]
    return {
        key: str(item) if isinstance(item, (UUID, date)) else item for key, item in asdict(value).items()
    }


def since_of(value: Any) -> datetime | timedelta | None:
    """Read the ``since`` of a window.

    Args:
        value (Any): An instant, a number of seconds or ``None``.

    Returns:
        datetime | timedelta | None: The argument of the store.
    """
    if value is None:
        return None
    return timedelta(seconds=value) if isinstance(value, int) else datetime.fromisoformat(value)


def stored(row: BaseAIUsageModel | None) -> dict[str, Any] | None:
    """The usage columns of a stored row.

    Args:
        row (BaseAIUsageModel | None): The row, or ``None``.

    Returns:
        dict[str, Any] | None: The columns, ids as text.
    """
    if row is None:
        return None
    values = {name: getattr(row, name) for name in VALUES}
    values["subject_id"] = None if row.subject_id is None else str(row.subject_id)
    return values


async def record_calls(db: AsyncDatabaseManager) -> list[dict[str, Any]]:
    """Record a call of each kind.

    Args:
        db (AsyncDatabaseManager): The database.

    Returns:
        list[dict[str, Any]]: The arguments and the row each one stored.
    """
    store = AIUsageStore(db, model=UsageModel)
    calls: list[dict[str, Any]] = [
        {"subject_id": ANA, "service": "summary", "model": "m-1", "usage": [12, 3, 15, 4]},
        {"subject_id": None, "service": "sweep", "model": None, "usage": [12, 3, 20, 0]},
        {"subject_id": ANA, "service": "summary", "model": "m-1", "usage": None},
        {"subject_id": ANA, "service": "summary", "model": "m-1", "usage": [12, 3, 0, 0]},
        {"subject_id": BIA, "seconds": 2.75, "model": "whisper"},
        {"subject_id": None, "seconds": 0.0, "model": None},
    ]
    recorded: list[dict[str, Any]] = []
    for call in calls:
        subject = None if call["subject_id"] is None else UUID(call["subject_id"])
        if "seconds" in call:
            row = await store.record_duration(subject_id=subject, seconds=call["seconds"], model=call["model"])
        else:
            usage = None if call["usage"] is None else TokenUsage(*call["usage"])
            row = await store.record(
                subject_id=subject, service=call["service"], usage=usage, model=call["model"]
            )
        recorded.append({"call": call, "row": stored(row)})
    return recorded


async def record_queries(db: AsyncDatabaseManager) -> list[dict[str, Any]]:
    """Run every aggregate over ``ROWS``.

    Args:
        db (AsyncDatabaseManager): The database, with an empty table.

    Returns:
        list[dict[str, Any]]: One entry per window.
    """
    async with db.get_session_context() as session:
        for created_at, subject, *values in ROWS:
            row = dict(zip(VALUES[1:], values, strict=True))
            session.add(
                UsageModel(
                    created_at=datetime.fromisoformat(created_at),
                    subject_id=None if subject is None else UUID(subject),
                    **row,
                )
            )
        await session.commit()
    store = AIUsageStore(db, model=UsageModel, **PRICES[2])  # type: ignore[arg-type]
    queries: list[dict[str, Any]] = []
    for since, subject in WINDOWS:
        window: dict[str, Any] = {
            "since": since_of(since),
            "subject_id": None if subject is None else UUID(subject),
        }
        entry: dict[str, Any] = {
            "since": since,
            "subject_id": subject,
            "totals": plain(await store.totals(**window)),
            "by_service": plain(await store.by_service(**window)),
            "per_day": plain(await store.per_day(**window)),
            "per_day_whole": plain(await store.per_day(**window, by_service=False)),
        }
        if subject is None:
            entry["top_subjects"] = {
                str(limit): plain(await store.top_subjects(window["since"], limit=limit)) for limit in (1, 20)
            }
        queries.append(entry)
    return queries


def record_estimates() -> list[dict[str, Any]]:
    """Price ``COUNTS`` with each price list.

    Returns:
        list[dict[str, Any]]: The prices and the estimates.
    """
    recorded: list[dict[str, Any]] = []
    for prices in PRICES:
        store = AIUsageStore(None, model=UsageModel, **prices)  # type: ignore[arg-type]
        recorded.append(
            {
                "prices": prices,
                "costs": [
                    store.estimate_cost(sent, produced, cache_hit_tokens=cached)
                    for sent, produced, cached in COUNTS
                ],
            }
        )
    return recorded


def record_refused() -> list[dict[str, Any]]:
    """The prices the constructor refuses, and its message.

    Returns:
        list[dict[str, Any]]: One entry per price list.
    """
    refused: list[dict[str, Any]] = []
    for name in ("price_input_per_1k", "price_output_per_1k", "price_cache_hit_per_1k"):
        try:
            AIUsageStore(None, model=UsageModel, **{name: -0.1})  # type: ignore[arg-type]
        except ValueError as error:
            refused.append({"prices": {name: -0.1}, "error": str(error)})
    return refused


async def record_metrics() -> dict[str, Any]:
    """Record a list of calls and expose them.

    The gauges of ``observe_inventory`` describe the engines a process
    loaded, which the port leaves out; they are not on the exposition kept.

    Returns:
        dict[str, Any]: The calls and the exposition, one per namespace.
    """
    calls: list[list[Any]] = [
        ["m-1", "generate", 0.25, 12, 3, "ok"],
        ["m-1", "chat", 7.5, 100, None, "ok"],
        ["m-1", "chat", 0.004, None, None, "error"],
        ["m-2", "embed", 20.0, 0, 0, "ok"],
        ['m-"3"', "generate", 1.0, 5, 0, "ok"],
    ]
    expositions: dict[str, str] = {}
    for namespace in ("genai", "loja"):
        registry = prometheus_client.CollectorRegistry()
        with scripted_clocks():
            metrics = GenAIMetrics(namespace=namespace, registry=registry)
            for model, op, seconds, sent, produced, status in calls:
                metrics.record(model, op, seconds, tokens_in=sent, tokens_out=produced, status=status)
            metrics.record_tokens("m-2", tokens_in=8, tokens_out=9)
        for gauge in (metrics._models_loaded, metrics._models_known, metrics._vram_free):
            registry.unregister(gauge)
        expositions[namespace] = prometheus_client.generate_latest(registry).decode()
    return {"calls": calls, "expositions": expositions}


async def hosted_generator_records() -> bool:
    """Whether ``OpenAICompatGenerator(metrics=...)`` records its calls.

    Returns:
        bool: Whether one call left a sample.
    """
    registry = prometheus_client.CollectorRegistry()
    reply = {
        "choices": [{"message": {"role": "assistant", "content": "oi"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4},
    }
    transport = httpx.MockTransport(lambda _request: httpx.Response(200, json=reply))
    generator = OpenAICompatGenerator(
        "m-1",
        api_key="test-key",
        base_url="http://hosted.local",
        metrics=GenAIMetrics(registry=registry),
        transport=transport,
    )
    await generator.generate("oi")
    return "m-1" in prometheus_client.generate_latest(registry).decode()


OLLAMA_REPLIES: list[list[Any]] = [
    [200, {"response": "oi", "prompt_eval_count": 7, "eval_count": 2}],
    [200, {"message": {"role": "assistant", "content": "oi"}, "prompt_eval_count": 11, "eval_count": 5}],
    [200, {"message": {"role": "assistant", "content": "oi"}, "eval_count": 3}],
    [404, {"error": "model not found"}],
]


async def record_ollama() -> dict[str, Any]:
    """Call the Ollama backends with metrics.

    Returns:
        dict[str, Any]: The replies, the samples of the generator and whether
        the embedder left one.
    """
    registry = prometheus_client.CollectorRegistry()
    metrics = GenAIMetrics(registry=registry)
    left = list(OLLAMA_REPLIES)

    def answer(_request: httpx.Request) -> httpx.Response:
        status, body = left.pop(0)
        return httpx.Response(status, json=body)

    generator = OllamaGenerator("m", num_ctx=4096, metrics=metrics, transport=httpx.MockTransport(answer))
    turns = [{"role": "user", "content": "oi"}]
    await generator.generate("oi")
    await generator.chat(turns)
    await generator.chat(turns)
    try:
        await generator.chat(turns)
    except Exception as error:
        failed = type(error).__name__
    samples = [
        line
        for line in prometheus_client.generate_latest(registry).decode().splitlines()
        if not line.startswith("#") and "_total{" in line
    ]
    empty = prometheus_client.CollectorRegistry()
    vectors = httpx.MockTransport(lambda _request: httpx.Response(200, json={"embeddings": [[0.5]]}))
    await OllamaEmbedder("m", metrics=GenAIMetrics(registry=empty), transport=vectors).embed(["oi"])
    return {
        "replies": OLLAMA_REPLIES,
        "samples": samples,
        "failed": failed,
        "embedder_records": "embed" in prometheus_client.generate_latest(empty).decode(),
    }


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    base = {"id", "is_active", "created_at", "updated_at"}
    with tempfile.TemporaryDirectory() as directory:
        sections: list[Any] = []
        for index, scenario in enumerate((record_calls, record_queries)):
            db = AsyncDatabaseManager(f"sqlite+aiosqlite:///{Path(directory) / f'{index}.db'}")
            await db.connect()
            async with db.engine.begin() as connection:
                await connection.run_sync(BaseModel.metadata.create_all, tables=[UsageModel.__table__])
            sections.append(await scenario(db))
            await db.disconnect()
    return {
        "columns": [
            {
                "name": column.name,
                "type": str(column.type),
                "nullable": column.nullable,
                "index": bool(column.index),
            }
            for column in UsageModel.__table__.columns
            if column.name not in base
        ],
        "refused": record_refused(),
        "counts": COUNTS,
        "estimates": record_estimates(),
        "recorded": sections[0],
        "rows": ROWS,
        "queries": sections[1],
        "metrics": await record_metrics(),
        "hosted_generator_records": await hosted_generator_records(),
        "ollama": await record_ollama(),
    }


def record_genai_usage() -> dict[str, Any]:
    """Record ``genai_usage.json``.

    Returns:
        dict[str, Any]: The content of the fixture.
    """
    return asyncio.run(_record())


if __name__ == "__main__":
    print(json.dumps(record_genai_usage(), ensure_ascii=False, indent=2))
