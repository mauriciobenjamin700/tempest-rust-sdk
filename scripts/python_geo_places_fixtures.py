"""Record the Python places backend for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/geo_places.json``. Sections:

- ``defaults``: the constants, the default retry policy and arguments.
- ``errors``: the ``ValueError`` of the constructor arguments.
- ``agents``: the ``User-Agent`` kept from accepted ones.
- ``parse``: what ``parse_overpass_places`` reads from many payloads.
- ``calls``: every call against a scripted transport, with the requests it
  sent and what it answered.
- ``bodies``: what ``PlaceSchema`` accepts and refuses.

No request leaves the process: the HTTP client runs on a ``MockTransport``.
"""

import asyncio
import inspect
import json
from typing import Any

import httpx
from pydantic import ValidationError

from tempest_fastapi_sdk.geo import (
    DEFAULT_OVERPASS_AMENITY_TYPES,
    DEFAULT_OVERPASS_RETRY_STATUSES,
    DEFAULT_OVERPASS_URL,
    BoundingBox,
    Coordinate,
    OverpassPlacesBackend,
    PlaceSchema,
    parse_overpass_places,
)
from tempest_fastapi_sdk.utils.retry import RetryPolicy

AGENT: str = "contract/1.0 (https://contract.example.com)"
SERVER: str = "http://overpass.local"

BAKERY: dict[str, Any] = {
    "type": "node", "id": 101, "lat": -5.0892, "lon": -42.8019,
    "tags": {
        "name": " Padaria São José ", "shop": "bakery; pastry;bakery", "amenity": "cafe;pastry",
        "addr:street": "Rua Álvaro Mendes", "addr:housenumber": "1200", "addr:suburb": "Centro",
        "addr:city": "Teresina", "addr:state": "PI", "addr:postcode": "64000-060",
        "phone": "+55 86 3000-0000", "website": "https://padaria.example.com",
    },
}


def _node(**changes: Any) -> dict[str, Any]:
    """Build a minimal valid element.

    Args:
        **changes (Any): Keys to replace; ``None`` stays as JSON null.

    Returns:
        dict[str, Any]: The element.
    """
    return {"type": "node", "id": 7, "lat": 1.5, "lon": 2.5, "tags": {"name": "X"}, **changes}


def _tagged(**tags: Any) -> dict[str, Any]:
    """Build a named element with ``addr:*`` tags.

    Args:
        **tags (Any): Tags, with ``_`` for ``:``.

    Returns:
        dict[str, Any]: The element.
    """
    return _node(tags={"name": "X", **{key.replace("_", ":"): value for key, value in tags.items()}})


PAYLOADS: list[dict[str, Any]] = [
    {},
    {"elements": None},
    {"elements": {"0": BAKERY}},
    {"elements": [None, 3, "x", [], BAKERY]},
    {"elements": [
        {"type": "way", "id": 202, "center": {"lat": -5.1, "lon": -42.7}, "tags": {"name": "Shopping", "shop": "mall"}},
        {"type": "relation", "id": "303", "center": {"lat": 10, "lon": 20}, "tags": {"name": "R"}},
        {"type": "way", "id": 1, "lat": 9.0, "center": {"lat": 1.0, "lon": 2.0}, "tags": {"name": "half"}},
        {"type": "way", "id": 1, "lat": 9.0, "center": [1.0, 2.0], "tags": {"name": "no center"}},
    ]},
    {"elements": [
        _node(id=value) for value in (None, True, 1.0, "", "  ", " 42 ", 0, -5, [], 9007199254740993)
    ]},
    {"elements": [_node(type=value) for value in (None, "", " way ", 4)]},
    {"elements": [_node(tags=value) for value in (None, [], {}, {"name": ""}, {"name": "  "}, {"name": 5})]},
    {"elements": [
        _node(lat=lat, lon=lon) for lat, lon in (
            (None, 1.0), ("1.0", 2.0), (True, 1.0), (90.0, 180.0), (-90, -180), (90.1, 0.0), (0.0, -180.5), (0, 0),
        )
    ]},
    {"elements": [
        _tagged(addr_street="S"),
        _tagged(addr_housenumber="9"),
        _tagged(addr_street="S", addr_housenumber="9"),
        _tagged(addr_housenumber="9", addr_full="Full, 9"),
        _tagged(addr_street=" ", addr_full=" Full "),
        _tagged(addr_street="S", addr_full="Full"),
        _tagged(addr_city="C"),
        _tagged(addr_state="ST", addr_postcode="1"),
        _tagged(addr_neighbourhood="N", addr_city="C", addr_state="ST"),
        _tagged(addr_suburb=" ", addr_neighbourhood="N"),
        _tagged(addr_suburb="Sub", addr_neighbourhood="N"),
        _tagged(addr_postcode=64000),
        _tagged(contact_phone="1", contact_website="w"),
        _tagged(phone=" ", contact_phone="1", website="a", contact_website="b"),
        _tagged(shop=" ; ;", amenity="bar"),
        _tagged(shop=3),
    ]},
]

