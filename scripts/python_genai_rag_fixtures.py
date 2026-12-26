"""Record ``tempest_fastapi_sdk.genai.rag`` for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/genai_rag.json``. The pgvector half
is in ``scripts/python_genai_rag_pg_fixtures.py``. Sections:

- ``defaults``: constants, presets and keyword defaults.
- ``chunking``, ``schemas``, ``context``, ``fusion``, ``memory``: the pure
  functions, call by call.
- ``bm25``: ``rank_bm25.BM25Okapi`` over the tokens ``HybridRetriever`` makes.
- ``retriever``, ``hybrid``, ``names``: scenarios over a counting embedder,
  with the calls it received.
- ``searxng``, ``web``, ``extract``: scripted HTTP, with the requests sent.
- ``bugs``: what v1.0.0 does where the port chose otherwise.

No request leaves the process: the HTTP clients run on a ``MockTransport``.
``trafilatura`` is replaced by a stub that reads the text between ``<p>`` and
``</p>``, since the port takes the extractor from the caller. The names run
on the plain loop, not on NumPy, whose ``float32`` product depends on the
BLAS of the machine.
"""

import asyncio
import inspect
from collections.abc import Awaitable, Callable, Sequence
from datetime import UTC, datetime, timedelta
from types import SimpleNamespace
from typing import Any

import httpx
from pydantic import ValidationError
from rank_bm25 import BM25Okapi

from tempest_fastapi_sdk.genai import embedding_prefixes
from tempest_fastapi_sdk.genai.rag import (
    Chunk,
    ContentExtractor,
    Document,
    HybridNameIndex,
    HybridRetriever,
    InMemoryVectorStore,
    PgChatMemory,
    PgVectorStore,
    Retriever,
    SearchResult,
    SearxngBackend,
    SemanticNameIndex,
    WebSearch,
    build_context,
    chunk_text,
    reciprocal_rank_fusion,
)
from tempest_agents.genai.rag import extract, memory, name_search
from tempest_agents.genai.rag.hybrid import _tokenize
from tempest_agents.genai.rag.schemas import _chunk_identity
from tempest_fastapi_sdk.utils.http_client import HTTPClient

LETTERS: str = "aeiourstlmn"
"""The letters :class:`CountingEmbedder` counts, one component each."""

NOW: datetime = datetime(2026, 12, 22, 12, 0, tzinfo=UTC)
"""The frozen "now" of the memory ranking."""


def _count(texts: list[str]) -> list[list[float]]:
    """Embed each text as its letter counts, plus a tenth of its length.

    Args:
        texts (list[str]): The texts.

    Returns:
        list[list[float]]: One vector per text.
    """
    return [
        [float(text.lower().count(letter)) for letter in LETTERS] + [len(text) / 10] for text in texts
    ]


class CountingEmbedder:
    """An embedder with only ``embed``, which keeps what it was asked."""

    def __init__(self) -> None:
        """Start with no call."""
        self.calls: list[list[Any]] = []

    async def embed(self, texts: list[str], *, batch_size: int = 32) -> list[list[float]]:
        """Embed ``texts``.

        Args:
            texts (list[str]): The texts.
            batch_size (int): Ignored.

        Returns:
            list[list[float]]: One vector per text.
        """
        self.calls.append(["embed", list(texts)])
        return _count(texts)


class RoleEmbedder(CountingEmbedder):
    """An embedder that tells queries from passages."""

    async def embed_query(self, texts: list[str], *, batch_size: int = 32) -> list[list[float]]:
        """Embed queries.

        Args:
            texts (list[str]): The queries.
            batch_size (int): Ignored.

        Returns:
            list[list[float]]: One vector per query.
        """
        self.calls.append(["embed_query", list(texts)])
        return _count([f"nnn {text}" for text in texts])

    async def embed_passages(self, texts: list[str], *, batch_size: int = 32) -> list[list[float]]:
        """Embed passages.

        Args:
            texts (list[str]): The passages.
            batch_size (int): Ignored.

        Returns:
            list[list[float]]: One vector per passage.
        """
        self.calls.append(["embed_passages", list(texts)])
        return _count(texts)


class ShortestFirst:
    """A reranker that scores a chunk by how short it is."""

    async def rerank(
        self, query: str, chunks: Sequence[Chunk], *, top_k: int | None = None
    ) -> list[Chunk]:
        """Order ``chunks`` by length.

        Args:
            query (str): Ignored.
            chunks (Sequence[Chunk]): The candidates.
            top_k (int | None): How many to keep.

        Returns:
            list[Chunk]: The best ones, scored.
        """
        scored = [chunk.model_copy(update={"score": 1 / len(chunk.text)}) for chunk in chunks]
        return sorted(scored, key=lambda chunk: -(chunk.score or 0.0))[:top_k]


