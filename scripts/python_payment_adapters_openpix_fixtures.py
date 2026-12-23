"""Record the Python SDK's OpenPix adapters for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/payment_adapters_openpix.json``:

- ``calls``: one method of ``OpenPixPixProvider`` or
  ``OpenPixPayoutProvider`` over a scripted server, with its outcome and the
  requests the server received;
- ``deliveries``: ``parse_webhook`` over a delivery body;
- ``deviations``: the same two, for the inputs the Rust port answers
  differently on purpose.

The bodies come from ``vendor/openpix-openapi.json`` and from the captures in
the Python tests. No request leaves the machine.
"""

import asyncio
import copy
import json
import pathlib
from typing import Any

import httpx
import tempest_fastapi_sdk
from pydantic import ValidationError
from python_http_fixtures import FakeHttp
from tempest_fastapi_sdk.exceptions import (
    PixRefundExceedsBalanceException,
    PixRefundReferenceConflictException,
)
from tempest_fastapi_sdk.exceptions.wallet import PayoutRejectedException
from tempest_fastapi_sdk.integrations.payment import PayoutRequest, PixChargeRequest
from tempest_fastapi_sdk.integrations.payment.adapters.openpix import (
    PROVIDER_NAME,
    OpenPixPayoutProvider,
    OpenPixPixProvider,
)
from tempest_fastapi_sdk.integrations.payment.openpix import (
    ChargeRefundStatus,
    OpenPixClient,
    OpenPixEventEnum,
    OpenPixWebhookEvent,
)
from tempest_fastapi_sdk.utils import PixKeyType
from tempest_fastapi_sdk.utils.http_client import HTTPClient
from tempest_fastapi_sdk.utils.retry import RetryPolicy

DOCUMENT: pathlib.Path = pathlib.Path(tempest_fastapi_sdk.__file__).parents[1] / "vendor" / "openpix-openapi.json"
"""OpenPix's own document, with its published examples."""

CREDENTIAL: str = "s3cret-fixture-credential"
"""The made-up AppID."""

CHARGE_ID: str = "Q2hhcmdlOjEyMw=="
"""The provider-side id of the scripted charge."""

CHARGES: str = "/api/v1/charge"
"""Where a charge is created."""

CHARGE_PATH: str = "/api/v1/charge/Q2hhcmdlOjEyMw%3D%3D"
"""The scripted charge."""

REFUNDS: str = "/api/v1/charge/order-1/refund"
"""Its refunds."""

PAYMENTS: str = "/api/v1/payment"
"""Where a payout is created."""

CAPTURED: dict[str, Any] = {
    "value": 1190,
    "identifier": "5400e12faa5b4dd2a1b7f7f0e0a3a0c1",
    "correlationID": "f2dc576d-a6db-4677-9cb7-4de54964cc87",
    "status": "ACTIVE",
    "expiresIn": 3600,
    "fee": 50,
    "expiresDate": "2026-08-29T15:17:16.060Z",
    "brCode": "00020101021226980014br.gov.bcb.pix",
    "comment": "Purchase of 100 coins",
}
"""A charge as the sandbox returned it (the Python tests' capture)."""

PAID: dict[str, Any] = {
    "value": 1990, "globalID": CHARGE_ID, "correlationID": "order-1", "status": "COMPLETED",
}
"""The charge the refunds are of."""

Call = tuple[str, str, dict[str, Any], dict[str, list[dict[str, Any]]]]
"""A name, a method, its arguments and the script of the server."""


def _reply(body: Any, status: int = 200) -> dict[str, Any]:
    """Script a JSON answer.

    Args:
        body (Any): The body.
        status (int): The HTTP status.

    Returns:
        dict[str, Any]: The reply.
    """
    return {"status": status, "body": json.dumps(body, ensure_ascii=False)}


def _refund(reference: str, value: int | None, status: str | None = "CONFIRMED", **more: Any) -> dict[str, Any]:
    """Build a refund as OpenPix lists it.

    Args:
        reference (str): Its ``correlationID``.
        value (int | None): Its cents.
        status (str | None): Its state.
        **more (Any): Other fields.

    Returns:
        dict[str, Any]: The refund.
    """
    return {"value": value, "status": status, "correlationID": reference, "refundId": f"id-{reference}", **more}