BBOX: dict[str, float] = {"min_latitude": -5.2, "max_latitude": -5.0, "min_longitude": -42.9, "max_longitude": -42.7}
FOUND: dict[str, Any] = {"status": 200, "body": json.dumps({"elements": [BAKERY]})}
NEARBY: dict[str, Any] = {"call": "search_nearby", "at": [-5.0892, -42.8019]}

CALLS: list[dict[str, Any]] = [
    {"name": "nearby defaults", **NEARBY, "replies": [FOUND]},
    {"name": "nearby options", **NEARBY, "at": [0.0, 1e-7], "kwargs": {"radius_m": 50, "timeout_s": 5}, "replies": [FOUND]},
    {"name": "only shops", **NEARBY, "options": {"amenity_types": []}, "replies": [FOUND]},
    {"name": "own amenities", **NEARBY, "options": {"amenity_types": ["bar", "pub", "bar", "x_1"]}, "replies": [FOUND]},
    {"name": "nothing", **NEARBY, "replies": [{"status": 200, "body": '{"elements": []}'}]},
    {"name": "radius zero", **NEARBY, "kwargs": {"radius_m": 0}},
    {"name": "timeout zero", **NEARBY, "kwargs": {"timeout_s": 0}},
    {"name": "both zero", **NEARBY, "kwargs": {"radius_m": 0, "timeout_s": 0}},
    {"name": "bbox", "call": "search_bbox", "bbox": BBOX, "replies": [FOUND]},
    {"name": "bbox timeout", "call": "search_bbox", "bbox": BBOX, "kwargs": {"timeout_s": 60}, "replies": [FOUND]},
    {"name": "bbox timeout zero", "call": "search_bbox", "bbox": BBOX, "kwargs": {"timeout_s": 0}},
    {"name": "bbox latitude inverted", "call": "search_bbox", "bbox": {**BBOX, "max_latitude": -6.0}},
    {"name": "bbox longitude inverted", "call": "search_bbox", "bbox": {**BBOX, "max_longitude": -43.0}},
    {
        "name": "tags", "call": "fetch_tags", "osm_id": "way/0456",
        "replies": [{"status": 200, "body": json.dumps(
            {"elements": [{"type": "way", "tags": {"name": "Ação", "level": 2, "ok": True, "none": None, "x": 1.0}}]}
        )}],
    },
    *[
        {"name": f"tags of {body}", "call": "fetch_tags", "osm_id": "node/1", "kwargs": {"timeout_s": 9}, "replies": [{"status": 200, "body": body}]}
        for body in ('{}', '{"elements": []}', '{"elements": [3]}', '{"elements": [{}]}', '{"elements": [{"tags": []}]}', '{"elements": {"a": 1}}')
    ],
    *[
        {"name": f"osm_id {osm_id!r}", "call": "fetch_tags", "osm_id": osm_id}
        for osm_id in (
            "", "node", "node/", "node/0", "node/00", "node/-1", "node/1/2", "area/1", "Node/1", "node/1);out;", "node/٣", " node/1", "/1",
        )
    ],
    {"name": "tags timeout zero", "call": "fetch_tags", "osm_id": "bad", "kwargs": {"timeout_s": 0}},
    {"name": "retried", **NEARBY, "replies": [{"status": 429}, {"status": 504}, FOUND]},
    {"name": "still failing", **NEARBY, "replies": [{"status": 503}] * 4},
    {"name": "one attempt", **NEARBY, "options": {"max_attempts": 1}, "replies": [{"status": 502}, FOUND]},
    {"name": "own statuses", **NEARBY, "options": {"max_attempts": 2, "retry_statuses": [418]}, "replies": [{"status": 418}, {"status": 429}, FOUND]},
    {"name": "500 is final", **NEARBY, "replies": [{"status": 500}, FOUND]},
    {"name": "refused agent", **NEARBY, "replies": [{"status": 406}]},
    {"name": "redirect", **NEARBY, "replies": [{"status": 302}]},
    {"name": "a list", **NEARBY, "replies": [{"status": 200, "body": "[]"}]},
    {"name": "not json", **NEARBY, "replies": [{"status": 200, "body": "<html>"}]},
]


