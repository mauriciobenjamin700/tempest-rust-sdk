"""Record the Python places integrations for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/places_integrations.json``. Two
sections, ``google`` and ``gmaps``, each with:

- ``defaults``: the constants and the default arguments.
- ``factory``: the ``ValueError`` of the HTTP client factory.
- ``parse``: what the pure parsers read.
- ``calls``: calls against a scripted transport, with the requests they sent,
  the sleeps they asked for and what they answered.

``gmaps`` adds ``client`` (the refusals of the constructor) and ``jobs``
(``build_job``). No request leaves the process: the HTTP clients run on a
``MockTransport``, and the polling loop on a clock that only its sleep moves.
"""

import asyncio
import csv
import inspect
import io
import json
import logging
import math
import time
from collections.abc import Awaitable, Callable
from types import SimpleNamespace
from typing import Any

import httpx

from tempest_fastapi_sdk.exceptions import AppException
from tempest_fastapi_sdk.geo import Coordinate, PlaceSchema
from tempest_fastapi_sdk.integrations.places import gmaps_scraper, google_places
from tempest_fastapi_sdk.integrations.places.gmaps_scraper import client as gmaps_client
from tempest_fastapi_sdk.utils.http_client import HTTPClient
from tempest_fastapi_sdk.utils.retry import RetryPolicy

SERVER: str = "http://127.0.0.1:9"
KEY: str = "contract-key"
HEADERS: tuple[str, ...] = ("accept", "content-type", "x-extra", "x-goog-api-key", "x-goog-fieldmask")
ONCE: RetryPolicy = RetryPolicy(max_attempts=1)

CAFE: dict[str, Any] = {
    "id": " ChIJ-1 ",
    "displayName": {"text": " Café da Avenida ", "languageCode": "pt"},
    "formattedAddress": "Av. Paulista, 1000 - São Paulo, SP",
    "location": {"latitude": -23.5614, "longitude": -46.6559},
    "types": ["cafe", " bakery ", "cafe", "", 3, None],
    "rating": 4,
    "internationalPhoneNumber": "+55 11 3000-0000",
    "nationalPhoneNumber": "(11) 3000-0000",
    "websiteUri": " https://cafe.example.com ",
}


def _google(**changes: Any) -> dict[str, Any]:
    """Build a minimal Google place.

    Args:
        **changes (Any): Keys to replace or add.

    Returns:
        dict[str, Any]: The place.
    """
    return {"id": "x", "displayName": {"text": "X"}, **changes}


GOOGLE_PAYLOADS: list[dict[str, Any]] = [
    {},
    {"places": None},
    {"places": {"0": CAFE}},
    {"places": [None, 3, "x", [], CAFE]},
    {"places": [
        {"name": "places/abc", "displayName": "Plain"},
        {"name": " places/ abc ", "displayName": " Plain "},
        {"name": "places/", "displayName": "X"},
        {"name": "abc", "displayName": "X"},
        {"id": 7, "name": "places/7", "displayName": "X"},
        {"id": "  ", "displayName": "X"},
        {"displayName": "X"},
    ]},
    {"places": [_google(displayName=value) for value in (None, {}, {"text": None}, {"text": " "}, " ", 5, ["X"])]},
    {"places": [
        _google(location=value) for value in (
            None, [], {}, {"latitude": 1.0}, {"latitude": True, "longitude": 1.0}, {"latitude": "1", "longitude": 1.0},
            {"latitude": 90, "longitude": -180}, {"latitude": 90.1, "longitude": 0.0}, {"latitude": 0.0, "longitude": 180.5},
        )
    ]},
    {"places": [_google(rating=value) for value in (None, True, "4.5", 0, 0.0, -1, 4.7)]},
    {"places": [_google(types=value) for value in (None, "cafe", {}, [])]},
    {"places": [
        _google(nationalPhoneNumber="1"),
        _google(internationalPhoneNumber=" ", nationalPhoneNumber=" 1 "),
        _google(formattedAddress=" ", websiteUri=9),
        _google(**{" extra ": [" a ", {" k ": " v "}]}),
    ]},
]