def _attempt(call: Callable[[], Any]) -> dict[str, Any]:
    """Run ``call`` and keep its result or its ``ValueError``.

    Args:
        call (Callable[[], Any]): What to run.

    Returns:
        dict[str, Any]: ``{"ok": ...}`` or ``{"error": message}``.
    """
    try:
        return {"ok": call()}
    except ValueError as error:
        return {"error": str(error)}


async def _attempt_async(call: Awaitable[Any]) -> dict[str, Any]:
    """Await ``call`` and keep its result or its error.

    Args:
        call (Awaitable[Any]): What to run.

    Returns:
        dict[str, Any]: ``{"ok": ...}`` or ``{"error": message}``.
    """
    try:
        return {"ok": await call}
    except (ValueError, RuntimeError) as error:
        return {"error": str(error)}


def _defaults_of(function: Callable[..., Any]) -> dict[str, Any]:
    """Read the keyword defaults of ``function``.

    Args:
        function (Callable[..., Any]): What to inspect.

    Returns:
        dict[str, Any]: Name to default, for the parameters that have one.
    """
    return {
        name: parameter.default
        for name, parameter in inspect.signature(function).parameters.items()
        if parameter.default is not inspect.Parameter.empty
    }


def _defaults() -> dict[str, Any]:
    """Record constants and keyword defaults.

    Returns:
        dict[str, Any]: The section.
    """
    functions: dict[str, Callable[..., Any]] = {
        "chunk_text": chunk_text,
        "build_context": build_context,
        "fusion": reciprocal_rank_fusion,
        "bm25": BM25Okapi.__init__,
        "retriever_search": Retriever.search,
        "retriever_retrieve": Retriever.retrieve,
        "hybrid": HybridRetriever.__init__,
        "hybrid_search": HybridRetriever.search,
        "hybrid_retrieve": HybridRetriever.retrieve,
        "semantic_search": SemanticNameIndex.search,
        "names": HybridNameIndex.__init__,
        "names_search": HybridNameIndex.search,
        "searxng": SearxngBackend.__init__,
        "web_retrieve": WebSearch.retrieve,
        "extractor": ContentExtractor.__init__,
        "extract_many": ContentExtractor.extract_many,
        "pg_store": PgVectorStore.__init__,
        "pg_store_search": PgVectorStore.search,
        "pg_memory": PgChatMemory.__init__,
    }
    return {
        "functions": {name: _defaults_of(function) for name, function in functions.items()},
        "min_lexical_word_length": name_search.MIN_LEXICAL_WORD_LENGTH,
        "redirect_statuses": sorted(extract.REDIRECT_STATUSES),
        "nomic": embedding_prefixes.NOMIC_EMBED_TEXT_PREFIXES,
        "e5": embedding_prefixes.MULTILINGUAL_E5_PREFIXES,
    }


CHUNKING: list[dict[str, Any]] = [
    {"text": "", "kwargs": {}},
    {"text": " \n\t\x1c ", "kwargs": {}},
    {"text": "abcdefghij", "kwargs": {"max_chars": 4, "overlap": 0}},
    {"text": "abcdefghij", "kwargs": {"max_chars": 4, "overlap": 3}},
    {"text": "abcdefghij", "kwargs": {"max_chars": 10, "overlap": 9}},
    {"text": "abcdefghij", "kwargs": {"max_chars": 6, "overlap": 2, "page": 3, "start_index": 7}},
    {"text": "ação  é   çã\U0001f600ü fim", "kwargs": {"max_chars": 5, "overlap": 1}},
    {"text": "a" + " " * 9 + "b", "kwargs": {"max_chars": 3, "overlap": 0}},
    {"text": "Pix é instantâneo. " * 150, "kwargs": {}},
    {"text": "x", "kwargs": {"max_chars": 0}},
    {"text": "x", "kwargs": {"max_chars": 5, "overlap": 5}},
    {"text": "x", "kwargs": {"max_chars": 5, "overlap": 6}},
]