async def _call(case: dict[str, Any]) -> dict[str, Any]:
    """Run one call against its scripted replies.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, the requests and the answer or the error.
    """
    sent: list[Any] = []
    replies: list[dict[str, Any]] = list(case.get("replies", []))

    def answer(request: httpx.Request) -> httpx.Response:
        """Record a request and answer the next reply.

        Args:
            request (httpx.Request): What the backend sent.

        Returns:
            httpx.Response: The scripted reply.
        """
        names: tuple[str, ...] = ("user-agent", "accept", "content-type")
        sent.append([request.method, request.url.path, [request.headers[name] for name in names], request.content.decode()])
        reply: dict[str, Any] = replies.pop(0)
        return httpx.Response(reply["status"], content=reply.get("body", "").encode())

    options: dict[str, Any] = dict(case.get("options", {}))
    policy: RetryPolicy = RetryPolicy(
        max_attempts=options.pop("max_attempts", 3), backoff_initial_seconds=0.0,
        retry_statuses=frozenset(options.pop("retry_statuses", DEFAULT_OVERPASS_RETRY_STATUSES)),
    )
    result: dict[str, Any] = {}
    async with httpx.AsyncClient(transport=httpx.MockTransport(answer)) as client:
        backend: OverpassPlacesBackend = OverpassPlacesBackend(
            user_agent=AGENT, base_url=f"{SERVER}/api/interpreter", client=client, retry_policy=policy, **options
        )
        kwargs: dict[str, Any] = case.get("kwargs", {})
        try:
            if case["call"] == "search_nearby":
                at = Coordinate(latitude=case["at"][0], longitude=case["at"][1])
                result["ok"] = [p.model_dump(mode="json") for p in await backend.search_nearby(at, **kwargs)]
            elif case["call"] == "search_bbox":
                found = await backend.search_bbox(BoundingBox(**case["bbox"]), **kwargs)
                result["ok"] = [p.model_dump(mode="json") for p in found]
            else:
                result["ok"] = await backend.fetch_tags(case["osm_id"], **kwargs)
        except httpx.HTTPStatusError as error:
            result["status"] = error.response.status_code
        except json.JSONDecodeError:
            result["undecodable"] = True
        except ValueError as error:
            result["error"] = str(error)
    return {**case, "sent": sent, **result}


def _errors() -> list[Any]:
    """Collect the refusals of the constructor.

    Returns:
        list[Any]: ``[kwargs, message]`` per case.
    """
    cases: list[dict[str, Any]] = [
        *[{"user_agent": agent} for agent in ("", "  ", "curl", "CURL/8.1", " Wget 1.2", "python-httpx/0.28", "httpx foo/1")],
        {"user_agent": AGENT, "base_url": "  "},
        *[{"user_agent": AGENT, "amenity_types": [value]} for value in ("", "Bar", "a b", 'bar"];out;', "a\n", "café")],
        {"user_agent": "", "base_url": "", "amenity_types": ["X"]},
    ]
    found: list[Any] = []
    for kwargs in cases:
        try:
            OverpassPlacesBackend(**kwargs)
        except ValueError as error:
            found.append([kwargs, str(error)])
    return found


def _bodies() -> list[Any]:
    """Validate bodies against ``PlaceSchema``.

    Returns:
        list[Any]: ``[body, dump]`` or ``[body, {"errors": [...]}]``.
    """
    least: dict[str, Any] = {"source": "s", "external_id": "e", "name": "n"}
    bodies: list[dict[str, Any]] = [
        least,
        {**least, "coordinate": {"latitude": 1.0, "longitude": 2.0}, "rating": 4.5, "raw_data": {" a ": [1, None, " x ", {" b": "\u00a0y "}]}, "categories": ["x"]},
        {**least, "coordinate": {"latitude": 91.0, "longitude": 2.0}, "categories": None, "raw_data": []},
        {},
    ]
    found: list[Any] = []
    for body in bodies:
        try:
            found.append([body, PlaceSchema.model_validate(body).model_dump(mode="json")])
        except ValidationError as error:
            found.append([body, {"errors": error.errors(include_url=False)}])
    return found


async def _agents() -> list[Any]:
    """Collect the accepted user agents.

    Returns:
        list[Any]: ``[given, kept]`` per case.
    """
    found: list[Any] = []
    for agent in (AGENT, "  app  ", "curlew/1", "my httpx", "/curl"):
        async with OverpassPlacesBackend(user_agent=agent) as backend:
            found.append([agent, backend.user_agent])
    return found


async def _policy() -> dict[str, Any]:
    """Read the default retry policy.

    Returns:
        dict[str, Any]: Its fields.
    """
    async with OverpassPlacesBackend(user_agent=AGENT) as backend:
        policy: RetryPolicy = backend.retry_policy
    return {
        "max_attempts": policy.max_attempts,
        "backoff_initial_seconds": policy.backoff_initial_seconds,
        "backoff_max_seconds": policy.backoff_max_seconds,
        "retry_statuses": sorted(policy.retry_statuses),
        "retry_on_read_timeout": policy.retry_on_read_timeout,
    }


async def record_geo_places() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    nearby = inspect.signature(OverpassPlacesBackend.search_nearby).parameters
    return {
        "defaults": {
            "url": DEFAULT_OVERPASS_URL,
            "amenity_types": list(DEFAULT_OVERPASS_AMENITY_TYPES),
            "retry_statuses": sorted(DEFAULT_OVERPASS_RETRY_STATUSES),
            "policy": await _policy(),
            "nearby": {name: nearby[name].default for name in ("radius_m", "timeout_s")},
        },
        "agent": AGENT,
        "errors": _errors(),
        "agents": await _agents(),
        "parse": [[payload, [p.model_dump(mode="json") for p in parse_overpass_places(payload)]] for payload in PAYLOADS],
        "calls": [await _call(case) for case in CALLS],
        "bodies": _bodies(),
    }


def record_geo_places_sync() -> dict[str, Any]:
    """Run :func:`record_geo_places` on its own event loop.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(record_geo_places())