def _creates() -> list[Call]:
    """List the charges to create.

    Returns:
        list[Call]: The calls.
    """
    order: dict[str, Any] = {"amount_cents": 1190, "reference": " order-1 "}
    made: dict[str, Any] = {CHARGES: [_reply({"charge": CAPTURED})]}
    payers: list[dict[str, Any]] = [
        {"name": "Ana"},
        {"email": "ana@example.com"},
        {"name": "", "email": "ana@example.com"},
        {"name": "Ana", "email": ""},
        {"name": "Ana", "email": "ana@example.com"},
        {"name": "Ana", "tax_id": "12345678909", "email": "", "phone": "5511999999999"},
    ]
    return [
        ("minimal", "create", order, made),
        ("whole", "create", {**order, "description": "Pedido 1", "expires_in": 3600.9}, made),
        ("no window", "create", {**order, "expires_in": 0.5}, made),
        *[(f"payer {index}", "create", {**order, "payer": payer}, made) for index, payer in enumerate(payers)],
        ("top level code", "create", order, {CHARGES: [_reply({"charge": {**CAPTURED, "brCode": None}, "brCode": "0002"})]}),
        ("both codes", "create", order, {CHARGES: [_reply({"charge": CAPTURED, "brCode": "0002"})]}),
        ("no charge", "create", order, {CHARGES: [_reply({"correlationID": "order-1"})]}),
        ("refused", "create", order, {CHARGES: [_reply({"error": "value is required"}, 400)]}),
        ("down", "create", order, {CHARGES: [_reply({}, 503)]}),
        ("not json", "create", order, {CHARGES: [{"status": 200, "body": "<html>"}]}),
    ]


def _reads() -> list[Call]:
    """List the charges to read and cancel.

    Returns:
        list[Call]: The calls.
    """
    shapes: dict[str, dict[str, Any]] = {
        "captured": CAPTURED,
        "paid": PAID,
        "expired": {**CAPTURED, "status": "EXPIRED"},
        "new state": {**CAPTURED, "status": "UNDER_REVIEW"},
        "blank state": {**CAPTURED, "status": ""},
        "no state": {**CAPTURED, "status": None},
        "global id": {**CAPTURED, "globalID": " Q2 ", "qrCodeImage": " https://qr.example.com/1.png "},
        "global id not text": {**CAPTURED, "globalID": 7, "qrCodeImage": ""},
        "only our id": {"value": 5, "correlationID": "order-1"},
        "nothing": {},
        "zero": {**CAPTURED, "value": 0},
        "negative": {**CAPTURED, "value": -1},
        "whole float": {**CAPTURED, "value": 1990.0},
        "fraction": {**CAPTURED, "value": 19.9},
        "bad date": {**CAPTURED, "expiresDate": "tomorrow"},
        "unknown fields": {**CAPTURED, "paidAt": "2026-08-29T15:00:00Z", "novel": {"a": [1, None]}},
        "discounted": {**PAID, "discount": 90, "valueWithDiscount": 1900},
        "paid method value": {**PAID, "paymentMethods": {"pix": {"value": 1, "status": "COMPLETED"}}},
    }
    return [
        *[(name, "get", {"id": CHARGE_ID}, {CHARGE_PATH: [_reply({"charge": shape})]}) for name, shape in shapes.items()],
        ("absent", "get", {"id": CHARGE_ID}, {CHARGE_PATH: [_reply({})]}),
        ("refused", "get", {"id": CHARGE_ID}, {CHARGE_PATH: [_reply({"error": "not found"}, 400)]}),
        ("dots", "get", {"id": ".."}, {}),
        ("reserved", "get", {"id": "pedido#4/2"}, {f"{CHARGES}/pedido%234%2F2": [_reply({"charge": PAID})]}),
        ("cancelled", "cancel", {"id": CHARGE_ID}, {CHARGE_PATH: [_reply({"status": "OK", "id": "fe78", "more": 1})]}),
        ("cancelled in silence", "cancel", {"id": CHARGE_ID}, {CHARGE_PATH: [_reply({})]}),
        ("cancel refused", "cancel", {"id": CHARGE_ID}, {CHARGE_PATH: [_reply({"error": "paid"}, 400)]}),
    ]