def _chunking() -> list[dict[str, Any]]:
    """Record ``chunk_text``.

    Returns:
        list[dict[str, Any]]: Each case with its chunks or its error.
    """
    return [
        {
            **case,
            **_attempt(
                lambda case=case: [
                    chunk.model_dump() for chunk in chunk_text(case["text"], source=" kb ", **case["kwargs"])
                ]
            ),
        }
        for case in CHUNKING
    ]


BODIES: list[tuple[type[Any], dict[str, Any]]] = [
    (SearchResult, {"url": " https://a.example ", "title": " A\n", "score": "1.5", "extra": 1}),
    (SearchResult, {"title": "no url"}),
    (SearchResult, {"url": "u", "score": "high", "content": None}),
    (Chunk, {"text": "  body ", "source": " s ", "index": "3", "page": 2.0}),
    (Chunk, {"text": "t", "source": "s", "index": 1.5}),
    (Document, {"source": "s", "text": "t", "pages": [{"number": 1, "text": " p "}], "metadata": {"title": " T "}}),
    (Document, {"source": "s", "text": "t"}),
    (Document, {"source": "s", "text": "t", "pages": [{"number": "x"}]}),
]


def _schemas() -> dict[str, Any]:
    """Record what the models accept and the chunk identity.

    Returns:
        dict[str, Any]: ``bodies`` and ``identities``.
    """
    bodies: list[dict[str, Any]] = []
    for model, body in BODIES:
        case: dict[str, Any] = {"model": model.__name__, "body": body}
        try:
            case["ok"] = model.model_validate(body).model_dump()
        except ValidationError as error:
            case["errors"] = error.errors(include_url=False)
        bodies.append(case)
    chunks = [
        Chunk(text="a", source="s", index=0),
        Chunk(text="a", source="s", index=1, page=4, score=0.5),
        Chunk(text="ação 😀", source="https://a.example/ç", index=-2),
    ]
    return {
        "bodies": bodies,
        "identities": [[chunk.model_dump(), _chunk_identity(chunk)] for chunk in chunks],
    }


def _context() -> list[dict[str, Any]]:
    """Record ``build_context``.

    Returns:
        list[dict[str, Any]]: Each call with its block.
    """
    web = [
        SearchResult(title="Pix", url="https://a.example", snippet="curto", content="corpo longo é este"),
        SearchResult(url="https://b.example", snippet="só o snippet"),
        SearchResult(url="https://c.example"),
    ]
    chunks = [
        Chunk(text="Reembolso em 7 dias.", source="manual.pdf", index=0, page=12),
        Chunk(text="Sem página", source="notas.txt", index=1),
    ]
    calls: list[tuple[list[SearchResult | Chunk], dict[str, Any]]] = [
        ([], {}),
        ([*web, *chunks], {}),
        ([*chunks, *web], {"long_text": False, "max_chars": 6}),
        ([*web, *chunks], {"long_text": False, "max_chars": 0}),
        ([*chunks], {"long_text": False, "max_chars": 20}),
        ([*chunks], {"long_text": True, "max_chars": 1}),
    ]
    return [
        {
            "sources": [[type(source).__name__, source.model_dump()] for source in sources],
            "kwargs": kwargs,
            "block": build_context(" Como peço reembolso? ", sources, **kwargs),
        }
        for sources, kwargs in calls
    ]


def _fusion() -> list[dict[str, Any]]:
    """Record ``reciprocal_rank_fusion``.

    Returns:
        list[dict[str, Any]]: Each call with its ranking.
    """
    calls: list[tuple[list[list[str]], int]] = [
        ([], 60),
        ([[], []], 60),
        ([["a", "b", "c"], ["a", "c", "b"]], 60),
        ([["a", "b"], ["c", "d"]], 60),
        ([["a", "a", "b"], ["b", "x", "a"]], 60),
        ([["a", "b", "c", "d"], ["d", "e"], ["c", "e", "a"]], 0),
        ([["a", "b", "c", "d"], ["d", "e"], ["c", "e", "a"]], 1000),
    ]
    return [{"rankings": lists, "k": k, "fused": reciprocal_rank_fusion(lists, k=k)} for lists, k in calls]


class _FrozenDatetime(datetime):
    """``datetime`` whose ``now`` is :data:`NOW`."""

    @classmethod
    def now(cls, tz: Any = None) -> datetime:
        """Return :data:`NOW`.

        Args:
            tz (Any): Ignored.

        Returns:
            datetime: The frozen instant.
        """
        return NOW