FOUND: dict[str, Any] = {"status": 200, "body": json.dumps({"places": [CAFE]})}
AT: list[float] = [-23.5505, -46.6333]


def _refused(status: int, body: Any) -> dict[str, Any]:
    """Script a Google answer with an error body.

    Args:
        status (int): The HTTP status.
        body (Any): The JSON body.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": status, "body": json.dumps(body)}


GOOGLE_ERRORS: list[dict[str, Any]] = [
    _refused(403, {"error": {"status": "PERMISSION_DENIED", "message": " Places API is disabled. "}}),
    _refused(400, {"error": {"status": " ", "message": "", "errors": [{"reason": " badRequest "}, {"reason": "other"}]}}),
    _refused(400, {"error": {"status": 400, "errors": [], "message": 7}}),
    _refused(400, {"error": {"errors": ["x"]}}),
    _refused(400, {"error": {"errors": {"reason": "x"}}}),
    _refused(401, {"error": {"status": "UNAUTHENTICATED", "message": "bad api_key=AIzaSecret for a@b.com, Bearer abc.def"}}),
    _refused(400, {"error": "x"}),
    _refused(400, []),
    {"status": 418, "body": "<html>"},
    {"status": 418},
    {"status": 302},
    {"status": 500, "body": "{}"},
]

GOOGLE_CALLS: list[dict[str, Any]] = [
    {"name": "defaults", "call": "backend", "at": AT, "radius_m": 800, "replies": [FOUND]},
    {"name": "options", "call": "search_nearby", "at": [0.0, 1e-7], "kwargs": {
        "radius_m": 50, "included_types": [" cafe ", "bakery", "cafe"], "max_results": 1,
        "field_mask": [" places.id ", "places.displayName", "places.id"],
    }, "replies": [FOUND]},
    {"name": "nothing", "call": "search_nearby", "at": AT, "replies": [{"status": 200, "body": "{}"}]},
    {"name": "extra headers", "call": "search_nearby", "at": AT, "headers": {"X-Extra": "1", "Accept": "text/plain"}, "replies": [FOUND]},
    *[
        {"name": f"refused {kwargs}", "call": "search_nearby", "at": AT, "kwargs": kwargs}
        for kwargs in (
            {"radius_m": 0}, {"max_results": 0}, {"max_results": 21}, {"field_mask": []}, {"field_mask": ["a", " "]},
            {"field_mask": ["a,b"]}, {"field_mask": ["a\rb"]}, {"field_mask": ["it's\nb"]}, {"included_types": [""]},
            {"included_types": ["cafe", " \t"]}, {"radius_m": 0, "max_results": 0},
            {"field_mask": [], "included_types": [""]},
        )
    ],
    *[
        {"name": f"error {index}", "call": "search_nearby", "at": AT, "replies": [reply]}
        for index, reply in enumerate(GOOGLE_ERRORS)
    ],
    *[
        {"name": f"body {body}", "call": call, "place_id": "x", "at": AT, "replies": [{"status": 200, "body": body}]}
        for call in ("search_nearby", "get_place_details", "get_place_website")
        for body in ("[]", "null", "", "<html>")
    ],
    {"name": "search 404", "call": "search_nearby", "at": AT, "replies": [{"status": 404}]},
    {"name": "details", "call": "get_place_details", "place_id": " ChIJ-1 ", "replies": [_refused(200, CAFE)]},
    {"name": "details without id nor name", "call": "get_place_details", "place_id": " a b ", "replies": [_refused(200, {"rating": 3.5})]},
    {"name": "details of another id", "call": "get_place_details", "place_id": "a", "kwargs": {"field_mask": ["name"]}, "replies": [_refused(200, {"name": "places/b"})]},
    {"name": "details 201", "call": "get_place_details", "place_id": "a", "replies": [_refused(201, {})]},
    {"name": "details 404", "call": "get_place_details", "place_id": "a", "replies": [{"status": 404}]},
    {"name": "details 500", "call": "get_place_details", "place_id": "a", "replies": [{"status": 500}]},
    {"name": "details bad mask", "call": "get_place_details", "place_id": "a", "kwargs": {"field_mask": []}},
    {"name": "both bad", "call": "get_place_details", "place_id": "", "kwargs": {"field_mask": []}},
    *[
        {"name": f"website {item}", "call": "get_place_website", "place_id": "ç?#%&+$:@", "replies": [_refused(200, item)]}
        for item in ({"websiteUri": " https://x "}, {"websiteUri": " "}, {"websiteUri": 3}, {})
    ],
    {"name": "website 404", "call": "get_place_website", "place_id": "a", "replies": [{"status": 404}]},
    {"name": "website 403", "call": "get_place_website", "place_id": "a", "replies": [GOOGLE_ERRORS[0]]},
    *[
        {"name": f"place_id {place_id!r}", "call": "get_place_website", "place_id": place_id}
        for place_id in ("", "  ", ".", "..", " .. ", "a/b", "a\\b", "a..b", "a\x00b", "a\x7fb", "it's/b", "\x1f")
    ],
    {"name": "retried", "call": "get_place_website", "place_id": "a", "attempts": 2, "replies": [{"status": 503}, _refused(200, {"websiteUri": "w"})]},
    {"name": "circuit", "call": "get_place_website", "place_id": "a", "warm": 5, "replies": [{"status": 500}] * 5},
    {"name": "connect", "call": "search_nearby", "at": AT, "raises": "ConnectError"},
]

COLUMNS: tuple[str, ...] = (
    "place_id", "title", "latitude", "longitude", "category", "categories", "address", "complete_address",
    "phone", "website", "web_site", "review_rating",
)


def _row(**changes: str) -> list[str]:
    """Build one valid row of the export.

    Args:
        **changes (str): Cells to replace.

    Returns:
        list[str]: The cells, in the order of :data:`COLUMNS`.
    """
    cells: dict[str, str] = {"place_id": "p", "title": "T", "latitude": "1.5", "longitude": "2.5", **changes}
    return [cells.get(name, "") for name in COLUMNS]


def _export(rows: list[dict[str, str]]) -> str:
    """Write rows as the sidecar's CSV.

    Args:
        rows (list[dict[str, str]]): The cells of each row; each gets an id of
            its own unless it names one.

    Returns:
        str: The CSV text.
    """
    output: io.StringIO = io.StringIO()
    writer = csv.writer(output, lineterminator="\n")
    writer.writerow(COLUMNS)
    for index, row in enumerate(rows):
        writer.writerow(_row(**{"place_id": f"p{index}", **row}))
    return output.getvalue()


def _state(state: str) -> dict[str, str]:
    """Build a row whose address only has a state.

    Args:
        state (str): The state.

    Returns:
        dict[str, str]: The cells.
    """
    return {"complete_address": json.dumps({"state": state}, ensure_ascii=False)}


STATES: tuple[str, ...] = (
    "Acre", "Alagoas", "Amapá", "Amazonas", "Bahia", "Ceará", "Distrito Federal", "Espírito Santo", "Goiás", "Maranhão",
    "Mato Grosso", "Mato Grosso do Sul", "Minas Gerais", "Pará", "Paraíba", "Paraná", "Pernambuco", "Piauí",
    "Rio de Janeiro", "Rio Grande do Norte", "Rio Grande do Sul", "Rondônia", "Roraima", "Santa Catarina", "São Paulo",
    "Sergipe", "Tocantins", "sp", " Rj ", "XX", "State of Piauí", "Estado do Ceará", "ESTADO  DE  são\tpaulo",
    "Estado da Bahia", "Estado de", "state of state of acre", "California", "Buenos Aires", "ＳＰ", "ﬁ",
)

PHONES: tuple[str, ...] = (
    "(86)99407-0266", "(11) 3000-0000", "+55 86 99407-0266", "+5511 3000 0000", "5511994070266", "551130000000",
    "+1 202-555-0100", "+551", "0800 123 4567", "0800 1234567", "190", "11 8407-02661", "(01) 3000-0000", "10 3000-0000",
    "55 99999-9999", "55 3000-0000", "abc", " ", "٨٦٩٩٤٠٧٠٢٦٦", "١١٣٠٠٠٠٠٠٠", "(86) 9²9407-0266", "00000000000",
)

FULL_ADDRESS: dict[str, Any] = {"street": " Rua A, 1 ", "borough": "Centro", "city": "Teresina", "state": "State of Piauí", "postal_code": "64000-060"}
HEAD: str = "place_id,title,latitude,longitude"

EXPORTS: list[str] = [
    "", " \n ", "\ufeff", "\ufeff\ufeff" + _export([{}]), HEAD, "\n" + _export([{}]),
    _export([
        {"title": " Padaria ", "category": "Bakery", "categories": "Bakery, Cafe ,,Store", "address": " Rua B ", "phone": "(86)99407-0266",
         "website": "https://a", "web_site": "https://b", "review_rating": "4.7", "complete_address": json.dumps(FULL_ADDRESS)},
        {"web_site": " https://b ", "review_rating": "0.0", "complete_address": json.dumps(FULL_ADDRESS, ensure_ascii=False)},
        {"place_id": "p0"}, {"place_id": " p0 "}, {"place_id": " "}, {"title": " "},
    ]),
    _export([{"place_id": "same", "latitude": "x"}, {"place_id": "same", "title": "second"}, {"place_id": "same", "title": "third"}]),
    _export([{"latitude": value} for value in ("", "x", "nan", "inf", "1_0", " 1.5 ", "+2", "1e1", "90", "90.0001", "-90", ".5", "0x1", "1,5")]),
    _export([{"longitude": value} for value in ("180", "-180.1", "-Infinity")]),
    _export([{"review_rating": value} for value in ("", "0", "-1", "nan", "inf", "5", "abc")]),
    _export([
        {"category": "A", "categories": value} for value in (
            '["A", "B", 3, null, " C "]', '["A"', '{"a": 1}', "[]", " [1] ", "B;C", "[x, y]",
        )
    ]),
    _export([{"complete_address": value} for value in (
        "", "{", "[]", "3", "null", "{}", '{"city": "C"}', '{"state": "ST"}', '{"city": "C", "state": "ST"}',
        '{"city": 5, "borough": " ", "postal_code": "1"}', '{"street": "S", "postal_code": "1"}', "{'city': 'C'}",
    )]),
    _export([_state(state) for state in STATES]),
    _export([{"phone": phone} for phone in PHONES]),
    f"{HEAD}\r\na,T,1,2\r\n\r\nb,T,1,2,extra,more\r\nc,T,1\r\n",
    f"{HEAD},note,note, spaced ,\na,T,1,2,first,second, x ,y\nb,T,1,2,only\n",
    f'{HEAD}\na,"T\n""quoted"", x",1,2\nb,T,1,"2',
    f'{HEAD}\na,"T\rU",1,2\n',
    f"{HEAD}\ra,T,1,2\r",
    f"{HEAD}\na,T,1,2\rb,T,1,2\n",
    f"{HEAD}\na,T,1,2\r\r\nb,T,1,2\n",
    "title;place_id\nT;a\n",
]

CREATED: dict[str, Any] = {"status": 201, "body": '{"id": "job-1"}'}
OK: dict[str, Any] = {"status": 200, "body": '{"status": "ok"}'}
PENDING: dict[str, Any] = {"status": 200, "body": '{"Status": "pending"}'}
EXPORT: dict[str, Any] = {"status": 200, "body": _export([{}])}
GONE: dict[str, Any] = {"status": 200}
SCRAPE: dict[str, Any] = {"call": "scrape", "at": [-5.0892, -42.8019], "keywords": [" padaria "]}


def _status(body: Any) -> dict[str, Any]:
    """Script a job status.

    Args:
        body (Any): The JSON body.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": 200, "body": json.dumps(body)}


