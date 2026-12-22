"""Record the Python Stripe integration for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/stripe.json``, and the event
vocabulary to ``src/integrations/payment/stripe/events.rs``. Sections:

- ``constants``: hosts, headers, the pinned version, the tolerance.
- ``events``: every member of ``StripeEvent``.
- ``money``: the currency tables and the conversions, errors included.
- ``forms``: ``form_encode`` over nested payloads.
- ``signature_headers``, ``signed`` and ``verified``: the signature.
- ``parsed``: ``parse_event`` over bodies of every shape.
- ``deliveries``: the FastAPI dependency behind a route.
- ``calls``: every client call over a scripted transport, with the requests
  as they would leave.
- ``bugs``: what Python 1.0.0 answers where the Rust port differs.

No request leaves the process: the transport is an ``httpx.MockTransport``.
Every key and secret is made up.
"""

import asyncio
import pathlib
import time
from collections.abc import Callable
from decimal import Decimal, InvalidOperation
from typing import Annotated, Any
from unittest import mock

import httpx
from fastapi import Depends, FastAPI
from fastapi.testclient import TestClient
from pydantic import BaseModel, ValidationError

from tempest_fastapi_sdk import register_exception_handlers
from tempest_fastapi_sdk.integrations.payment.stripe import (
    DEFAULT_TOLERANCE_SECONDS,
    STRIPE_API_VERSION,
    STRIPE_BASE_URL,
    STRIPE_IDEMPOTENCY_HEADER,
    STRIPE_SIGNATURE_HEADER,
    STRIPE_VERSION_HEADER,
    THREE_DECIMAL_CURRENCIES,
    ZERO_DECIMAL_CURRENCIES,
    StripeClient,
    StripeError,
    StripeEvent,
    StripeObjectMismatchError,
    StripeWebhookEvent,
    currency_exponent,
    format_amount,
    from_minor_units,
    make_stripe_webhook_dependency,
    parse_event,
    parse_signature_header,
    sign_payload,
    stripe_http_client,
    to_minor_units,
    verify_signature,
)
from tempest_fastapi_sdk.utils.forms import form_encode
from tempest_fastapi_sdk.utils.http_client import RetryPolicy

NOW: int = 1_737_052_800
SECRET: str = "whsec_fixture"
KEY: str = "sk_test_fixture"

AMOUNTS: list[tuple[Any, str]] = [
    ("10.50", "BRL"), ("10.505", "brl"), ("10.504", " brl "), ("-0.005", "brl"), ("0", "usd"),
    ("1050", "JPY"), ("0.5", "jpy"), ("10.505", "BHD"), ("10.5055", "kwd"), (" 1.5 ", "brl"),
    ("1e3", "brl"), ("5", "isk"), ("5", "zzz"), (19, "brl"), (-3, "jpy"), ("abc", "brl"), ("", "brl"),
    ("NaN", "brl"), ("Infinity", "brl"), ("1e30", "brl"),
]

FORMS: list[Any] = [
    None,
    {},
    {"amount": 1000, "metadata": {"user_id": 42}},
    {"items": [{"price": "price_123", "quantity": 2}, {"price": "p2"}]},
    {"paid": True, "off": False, "note": None, "empty": "", "none": [], "nothing": {}},
    {"expand": ["customer", "latest_charge.refunds"]},
    {"rate": 1.5, "big": 1e20, "deep": [[1, [2]], {"a": {"b": "ç &="}}]},
    {"a": {"b": 1}, "c": 2, "a[b]": 3},
    {"": {"x": 1}, "y": 2},
]

HEADERS: list[str] = [
    "", "t=1", "v1=ab", "t=1,v1=ab,v1=cd", " t = 1 , v1=ab", "t=1, v1=ab ,v0=zz", "t=x,v1=ab",
    "t=1,t=2,v1=ab", "t=1,t=x,v1=ab", "t=+1_000,v1=", "t=-5,v1=a=b", "t,v1", "t=1;v1=ab", "t= 7 ,v1=ab",
]

BODY: bytes = b'{"id":"evt_1","type":"payment_intent.succeeded","data":{"object":{"id":"pi_1","amount":1990}}}'