def _refunds() -> list[Call]:
    """List the refunds to make.

    Returns:
        list[Call]: The calls.
    """
    first: dict[str, Any] = _refund("r-1", 500, endToEndId="D1", time="2026-11-13T12:00:00.000Z")
    pending: dict[str, Any] = _refund("r-2", 300, "IN_PROCESSING")
    refused: dict[str, Any] = _refund("r-3", 900, "REJECTED")

    def script(*posts: dict[str, Any], listed: list[Any], charge: Any = PAID) -> dict[str, list[dict[str, Any]]]:
        """Script the charge, its refunds, and what follows on that route.

        Args:
            *posts (dict[str, Any]): The answers after the first list.
            listed (list[Any]): The refunds first listed.
            charge (Any): The charge.

        Returns:
            dict[str, list[dict[str, Any]]]: The script.
        """
        return {CHARGE_PATH: [_reply({"charge": charge})], REFUNDS: [_reply({"refunds": listed}), *posts]}

    def ask(amount: int | None, reference: str) -> dict[str, Any]:
        """Build the arguments of a refund.

        Args:
            amount (int | None): The cents.
            reference (str): The reference.

        Returns:
            dict[str, Any]: The arguments.
        """
        return {"id": CHARGE_ID, "amount": amount, "reference": reference}

    refuse: dict[str, Any] = _reply({"error": "nope"}, 400)
    cut: dict[str, Any] = {"close": True}
    return [
        ("partial", "refund", ask(500, "r-1"), script(_reply({"refund": first}), listed=[])),
        ("the rest", "refund", ask(None, "r-9"), script(_reply({"refund": _refund("r-9", 1190)}), listed=[first, pending, refused])),
        ("exactly the rest", "refund", ask(1190, "r-9"), script(_reply({"refund": _refund("r-9", 1190, None)}), listed=[first, pending, refused])),
        ("answered without a refund", "refund", ask(500, "r-1"), script(_reply({}), listed=[pending])),
        ("replay", "refund", ask(500, "r-1"), script(listed=[pending, first])),
        ("replay of the rest", "refund", ask(None, "r-1"), script(listed=[_refund("r-1", 1990)])),
        ("replay of a refusal", "refund", ask(900, "r-3"), script(listed=[first, refused])),
        ("conflict", "refund", ask(400, "r-1"), script(listed=[first])),
        ("too much", "refund", ask(1191, "r-9"), script(listed=[first, pending, refused])),
        ("nothing left", "refund", ask(None, "r-9"), script(listed=[_refund("r-1", 1990)])),
        ("more was refunded", "refund", ask(None, "r-9"), script(listed=[_refund("r-1", 2000)])),
        ("nothing charged", "refund", ask(None, "r-9"), script(listed=[], charge={**PAID, "value": None})),
        ("zero", "refund", ask(0, "r-1"), {}),
        ("negative", "refund", ask(-5, "r-1"), {}),
        ("no charge", "refund", ask(5, "r-1"), {CHARGE_PATH: [_reply({})]}),
        ("no reference", "refund", ask(5, "r-1"), {CHARGE_PATH: [_reply({"charge": {**PAID, "correlationID": None}})]}),
        ("refused", "refund", ask(500, "r-1"), script(refuse, _reply({"refunds": [pending]}), listed=[])),
        ("refused as a repetition", "refund", ask(500, "r-1"), script(refuse, _reply({"refunds": [first]}), listed=[])),
        ("down and landed", "refund", ask(500, "r-1"), script(_reply({}, 503), _reply({"refunds": [pending, first]}), listed=[pending])),
        ("cut and landed", "refund", ask(None, "r-1"), script(cut, _reply({"refunds": [_refund("r-1", 1990)]}), listed=[])),
        ("cut and lost", "refund", ask(500, "r-1"), script(cut, _reply({"refunds": []}), listed=[])),
        ("landed with another amount", "refund", ask(500, "r-1"), script(cut, _reply({"refunds": [_refund("r-1", 400)]}), listed=[])),
        ("unreadable and landed", "refund", ask(500, "r-1"), script({"status": 200, "body": "<html>"}, _reply({"refunds": [first]}), listed=[])),
        ("unknown state", "refund", ask(500, "r-1"), script(listed=[_refund("r-7", 1, "LATER")])),
        ("counted", "refunded", {"id": CHARGE_ID}, script(listed=[first, pending, refused, _refund("r-4", 10, None), _refund("r-5", None)])),
        ("none counted", "refunded", {"id": CHARGE_ID}, script(listed=[])),
        ("counted without a charge", "refunded", {"id": CHARGE_ID}, {CHARGE_PATH: [_reply({})]}),
        *[
            (f"state {status.value}", "refund", ask(5, "r-1"), script(_reply({"refund": _refund("r-1", 5, status.value)}), listed=[]))
            for status in (ChargeRefundStatus.IN_PROCESSING, ChargeRefundStatus.CONFIRMED)
        ],
    ]