GMAPS_CALLS: list[dict[str, Any]] = [
    {"name": "polled", **SCRAPE, "replies": [CREATED, PENDING, PENDING, _status({"status": " OK "}), EXPORT, GONE]},
    {"name": "options", **SCRAPE, "kwargs": {
        "radius_m": 50, "zoom": 21, "depth": 3, "lang": " en ", "max_time_seconds": 300, "poll_seconds": 0.5, "wait_seconds": 1.2,
    }, "replies": [CREATED, PENDING, PENDING, PENDING, PENDING, GONE]},
    {"name": "client defaults", **SCRAPE, "options": {
        "zoom": 3, "depth": 2, "lang": " es ", "max_time_seconds": 181, "poll_seconds": 7, "wait_seconds": 8,
    }, "replies": [CREATED, _status({}), _status({"status": 3}), _status({"status": None, "Status": "Working"}), GONE]},
    {"name": "no status until the end", **SCRAPE, "kwargs": {"wait_seconds": 1}, "replies": [CREATED, _status({}), _status({}), GONE]},
    *[
        {"name": f"failed {body}", **SCRAPE, "replies": [CREATED, _status({"status": "Failed", **body}), GONE]}
        for body in (
            {}, {"error": " boom "}, {"message": "why"}, {"error": "", "message": "why"}, {"error": " ", "message": "why"},
            {"error": {"a": 1}, "message": "why"}, {"error": 0, "message": 5},
        )
    ],
    {"name": "status is a list", **SCRAPE, "replies": [CREATED, _status([]), GONE]},
    {"name": "status is not json", **SCRAPE, "replies": [CREATED, {"status": 200, "body": "<html>"}, GONE]},
    {"name": "status 404", **SCRAPE, "replies": [CREATED, {"status": 404}, GONE]},
    {"name": "download 500", **SCRAPE, "replies": [CREATED, OK, {"status": 500}, GONE]},
    {"name": "download is broken", **SCRAPE, "replies": [CREATED, OK, {"status": 200, "body": f"{HEAD}\na,T\rb"}, GONE]},
    {"name": "download is empty", **SCRAPE, "replies": [CREATED, OK, {"status": 200}, {"status": 204}]},
    {"name": "delete 500", **SCRAPE, "replies": [CREATED, OK, EXPORT, {"status": 500}]},
    {"name": "delete 500 after a failure", **SCRAPE, "replies": [CREATED, _status({"status": "failed"}), {"status": 500}]},
    {"name": "create 503", **SCRAPE, "replies": [{"status": 503}]},
    {"name": "create 302", **SCRAPE, "replies": [{"status": 302}]},
    {"name": "create is not json", **SCRAPE, "replies": [{"status": 200, "body": "x"}]},
    *[
        {"name": f"created {body}", **SCRAPE, "replies": [{"status": 200, "body": body}]}
        for body in ("[]", "null", "{}", '{"id": 3}', '{"ID": "x"}')
    ],
    *[
        {"name": f"job_id {job_id!r}", **SCRAPE, "replies": [_status({"id": job_id})]}
        for job_id in ("", ".", "..", "a..b", "a/b", "a\\b", "a?b", "a#b", "a%2f", " a", "a\x01", "a\x7f", "it's/")
    ],
    {"name": "job_id is quoted", **SCRAPE, "replies": [_status({"id": "jób:1&2"}), OK, EXPORT, GONE]},
    *[
        {"name": f"refused {kwargs}", **SCRAPE, "kwargs": kwargs}
        for kwargs in (
            {"poll_seconds": 0}, {"wait_seconds": -1}, {"poll_seconds": 0, "wait_seconds": 0}, {"radius_m": 0}, {"zoom": 0},
            {"zoom": 22}, {"depth": 0}, {"lang": " "}, {"max_time_seconds": 179}, {"poll_seconds": 0, "zoom": 0},
        )
    ],
    {"name": "no keyword", **SCRAPE, "keywords": []},
    {"name": "blank keyword", **SCRAPE, "keywords": ["a", " "]},
    {"name": "nearby", "call": "search_nearby", "at": [1.0, 2.0], "options": {"default_keywords": [" bar ", "bar"]}, "replies": [CREATED, OK, EXPORT, GONE]},
    {"name": "nearby types", "call": "search_nearby", "at": [1.0, 2.0], "options": {"default_keywords": ["bar"]},
     "kwargs": {"radius_m": 10, "included_types": ["pub"]}, "replies": [CREATED, OK, EXPORT, GONE]},
    {"name": "nearby without keywords", "call": "search_nearby", "at": [1.0, 2.0]},
    {"name": "nearby with no types", "call": "search_nearby", "at": [1.0, 2.0], "options": {"default_keywords": ["bar"]}, "kwargs": {"included_types": []}},
    {"name": "nearby radius zero", "call": "search_nearby", "at": [1.0, 2.0], "options": {"default_keywords": ["bar"]}, "kwargs": {"radius_m": 0}},
    {"name": "connect", **SCRAPE, "raises": "ConnectError"},
]