BODIES: list[str] = [
    BODY.decode(), "", "not json", "[]", "null", '"text"', "{}", '{"id":"evt_2","type":"brand.new"}',
    '{"id":7,"type":true}', '{"id":"evt_3","type":"charge.refunded","data":{"object":[]}}',
    '{"id":"evt_4","type":"charge.refunded","data":[]}', '{"data":{"object":{"a":" b "}}}',
]

CUSTOMER: dict[str, Any] = {
    "id": "cus_1", "object": "customer", "livemode": False, "email": " ana@example.com ", "name": None,
    "created": NOW, "metadata": {"order": " 1042 "}, "balance": 0, "address": {"city": "Teresina"},
}
INTENT: dict[str, Any] = {
    "id": "pi_1", "object": "payment_intent", "amount": 1990, "amount_received": 0, "currency": "brl",
    "status": "requires_payment_method", "client_secret": "pi_1_secret_fixture", "customer": "cus_1",
    "latest_charge": None, "metadata": {}, "capture_method": "automatic",
}


def _reply(body: Any, status: int = 200, **headers: str) -> dict[str, Any]:
    """Describe one scripted answer.

    Args:
        body (Any): The JSON body, or a ``str`` sent as it is.
        status (int): The HTTP status.
        **headers (str): Response headers, ``_`` standing for ``-``.

    Returns:
        dict[str, Any]: The answer.
    """
    return {"status": status, "body": body, "headers": {name.replace("_", "-"): value for name, value in headers.items()}}


def _object(kind: str, **fields: Any) -> dict[str, Any]:
    """Describe a Stripe object.

    Args:
        kind (str): Its ``object``.
        **fields (Any): Its other fields.

    Returns:
        dict[str, Any]: The object.
    """
    return {"id": f"{kind}_1", "object": kind, **fields}


def _page(ids: list[str], has_more: bool) -> dict[str, Any]:
    """Describe one page of customers.

    Args:
        ids (list[str]): The customers' ids.
        has_more (bool): Whether another page exists.

    Returns:
        dict[str, Any]: The answer.
    """
    data: list[dict[str, Any]] = [{"id": name, "object": "customer"} for name in ids]
    return _reply({"object": "list", "data": data, "has_more": has_more, "url": "/v1/customers"})


ERROR: dict[str, Any] = {
    "error": {
        "type": "card_error", "code": "card_declined", "decline_code": "insufficient_funds",
        "message": "Your card was declined.", "param": "payment_method",
    }
}

