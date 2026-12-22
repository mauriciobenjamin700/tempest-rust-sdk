"""Record the handwritten Mercado Pago module for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/mercado_pago.json``. Sections:

- ``constants`` and ``events``: host, header names, defaults, topics.
- ``money``: the conversions, error messages included.
- ``headers``: ``parse_signature_header`` and the digest it picks.
- ``manifests``: ``build_manifest`` and ``sign_manifest``.
- ``verified``: ``verify_signature`` around every rule, forged headers too.
- ``deliveries``: the FastAPI dependency behind a route.
- ``differs``: what Python 1.0.0 answers where the Rust port differs.

Every secret and id is made up, and nothing leaves the process.
"""

import asyncio
import time
from collections.abc import Callable
from decimal import Decimal
from typing import Annotated, Any
from unittest import mock

import httpx
from fastapi import Depends, FastAPI

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.integrations.payment.mercado_pago import (
    DEFAULT_BASE_URL,
    DEFAULT_SIGNATURE_VERSIONS,
    DEFAULT_TOLERANCE_SECONDS,
    MERCADO_PAGO_DATA_ID_QUERY,
    MERCADO_PAGO_REQUEST_ID_HEADER,
    MERCADO_PAGO_SIGNATURE_HEADER,
    MercadoPagoEventEnum,
    MercadoPagoWebhookEvent,
    SignatureHeader,
    build_manifest,
    format_amount,
    from_cents,
    make_mercado_pago_webhook_dependency,
    parse_signature_header,
    sign_manifest,
    to_cents,
    verify_signature,
)

NOW: int = 1_742_505_638
SECRET: str = "mp-webhook-fixture"
ORDER: str = "ORD01M7B5HWREYRJCAPJ61QTF1SRW"
REQUEST: str = "bb56a2f1-6aae-46ac-982e-9dcd3581d08e"
KELVIN: str = "\u212a"

AMOUNTS: list[float | int | str | Decimal] = [
    19.9, 0.29, 1.1, 0.0, 1e3, 1234567.89, 0.1 + 0.2, 19.999, -0.01, -19.9, float("nan"),
    0, 19, -1, "19.90", " 19.9 ", "1e3", "0.005", "-5", "it's", "", "NaN", "-0", "0.010",
    Decimal("100.10"), Decimal("0.001"), Decimal("-2.50"), "92233720368547758.07",
]

HEADERS: list[str] = [
    "", "ts=1,v1=ab", " ts = 1 , v1 = ab ", "v1=ab,ts=1", "TS=1,V1=AB", "ts=1,v1=ab,v2=cd", "ts=1", "v1=ab",
    "ts=1,v1=ab,v1=cd", "ts=1,ts=2,v1=ab", "ts=1,ts=,v1=ab,v1=", "ts=1;v1=ab", "not-a-signature", "ts,v1",
    "ts=1,v=ab,v1x=cd,vv1=ef,x=1", "ts=1,v1=a=b", ",,ts=1,,v1=ab,", "=1,ts=2", "ts=+1,v1=ab", "ts=1,v01=ab",
    "\u00a0ts\u00a0=\u00a01\u00a0,\u00a0v1=ab", "ts=1,v1=\u00e9",
]

IDS: list[tuple[str, str]] = [
    (ORDER, REQUEST), ("123456789", REQUEST), ("", REQUEST), (ORDER, ""), ("", ""), ("  ", " \t "),
    (f" {ORDER} ", f" {REQUEST} "), ("\u00c9", "\u00e9"), ("a;request-id:b", ""), ("\u00a0", "\u00a0x\u00a0"),
]


def _sign(data_id: str = ORDER, request_id: str = REQUEST, ts: str = str(NOW), secret: str = SECRET) -> str:
    """Sign one manifest.

    Args:
        data_id (str): The resource id.
        request_id (str): The request id.
        ts (str): The timestamp.
        secret (str): The secret.

    Returns:
        str: The digest.
    """
    return sign_manifest(secret=secret, data_id=data_id, request_id=request_id, timestamp=ts)