JOBS: list[dict[str, Any]] = [
    {"at": [-23.5505, -46.6333], "keywords": ["cafeteria"]},
    {"at": [0.015625, 0.046875], "keywords": [" a ", "a", "ção"], "kwargs": {
        "radius_m": 1, "zoom": 1, "depth": 9, "lang": " en ", "max_time_seconds": 3600}},
    {"at": [-0.0, 1e-7], "keywords": ["a"], "kwargs": {"zoom": 21}},
    *[
        {"at": [1.0, 2.0], "keywords": keywords, "kwargs": kwargs}
        for keywords, kwargs in (
            ([], {}), ([""], {}), ([""], {"radius_m": 0}), (["a"], {"radius_m": 0, "zoom": 0}), (["a"], {"zoom": 0, "depth": 0}),
            (["a"], {"zoom": 22}), (["a"], {"depth": 0, "lang": ""}), (["a"], {"lang": " ", "max_time_seconds": 1}),
            (["a"], {"max_time_seconds": 179}), (["a"], {"max_time_seconds": -1}),
        )
    ],
]


def _dump(answer: Any) -> Any:
    """Turn an answer into JSON values.

    Args:
        answer (Any): Places, one place, a string or ``None``.

    Returns:
        Any: The JSON value.
    """
    if isinstance(answer, list):
        return [_dump(item) for item in answer]
    return answer.model_dump(mode="json") if isinstance(answer, PlaceSchema) else answer