CALLS: list[tuple[str, str, dict[str, Any], list[dict[str, Any]]]] = [
    ("customers", "create", {"params": {"email": "ana@example.com", "metadata": {"order": "1042"}}, "idempotency_key": "order-1042"}, [_reply(CUSTOMER)]),
    ("customers", "create", {"params": {}}, [_reply(CUSTOMER)]),
    ("customers", "create", {"params": {"name": "Ção & Cia"}, "idempotency_key": ""}, [_reply(CUSTOMER)]),
    ("customers", "retrieve", {"id": "cus_1"}, [_reply(CUSTOMER)]),
    ("customers", "retrieve", {"id": "../subscriptions/sub_1?x#y ç"}, [_reply(CUSTOMER)]),
    *[("customers", "retrieve", {"id": bad}, []) for bad in ("", ".", "..")],
    ("customers", "update", {"id": "cus_1", "params": {"name": "Ana", "phone": None}, "idempotency_key": "k"}, [_reply(CUSTOMER)]),
    ("customers", "update", {"id": "..", "params": {}}, []),
    ("customers", "delete", {"id": "cus_1"}, [_reply({"id": "cus_1", "object": "customer", "deleted": True})]),
    ("customers", "delete", {"id": "../subscriptions/sub_1"}, [_reply(_object("subscription", deleted=True), Request_Id="req_9")]),
    ("customers", "delete", {"id": "."}, []),
    ("customers", "list", {}, [_page(["cus_1"], False)]),
    ("customers", "list", {"params": {"limit": 2, "created": {"gte": 1}}}, [_page(["cus_1", "cus_2"], True)]),
    ("customers", "list", {}, [_reply({})]),
    ("customers", "auto_paginate", {}, [_page(["a", "b"], True), _page(["c"], True), _page([], True)]),
    ("customers", "auto_paginate", {"params": {"limit": 1, "email": "x"}, "page_size": 3}, [_page(["a"], True), _page(["b"], False)]),
    ("customers", "auto_paginate", {}, [_page(["a"], True), _reply(ERROR, 402)]),
    ("payment_intents", "create", {"params": {"amount": 1990, "currency": "brl", "automatic_payment_methods": {"enabled": True}}, "idempotency_key": "k"}, [_reply(INTENT)]),
    ("payment_intents", "retrieve", {"id": "pi_1", "params": {"expand": ["latest_charge"]}}, [_reply(INTENT)]),
    ("refunds", "create", {"params": {"payment_intent": "pi_1", "amount": 500}, "idempotency_key": "k"}, [_reply(_object("refund", amount=500, currency="brl", status="succeeded", payment_intent="pi_1", charge=" ch_1 "))]),
    ("products", "retrieve", {"id": "prod_1"}, [_reply(_object("product", name="Plano", active=False, default_price="price_1"))]),
    ("products", "retrieve", {"id": "prod_1"}, [_reply(_object("product"))]),
    ("prices", "retrieve", {"id": "price_1"}, [_reply(_object("price", product="prod_1", unit_amount=1990, currency="brl", recurring={"interval": "month"}))]),
    ("prices", "retrieve", {"id": "price_1"}, [_reply(_object("price"))]),
    ("subscriptions", "retrieve", {"id": "sub_1"}, [_reply(_object("subscription", customer="cus_1", status="active", cancel_at_period_end=True, latest_invoice="in_1", items={"object": "list", "data": []}))]),
    ("invoices", "retrieve", {"id": "in_1"}, [_reply(_object("invoice", customer="cus_1", status="open", amount_due=10, total=10, hosted_invoice_url="https://invoice.example.com"))]),
    ("checkout_sessions", "create", {"params": {"mode": "payment", "line_items": [{"price": "price_1", "quantity": 1}]}, "idempotency_key": "k"}, [_reply({**_object("checkout.session"), "url": "https://checkout.example.com", "status": "open", "payment_status": "unpaid", "mode": "payment", "amount_total": 1990, "expires_at": NOW})]),
    ("events", "retrieve", {"id": "evt_1"}, [_reply(_object("event", type="charge.failed", api_version=STRIPE_API_VERSION, data={"object": {"id": "ch_1"}}))]),
    ("events", "retrieve", {"id": "evt_1"}, [_reply(INTENT, Request_Id="req_1")]),
    ("events", "retrieve", {"id": "evt_1"}, [_reply({"object": 5})]),
    ("events", "retrieve", {"id": "evt_1"}, [_reply("<html>")]),
    ("customers", "retrieve", {"id": "cus_1"}, [_reply(ERROR, 402, Request_Id="req_2")]),
    ("customers", "retrieve", {"id": "cus_1"}, [_reply({"error": {"message": "", "type": 5}}, 400)]),
    ("customers", "retrieve", {"id": "cus_1"}, [_reply({"error": "nope"}, 401)]),
    ("customers", "retrieve", {"id": "cus_1"}, [_reply("<html>bad gateway</html>", 502)]),
    ("customers", "retrieve", {"id": "cus_1"}, [_reply([1], 500)]),
    ("", "request", {"method": "POST", "path": "/v1/payment_intents/pi_1/capture", "data": {"amount_to_capture": 5}, "idempotency_key": "cap"}, [_reply(INTENT)]),
    ("", "request", {"method": "GET", "path": "/v1/balance", "idempotency_key": "ignored"}, [_reply([1, 2])]),
    ("", "request", {"method": "GET", "path": "/v1/balance"}, [_reply("plain")]),
    ("", "request", {"method": "DELETE", "path": "/v1/x", "params": {"a": [1]}, "idempotency_key": "k"}, [_reply({})]),
]