def _memory() -> dict[str, Any]:
    """Record ``_rank_hits`` with the clock frozen.

    Returns:
        dict[str, Any]: ``now``, the ``candidates`` and the ``calls``.
    """
    ages: list[tuple[timedelta | None, float]] = [
        (timedelta(days=0), 0.3),
        (timedelta(days=14), 0.1),
        (timedelta(days=90, microseconds=7), 0.0),
        (None, 0.2),
        (timedelta(days=-3), 0.25),
        (timedelta(days=1), 0.45),
        (timedelta(days=1), 0.451),
        (timedelta(hours=5), 1.7),
        (timedelta(hours=5), -0.1),
        (timedelta(days=0), 0.3),
    ]
    candidates = [
        memory._MemoryCandidate(
            content=f" message {position} ",
            role="user" if position % 2 else "assistant",
            chat_id=f"chat-{position % 3}",
            created_at=None if age is None else NOW - age,
            distance=distance,
        )
        for position, (age, distance) in enumerate(ages)
    ]
    options: list[dict[str, Any]] = [
        {"floor": 0.55, "top_k": 5, "recency_weight": 0.5, "recency_halflife_days": 14.0},
        {"floor": 0.0, "top_k": 99, "recency_weight": 0.5, "recency_halflife_days": 14.0},
        {"floor": 0.0, "top_k": 99, "recency_weight": 1.0, "recency_halflife_days": 3.5},
        {"floor": 0.0, "top_k": 99, "recency_weight": 0.0, "recency_halflife_days": 14.0},
        {"floor": 0.0, "top_k": 99, "recency_weight": 0.5, "recency_halflife_days": 0.0},
        {"floor": 0.9, "top_k": 1, "recency_weight": 0.2, "recency_halflife_days": 14.0},
        {"floor": 0.0, "top_k": 0, "recency_weight": 0.2, "recency_halflife_days": 14.0},
    ]
    original = memory.datetime
    memory.datetime = _FrozenDatetime  # type: ignore[attr-defined, misc]
    try:
        calls = [
            {"options": option, "hits": [hit.model_dump(mode="json") for hit in memory._rank_hits(candidates, **option)]}
            for option in options
        ]
    finally:
        memory.datetime = original  # type: ignore[attr-defined, misc]
    return {
        "now": NOW.isoformat(),
        "candidates": [
            {**row._asdict(), "created_at": row.created_at.isoformat() if row.created_at else None}
            for row in candidates
        ],
        "calls": calls,
    }


CORPUS: list[str] = [
    "O PIX é um meio de pagamento instantâneo do BACEN.",
    "BACEN é o Banco Central do Brasil; o BACEN regula o PIX e o pix_automatico.",
    "Boleto vence em 3 dias úteis.",
    "O CNPJ identifica a empresa. O CNPJ tem 14 dígitos.",
    "Refunds take 7 days; ask support@example.com.",
    "ΟΔΟΣ e İstanbul são nomes próprios – naïve café n\u0303o.",
    "--- !!! ---",
]
QUERIES: list[str] = [
    "o que faz o BACEN?", "PIX pix PIX", "boleto", "CNPJ 14", "o", "ausente", "", "...", "οδος istanbul", "pix_automatico", "não café",
]


def _bm25() -> list[dict[str, Any]]:
    """Record tokens and scores over corpora of several sizes.

    Returns:
        list[dict[str, Any]]: Per corpus, its tokens and each query's scores.
    """
    corpora: list[list[str]] = [CORPUS, CORPUS[:1], CORPUS[:2], ["a b", "a b", "a c"], CORPUS * 4]
    recorded: list[dict[str, Any]] = []
    for corpus in corpora:
        tokens = [_tokenize(text) for text in corpus]
        index = BM25Okapi(tokens)
        recorded.append(
            {
                "corpus": corpus,
                "tokens": tokens,
                "queries": [
                    [query, _tokenize(query), [float(score) for score in index.get_scores(_tokenize(query))]]
                    for query in QUERIES
                ],
            }
        )
    return recorded


def _chunks(texts: list[str], source: str) -> list[Chunk]:
    """Make one chunk per text.

    Args:
        texts (list[str]): The bodies.
        source (str): Their source.

    Returns:
        list[Chunk]: The chunks.
    """
    return [Chunk(text=text, source=source, index=index) for index, text in enumerate(texts)]


def _batches() -> list[list[Chunk]]:
    """The batches both retrievers index, the last replacing the first.

    Returns:
        list[list[Chunk]]: The batches, in order.
    """
    first = _chunks(CORPUS[:4], "kb")
    return [
        [*first, first[0], *_chunks(CORPUS[4:6], "en")],
        [],
        _chunks([CORPUS[2], CORPUS[0]], "kb"),
    ]


