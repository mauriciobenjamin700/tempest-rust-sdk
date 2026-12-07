"""Record the Python text matching helpers for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/text.json`` and the Unicode data
the Rust port embeds to ``crates/tempest-rust-sdk/src/text/unicode_tables.json``:

- ``unicode``: the ``unicodedata`` version, and a SHA-256 over
  ``strip_accents`` and ``normalize_text`` of every code point (surrogates
  excepted), so the Rust tables are checked against the whole code space;
- ``normalize`` / ``tokenize``: hand-picked strings;
- ``levenshtein``: hand-picked pairs and seeded random pairs, each with
  several ``limit`` values, plus ``similarity`` and ``trigrams``;
- ``max_edits``: a grid of lengths and cutoffs;
- ``fuzzy``: ``FuzzyIndex`` scenarios (``len``, ``exact`` and ``search``
  with ``limit`` / ``cutoff``, including the ``ValueError``).

The tables are what Python's ``unicodedata`` knows and Rust's standard
library may not (Python 3.13 ships Unicode 15.1): which code points are
assigned, which are letters or digits (``str.isalnum``, the ``[^\\W_]`` the
tokenizer matches) and where ``str.casefold`` differs from ``str.lower``.
"""

from __future__ import annotations

import hashlib
import json
import pathlib
import random
import sys
import unicodedata
from typing import Any

from tempest_fastapi_sdk.text import (
    FuzzyIndex,
    levenshtein,
    max_edits,
    normalize_text,
    similarity,
    strip_accents,
    tokenize,
    trigrams,
)

SURROGATES: range = range(0xD800, 0xE000)
"""Code points a Rust ``char`` cannot hold."""


def _code_points() -> list[int]:
    """Every code point except the surrogates.

    Returns:
        list[int]: ``0..=0x10FFFF`` without ``0xD800..0xE000``.
    """
    return [point for point in range(sys.maxunicode + 1) if point not in SURROGATES]


def _ranges(predicate: Any) -> list[list[int]]:
    """Collapse the code points matching ``predicate`` into inclusive ranges.

    Args:
        predicate (Any): A callable taking one character.

    Returns:
        list[list[int]]: ``[start, end]`` pairs, ascending.
    """
    found: list[list[int]] = []
    for point in range(sys.maxunicode + 1):
        if predicate(chr(point)):
            if found and found[-1][1] == point - 1:
                found[-1][1] = point
            else:
                found.append([point, point])
    return found


def unicode_tables() -> dict[str, Any]:
    """The Unicode data the Rust port embeds.

    Returns:
        dict[str, Any]: Version, assigned and word ranges, and the casefold
        exceptions as ``[code point, folded]``.
    """
    return {
        "unidata_version": unicodedata.unidata_version,
        "assigned": _ranges(lambda char: unicodedata.category(char) != "Cn"),
        "word": _ranges(lambda char: char.isalnum()),
        "casefold": [
            [point, chr(point).casefold()]
            for point in _code_points()
            if chr(point).casefold() != chr(point).lower()
        ],
    }


def _digest() -> dict[str, Any]:
    """Hash the per-character results over the whole code space.

    Returns:
        dict[str, Any]: The hex digest and how many code points went in.
    """
    hasher = hashlib.sha256()
    points: list[int] = _code_points()
    for point in points:
        char = chr(point)
        line = f"{point:x}\t{strip_accents(char)}\t{normalize_text(char)}\n"
        hasher.update(line.encode("utf-8", "surrogatepass"))
    return {"sha256": hasher.hexdigest(), "count": len(points)}


TEXTS: list[str] = [
    "",
    "   ",
    "São Paulo",
    "  São José-dos Campos/SP ",
    "SÃO  PAULO!",
    "straße STRASSE ẞ",
    "ﬁnance ﬂow Ⅻ ½ ² ①",
    "ΣΑΣ σας ς",
    "İstanbul ı",
    "ǰ ŉ ﬀ",
    "a_b__c",
    "x́y ́",
    "한국어 日本語 العربية हिन्दी",
    "Ⓐ ⓑ 🙂 emoji👍🏽",
    "café\tCAFÉ\nCafé",
    "0123 ٠١٢ ۴۵ १२",
    "Ꭰ ꭰ ﬆ",
    "µ μ ſ",
]
"""Strings for ``strip_accents`` / ``normalize_text`` / ``tokenize``."""

PAIRS: list[tuple[str, str]] = [
    ("", ""),
    ("", "abc"),
    ("abc", ""),
    ("abc", "abc"),
    ("paolo", "paulo"),
    ("soa", "sao"),
    ("ca", "abc"),
    ("abcdef", "badcfe"),
    ("kitten", "sitting"),
    ("sao paulo", "sao paolo"),
    ("são", "sao"),
    ("😀a", "a😀"),
    ("flaw", "lawn"),
    ("a", "bbbbbbbbbb"),
    ("abcdefghij", "jihgfedcba"),
]
"""Hand-picked edit distance cases."""

LIMITS: list[int | None] = [None, 0, 1, 2, 3, 5]
"""The ``limit`` values every pair runs with."""


def _random_pairs() -> list[tuple[str, str]]:
    """Seeded random pairs over a small alphabet, so swaps are common.

    Returns:
        list[tuple[str, str]]: 300 pairs of length 0 to 8.
    """
    generator = random.Random(20261206)
    pairs: list[tuple[str, str]] = []
    for _ in range(300):
        left = "".join(generator.choice("abcá") for _ in range(generator.randint(0, 8)))
        right = "".join(generator.choice("abcá") for _ in range(generator.randint(0, 8)))
        pairs.append((left, right))
    return pairs