async def _outcome(call: Callable[[], Awaitable[Any]]) -> dict[str, Any]:
    """Await a call and describe how it ended.

    Args:
        call (Callable[[], Awaitable[Any]]): The call.

    Returns:
        dict[str, Any]: ``ok``, or the error by kind.
    """
    try:
        return {"ok": _dump(await call())}
    except AppException as error:
        return {"exception": {"status": error.status_code, "code": error.code, "detail": error.message, "details": error.details}}
    except httpx.HTTPStatusError as error:
        return {"status": error.response.status_code}
    except (json.JSONDecodeError, httpx.TransportError) as error:
        return {"unreadable": type(error).__name__}
    except csv.Error as error:
        return {"backend": str(error)}
    except ValueError as error:
        return {"error": str(error)}


def _transport(case: dict[str, Any], sent: list[Any]) -> httpx.MockTransport:
    """Script the replies of a case.

    Args:
        case (dict[str, Any]): The case.
        sent (list[Any]): Where each request is recorded.

    Returns:
        httpx.MockTransport: The transport.
    """
    replies: list[dict[str, Any]] = list(case.get("replies", []))

    def answer(request: httpx.Request) -> httpx.Response:
        """Record a request and answer the next reply.

        Args:
            request (httpx.Request): What the client sent.

        Returns:
            httpx.Response: The scripted reply.
        """
        if "raises" in case:
            raise getattr(httpx, case["raises"])("scripted")
        headers: dict[str, str] = {name: request.headers[name] for name in HEADERS if name in request.headers}
        sent.append([request.method, request.url.raw_path.decode(), headers, request.content.decode()])
        reply: dict[str, Any] = replies.pop(0)
        return httpx.Response(reply["status"], content=reply.get("body", "").encode())

    return httpx.MockTransport(answer)