BUG_CALLS: list[tuple[str, str, dict[str, Any], list[dict[str, Any]]]] = [
    ("payment_intents", "retrieve", {"id": "pi_1", "params": {"expand": ["customer"]}}, [_reply({**INTENT, "customer": CUSTOMER})]),
    ("refunds", "retrieve", {"id": "re_1"}, [_reply(_object("refund", status=None))]),
    ("checkout_sessions", "retrieve", {"id": "cs_1"}, [_reply({**_object("checkout.session"), "status": None, "metadata": None})]),
    ("customers", "retrieve", {"id": "cus_1"}, [_reply({"error": {"type": "api_error", "code": None, "param": None, "message": "x"}}, 400)]),
]


def _error(error: Exception) -> dict[str, Any]:
    """Describe what a client call raised.

    Args:
        error (Exception): The exception.

    Returns:
        dict[str, Any]: Its class, message and typed fields.
    """
    found: dict[str, Any] = {"error": type(error).__name__}
    if isinstance(error, ValidationError):
        return {**found, "fields": [list(item["loc"]) for item in error.errors()]}
    found["message"] = str(error)
    if isinstance(error, StripeError):
        for name in ("status_code", "error_type", "code", "param", "decline_code", "request_id", "payload"):
            found[name] = getattr(error, name)
    if isinstance(error, StripeObjectMismatchError):
        found["expected_object"] = error.expected_object
        found["received_object"] = error.received_object
    return found


async def _call(resource: str, verb: str, arguments: dict[str, Any], replies: list[dict[str, Any]]) -> dict[str, Any]:
    """Run one call over a scripted transport.

    Args:
        resource (str): The client's attribute, empty for the client.
        verb (str): The method.
        arguments (dict[str, Any]): Its arguments.
        replies (list[dict[str, Any]]): The scripted answers.

    Returns:
        dict[str, Any]: The outcome, and every request sent.
    """
    sent: list[Any] = []

    def answer(request: httpx.Request) -> httpx.Response:
        """Keep a request and answer the next reply.

        Args:
            request (httpx.Request): The request.

        Returns:
            httpx.Response: The scripted answer.
        """
        reply: dict[str, Any] = replies[len(sent)]
        sent.append([
            request.method,
            request.url.raw_path.decode(),
            {
                name: request.headers.get(name)
                for name in ("authorization", "stripe-version", "accept", "idempotency-key", "content-type", "stripe-account")
            },
            request.content.decode(),
        ])
        body: Any = reply["body"]
        content: dict[str, Any] = {"text": body} if isinstance(body, str) else {"json": body}
        return httpx.Response(reply["status"], headers=reply["headers"], **content)

    client: StripeClient = StripeClient(
        stripe_http_client(
            KEY,
            retry_policy=RetryPolicy(max_attempts=1),
            extra_headers={"Stripe-Account": "acct_1"},
            transport=httpx.MockTransport(answer),
        )
    )
    keywords: dict[str, Any] = dict(arguments)
    positional: list[Any] = [keywords.pop(name) for name in ("id", "method", "path") if name in keywords]
    target: Any = getattr(client, resource) if resource else client
    seen: list[Any] = []
    outcome: dict[str, Any]
    try:
        if verb == "auto_paginate":
            async for item in target.auto_paginate(**keywords):
                seen.append(item.id)
            outcome = {"ok": seen}
        else:
            result: Any = await getattr(target, verb)(*positional, **keywords)
            outcome = {"ok": result.model_dump(mode="json") if isinstance(result, BaseModel) else result}
    except (StripeError, ValueError) as error:
        outcome = {**_error(error), **({"seen": seen} if seen else {})}
    for request in sent:
        if request[2]["idempotency-key"] and arguments.get("idempotency_key") != request[2]["idempotency-key"]:
            request[2]["idempotency-key"] = "<generated>"
    return {"resource": resource, "verb": verb, "arguments": arguments, "replies": replies, "outcome": outcome, "sent": sent}


async def _calls(calls: list[tuple[str, str, dict[str, Any], list[dict[str, Any]]]]) -> list[dict[str, Any]]:
    """Run calls one after the other.

    Args:
        calls (list[tuple[str, str, dict[str, Any], list[dict[str, Any]]]]): The calls.

    Returns:
        list[dict[str, Any]]: What each did.
    """
    return [await _call(*call) for call in calls]


