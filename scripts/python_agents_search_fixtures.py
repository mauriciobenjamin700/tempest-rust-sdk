"""Record the Python lookup tools of an agent for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/agents_search.json``. The embedder
counts letters and the municipalities ship with the SDK: no model and no
network. Sections:

- ``specs``: what the model is told about each tool.
- ``entries``: the list behind every index.
- ``names``: per call, the index, the arguments and the text or the error.
- ``municipalities``: per call, the arguments and the text or the error.
"""

import asyncio
from typing import Any

from python_genai_rag_fixtures import CountingEmbedder

from tempest_fastapi_sdk.agents import AgentTool, AgentToolError, municipality_search_tool, name_search_tool
from tempest_fastapi_sdk.genai.rag import HybridNameIndex, SemanticNameIndex
from tempest_fastapi_sdk.text import FuzzyIndex

ENTRIES: list[tuple[str, str]] = [
    ("Camiseta básica de algodão", "SKU-1"),
    ("Calçado esportivo", "SKU-2"),
    ("Tênis de corrida", "SKU-3"),
    ("Tenis de Corrida", "SKU-4"),
    ("Boné", "SKU-5"),
    ("Relógio de pulso", "SKU-6"),
    ("Meia", "SKU-7"),
]
"""The products behind every index; two spell the same name."""

NAME_CALLS: list[dict[str, Any]] = [
    {"query": "tenis de corida"},
    {"query": "  bone "},
    {"query": "camizeta basica"},
    {"query": "tênis de corrida", "limit": 1},
    {"query": "tênis de corrida", "limit": "2"},
    {"query": "tênis de corrida", "limit": 0},
    {"query": "tênis de corrida", "limit": 2.9},
    {"query": "geladeira"},
    {"query": "it's a \"fridge\"\n"},
    {"query": "%"},
    {"query": 7},
    {"query": "   "},
    {},
]
"""What a model asks of each index."""

CITY_CALLS: list[dict[str, Any]] = [
    {"text": "moro em sao jose dos campos - sp"},
    {"text": "bom jesus"},
    {"text": "bom jesus", "uf": "PI"},
    {"text": "bom jesus", "uf": " pi "},
    {"text": "vou pra floripa semana que vem", "uf": "SC"},
    {"text": "de Campinas para São Paulo"},
    {"text": "sao paolo"},
    {"text": "campinas", "uf": ""},
    {"text": "campinas", "uf": None},
    {"text": "campinas", "uf": "XX"},
    {"text": "campinas", "uf": "são paulo"},
    {"text": "campinas", "uf": 3},
    {"text": "estou feliz hoje"},
    {"text": "  "},
    {},
]
"""What a model asks of the municipality tool."""


async def _said(tool: AgentTool, arguments: dict[str, Any]) -> dict[str, Any]:
    """Call a tool outside an agent.

    Args:
        tool (AgentTool): The tool.
        arguments (dict[str, Any]): What the model passes.

    Returns:
        dict[str, Any]: The arguments with the ``text`` or the ``error``.
    """
    try:
        return {"arguments": arguments, "text": str(await tool.handler(arguments, None))}
    except AgentToolError as error:
        return {"arguments": arguments, "error": str(error)}


async def record_agents_search_async() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    indexes: dict[str, Any] = {
        "fuzzy": FuzzyIndex(ENTRIES),
        "semantic": SemanticNameIndex(CountingEmbedder(), ENTRIES),
        "hybrid": HybridNameIndex(CountingEmbedder(), ENTRIES),
    }
    names: list[dict[str, Any]] = []
    for index_name, index in indexes.items():
        tool = name_search_tool(index)
        names.extend([{"index": index_name, **await _said(tool, arguments)} for arguments in NAME_CALLS])
    cities = municipality_search_tool()
    return {
        "specs": [name_search_tool(FuzzyIndex()).to_spec(), cities.to_spec()],
        "entries": ENTRIES,
        "names": names,
        "municipalities": [await _said(cities, arguments) for arguments in CITY_CALLS],
    }


def record_agents_search() -> dict[str, Any]:
    """Run :func:`record_agents_search_async` on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(record_agents_search_async())