def _payouts() -> tuple[list[Call], list[Call]]:
    """List the payouts to send.

    Returns:
        tuple[list[Call], list[Call]]: The ones both SDKs answer alike, and
        the ones the Rust port keeps in doubt.
    """
    document: Any = json.loads(DOCUMENT.read_text(encoding="utf-8"))
    answers: Any = document["paths"][PAYMENTS]["post"]["responses"]["200"]
    examples: Any = answers["content"]["application/json"]["examples"]
    approved: Any = examples["autoApproved"]["value"]
    created: Any = examples["pixKey"]["value"]

    def state(status: str | None) -> dict[str, Any]:
        """Replace the state of the published example.

        Args:
            status (str | None): The state.

        Returns:
            dict[str, Any]: The answer.
        """
        body: Any = copy.deepcopy(created)
        body["payment"]["status"] = status
        return _reply(body)

    request: dict[str, Any] = {
        "amount_cents": 100, "pix_key": "c4249323-b4ca-43f2-8139-8232aab09b93", "pix_key_type": "random",
        "correlation_id": "payment1", "comment": "payment comment",
    }
    refusals: tuple[int, ...] = (400, 401, 402, 403, 404, 405, 406, 411, 413, 414, 415, 422, 431)
    doubts: tuple[int, ...] = (408, 409, 410, 418, 423, 425, 429, 451, 499)

    def pay(name: str, reply: dict[str, Any], body: dict[str, Any] = request) -> Call:
        """Build a payout call.

        Args:
            name (str): Its name.
            reply (dict[str, Any]): The answer.
            body (dict[str, Any]): The request.

        Returns:
            Call: The call.
        """
        return (name, "payout", body, {PAYMENTS: [reply]})

    alike: list[Call] = [
        pay("approved", _reply(approved)),
        *[pay(f"state {status}", state(status)) for status in ("CREATED", "CONFIRMED", "DENIED", "FAILED", "LATER", "", None)],
        pay("no payment", _reply({})),
        pay("no comment", _reply(created), {**request, "comment": None, "payee_id": "owner-1"}),
        *[pay(f"key {kind.value}", _reply(created), {**request, "pix_key_type": kind.value}) for kind in PixKeyType],
        *[pay(f"refused {status}", _reply({"error": "Saldo insuficiente"}, status)) for status in refusals],
        pay("key does not exist", _reply({"error": "Chave Pix não existe"}, 400)),
        *[pay(f"down {status}", _reply({"error": "boom"}, status)) for status in (302, 500, 502, 503, 504)],
        pay("cut", {"close": True}),
        pay("not json", {"status": 200, "body": "<html>"}),
    ]
    sent: tuple[str, ...] = (
        "correlationID must be unique", "Payment already exists", "duplicated payment", "Pagamento duplicado",
        "Já existe um pagamento",
    )
    apart: list[Call] = [
        *[pay(f"doubt {status}", _reply({"error": "refused"}, status)) for status in doubts],
        *[pay(f"sent: {message}", _reply({"error": message}, 400)) for message in sent],
    ]
    return alike, apart


async def _run(op: str, args: dict[str, Any], http: HTTPClient) -> Any:
    """Run one method of an adapter.

    Args:
        op (str): The method.
        args (dict[str, Any]): Its arguments.
        http (HTTPClient): The transport.

    Returns:
        Any: What it answered, as JSON.
    """
    if op == "payout":
        paid: Any = await OpenPixPayoutProvider(http).transfer_to_pix_key(PayoutRequest(**args))
        return paid.model_dump(mode="json")
    provider: OpenPixPixProvider = OpenPixPixProvider(OpenPixClient(http))
    if op == "refunded":
        return await provider.get_refunded_cents(args["id"])
    answer: Any
    if op == "create":
        answer = await provider.create_pix_charge(PixChargeRequest(**args))
    elif op == "get":
        answer = await provider.get_pix_charge(args["id"])
    elif op == "cancel":
        answer = await provider.cancel_pix_charge(args["id"])
    else:
        answer = await provider.refund_pix_charge(args["id"], args["amount"], refund_reference=args["reference"])
    return answer.model_dump(mode="json")