def _header(data_id: str = ORDER, request_id: str = REQUEST, ts: str = str(NOW), secret: str = SECRET) -> str:
    """Build the ``x-signature`` value of one delivery.

    Args:
        data_id (str): The resource id.
        request_id (str): The request id.
        ts (str): The timestamp.
        secret (str): The secret.

    Returns:
        str: The header.
    """
    return f"ts={ts},v1={_sign(data_id, request_id, ts, secret)}"


def _attempt(call: Callable[[], Any]) -> Any:
    """Run a call that may raise.

    Args:
        call (Callable[[], Any]): The call.

    Returns:
        Any: Its result, or the exception's class and message.
    """
    try:
        return call()
    except (ArithmeticError, ValueError) as error:
        return {"error": type(error).__name__, "message": str(error)}


def _money() -> dict[str, Any]:
    """Record the conversions.

    Returns:
        dict[str, Any]: ``to_cents`` as ``[type, amount, result]``, and
        ``from_cents`` as ``[cents, amount, text]``.
    """
    cents: list[int] = [0, 5, 1990, 100, 9_223_372_036_854_775_807, -1]
    return {
        "to_cents": [
            [type(amount).__name__, str(amount) if amount != amount or isinstance(amount, Decimal) else amount,
             _attempt(lambda: to_cents(amount))]
            for amount in AMOUNTS
        ],
        "from_cents": [
            [value, _attempt(lambda: str(from_cents(value))), _attempt(lambda: format_amount(value))] for value in cents
        ],
    }


def _headers() -> list[Any]:
    """Parse headers of every shape.

    Returns:
        list[Any]: ``[header, timestamp, hashes, digest, digest preferring v2]``.
    """
    found: list[Any] = []
    for header in HEADERS:
        parsed: SignatureHeader = parse_signature_header(header)
        found.append([header, parsed.timestamp, dict(parsed.hashes), parsed.digest(), parsed.digest(("V2", "v1"))])
    return found


