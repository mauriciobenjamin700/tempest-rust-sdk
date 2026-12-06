"""Record the Python SDK's share pages for the Rust ``share`` contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/share.json``. Sections:

- ``urls``: what ``require_absolute_http_url`` accepts and the message it
  refuses the rest with.
- ``collapse``: ``collapse_whitespace`` on each text.
- ``validate``: each input validated against ``SharePreviewSchema``,
  ``ShareCardSchema`` or ``ShareFrameSchema``, with the dump or the error
  list (``error.json()``).
- ``pages``: ``render_share_page`` with each set of arguments.
- ``etags``: ``card_etag`` of a stub renderer.
- ``router_errors``: the ``ValueError`` of ``make_share_router`` for a bad
  ``public_url`` or ``prefix``.
- ``routers``: requests to apps mounting ``make_share_router`` with the
  status, the response headers and the body (``body_hex`` for the image).
  ``ETAG:1`` in a request header stands for the ``ETag`` of item ``1``.

The renderer is a stub (``StubRenderer``) with a fixed ``fingerprint`` and
a ``render`` that writes ``PNG:<title>``: the router only reads those two,
and the Pillow drawing is not ported (D50).
"""

import hashlib
import json
from typing import Any

from fastapi import FastAPI
from fastapi.testclient import TestClient

from tempest_fastapi_sdk.share import (
    ShareCardSchema,
    ShareFrameSchema,
    SharePreviewSchema,
    make_share_router,
    render_share_page,
)
from tempest_fastapi_sdk.share.card import card_etag
from tempest_fastapi_sdk.share.schemas import collapse_whitespace, require_absolute_http_url


FINGERPRINT: str = "f" * 64
"""The stub renderer's fingerprint."""


class StubRenderer:
    """Stands in for ``ShareCardRenderer``: the router reads only these two."""

    fingerprint: str = FINGERPRINT

    def render(self, card: ShareCardSchema) -> bytes:
        """Write a fake PNG naming the card.

        Args:
            card (ShareCardSchema): The card.

        Returns:
            bytes: ``PNG:<title>``.
        """
        return b"PNG:" + card.title.encode()


URL_CASES: list[str] = [
    "https://app.example.com/p/1",
    "http://app.example.com",
    "HTTPS://APP.EXAMPLE.COM/x",
    "https://user:pw@host:8080/a?b#c",
    "  https://app.example.com/lead",
    "\x00\x1fhttps://app.example.com/control",
    "ht\ttps://app.example.com/tab",
    "https://app.exa\nmple.com/newline",
    "https://[::1]/v6",
    "https://[::1/v6",
    "https://::1]/v6",
    "javascript:alert(1)",
    "data:text/html,<b>x</b>",
    "/relative/path",
    "//app.example.com/no-scheme",
    "https:///no-host",
    "https:/one-slash",
    "https:",
    "ftp://files.example.com",
    "1https://x.com",
    "h-t.t+p://x.com",
    "",
    "https://ação.com/ç",
    "https://host?q=1",
    "https://host#frag",
]
"""URLs handed to ``require_absolute_http_url``."""

COLLAPSE_CASES: list[str] = [
    "a  b",
    "  lead and trail  ",
    "line\nbreak\r\nand\ttab",
    "\x1c\x1d\x1e\x1fsep",
    "nbsp\u00a0here\u2003em",
    "zero\u200bwidth",
    "",
    "   ",
    "\u0085next\u2028line",
]
"""Texts handed to ``collapse_whitespace``."""

GOOD_CARD: dict[str, Any] = {
    "title": "Teresina → Fortaleza",
    "brand": "BusCar",
    "kicker": "Carona disponível",
    "lines": [{"text": "Sai sexta, 18h", "icon": "→"}, {"text": "3 vagas"}],
    "chips": ["R$ 80 por vaga", "3 vagas"],
    "footer": "Motorista: Ana (4,9)",
}
"""A card with every field."""