async def _retrievers() -> dict[str, Any]:
    """Run ``Retriever`` and ``HybridRetriever`` over the same steps.

    Returns:
        dict[str, Any]: ``batches`` and one section per retriever.
    """
    recorded: dict[str, Any] = {
        "batches": [[chunk.model_dump() for chunk in batch] for batch in _batches()]
    }
    dense_calls: list[dict[str, Any]] = [
        {}, {"top_k": 2}, {"top_k": 0}, {"top_k": 99}, {"top_k": 2, "rerank_candidates": 3}, {"top_k": 4, "rerank_candidates": 1},
    ]
    for name, embedder, reranker in [
        ("dense", CountingEmbedder(), None),
        ("roles", RoleEmbedder(), None),
        ("reranked", CountingEmbedder(), ShortestFirst()),
    ]:
        store = InMemoryVectorStore()
        rag = Retriever(embedder, store, reranker=reranker)
        steps: list[dict[str, Any]] = []
        for batch in _batches():
            indexed = await rag.index(batch)
            searches = [
                [kwargs, [chunk.model_dump() for chunk in await rag.search("o que é o BACEN?", **kwargs)]]
                for kwargs in dense_calls
            ]
            steps.append(
                {
                    "indexed": indexed,
                    "stored": len(store),
                    "searches": searches,
                    "block": await rag.retrieve("PIX", top_k=1, long_text=False, max_chars=10),
                }
            )
        recorded[name] = {"steps": steps, "embedder_calls": embedder.calls}
    hybrid_calls: list[dict[str, Any]] = [
        {}, {"top_k": 1}, {"top_k": 0}, {"top_k": 3, "candidates": 2}, {"top_k": 9, "candidates": 0},
    ]
    embedder = RoleEmbedder()
    hybrid = HybridRetriever(embedder, InMemoryVectorStore(), k_rrf=3)
    steps = []
    for batch in _batches():
        indexed = await hybrid.index(batch)
        searches = [
            [query, kwargs, [chunk.model_dump() for chunk in await hybrid.search(query, **kwargs)]]
            for query in QUERIES
            for kwargs in hybrid_calls
        ]
        steps.append(
            {
                "indexed": indexed,
                "searches": searches,
                "block": await hybrid.retrieve("boleto", top_k=2, candidates=4, long_text=False, max_chars=9),
            }
        )
    recorded["hybrid"] = {"steps": steps, "embedder_calls": embedder.calls}
    store = InMemoryVectorStore()
    recorded["store_errors"] = {
        "counts": await _attempt_async(store.add(_chunks(["a", "b"], "s"), [[1.0]])),
    }
    await store.add(_chunks(["a"], "s"), [[1.0, 0.0]])
    recorded["store_errors"]["dimensions"] = await _attempt_async(store.search([1.0]))
    recorded["store_zero"] = [chunk.model_dump() for chunk in await store.search([0.0, 0.0])]
    return recorded


NAMES: list[str] = [
    "Rio de Janeiro", "São Paulo", "Camiseta básica de algodão", "Tênis de corrida", "  ", "São Paulo", "Rio Branco", "UF", "Calça jeans",
]


async def _names() -> dict[str, Any]:
    """Run both name indexes.

    Returns:
        dict[str, Any]: The entries, the searches and the embedder's calls.
    """
    name_search._HAS_NUMPY = False
    queries: list[str] = ["rio de janiero", "camizeta basica", "sao paulo", "corrida", "de", "uf", "", "!!!", "zzzz"]
    semantic_embedder, hybrid_embedder = CountingEmbedder(), RoleEmbedder()
    entries = [(name, position) for position, name in enumerate(NAMES)]
    semantic = SemanticNameIndex(semantic_embedder, entries[:4])
    hybrid = HybridNameIndex(hybrid_embedder, entries, rrf_k=10)

    def dump(matches: list[Any]) -> list[list[Any]]:
        """Flatten matches.

        Args:
            matches (list[Any]): The matches.

        Returns:
            list[list[Any]]: The five fields of each.
        """
        return [
            [match.key, match.value, match.score, match.lexical_score, match.semantic_score] for match in matches
        ]

    semantic_searches: list[list[Any]] = []
    for query in queries:
        for kwargs in ({}, {"limit": None, "min_score": 0.8}, {"limit": 1}):
            semantic_searches.append([query, kwargs, dump(await semantic.search(query, **kwargs))])
    for name, position in entries[4:]:
        semantic.add(name, position)
    grown = dump(await semantic.search("sao paulo", limit=None))
    hybrid_searches: list[list[Any]] = []
    for query in queries:
        for kwargs in (
            {},
            {"limit": None, "cutoff": 0.6, "candidates": 3},
            {"limit": None, "min_semantic_score": 0.95},
        ):
            hybrid_searches.append([query, kwargs, dump(await hybrid.search(query, **kwargs))])
    return {
        "entries": NAMES,
        "semantic": semantic_searches,
        "grown": grown,
        "lengths": [len(semantic), len(hybrid)],
        "hybrid": hybrid_searches,
        "bad_cutoff": await _attempt_async(hybrid.search("rio branco", cutoff=1.5)),
        "semantic_calls": semantic_embedder.calls,
        "hybrid_calls": hybrid_embedder.calls,
    }