def _verified() -> list[Any]:
    """Verify genuine, altered and forged signatures.

    Returns:
        list[Any]: ``[secret, header, data_id, request_id, versions,
        tolerance, now, verdict]``.
    """
    good: str = _sign()
    ts: str = f"ts={NOW}"
    millis: str = f"{NOW}123"
    versions: list[str] = list(DEFAULT_SIGNATURE_VERSIONS)
    window: float | None = DEFAULT_TOLERANCE_SECONDS
    plain: list[tuple[str, str, str, str]] = [
        (SECRET, _header(), ORDER, REQUEST),
        (SECRET, _header(), ORDER.lower(), REQUEST),
        (SECRET, _header(), f" {ORDER} ", f" {REQUEST} "),
        (SECRET, _header(), "ORD02", REQUEST),
        (SECRET, _header(), "", REQUEST),
        (SECRET, _header(), ORDER, ""),
        (SECRET, _header(), ORDER, REQUEST.upper()),
        (SECRET, _header(), REQUEST, ORDER),
        (SECRET, _header(data_id=""), "", REQUEST),
        (SECRET, _header(data_id=""), " ", REQUEST),
        (SECRET, _header(data_id=""), ORDER, REQUEST),
        (SECRET, _header(request_id=""), ORDER, ""),
        (SECRET, _header(data_id="", request_id=""), "", ""),
        (SECRET, _header(secret="other"), ORDER, REQUEST),
        ("", _header(secret=""), ORDER, REQUEST),
        ("", _header(), ORDER, REQUEST),
        (f"{SECRET} ", _header(), ORDER, REQUEST),
        *[
            (SECRET, header, ORDER, REQUEST)
            for header in (
                "", " ", "garbage", ts, f"{ts},v1=", f"v1={good}", f"ts=,v1={good}", f"{ts};v1={good}",
                f"{ts},v1={good.upper()}", f"{ts},v1={good}0", f"{ts},v1={good[:-1]}", f"{ts},v1=\u00e9{good[1:]}",
                f"{ts},v2={good}", f"{ts},v01={good}", f"{ts},v1={good},v1={'0' * 64}", f"{ts},v1={'0' * 64},v1={good}",
                f"{ts},v1={good},v2=deadbeef", f"ts={NOW + 1},v1={good}", f"ts={NOW + 1},{ts},v1={good}",
                f"{ts},ts={NOW + 1},v1={good}", f"{ts},ts=,v1={good}", f"TS={NOW} , V1 = {good} ", f"ts=+{NOW},v1={good}",
                f"ts=0{NOW},v1={good}", _header(ts=f"0{NOW}"), _header(ts="abc"), _header(ts=f"-{NOW}"), _header(ts="1_0"),
                _header(ts=f"{NOW}.0"), _header(ts=f"+{NOW}"), _header(ts="0"), _header(ts="9" * 40), _header(ts=millis),
                _header(ts=f"{NOW}000000"),
            )
        ],
    ]
    cases: list[tuple[str, str, str, str, list[str], float | None, float]] = [
        (*case, versions, window, float(NOW)) for case in plain
    ]
    cases += [
        (SECRET, _header(), ORDER, REQUEST, versions, tolerance, NOW + drift)
        for tolerance, drift in (
            (300.0, 300.0), (300.0, 300.5), (300.0, -300.0), (300.0, -300.5), (0.0, 0.0), (0.0, 0.5), (0.5, 0.5),
            (-1.0, 0.0), (None, 1e9), (None, -1e9),
        )
    ]
    cases += [
        (SECRET, _header(ts=stamp), ORDER, REQUEST, versions, 300.0, now)
        for stamp, now in (
            (millis, NOW + 300.0), (millis, NOW - 300.0), ("999999999999", 999_999_999_999.0),
            ("1000000000000", 1_000_000_000.0), ("1000000000000", 1_000_000_000_000.0),
        )
    ]
    cases += [
        (SECRET, header, ORDER, REQUEST, accepted, 300.0, float(NOW))
        for header, accepted in (
            (f"{ts},v2={good}", ["v2", "v1"]), (f"{ts},v2={good}", ["V2"]), (f"{ts},v1={good},v2=deadbeef", ["v2", "v1"]),
            (f"{ts},v1={good}", ["v2", "v1"]), (f"{ts},v1={good}", ["v2"]), (f"{ts},v1={good}", []), (f"{ts},v1={good}", ["ts"]),
        )
    ]
    cases.append((SECRET, _header(ts="9" * 40), ORDER, REQUEST, versions, None, float(NOW)))
    return [
        [
            *case,
            verify_signature(
                secret=case[0], signature_header=case[1], data_id=case[2], request_id=case[3], versions=case[4],
                tolerance_seconds=case[5], now=lambda: case[6],
            ),
        ]
        for case in cases
    ]


def _app(secret: str, **options: Any) -> FastAPI:
    """Build an app with one route behind the dependency.

    Args:
        secret (str): The secret.
        **options (Any): Forwarded to the factory.

    Returns:
        FastAPI: The app.
    """
    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    verified: Any = make_mercado_pago_webhook_dependency(secret, **options)

    @app.post("/webhooks/mercado-pago")
    async def receive(event: Annotated[MercadoPagoWebhookEvent, Depends(verified)]) -> dict[str, Any]:
        """Answer what was delivered.

        Args:
            event (MercadoPagoWebhookEvent): The notification.

        Returns:
            dict[str, Any]: Its fields.
        """
        return {
            "topic": event.topic,
            "event": event.event.value if event.event else None,
            "data_id": event.data_id,
            "payload": event.payload,
            "body": event.body.decode("latin-1"),
        }

    return app