def _attempt(call: Callable[[], Any]) -> Any:
    """Run a conversion.

    Args:
        call (Callable[[], Any]): The conversion.

    Returns:
        Any: The result, or the exception's class name.
    """
    try:
        return call()
    except (InvalidOperation, ValueError, OverflowError) as error:
        return {"error": type(error).__name__}


def _money() -> dict[str, Any]:
    """Record the currency tables and the conversions.

    Returns:
        dict[str, Any]: The section.
    """
    codes: list[str] = ["BRL", " jpy ", "Bhd", "usd", "isk", "huf", "zzz", ""]
    return {
        "zero": sorted(ZERO_DECIMAL_CURRENCIES),
        "three": sorted(THREE_DECIMAL_CURRENCIES),
        "exponents": [[code, currency_exponent(code)] for code in codes],
        "to_minor": [[amount, code, _attempt(lambda: to_minor_units(amount, code))] for amount, code in AMOUNTS],
        "from_minor": [
            [amount, code, str(from_minor_units(amount, code)), format_amount(amount, code)]
            for amount in (0, 5, 1050, -7, 123_456_789_012)
            for code in ("brl", " JPY ", "kwd")
        ],
    }


def _parsed(event: StripeWebhookEvent) -> dict[str, Any]:
    """Describe a decoded delivery.

    Args:
        event (StripeWebhookEvent): The delivery.

    Returns:
        dict[str, Any]: Its fields.
    """
    return {
        "event_type": event.event_type,
        "event": event.event.value if event.event else None,
        "event_id": event.event_id,
        "payload": event.payload,
        "data_object": event.data_object,
        "body": event.body.decode(),
    }


def _verified() -> list[Any]:
    """Verify signatures around the window, the secret and rotation.

    Returns:
        list[Any]: ``[header, secret, tolerance, now, verdict]``.
    """
    good: str = sign_payload(BODY, SECRET, timestamp=NOW)
    digest: str = good.split("v1=")[1]
    old: str = sign_payload(BODY, "whsec_old", timestamp=NOW).split("v1=")[1]
    cases: list[tuple[str, str, int, float]] = [
        (good, SECRET, 300, NOW),
        *[(good, SECRET, 300, NOW + delta) for delta in (300, 300.5, 301, -300, -301)],
        (good, SECRET, 0, NOW + 10**6),
        (good, SECRET, 1, NOW + 2),
        (good, "whsec_old", 300, NOW),
        (good, "", 300, NOW),
        (good, "  ", 300, NOW),
        (f"t={NOW},v1={old},v1={digest}", SECRET, 300, NOW),
        (f"t={NOW},v1=,v1={digest}", SECRET, 300, NOW),
        (f"t={NOW},v1=", SECRET, 300, NOW),
        (f"t={NOW},v0={digest}", SECRET, 300, NOW),
        (f"v1={digest}", SECRET, 300, NOW),
        (f"t={NOW}", SECRET, 300, NOW),
        (f"t={NOW + 1},v1={digest}", SECRET, 300, NOW),
        (f"t={NOW},v1={digest.upper()}", SECRET, 300, NOW),
        (f"t={NOW},v1={digest}0", SECRET, 300, NOW),
        (f"t= +{NOW} ,v1={digest}", SECRET, 300, NOW),
        ("", SECRET, 300, NOW),
    ]
    return [
        [header, secret, tolerance, now, verify_signature(BODY, header, secret, tolerance_seconds=tolerance, now=now)]
        for header, secret, tolerance, now in cases
    ]