async def _google_call(case: dict[str, Any]) -> dict[str, Any]:
    """Run one Google Places call.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, its requests and its outcome.
    """
    sent: list[Any] = []
    http: HTTPClient = google_places.google_places_http_client(
        f" {KEY} ", base_url=f" {SERVER}// ", extra_headers=case.get("headers"), transport=_transport(case, sent),
        retry_policy=RetryPolicy(max_attempts=case.get("attempts", 1), backoff_initial_seconds=0.0),
    )
    client = google_places.GooglePlacesClient(http)

    async def call() -> Any:
        """Make the call the case names.

        Returns:
            Any: Its answer.
        """
        kwargs: dict[str, Any] = case.get("kwargs", {})
        if case["call"] in ("backend", "search_nearby"):
            at = Coordinate(latitude=case["at"][0], longitude=case["at"][1])
            return await client.search_nearby(at, **kwargs)
        return await getattr(client, case["call"])(case["place_id"], **kwargs)

    async with http:
        for _ in range(case.get("warm", 0)):
            await _outcome(call)
        outcome: dict[str, Any] = await _outcome(call)
    return {**case, "sent": sent, "outcome": outcome}


async def _gmaps_call(case: dict[str, Any]) -> dict[str, Any]:
    """Run one scraper call on a clock that only the polling moves.

    Args:
        case (dict[str, Any]): The case.

    Returns:
        dict[str, Any]: The case, its requests, sleeps and outcome.
    """
    sent: list[Any] = []
    sleeps: list[float] = []

    async def sleep(delay: float) -> None:
        """Record a sleep and move the clock.

        Args:
            delay (float): Seconds asked for.
        """
        sleeps.append(delay)

    gmaps_client.asyncio = SimpleNamespace(sleep=sleep)
    gmaps_client.time = SimpleNamespace(monotonic=lambda: math.fsum(sleeps))
    http: HTTPClient = gmaps_scraper.gmaps_scraper_http_client(f" {SERVER} ", retry_policy=ONCE, transport=_transport(case, sent))
    try:
        async with http:
            client = gmaps_scraper.GmapsScraperClient(http, **case.get("options", {}))
            at = Coordinate(latitude=case["at"][0], longitude=case["at"][1])
            kwargs: dict[str, Any] = dict(case.get("kwargs", {}))
            if case["call"] == "scrape":
                kwargs["keywords"] = case["keywords"]
            outcome: dict[str, Any] = await _outcome(lambda: getattr(client, case["call"])(at, **kwargs))
    finally:
        gmaps_client.asyncio = asyncio
        gmaps_client.time = time
    return {**case, "sent": sent, "sleeps": [float(value) for value in sleeps], "outcome": outcome}