def _deliver(query: str, headers: list[tuple[str, str]], body: bytes, secret: str = SECRET, **options: Any) -> list[Any]:
    """Post one delivery.

    Args:
        query (str): The raw query string.
        headers (list[tuple[str, str]]): The headers, in order, as Latin-1.
        body (bytes): The body.
        secret (str): The secret the route verifies with.
        **options (Any): Forwarded to the factory.

    Returns:
        list[Any]: ``[secret, options, query, headers, body, status, answer]``.
    """

    async def post() -> httpx.Response:
        """Hand the request to the app, header bytes untouched.

        Returns:
            httpx.Response: The answer.
        """
        transport: httpx.ASGITransport = httpx.ASGITransport(app=_app(secret, **options), raise_app_exceptions=False)
        async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
            return await client.post(
                f"/webhooks/mercado-pago?{query}",
                content=body,
                headers=[(name.encode(), value.encode("latin-1")) for name, value in headers],
            )

    with mock.patch.object(time, "time", return_value=float(NOW)):
        answer: httpx.Response = asyncio.run(post())
    return [secret, options, query, headers, body.decode("latin-1"), answer.status_code, answer.json()]


def _signed(header: str | None = None, request_id: str = REQUEST) -> list[tuple[str, str]]:
    """List the headers of a genuine delivery.

    Args:
        header (str | None): The signature, the genuine one when None.
        request_id (str): The request id.

    Returns:
        list[tuple[str, str]]: The headers.
    """
    return [("x-signature", _header() if header is None else header), ("x-request-id", request_id)]


def _deliveries() -> list[Any]:
    """Post deliveries of every shape.

    Returns:
        list[Any]: What ``_deliver`` returns for each.
    """
    query: str = f"data.external_reference=ref-1&data.id={ORDER}&type=order"
    body: bytes = b'{"action":"order.canceled","type":"order","data":{"id":"ORD01M7B5HWREYRJCAPJ61QTF1SRW"}}'
    found: list[Any] = [
        _deliver(query, _signed(), body),
        _deliver(query, _signed(), b'{"type":"payment","data":{"id":"from-body"}}'),
        _deliver(query, [("X-SIGNATURE", _header()), ("X-Request-Id", REQUEST)], body),
        _deliver(query, [*_signed(), ("x-signature", "garbage"), ("x-request-id", "other")], body),
        _deliver(query, [("x-signature", "garbage"), ("x-request-id", REQUEST), ("x-signature", _header())], body),
        _deliver(query, [("x-signature", _header()), ("x-request-id", "other"), ("x-request-id", REQUEST)], body),
        _deliver(f"data.id=ORD99&{query}", _signed(), body),
        _deliver(f"{query}&data.id=ORD99", _signed(), body),
        _deliver(f"{query}&data.id=", _signed(), body),
        _deliver(f"data.id=%20{ORDER}+&type=order", _signed(), body),
        _deliver(f"data%2Eid={ORDER}", _signed(), body),
        _deliver(f"data.id={ORDER.lower()}&type=order", _signed(), body),
        _deliver(f"DATA.ID={ORDER}&type=order", _signed(), body),
        _deliver(f"id={ORDER}&topic=order", _signed(), body),
        _deliver("type=payment", _signed(_header(data_id="")), body),
        _deliver("data.id&type=payment", _signed(_header(data_id="")), body),
        _deliver("", _signed(_header(data_id="")), b"{}"),
        _deliver(query, [("x-request-id", REQUEST)], body),
        _deliver(query, [("x-signature", "")], body),
        _deliver(query, [("x-signature", _header())], body),
        _deliver(query, _signed("ts=\u00b2,v1=\u00e9"), body),
        _deliver(query, _signed(_header(request_id="\u00e9"), "\u00e9"), body),
        _deliver(query, _signed(_header(ts=str(NOW - 300))), body),
        _deliver(query, _signed(_header(ts=str(NOW - 301))), body),
        _deliver(query, _signed(_header(ts=str(NOW + 301))), body),
        _deliver(query, _signed(_header(ts=str(NOW - 301))), body, tolerance_seconds=None),
        _deliver(query, _signed(_header(ts=str(NOW - 1))), body, tolerance_seconds=0.0),
        _deliver(query, _signed(_header().replace("v1", "v2")), body, versions=["v2"]),
        _deliver(query, _signed("garbage"), body, error_message="nope"),
        _deliver(query, _signed(_header(secret="")), body, secret=""),
        _deliver(query, _signed(_header(secret="other")), body),
    ]
    bodies: list[bytes] = [
        b"", b"not json", b"[]", b"null", b'"payment"', b"{}", b"\xff\xfe", b'{"type":"brand_new_topic"}', b'{"type":" payment "}',
        b'{"type":null}', b'{"type":""}', b'{"type":" "}', b'{"type":0}', b'{"type":5}', b'{"type":true}', b'{"type":["payment"]}',
        b'{"type":"unknown"}', b'{"type":"PAYMENT"}', b'{"type":"point_integration_wh"}', b'{"type":"merchant_order","type":"payment"}',
    ]
    found += [_deliver(query, _signed(), item) for item in bodies]
    found += [_deliver(f"data.id={ORDER}&type=payment&type=brand", _signed(), b"{}")]
    return found