def _deliveries() -> list[Any]:
    """Post deliveries to a route behind the dependency.

    Returns:
        list[Any]: ``[body, header, status, answer]``.
    """
    app: FastAPI = FastAPI()
    register_exception_handlers(app)
    verified: Any = make_stripe_webhook_dependency(SECRET)

    @app.post("/webhooks/stripe")
    async def receive(event: Annotated[StripeWebhookEvent, Depends(verified)]) -> dict[str, str]:
        """Answer what was delivered.

        Args:
            event (StripeWebhookEvent): The delivery.

        Returns:
            dict[str, str]: The id and the type.
        """
        return {"id": event.event_id, "type": event.event_type}

    client: TestClient = TestClient(app)
    cases: list[tuple[bytes, str | None]] = [
        (BODY, sign_payload(BODY, SECRET, timestamp=NOW)),
        (BODY + b" ", sign_payload(BODY, SECRET, timestamp=NOW)),
        (BODY, sign_payload(BODY, SECRET, timestamp=NOW - 301)),
        (BODY, sign_payload(BODY, "whsec_other", timestamp=NOW)),
        (b"not json", sign_payload(b"not json", SECRET, timestamp=NOW)),
        (BODY, "garbage"),
        (BODY, ""),
        (BODY, None),
    ]
    found: list[Any] = []
    with mock.patch.object(time, "time", return_value=float(NOW)):
        for body, header in cases:
            headers: dict[str, str] = {} if header is None else {STRIPE_SIGNATURE_HEADER: header}
            answer: httpx.Response = client.post("/webhooks/stripe", content=body, headers=headers)
            found.append([body.decode(), header, answer.status_code, answer.json()])
    return found


def _boot(secret: str) -> str:
    """Build the dependency with a blank secret.

    Args:
        secret (str): The secret.

    Returns:
        str: The ``ValueError`` message.
    """
    try:
        make_stripe_webhook_dependency(secret)
    except ValueError as error:
        return str(error)
    raise AssertionError("a blank secret was accepted")


def record_stripe() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    unknown: StripeWebhookEvent = parse_event(b'{"id":null,"type":null}')
    return {
        "constants": {
            "base_url": STRIPE_BASE_URL,
            "api_version": STRIPE_API_VERSION,
            "version_header": STRIPE_VERSION_HEADER,
            "idempotency_header": STRIPE_IDEMPOTENCY_HEADER,
            "signature_header": STRIPE_SIGNATURE_HEADER,
            "tolerance_seconds": DEFAULT_TOLERANCE_SECONDS,
        },
        "events": [event.value for event in StripeEvent],
        "money": _money(),
        "forms": [[payload, list(form_encode(payload).items())] for payload in FORMS],
        "signature_headers": [[header, list(parse_signature_header(header))] for header in HEADERS],
        "signed": sign_payload(BODY, SECRET, timestamp=NOW),
        "body": BODY.decode(),
        "verified": _verified(),
        "parsed": [_parsed(parse_event(body.encode())) for body in BODIES],
        "boot": [_boot(""), _boot(" \t")],
        "deliveries": _deliveries(),
        "calls": asyncio.run(_calls(CALLS)),
        "bugs": {
            "calls": asyncio.run(_calls(BUG_CALLS)),
            "null_event": [unknown.event_id, unknown.event_type],
            "ugx": to_minor_units(Decimal(5), "ugx"),
        },
    }


def write_stripe_events(crate: pathlib.Path) -> None:
    """Write the Rust enum of the webhook events.

    Args:
        crate (pathlib.Path): The crate's root.
    """
    lines: list[str] = [
        "//! Stripe webhook event types.",
        "//!",
        "//! Generated by `scripts/python_stripe_fixtures.py` from the Python SDK's",
        "//! `StripeEvent`. Do not edit by hand.",
        "",
        "use crate::locations::str_enum;",
        "",
        "str_enum! {",
        "    /// A Stripe webhook event type: `StripeEvent`.",
        "    ///",
        "    /// Stripe adds types between releases of this crate:",
        "    /// [`from_value`](Self::from_value) answers `None` for those.",
        "    StripeEvent {",
    ]
    for event in StripeEvent:
        name: str = "".join(part.capitalize() for part in event.name.split("_"))
        lines += [f"        /// `{event.value}`.", f'        {name} => "{event.value}",']
    lines += ["    }", "}", ""]
    target: pathlib.Path = crate / "src" / "integrations" / "payment" / "stripe" / "events.rs"
    target.write_text("\n".join(lines))