def _errors(build: Callable[..., Any], cases: list[dict[str, Any]]) -> list[Any]:
    """Collect the ``ValueError`` of each set of arguments.

    Args:
        build (Callable[..., Any]): What refuses them.
        cases (list[dict[str, Any]]): The keyword arguments.

    Returns:
        list[Any]: ``[kwargs, message]`` per case, ``None`` when accepted.
    """
    found: list[Any] = []
    for kwargs in cases:
        try:
            build(**kwargs)
            found.append([kwargs, None])
        except ValueError as error:
            found.append([kwargs, str(error)])
    return found


def _defaults(function: Callable[..., Any]) -> dict[str, Any]:
    """Read the default arguments of a function.

    Args:
        function (Callable[..., Any]): The function.

    Returns:
        dict[str, Any]: The defaults, by name.
    """
    return {
        name: parameter.default
        for name, parameter in inspect.signature(function).parameters.items()
        if parameter.default is not inspect.Parameter.empty
    }


def _parsed_exports() -> list[Any]:
    """Read every export.

    Returns:
        list[Any]: ``[text, places]`` or ``[text, {"backend": message}]``.
    """
    found: list[Any] = []
    for text in EXPORTS + [f"{HEAD}\na,{'x' * 131_073},1,2"]:
        given: Any = text if len(text) < 100_000 else {"title_length": 131_073}
        try:
            found.append([given, _dump(gmaps_scraper.parse_gmaps_csv(text))])
        except csv.Error as error:
            found.append([given, {"backend": str(error)}])
    return found