def _differs() -> dict[str, Any]:
    """Record what Python answers where the Rust port differs on purpose.

    The payload of ``bodies`` is recorded as its number of keys: one is
    nested deeper than ``serde_json`` reads.

    Returns:
        dict[str, Any]: Deliveries, and calls with their outcome.
    """
    merged: str = f"{ORDER.lower()};request-id:{REQUEST}"
    kelvin: str = f"ORD01{KELVIN}"
    lenient: list[bytes] = [
        b'\xef\xbb\xbf{"type":"payment"}',
        '{"type":"payment"}'.encode("utf-16-le"),
        b'{"type":"payment","x":' + b"[" * 200 + b"]" * 200 + b"}",
    ]

    def verdict(secret: str, ts: str) -> Any:
        """Verify a delivery signed with ``secret`` at ``ts``.

        Args:
            secret (str): The secret.
            ts (str): The timestamp.

        Returns:
            Any: The verdict, or the exception.
        """
        found: Any = _attempt(
            lambda: verify_signature(
                secret=secret, signature_header=_header(ts=ts, secret=secret), data_id=ORDER, request_id=REQUEST,
                now=lambda: float(NOW),
            )
        )
        return [secret, _header(ts=ts, secret=secret), found["error"] if isinstance(found, dict) else found]

    return {
        "captured": [
            _deliver(f"data.id={merged}", [("x-signature", _header())], b"{}"),
            _deliver("data.id=ORD01%E2%84%AA", _signed(_header(data_id="ORD01K")), b"{}"),
        ],
        "kelvin_manifest": build_manifest(data_id=kelvin, timestamp="1"),
        "verified": [
            verdict("  ", str(NOW)), verdict(SECRET, "\u00b2"), verdict(SECRET, "\u0661"), verdict(SECRET, "9" * 400),
            verdict(SECRET, "9" * 5000),
        ],
        "bodies": [
            [*found[:-1], {**found[-1], "payload": len(found[-1]["payload"])}]
            for found in (_deliver(f"data.id={ORDER}&type=order", _signed(), item) for item in lenient)
        ],
        "amounts": [[amount, _attempt(lambda: to_cents(amount))] for amount in ("1_000", "0.0000000000000000000000000000001", "19.900000000000000000000000000000001", "1e30")],
    }


def record_mercado_pago() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "constants": {
            "base_url": DEFAULT_BASE_URL,
            "signature_header": MERCADO_PAGO_SIGNATURE_HEADER,
            "request_id_header": MERCADO_PAGO_REQUEST_ID_HEADER,
            "data_id_query": MERCADO_PAGO_DATA_ID_QUERY,
            "versions": list(DEFAULT_SIGNATURE_VERSIONS),
            "tolerance_seconds": DEFAULT_TOLERANCE_SECONDS,
        },
        "events": [event.value for event in MercadoPagoEventEnum],
        "money": _money(),
        "headers": _headers(),
        "manifests": [
            [data_id, request_id, build_manifest(data_id=data_id, request_id=request_id, timestamp=str(NOW)), _sign(data_id, request_id)]
            for data_id, request_id in IDS
        ],
        "verified": _verified(),
        "deliveries": _deliveries(),
        "differs": _differs(),
    }