def _client(handler: Callable[[httpx.Request], httpx.Response]) -> HTTPClient:
    """Build an ``HTTPClient`` over a scripted transport.

    Args:
        handler (Callable[[httpx.Request], httpx.Response]): The replies.

    Returns:
        HTTPClient: The client, with one attempt per call.
    """
    client = HTTPClient()
    client._client = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    return client


SEARX_REPLIES: list[dict[str, Any]] = [
    {"status": 200, "body": '{"results": [{"url": "https://a.example", "title": " A ", "content": "snip", "score": 1.25}, {"url": ""}, {"title": "no url"}, 7, {"url": 5, "title": 6, "score": null}, {"url": "https://late.example"}]}'},
    {"status": 200, "body": '{"results": [{"url": "https://a.example", "score": "2.5"}]}'},
    {"status": 200, "body": "{}"},
    {"status": 200, "body": '{"results": null}'},
    {"status": 200, "body": '{"results": {"0": 1}}'},
    {"status": 200, "body": "<html>"},
    {"status": 403, "body": "{}"},
    {"status": 302, "body": "{}"},
]


async def _searxng() -> list[dict[str, Any]]:
    """Run ``SearxngBackend`` against each scripted reply.

    Returns:
        list[dict[str, Any]]: Reply, request target and outcome.
    """
    recorded: list[dict[str, Any]] = []
    for reply in SEARX_REPLIES:
        sent: list[str] = []

        def handler(request: httpx.Request, reply: dict[str, Any] = reply, sent: list[str] = sent) -> httpx.Response:
            """Answer ``reply``.

            Args:
                request (httpx.Request): What was sent.
                reply (dict[str, Any]): The scripted reply.
                sent (list[str]): Where the target is kept.

            Returns:
                httpx.Response: The reply.
            """
            sent.append(request.url.raw_path.decode())
            return httpx.Response(reply["status"], text=reply["body"])

        backend = SearxngBackend("http://searx.local/base//", http_client=_client(handler), language="pt-BR")
        try:
            results = await backend.search("o que é PIX? a&b", max_results=5)
            outcome: dict[str, Any] = {"ok": [result.model_dump() for result in results]}
        except RuntimeError as error:
            outcome = {"error": str(error)}
        recorded.append({"reply": reply, "sent": sent, **outcome})
    return recorded


def _paragraph(html: str) -> str | None:
    """Stand in for ``trafilatura.extract``.

    Args:
        html (str): The page.

    Returns:
        str | None: The text between ``<p>`` and ``</p>``.
    """
    _, found, rest = html.partition("<p>")
    return rest.partition("</p>")[0] if found else None