VALIDATE_CASES: list[tuple[str, Any]] = [
    ("preview", {"title": "T", "description": "D", "redirect_url": "https://app.example.com/1"}),
    (
        "preview",
        {
            "title": "  Carona  ",
            "description": " Sexta ",
            "redirect_url": "https://app.example.com/1",
            "canonical_url": "https://app.example.com/c",
            "image_url": "https://cdn.example.com/i.png",
            "image_alt": "alt",
            "version": "2026-11-23T10:00:00+00:00",
            "card": GOOD_CARD,
        },
    ),
    ("preview", {"title": "T", "description": "D", "redirect_url": "javascript:alert(1)"}),
    ("preview", {"title": "T", "description": "D", "redirect_url": "/relative"}),
    (
        "preview",
        {
            "title": "T",
            "description": "D",
            "redirect_url": "https://ok.example.com",
            "canonical_url": "ftp://x",
            "image_url": "data:image/png;base64,AA",
        },
    ),
    ("preview", {"title": "T", "description": "D", "redirect_url": "https://[::1/x"}),
    ("preview", {"description": "D"}),
    ("preview", {"title": 1, "description": None, "redirect_url": ["x"]}),
    ("preview", {"title": "T", "description": "D", "redirect_url": "https://ok.example.com", "card": {"title": "C", "chips": "x"}}),
    ("preview", {"title": "T", "description": "D", "redirect_url": "https://ok.example.com", "extra": 1}),
    ("card", GOOD_CARD),
    ("card", {"title": "  multi\n line\ttitle  ", "brand": "a\n\nb", "chips": ["  ", "x  y", "", "\n"], "footer": None}),
    ("card", {"title": "T", "lines": [{"text": "a\nb", "icon": "★"}, {"text": " ", "icon": "  "}]}),
    ("card", {"title": "T", "lines": [{"text": "a", "icon": "12345"}]}),
    ("card", {"title": "T", "lines": [{"text": "a", "icon": " a b c "}]}),
    ("card", {"title": "T", "lines": [{"icon": "→"}], "chips": [1]}),
    ("card", {}),
    ("card", "not an object"),
    ("frame", {"url": "https://app.example.com/s/42", "title": "Ana Souza"}),
    (
        "frame",
        {
            "url": "https://app.example.com/s/42",
            "title": " Ana\nSouza ",
            "subtitle": "Teresina →  Fortaleza",
            "brand": "BusCar",
            "caption": "Escaneie",
            "show_url": False,
        },
    ),
    ("frame", {"url": "mailto:x@y.com", "title": "T"}),
    ("frame", {"url": "https://x.com", "title": "T", "show_url": "no"}),
    ("frame", {"url": "https://x.com"}),
]
"""``(schema, input)`` pairs validated by Pydantic."""

PAGE_CASES: list[dict[str, Any]] = [
    {
        "preview": {"title": "<b>Promo</b>", "description": "Hoje", "redirect_url": "https://app.example.com/p/1"},
        "url": "https://api.example.com/s/1",
        "image_url": None,
    },
    {
        "preview": {
            "title": "Carona \"Teresina\" → 'Fortaleza' & cia",
            "description": "Sexta, 18h · R$ 80 <por> vaga",
            "redirect_url": "https://app.example.com/caronas/42?a=1&b=\"2\"",
            "image_alt": "Mapa & rota",
        },
        "url": "https://api.example.com/s/42?x=<y>",
        "image_url": "https://cdn.example.com/og.png?v=1&w=2",
        "image_width": 1200,
        "image_height": 630,
        "site_name": "Bus & Car",
        "locale": "pt_BR",
        "link_text": "Abrir <app>",
    },
    {
        "preview": {"title": "T", "description": "D", "redirect_url": "https://a.example.com"},
        "url": "https://api.example.com/s/2",
        "image_url": "https://cdn.example.com/i.png",
        "image_width": 1200,
        "locale": "en-US",
    },
    {
        "preview": {"title": "T", "description": "D", "redirect_url": "https://a.example.com", "image_alt": ""},
        "url": "https://api.example.com/s/3",
        "image_url": "https://cdn.example.com/i.png",
        "locale": "\"x_Y",
        "site_name": "",
    },
]
"""Arguments of ``render_share_page``; ``preview`` is validated first."""

ETAG_CASES: list[tuple[str, str]] = [
    ("abc", "1"),
    ("ção/é", "2026-11-23T10:00:00+00:00"),
    ("", ""),
]
"""``(version, item_id)`` pairs for ``card_etag``."""

ROUTER_ERROR_CASES: list[dict[str, str]] = [
    {"public_url": "api.example.com", "prefix": "/s"},
    {"public_url": "javascript:x", "prefix": "/s"},
    {"public_url": "https://api.example.com", "prefix": "s"},
    {"public_url": "https://api.example.com", "prefix": "/"},
    {"public_url": "https://api.example.com", "prefix": ""},
]
"""Arguments ``make_share_router`` refuses (or accepts, recorded as ``None``)."""