def _failure(error: Exception) -> dict[str, Any]:
    """Name an exception so that both SDKs spell it the same way.

    Args:
        error (Exception): What the call raised.

    Returns:
        dict[str, Any]: One key saying the kind, with its detail.
    """
    if isinstance(error, PayoutRejectedException):
        return {"rejected": error.message}
    if isinstance(error, PixRefundExceedsBalanceException):
        return {"exceeds": [error.charge_id, error.requested_cents, error.refundable_cents]}
    if isinstance(error, PixRefundReferenceConflictException):
        return {"conflict": [error.charge_id, error.refund_reference]}
    if isinstance(error, httpx.HTTPStatusError):
        return {"status": error.response.status_code}
    if isinstance(error, (httpx.HTTPError, ValidationError, json.JSONDecodeError)):
        return {"failed": True}
    if isinstance(error, ValueError):
        return {"value_error": str(error)}
    raise error


async def _call(call: Call) -> dict[str, Any]:
    """Run a call against its scripted server.

    Args:
        call (Call): The call.

    Returns:
        dict[str, Any]: The call, its outcome and the requests received.
    """
    name, op, args, script = call
    server: FakeHttp = FakeHttp(script)
    port: int = await server.start()
    http: HTTPClient = HTTPClient(
        base_url=f"http://127.0.0.1:{port}",
        default_headers={"Authorization": CREDENTIAL},
        retry_policy=RetryPolicy(max_attempts=1),
    )
    outcome: dict[str, Any]
    try:
        outcome = {"ok": await _run(op, args, http)}
    except Exception as error:
        outcome = {"error": _failure(error)}
    finally:
        await http.aclose()
        await server.stop()
    return {
        "name": name, "op": op, "args": args, "script": script,
        "outcome": outcome, "requests": server.requests,
    }


def _delivery(body: dict[str, Any]) -> dict[str, Any]:
    """Read one delivery through the adapter.

    Args:
        body (dict[str, Any]): Its body.

    Returns:
        dict[str, Any]: The body and what it became.
    """
    name: str = str(body.get("event") or "")
    known: OpenPixEventEnum | None = next((event for event in OpenPixEventEnum if event.value == name), None)
    event: OpenPixWebhookEvent = OpenPixWebhookEvent(
        event_name=name, event=known, payload=body, body=json.dumps(body).encode(),
    )
    provider: OpenPixPixProvider = OpenPixPixProvider(OpenPixClient(HTTPClient(base_url="http://127.0.0.1:9")))
    outcome: dict[str, Any]
    try:
        outcome = {"ok": provider.parse_webhook(event).model_dump(mode="json")}
    except ValueError as error:
        outcome = _failure(error)
    return {"body": body, "outcome": outcome}