PAGES: dict[str, dict[str, Any]] = {
    "/ok": {"status": 200, "type": "text/html; charset=utf-8", "body": "<p>olá é</p>".encode().hex()},
    "/untyped": {"status": 200, "body": b"<p>raw</p>".hex()},
    "/latin1": {"status": 200, "type": 'text/html; Charset="ISO-8859-1"', "body": "<p>ação</p>".encode("latin-1").hex()},
    "/cp1252": {"status": 200, "type": "text/html; charset=windows-1252", "body": "<p>“ação” –</p>".encode("cp1252").hex()},
    "/undeclared-latin1": {"status": 200, "type": "text/html", "body": "<p>ação</p>".encode("latin-1").hex()},
    "/unknown-charset": {"status": 200, "type": "text/html; charset=nope", "body": b"<p>x</p>".hex()},
    "/no-text": {"status": 200, "type": "text/html", "body": b"<div></div>".hex()},
    "/empty-text": {"status": 200, "type": "text/html", "body": b"<p></p>".hex()},
    "/xhtml": {"status": 200, "type": "application/xhtml+xml", "body": b"<p>x</p>".hex()},
    "/not-found": {"status": 404, "type": "text/html", "body": b"<p>x</p>".hex()},
    "/server-error": {"status": 503, "type": "text/html", "body": b"<p>x</p>".hex()},
    "/at-cap": {"status": 200, "type": "text/html", "body": (b"<p>" + b"a" * 193 + b"</p>").hex()},
    "/over-cap": {"status": 200, "type": "text/html", "body": (b"<p>" + b"a" * 194 + b"</p>").hex()},
    "/over-cap-streamed": {"status": 200, "type": "text/html", "stream": True, "body": (b"<p>" + b"a" * 194 + b"</p>").hex()},
    "/hop/5": {"status": 200, "type": "text/html", "body": b"<p>end</p>".hex()},
    **{f"/hop/{n}": {"status": 301 + n % 3, "location": str(n + 1)} for n in range(5)},
    "/hop/start": {"status": 308, "location": "/hop/0"},
    "/temporary": {"status": 307, "location": "/ok"},
    "/no-location": {"status": 302, "type": "text/html", "body": b"<p>x</p>".hex()},
    "/not-a-redirect": {"status": 200, "type": "text/html", "location": "/not-found", "body": b"<p>here</p>".hex()},
    "/to-file": {"status": 302, "location": "file:///etc/passwd"},
    "/to-ftp": {"status": 302, "location": "ftp://example.com/x"},
    "/loop": {"status": 302, "location": "/loop"},
}
"""The pages of the extractor cases: the test server of the Rust side too."""

PAGE_CAP: int = 200
"""The ``max_response_bytes`` of the extractor cases."""

REFUSED: list[tuple[str, list[str]]] = [
    ("http://127.0.0.1/", []),
    ("http://localhost/", ["127.0.0.1"]),
    ("http://10.0.0.5/", []),
    ("http://192.168.0.1/", []),
    ("http://172.16.3.4/", []),
    ("http://100.64.0.1/", []),
    ("http://0.0.0.0/", []),
    ("http://169.254.169.254/latest/meta-data/", []),
    ("http://[::1]/", []),
    ("http://[::ffff:10.0.0.1]/", []),
    ("http://[64:ff9b::a9fe:a9fe]/", []),
    ("http://[fd00::1]/", []),
    ("http://[fe80::1]/", []),
    ("http://2130706433/", ["127.0.0.1"]),
    ("http://127.1/", ["127.0.0.1"]),
    ("http://intranet.example/", ["10.1.2.3"]),
    ("http://mixed.example/", ["8.8.8.8", "192.168.1.1"]),
    ("http://six.example/", ["fd00::2"]),
    ("http://nothing.example/", []),
    ("https://intranet.example/", ["10.1.2.3"]),
    ("file:///etc/passwd", []),
    ("ftp://example.com/", ["8.8.8.8"]),
    ("gopher://example.com/", ["8.8.8.8"]),
    ("//example.com/", ["8.8.8.8"]),
    ("not a url", []),
    ("", []),
]
"""URLs the guard refuses, with the answer of the resolver."""


def _page(request: httpx.Request) -> httpx.Response:
    """Answer a request from :data:`PAGES`.

    Args:
        request (httpx.Request): The request.

    Returns:
        httpx.Response: The page.
    """
    page = PAGES[request.url.path]
    headers = {
        name: page[key] for name, key in (("content-type", "type"), ("location", "location")) if key in page
    }
    body = bytes.fromhex(page.get("body", ""))
    if page.get("stream"):

        async def pieces() -> Any:
            """Yield the body in two parts.

            Yields:
                bytes: One part.
            """
            yield body[:100]
            yield body[100:]

        return httpx.Response(page["status"], headers=headers, content=pieces())
    return httpx.Response(page["status"], headers=headers, content=body)