PREVIEWS: dict[str, dict[str, Any]] = {
    "1": {
        "title": "Carona Teresina → Fortaleza",
        "description": "Sexta, 18h · R$ 80 por vaga",
        "redirect_url": "https://app.example.com/caronas/1",
        "version": "v1",
        "card": GOOD_CARD,
    },
    "2": {
        "title": "Sem versão",
        "description": "O hash vem do card",
        "redirect_url": "https://app.example.com/caronas/2",
        "card": {"title": "Card <2>", "chips": ["a"], "lines": [{"text": "ação", "icon": "✓"}]},
    },
    "3": {
        "title": "Imagem própria",
        "description": "Com image_url",
        "redirect_url": "https://app.example.com/caronas/3",
        "canonical_url": "https://app.example.com/c/3",
        "image_url": "https://cdn.example.com/3.png",
        "card": {"title": "ignored for the page"},
        "version": "v3",
    },
    "4": {
        "title": "Sem card",
        "description": "Nada a desenhar",
        "redirect_url": "https://app.example.com/caronas/4",
    },
    "ação 5": {
        "title": "Id com acento e espaço",
        "description": "Percent-encoded",
        "redirect_url": "https://app.example.com/caronas/5",
        "card": {"title": "Cinco"},
        "version": "5",
    },
}
"""Items the resolver knows, by id."""

FALLBACK: dict[str, Any] = {
    "title": "BusCar",
    "description": "Caronas entre cidades",
    "redirect_url": "https://app.example.com",
    "image_url": "https://cdn.example.com/brand.png",
    "card": {"title": "ignored"},
    "version": "ignored",
}
"""The fallback preview."""

FALLBACK_NO_IMAGE: dict[str, Any] = {
    "title": "BusCar",
    "description": "Caronas",
    "redirect_url": "https://app.example.com",
}
"""A fallback without a static image."""


def _etag_of(item_id: str, version: str) -> str:
    """The ETag the stub renderer gives an item.

    Args:
        item_id (str): The item.
        version (str): The image version.

    Returns:
        str: The weak ETag.
    """
    return card_etag(StubRenderer(), version, item_id)  # type: ignore[arg-type]


ROUTERS: list[dict[str, Any]] = [
    {
        "name": "full",
        "options": {
            "public_url": "https://api.example.com/",
            "fallback": "FALLBACK",
            "renderer": True,
            "site_name": "BusCar",
            "locale": "pt_BR",
            "link_text": "Abrir",
        },
        "requests": [
            {"method": "GET", "url": "/s/1"},
            {"method": "HEAD", "url": "/s/1"},
            {"method": "GET", "url": "/s/2"},
            {"method": "GET", "url": "/s/3"},
            {"method": "GET", "url": "/s/4"},
            {"method": "GET", "url": "/s/missing"},
            {"method": "GET", "url": "/s/a%C3%A7%C3%A3o%205"},
            {"method": "GET", "url": "/s/1/og.png"},
            {"method": "HEAD", "url": "/s/1/og.png"},
            {"method": "GET", "url": "/s/2/og.png"},
            {"method": "GET", "url": "/s/3/og.png"},
            {"method": "GET", "url": "/s/4/og.png"},
            {"method": "GET", "url": "/s/missing/og.png"},
            {"method": "GET", "url": "/s/a%C3%A7%C3%A3o%205/og.png"},
            {"method": "GET", "url": "/s/1/og.png", "headers": {"If-None-Match": "ETAG:1"}},
            {"method": "GET", "url": "/s/1/og.png", "headers": {"If-None-Match": "W/\"nope\", ETAG:1"}},
            {"method": "GET", "url": "/s/1/og.png", "headers": {"If-None-Match": "*"}},
            {"method": "GET", "url": "/s/1/og.png", "headers": {"If-None-Match": "\"other\""}},
            {"method": "GET", "url": "/s/1/og.png?v=anything"},
            {"method": "GET", "url": "/s/1?utm_source=x"},
        ],
    },
    {
        "name": "plain",
        "options": {
            "public_url": "http://localhost:8000",
            "fallback": "FALLBACK_NO_IMAGE",
            "prefix": "/share/",
            "cache_control": "no-cache",
        },
        "requests": [
            {"method": "GET", "url": "/share/1"},
            {"method": "GET", "url": "/share/3"},
            {"method": "GET", "url": "/share/nope"},
            {"method": "HEAD", "url": "/share/nope"},
            {"method": "GET", "url": "/share/1/og.png"},
        ],
    },
]
"""Apps mounting ``make_share_router`` and the requests sent to each."""

KEPT_HEADERS: tuple[str, ...] = ("content-type", "content-length", "cache-control", "etag")
"""Response headers the fixture records."""