def _deliveries() -> tuple[list[Any], list[Any]]:
    """List the deliveries to read.

    Returns:
        tuple[list[Any], list[Any]]: The ones both SDKs read alike, and the
        settlements that paid less than the charge.
    """
    document: Any = json.loads(DOCUMENT.read_text(encoding="utf-8"))
    published: list[Any] = [
        hook["post"]["requestBody"]["content"]["application/json"].get("example")
        for hook in document["webhooks"].values()
    ]
    settled: str = "OPENPIX:CHARGE_COMPLETED"
    charge: dict[str, Any] = {
        "value": 1990, "globalID": CHARGE_ID, "identifier": "id-1", "correlationID": "order-1",
        "status": "COMPLETED", "paidAt": "2025-09-24T15:07:50.891Z", "brCode": " 0002 ",
    }

    def shaped(**changes: Any) -> dict[str, Any]:
        """Deliver the charge with some fields changed.

        Args:
            **changes (Any): The fields.

        Returns:
            dict[str, Any]: The delivery.
        """
        return {"event": settled, "charge": {**charge, **changes}}

    def paid(value: Any, **changes: Any) -> dict[str, Any]:
        """Deliver the charge with the Pix that paid it.

        Args:
            value (Any): What the Pix was worth.
            **changes (Any): Changes to the charge.

        Returns:
            dict[str, Any]: The delivery.
        """
        return {**shaped(**changes), "pix": {"value": value, "endToEndId": "E1"}}

    alike: list[Any] = [
        *[body for body in published if body is not None],
        *[{"event": event.value, "charge": charge} for event in OpenPixEventEnum],
        *[shaped(status=status) for status in ("ACTIVE", "EXPIRED", "LATER", "", None, 3)],
        *[
            shaped(value=value)
            for value in ("1990", 1990.0, 0, None, "x", "", 19.9, -1, [], {"a": 1}, "NaN")
        ],
        shaped(value=None, correlationID="", identifier="id-1"),
        shaped(value=None, correlationID=None, identifier=None),
        shaped(globalID=None), shaped(globalID=7, identifier=""), shaped(globalID=None, identifier=None, correlationID=None),
        shaped(paidAt="yesterday", expiresDate="2026-01-02T03:04:05+00:00", brCode="", qrCodeImage=" https://x "),
        {"event": settled}, {"event": settled, "charge": None}, {"event": settled, "charge": [charge]},
        {"event": "OPENPIX:NEW", "charge": charge}, {"event": " OPENPIX:NEW "}, {"charge": charge}, {},
        paid(1990), paid(2000), paid(1900, discount=90, valueWithDiscount=1900), paid(None), paid(1990, valueWithDiscount="x"),
        {**paid(1990), "pix": None}, {**paid(1), "event": "OPENPIX:TRANSACTION_REFUND_RECEIVED"},
    ]
    apart: list[Any] = [
        paid(1989), paid(1), paid(0), paid("x"), paid(19.9), paid(1899, discount=90, valueWithDiscount=1900),
        paid(1900, valueWithDiscount=None), {**paid(1), "event": "OPENPIX:CHARGE_COMPLETED_NOT_SAME_CUSTOMER_PAYER"},
    ]
    return alike, apart


async def _record() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    payouts, doubts = _payouts()
    alike, short = _deliveries()
    calls: list[Call] = [*_creates(), *_reads(), *_refunds(), *payouts]
    listed: dict[str, Any] = _reply({"refunds": []})
    landed: dict[str, Any] = _reply({"refunds": [_refund("r-1", 500)]})
    charge: dict[str, Any] = _reply({"charge": PAID})
    lost: dict[str, Call] = {
        "padded_reference": (
            "padded", "refund", {"id": CHARGE_ID, "amount": 500, "reference": " r-1 "},
            {CHARGE_PATH: [charge], REFUNDS: [landed, _reply({"refund": _refund("r-1", 500)})]},
        ),
        "blank_reference": (
            "blank", "refund", {"id": CHARGE_ID, "amount": 500, "reference": " "},
            {CHARGE_PATH: [charge], REFUNDS: [listed, _reply({"refund": _refund("", 500)})]},
        ),
        "list_down_after_a_cut": (
            "list down", "refund", {"id": CHARGE_ID, "amount": 500, "reference": "r-1"},
            {CHARGE_PATH: [charge], REFUNDS: [listed, {"close": True}, _reply({"error": "no"}, 400)]},
        ),
        "refused_at_once": (
            "refused at once", "refund", {"id": CHARGE_ID, "amount": 500, "reference": "r-1"},
            {CHARGE_PATH: [charge], REFUNDS: [listed, _reply({"refund": _refund("r-1", 500, "REJECTED")})]},
        ),
        **{
            f"{name}_date": (
                name, "get", {"id": CHARGE_ID},
                {CHARGE_PATH: [_reply({"charge": {**PAID, "expiresDate": text}})]},
            )
            for name, text in (("naive", "2026-08-29T15:17:16"), ("offset", "2026-08-29T12:17:16-03:00"))
        },
    }
    return {
        "provider_name": PROVIDER_NAME,
        "calls": [await _call(call) for call in calls],
        "deliveries": [_delivery(body) for body in alike],
        "deviations": {
            "payouts": [await _call(call) for call in doubts],
            "short_payments": [_delivery(body) for body in short],
            "boolean_value": _delivery({"event": "OPENPIX:CHARGE_COMPLETED", "charge": {**PAID, "value": True}}),
            **{name: await _call(call) for name, call in lost.items()},
        },
    }


def record_payment_adapters_openpix() -> dict[str, Any]:
    """Record the OpenPix adapters.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