async def _extract() -> dict[str, Any]:
    """Run ``ContentExtractor`` over the scripted pages and refused URLs.

    Returns:
        dict[str, Any]: ``pages``, ``fetched`` and ``refused``.
    """
    extract._require_trafilatura = lambda: SimpleNamespace(extract=_paragraph)
    sent: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        """Keep the path and answer.

        Args:
            request (httpx.Request): The request.

        Returns:
            httpx.Response: The page.
        """
        sent.append(request.url.path)
        return _page(request)

    http = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    extractor = ContentExtractor(http_client=http, allow_private_networks=True, max_response_bytes=PAGE_CAP)
    fetched: list[dict[str, Any]] = []
    for path in PAGES:
        sent.clear()
        result = await extractor.extract(f"http://pages.local{path}")
        fetched.append({"path": path, "text": result.text, "failed": result.failed, "sent": list(sent)})
    many = await extractor.extract_many([f"http://pages.local{path}" for path in PAGES], concurrency=2)
    refused: list[dict[str, Any]] = []
    for url, addresses in REFUSED:
        sent.clear()

        async def resolver(host: str, addresses: list[str] = addresses) -> list[str]:
            """Answer the scripted addresses.

            Args:
                host (str): Ignored.
                addresses (list[str]): The answer.

            Returns:
                list[str]: The answer.
            """
            return addresses

        result = await ContentExtractor(http_client=http, resolver=resolver).extract(url)
        refused.append({"url": url, "addresses": addresses, "failed": result.failed, "sent": len(sent)})

    web = WebSearch(
        SearxngBackend(
            "http://searx.local",
            http_client=_client(
                lambda request: httpx.Response(
                    200,
                    json={
                        "results": [
                            {"url": f"http://pages.local{path}", "title": path, "content": f"snippet of {path}"}
                            for path in ("/ok", "/not-found", "/latin1")
                        ]
                    },
                )
            ),
        )
    )
    return {
        "cap": PAGE_CAP,
        "pages": PAGES,
        "fetched": fetched,
        "many": [[result.text, result.failed] for result in many],
        "refused": refused,
        "web": {
            "snippets": await web.retrieve("PIX?"),
            "bodies": await web.retrieve("PIX?", extractor=extractor, max_results=2),
            "short": await web.retrieve("PIX?", extractor=extractor, long_text=False, max_chars=3),
        },
    }


async def _bugs() -> dict[str, Any]:
    """Record the v1.0.0 behavior the port does not keep.

    Returns:
        dict[str, Any]: One entry per bug.
    """

    class Slow(CountingEmbedder):
        """An embedder that yields before answering, as a network one does."""

        async def embed(self, texts: list[str], *, batch_size: int = 32) -> list[list[float]]:
            """Yield, then embed.

            Args:
                texts (list[str]): The texts.
                batch_size (int): Ignored.

            Returns:
                list[list[float]]: One vector per text.
            """
            await asyncio.sleep(0)
            return _count(texts)

    index = SemanticNameIndex(Slow(), [("Rio", 1), ("Santos", 2)])
    race = await asyncio.gather(index.search("rio"), index.search("santos"), return_exceptions=True)
    store = InMemoryVectorStore()
    try:
        await HybridRetriever(CountingEmbedder(), store).index(_chunks(["--- !!!"], "s"))
        no_words = "indexed"
    except ZeroDivisionError as error:
        no_words = f"{type(error).__name__}: {error}, {len(store)} chunk left in the store"
    null_title = await SearxngBackend(
        "http://searx.local",
        http_client=_client(
            lambda request: httpx.Response(200, json={"results": [{"url": "u", "title": None, "content": None}]})
        ),
    ).search("q")
    try:
        await SearxngBackend(
            "http://searx.local", http_client=_client(lambda request: httpx.Response(200, json=[]))
        ).search("q")
        list_payload = "accepted"
    except AttributeError as error:
        list_payload = f"{type(error).__name__}: {error}"
    binary = httpx.AsyncClient(
        transport=httpx.MockTransport(
            lambda request: httpx.Response(
                200, headers={"content-type": "application/pdf"}, content=b"<p>pdf</p>"
            )
        )
    )
    wrong_type = await ContentExtractor(http_client=binary, allow_private_networks=True).extract("http://x/")
    return {
        "concurrent_first_search": [repr(outcome) for outcome in race],
        "corpus_without_words": no_words,
        "null_title": null_title[0].model_dump(),
        "list_payload": list_payload,
        "content_type_ignored": wrong_type.text,
    }


def record_genai_rag() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture document.
    """
    return {
        "defaults": _defaults(),
        "chunking": _chunking(),
        "schemas": _schemas(),
        "context": _context(),
        "fusion": _fusion(),
        "memory": _memory(),
        "bm25": _bm25(),
        "retrievers": asyncio.run(_retrievers()),
        "names": asyncio.run(_names()),
        "searxng": asyncio.run(_searxng()),
        "extract": asyncio.run(_extract()),
        "bugs": asyncio.run(_bugs()),
    }