def record_levenshtein() -> list[dict[str, Any]]:
    """Run every pair through the similarity helpers.

    Returns:
        list[dict[str, Any]]: One entry per pair.
    """
    cases: list[dict[str, Any]] = []
    for left, right in [*PAIRS, *_random_pairs()]:
        cases.append(
            {
                "left": left,
                "right": right,
                "distances": [
                    {"limit": limit, "distance": levenshtein(left, right, limit=limit)}
                    for limit in LIMITS
                ],
                "similarity": similarity(left, right),
            }
        )
    return cases


CUTOFFS: list[float] = [0.05, 0.1, 0.25, 0.5, 0.6, 0.7, 0.75, 0.8, 0.85, 0.9, 0.95, 1.0]
"""Cutoffs for the ``max_edits`` grid."""

CITIES: list[tuple[str, int]] = [
    ("São Paulo", 1),
    ("Santos", 2),
    ("Santo André", 3),
    ("São José dos Campos", 4),
    ("São José", 5),
    ("Rio de Janeiro", 6),
    ("Rio", 7),
    ("sao paulo", 8),
    ("Campinas", 9),
    ("Sorocaba", 10),
    ("ebfg", 11),
    ("!!!", 12),
    ("Belo Horizonte", 13),
    ("Bauru", 14),
    ("Barueri", 15),
    ("Ouro", 16),
    ("Euro", 17),
]
"""Entries of the index scenarios; ``"!!!"`` normalizes to nothing."""

SEARCHES: list[dict[str, Any]] = [
    {"query": "sao paolo"},
    {"query": "SÃO PAULO"},
    {"query": "santo", "cutoff": 0.6},
    {"query": "santo", "cutoff": 0.6, "limit": None},
    {"query": "santo", "cutoff": 0.6, "limit": 1},
    {"query": "santo", "cutoff": 0.6, "limit": 0},
    {"query": "efbg", "cutoff": 0.75},
    {"query": "efbg", "cutoff": 0.5, "limit": None},
    {"query": "rio", "cutoff": 0.3, "limit": None},
    {"query": "sao jose", "limit": None, "cutoff": 0.5},
    {"query": "sao paulo", "cutoff": 1.0},
    {"query": "sao paulx", "cutoff": 1.0},
    {"query": "", "cutoff": 0.5},
    {"query": "???"},
    {"query": "barueri", "cutoff": 0.4, "limit": None},
    {"query": "b", "cutoff": 0.05, "limit": None},
    {"query": "auro", "cutoff": 0.7, "limit": None},
    {"query": "x", "cutoff": 0.0},
    {"query": "x", "cutoff": 1.5},
    {"query": "x", "cutoff": -0.5},
]
"""Searches run against :data:`CITIES`."""

EXACTS: list[str] = ["SAO PAULO", "santos", "Santos!", "nowhere", "", "!!!"]
"""Exact lookups run against :data:`CITIES`."""


def record_fuzzy() -> dict[str, Any]:
    """Run the index scenarios.

    Returns:
        dict[str, Any]: Entries, length, exact lookups and searches.
    """
    index: FuzzyIndex[int] = FuzzyIndex(CITIES)
    searches: list[dict[str, Any]] = []
    for case in SEARCHES:
        options = {key: value for key, value in case.items() if key != "query"}
        try:
            matches = index.search(case["query"], **options)
        except ValueError as error:
            searches.append({**case, "error": str(error)})
            continue
        searches.append(
            {
                **case,
                "matches": [
                    {"key": match.key, "value": match.value, "score": match.score} for match in matches
                ],
            }
        )
    empty: FuzzyIndex[int] = FuzzyIndex()
    return {
        "entries": [list(entry) for entry in CITIES],
        "len": len(index),
        "empty_len": len(empty),
        "empty_search": [match.key for match in empty.search("abc", cutoff=0.1)],
        "exact": [{"query": query, "values": index.exact(query)} for query in EXACTS],
        "searches": searches,
    }


def record_text() -> dict[str, Any]:
    """Record every case of the ``text`` module.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return {
        "unicode": {"unidata_version": unicodedata.unidata_version, **_digest()},
        "normalize": [
            {"text": text, "strip_accents": strip_accents(text), "normalize_text": normalize_text(text)}
            for text in TEXTS
        ],
        "tokenize": [
            {
                "text": text,
                "tokens": [
                    {"text": token.text, "start": token.start, "end": token.end, "original": token.original}
                    for token in tokenize(text)
                ],
            }
            for text in TEXTS
        ],
        "levenshtein": record_levenshtein(),
        "trigrams": [{"text": text, "trigrams": sorted(trigrams(text))} for text in ["", "a", "rio", "sao paulo", "aaaa"]],
        "max_edits": [
            {"length": length, "cutoff": cutoff, "edits": max_edits(length, cutoff)}
            for length in [0, 1, 2, 3, 4, 5, 7, 10, 13, 20, 33]
            for cutoff in CUTOFFS
        ],
        "fuzzy": record_fuzzy(),
    }


def write_unicode_tables(path: pathlib.Path) -> None:
    """Write the Unicode tables the Rust ``text`` module embeds.

    Args:
        path (pathlib.Path): Destination of ``unicode_tables.json``.
    """
    path.write_text(json.dumps(unicode_tables(), ensure_ascii=False, separators=(",", ":")) + "\n")