def _jobs() -> list[Any]:
    """Build every job.

    Returns:
        list[Any]: The case with its ``body`` (the JSON text) or ``error``.
    """
    found: list[Any] = []
    for case in JOBS:
        at = Coordinate(latitude=case["at"][0], longitude=case["at"][1])
        try:
            job: dict[str, Any] = gmaps_scraper.GmapsScraperClient.build_job(at, keywords=case["keywords"], **case.get("kwargs", {}))
            found.append({**case, "body": json.dumps(job, ensure_ascii=False, separators=(",", ":"))})
        except ValueError as error:
            found.append({**case, "error": str(error)})
    return found


async def _record() -> dict[str, Any]:
    """Record both providers.

    Returns:
        dict[str, Any]: The fixture.
    """
    scraper: type[gmaps_scraper.GmapsScraperClient] = gmaps_scraper.GmapsScraperClient
    return {
        "key": KEY,
        "google": {
            "defaults": {
                "constants": {name: getattr(google_places, name) for name in sorted(google_places.__all__) if name.isupper()},
                "factory": _defaults(google_places.google_places_http_client),
                "search_nearby": _defaults(google_places.GooglePlacesClient.search_nearby),
            },
            "factory": _errors(google_places.google_places_http_client, [
                {"api_key": ""}, {"api_key": " \t\n"}, {"api_key": "k", "base_url": " "}, {"api_key": "k", "base_url": " // "},
                {"api_key": "k", "timeout": 0.0}, {"api_key": "k", "timeout": -1.0}, {"api_key": " ", "base_url": "", "timeout": 0.0},
                {"api_key": "k", "base_url": "", "timeout": 0.0}, {"api_key": "k"},
            ]),
            "parse": [[payload, _dump(google_places.parse_google_places(payload))] for payload in GOOGLE_PAYLOADS],
            "calls": [await _google_call(case) for case in GOOGLE_CALLS],
        },
        "gmaps": {
            "defaults": {
                "constants": {name: getattr(gmaps_scraper, name) for name in sorted(gmaps_scraper.__all__) if name.isupper()},
                "factory": _defaults(gmaps_scraper.gmaps_scraper_http_client),
                "client": _defaults(scraper),
                "build_job": _defaults(scraper.build_job),
                "scrape": _defaults(scraper.scrape),
                "search_nearby": _defaults(scraper.search_nearby),
            },
            "factory": _errors(gmaps_scraper.gmaps_scraper_http_client, [
                {"base_url": ""}, {"base_url": "  "}, {"base_url": "http://x", "timeout": 0.0}, {"base_url": "http://x", "timeout": -1.0},
                {"base_url": "", "timeout": 0.0}, {"base_url": " http://x "},
            ]),
            "client": _errors(lambda **kwargs: scraper(gmaps_scraper.gmaps_scraper_http_client("http://x"), **kwargs), [
                {}, {"default_keywords": ["a", " "]}, {"zoom": 0}, {"zoom": 22}, {"zoom": 21}, {"depth": 0}, {"lang": " "},
                {"max_time_seconds": 179}, {"poll_seconds": 0.0}, {"wait_seconds": -1.0}, {"poll_seconds": 0.0, "wait_seconds": 0.0},
                {"default_keywords": [""], "zoom": 0, "depth": 0, "lang": "", "max_time_seconds": 0, "poll_seconds": 0.0},
                {"zoom": 0, "depth": 0}, {"depth": 0, "lang": ""}, {"lang": "", "max_time_seconds": 0}, {"max_time_seconds": 0, "poll_seconds": 0.0},
            ]),
            "jobs": _jobs(),
            "parse": _parsed_exports(),
            "calls": [await _gmaps_call(case) for case in GMAPS_CALLS],
        },
    }


def record_places_integrations() -> dict[str, Any]:
    """Record the fixture, with the cleanup warnings kept off the terminal.

    Returns:
        dict[str, Any]: The fixture.
    """
    logger: logging.Logger = logging.getLogger(gmaps_client.__name__)
    disabled: bool = logger.disabled
    logger.disabled = True
    try:
        return asyncio.run(_record())
    finally:
        logger.disabled = disabled