async def _resolve(item_id: str) -> SharePreviewSchema | None:
    """Look up a known item.

    Args:
        item_id (str): The item.

    Returns:
        SharePreviewSchema | None: The preview, or ``None``.
    """
    data = PREVIEWS.get(item_id)
    return None if data is None else SharePreviewSchema.model_validate(data)


def _validate(schema: str, data: Any) -> dict[str, Any]:
    """Validate ``data`` and describe the outcome.

    Args:
        schema (str): ``preview``, ``card`` or ``frame``.
        data (Any): The input.

    Returns:
        dict[str, Any]: ``{"ok": dump}`` or ``{"errors": [...]}``.
    """
    from pydantic import ValidationError

    model = {"preview": SharePreviewSchema, "card": ShareCardSchema, "frame": ShareFrameSchema}[schema]
    try:
        return {"ok": json.loads(model.model_validate(data).model_dump_json())}
    except ValidationError as error:
        return {"errors": json.loads(error.json(include_url=False))}


def _url_case(value: str) -> dict[str, Any]:
    """Run ``require_absolute_http_url``.

    Args:
        value (str): The URL.

    Returns:
        dict[str, Any]: ``{"ok": value}`` or ``{"error": message}``.
    """
    try:
        return {"input": value, "ok": require_absolute_http_url(value)}
    except ValueError as error:
        return {"input": value, "error": str(error)}


def _router_error(case: dict[str, str]) -> dict[str, Any]:
    """Build a router and record its refusal.

    Args:
        case (dict[str, str]): ``public_url`` and ``prefix``.

    Returns:
        dict[str, Any]: The case with ``error`` (``None`` when accepted).
    """
    try:
        make_share_router(
            _resolve,
            public_url=case["public_url"],
            fallback=SharePreviewSchema.model_validate(FALLBACK_NO_IMAGE),
            prefix=case["prefix"],
        )
    except ValueError as error:
        return {**case, "error": str(error)}
    return {**case, "error": None}


def _record_router(spec: dict[str, Any]) -> dict[str, Any]:
    """Send the requests of one router spec.

    Args:
        spec (dict[str, Any]): The router spec.

    Returns:
        dict[str, Any]: The spec with each request's answer.
    """
    options = dict(spec["options"])
    fallback = SharePreviewSchema.model_validate(FALLBACK if options.pop("fallback") == "FALLBACK" else FALLBACK_NO_IMAGE)
    renderer = StubRenderer() if options.pop("renderer", False) else None
    app = FastAPI()
    app.include_router(make_share_router(_resolve, fallback=fallback, renderer=renderer, **options))  # type: ignore[arg-type]
    client = TestClient(app)
    preview_one = SharePreviewSchema.model_validate(PREVIEWS["1"])
    version_one = hashlib.sha256(f"{preview_one.version}\x00{FINGERPRINT}".encode()).hexdigest()[:16]
    etag_one = _etag_of("1", version_one)
    answers: list[dict[str, Any]] = []
    for request in spec["requests"]:
        headers = {
            name: value.replace("ETAG:1", etag_one) for name, value in request.get("headers", {}).items()
        }
        response = client.request(request["method"], request["url"], headers=headers)
        kept = {name: response.headers[name] for name in KEPT_HEADERS if name in response.headers}
        body: dict[str, str]
        if response.headers.get("content-type", "").startswith("text/html"):
            body = {"body": response.text}
        else:
            body = {"body_hex": response.content.hex()}
        answers.append({**request, "status": response.status_code, "response_headers": kept, **body})
    return {"name": spec["name"], "options": spec["options"], "requests": answers}


def record_share() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture document.
    """
    pages: list[dict[str, Any]] = []
    for case in PAGE_CASES:
        arguments = {key: value for key, value in case.items() if key != "preview"}
        html = render_share_page(SharePreviewSchema.model_validate(case["preview"]), **arguments)
        pages.append({**case, "html": html})
    return {
        "fingerprint": FINGERPRINT,
        "previews": PREVIEWS,
        "fallback": FALLBACK,
        "fallback_no_image": FALLBACK_NO_IMAGE,
        "urls": [_url_case(value) for value in URL_CASES],
        "collapse": [{"input": value, "output": collapse_whitespace(value)} for value in COLLAPSE_CASES],
        "validate": [{"schema": schema, "input": data, "result": _validate(schema, data)} for schema, data in VALIDATE_CASES],
        "pages": pages,
        "etags": [{"version": version, "item_id": item_id, "etag": _etag_of(item_id, version)} for version, item_id in ETAG_CASES],
        "router_errors": [_router_error(case) for case in ROUTER_ERROR_CASES],
        "routers": [_record_router(spec) for spec in ROUTERS],
    }
