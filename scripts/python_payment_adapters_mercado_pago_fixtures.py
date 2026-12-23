"""Record the Python SDK's Mercado Pago adapters for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/payment_adapters_mercado_pago.json``:

- ``keys``: the ``X-Idempotency-Key`` of a Pix create, by reference;
- ``calls``: one method of ``MercadoPagoPixProvider`` or
  ``MercadoPagoCardProvider`` over a scripted server, with its outcome and
  the requests the server received;
- ``deliveries``: ``read_delivery`` and ``parse_webhook`` of a notification;
- ``deviations``: calls the Rust port answers differently on purpose.

The answers are the redacted captures of the provider's sandbox in the Python
tests. No request leaves the machine.
"""

import asyncio
import contextlib
import copy
import json
import pathlib
import uuid
from datetime import timedelta
from typing import Any

import httpx
import tempest_fastapi_sdk
from pydantic import ValidationError
from python_http_fixtures import FakeHttp
from tempest_fastapi_sdk.exceptions import (
    PixRefundExceedsBalanceException,
    PixRefundReferenceConflictException,
)
from tempest_fastapi_sdk.integrations.payment import CardChargeRequest, PixChargeRequest
from tempest_fastapi_sdk.integrations.payment.adapters import (
    MercadoPagoCardProvider,
    MercadoPagoPixProvider,
)
from tempest_fastapi_sdk.integrations.payment.adapters.mercado_pago import reference_idempotency_key
from tempest_fastapi_sdk.integrations.payment.mercado_pago import MercadoPagoWebhookEvent
from tempest_fastapi_sdk.utils.http_client import HTTPClient
from tempest_fastapi_sdk.utils.retry import RetryPolicy

CAPTURES: pathlib.Path = (
    pathlib.Path(tempest_fastapi_sdk.__file__).parents[1]
    / "tests" / "integrations" / "payment" / "adapters" / "fixtures" / "mercado_pago_orders"
)
"""What the provider's sandbox answered, redacted."""

CREDENTIAL: str = "Bearer TEST-s3cret-fixture-token"
"""The made-up access token."""

ORDER: str = "ORDTST1"
"""The id the calls are addressed to."""

ORDERS: str = "/v1/orders"
"""Where an order is created."""

PATH: str = f"{ORDERS}/{ORDER}"
"""The order of the calls."""

NOT_YET: dict[str, Any] = {"errors": [{"code": "processor_communication_error", "message": "try again"}]}
"""A ``409`` that means "not yet"."""

NOT_PAID: dict[str, Any] = {"errors": [{"code": "cannot_refund_order", "message": "the order is not paid"}]}
"""The ``409`` of a refund the order's state does not take."""

REUSED: dict[str, Any] = {"errors": [{"code": "idempotency_key_already_used", "message": "other body"}]}
"""The ``409`` of a key that came with another body."""

BUYER: dict[str, Any] = {"email": "buyer@example.com"}
"""The payer the provider requires."""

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


def _capture(name: str) -> dict[str, Any]:
    """Script what the sandbox answered.

    Args:
        name (str): The capture.

    Returns:
        dict[str, Any]: The reply.
    """
    captured: Any = json.loads((CAPTURES / f"{name}.json").read_text(encoding="utf-8"))
    return _reply(captured["body"], captured["status"])


def _order(name: str, **changes: Any) -> dict[str, Any]:
    """Take the order of a capture and change it.

    Args:
        name (str): The capture.
        **changes (Any): Top-level fields; ``payment`` updates the first
            payment and ``refunds`` replaces the refunds; ``...`` removes.

    Returns:
        dict[str, Any]: The order.
    """
    order: dict[str, Any] = copy.deepcopy(json.loads(_capture(name)["body"]))
    for key, value in changes.items():
        if key == "payment":
            order["transactions"]["payments"][0].update(value)
        elif key == "refunds":
            order["transactions"]["refunds"] = value
        elif value is ...:
            order.pop(key, None)
        else:
            order[key] = value
    return order


def _reads() -> list[Call]:
    """List the orders to read.

    Returns:
        list[Call]: Every capture, then every state and malformation.
    """
    calls: list[Call] = []
    for capture in sorted(path.stem for path in CAPTURES.glob("*.json")):
        op: str = "card_get" if capture.startswith("card") else "pix_get"
        calls.append((f"read {capture}", op, {"id": ORDER}, {PATH: [_capture(capture)]}))
    states: list[tuple[Any, Any]] = [
        ("created", None), ("action_required", "waiting_transfer"), ("action_required", "waiting_capture"),
        ("processing", "in_process"), ("processed", "accredited"), ("processed", "partially_refunded"),
        ("canceled", "canceled"), ("canceled", "expired"), ("failed", "failed"), ("refunded", "refunded"),
        ("charged_back", "in_process"), ("PROCESSED", "accredited"), ("processed ", "accredited"),
        ("paid", "accredited"), ("approved", "accredited"), ("", None), (None, None), (1, True),
    ]
    odd: list[tuple[str, dict[str, Any]]] = [
        *[(f"state {status} {detail}", {"status": status, "status_detail": detail}) for status, detail in states],
        *[
            (f"amount {amount!r}", {"total_amount": amount})
            for amount in ("10", "10.5", "10.999", " 10.00 ", "", "ten", "NaN", "-1.00", "1e2", 10, 10.5, None, True, [])
        ],
        ("no id", {"id": ...}), ("empty id", {"id": ""}), ("numeric id", {"id": 7}),
        ("no reference", {"external_reference": ...}), ("no currency", {"currency": ...}),
        ("other currency", {"currency": "USD"}), ("no transactions", {"transactions": ...}),
        ("empty transactions", {"transactions": {}}), ("null transactions", {"transactions": None}),
        ("no payments", {"transactions": {"payments": []}}),
        ("payments of another shape", {"transactions": {"payments": ["x"]}}),
        ("bad date", {"payment": {"date_of_expiration": "tomorrow"}}),
        ("numeric date", {"payment": {"date_of_expiration": 1700000000}}),
        ("date with offset", {"payment": {"date_of_expiration": "2026-10-11T01:58:00.000-03:00"}}),
        ("extra", {"new_field": {"a": [1, None]}}),
    ]
    for name, changes in odd:
        for op, capture in (("pix_get", "pix_get"), ("card_get", "card_approved")):
            body: dict[str, Any] = _order(capture, **changes)
            calls.append((f"{op} {name}", op, {"id": ORDER}, {PATH: [_reply(body)]}))
    calls += [
        ("cent of installments", "card_get", {"id": ORDER}, {PATH: [_reply(_order("card_installments", **{"payment": extra}))]})
        for extra in ({"paid_amount": None}, {"paid_amount": "x"}, {"paid_amount": 101.5}, {"status_detail": ""})
    ]
    for name, reply in (
        ("404", _reply({"errors": [{"code": "order_not_found"}]}, 404)),
        ("401", _reply({}, 401)), ("500", {"status": 500, "body": "oops"}),
        ("not json", {"status": 200, "body": "<html>"}), ("empty", {"status": 200, "body": ""}),
        ("closed", {"close": True}),
    ):
        calls.append((f"read {name}", "pix_get", {"id": ORDER}, {PATH: [reply]}))
        calls.append((f"refunded {name}", "refunded", {"id": ORDER}, {PATH: [reply]}))
    return calls


def _creates() -> list[Call]:
    """List the orders to create.

    Returns:
        list[Call]: The calls.
    """
    pix: dict[str, Any] = {"amount_cents": 1500, "reference": "order-1042", "payer": BUYER}
    card: dict[str, Any] = {
        "amount_cents": 10000, "reference": "order-1042", "card_token": "tok_123",
        "payment_method_id": "visa", "payer": BUYER,
    }
    made: dict[str, Any] = _capture("pix_create")
    calls: list[Call] = [
        (f"pix {name}", "pix_create", {**pix, **changes}, {ORDERS: [made]})
        for name, changes in (
            ("plain", {}), ("one cent", {"amount_cents": 1}), ("large", {"amount_cents": 123456789012}),
            ("described", {"description": "Café — 100 moedas"}), ("expiring", {"expires_in": 1800}),
            ("expiring in fractions", {"expires_in": 90.9}), ("unicode reference", {"reference": "  pedido-é-🙂 "}),
            ("no payer", {"payer": None}), ("empty payer", {"payer": {}}),
            ("cpf", {"payer": {**BUYER, "name": "Ana Souza Lima", "tax_id": "123.456.789-09", "phone": "+5511"}}),
            ("cnpj", {"payer": {**BUYER, "tax_id": "12.345.678/0001-95"}}),
            ("other document", {"payer": {**BUYER, "tax_id": "AB-12"}}),
        )
    ]
    calls += [
        (f"pix answered {name}", "pix_create", pix, {ORDERS: [reply]})
        for name, reply in (
            ("without a payer", _reply({"errors": [{"code": "invalid_payer"}]}, 400)),
            ("another body", _reply(REUSED, 409)), ("503", _reply({}, 503)),
            ("no amount", _reply(_order("pix_create", total_amount=...))), ("closed", {"close": True}),
            ("a list", {"status": 201, "body": "[]"}), ("not json", {"status": 201, "body": "{"}),
            ("a surrogate pair", _reply(_order("pix_create", description="🙂"), 201)),
        )
    ]
    declined: Any = json.loads(_capture("card_rejected")["body"])
    calls += [
        (f"card {name}", "card_create", {**card, **changes}, {ORDERS: [_capture(capture)]})
        for name, changes, capture in (
            ("approved", {}, "card_approved"), ("rejected", {}, "card_rejected"),
            ("manual", {"capture": False}, "card_manual"),
            ("installments", {"installments": 3, "description": "Tênis"}, "card_installments"),
        )
    ]
    calls += [
        (f"card answered {name}", "card_create", card, {ORDERS: [reply]})
        for name, reply in (
            ("402 without an order", _reply({"errors": declined["errors"]}, 402)),
            ("402 with a null order", _reply({"data": None}, 402)),
            ("400", _reply({}, 400)), ("401", _reply({}, 401)), ("409 reused", _reply(REUSED, 409)),
            ("closed", {"close": True}), ("not json", {"status": 201, "body": "<"}),
            ("402 without an id", _reply({"data": {**declined["data"], "id": None}}, 402)),
        )
    ]
    return calls


def _actions() -> list[Call]:
    """List the cancellations, captures and refunds.

    Returns:
        list[Call]: The calls.
    """
    at: dict[str, Any] = {"id": ORDER}
    cancel, capture, refund = f"{PATH}/cancel", f"{PATH}/capture", f"{PATH}/refund"
    not_yet: dict[str, Any] = _reply(NOT_YET, 409)
    finishing: dict[str, Any] = _reply({"errors": [{"code": "unprocessable_entity"}]}, 422)
    pending: dict[str, Any] = _reply({"errors": [{"code": "post_processing_operation_pending"}]}, 409)
    paid, unpaid = _capture("pix_get_paid"), _capture("pix_get")
    approved, part, after = _capture("card_approved"), _capture("pix_refund_partial"), _capture("pix_get_after_partial_refund")
    spent, rest = _capture("pix_get_after_refund"), _capture("pix_refund_rest")
    keyed: dict[str, Any] = {**at, "amount": 300, "reference": "ticket-1"}
    full: dict[str, Any] = {**keyed, "amount": None}
    refused: dict[str, Any] = _capture("pix_refund_unpaid")
    failed: list[dict[str, Any]] = [
        {"id": "REF1", "status": "failed", "amount": "1.00"}, {"id": "REF2", "status": "in_process", "amount": "2.00"},
        {"id": "REF3", "status": "processed", "amount": "0.50"},
    ]
    bare: dict[str, Any] = {"transactions": {"payments": []}}
    return [
        ("cancel pix", "pix_cancel", at, {cancel: [_capture("pix_cancel")]}),
        ("cancel pix late", "pix_cancel", at, {cancel: [_reply({"errors": [{"code": "cannot_cancel_order"}]}, 409)]}),
        ("cancel after not yet", "card_cancel", at, {cancel: [not_yet, not_yet, _capture("card_cancel_auth")]}),
        ("cancel gives up", "card_cancel", at, {cancel: [not_yet] * 4}),
        ("cancel 422", "card_cancel", at, {cancel: [finishing]}),
        ("cancel manual", "card_cancel", at, {cancel: [_capture("card_manual_cancel")]}),
        ("capture", "capture", at, {capture: [_capture("card_capture")], PATH: [approved]}),
        ("capture after pending", "capture", at, {capture: [pending, _capture("card_capture")], PATH: [approved]}),
        ("capture 404", "capture", at, {capture: [_reply({}, 404)]}),
        ("card refund part", "card_refund", {**at, "amount": 3000}, {
            PATH: [approved, _capture("card_get_after_refund")], refund: [_capture("card_refund_partial")],
        }),
        ("card refund all", "card_refund", {**at, "amount": None}, {
            PATH: [_capture("card_get_after_refund")], refund: [_capture("card_refund_rest")],
        }),
        ("card refund while finishing", "card_refund", {**at, "amount": None}, {
            PATH: [_capture("card_get_after_refund")], refund: [finishing, pending, _capture("card_refund_rest")],
        }),
        ("card refund 422", "card_refund", {**at, "amount": None}, {refund: [finishing] * 4}),
        ("card refund refused", "card_refund", {**at, "amount": None}, {refund: [refused]}),
        ("card refund without a payment", "card_refund", {**at, "amount": 1}, {PATH: [_reply(_order("card_approved", **bare))]}),
        ("refund part", "refund", keyed, {PATH: [paid, after], refund: [part]}),
        ("refund all", "refund", full, {PATH: [paid, spent], refund: [rest]}),
        ("refund unicode", "refund", {**full, "reference": "devolução 🙂"}, {PATH: [paid, spent], refund: [rest]}),
        ("refund after not yet", "refund", keyed, {PATH: [paid, after], refund: [not_yet, finishing, part]}),
        ("refund replayed with nothing left", "refund", full, {PATH: [spent, spent], refund: [rest]}),
        ("refund nothing left", "refund", {**full, "reference": "ticket-2"}, {PATH: [spent], refund: [refused]}),
        ("refund too much", "refund", {**keyed, "amount": 10**9}, {PATH: [paid], refund: [_reply({}, 400)]}),
        ("refund unpaid", "refund", full, {PATH: [unpaid], refund: [refused]}),
        ("refund another amount", "refund", keyed, {PATH: [paid], refund: [_reply(REUSED, 409)]}),
        ("refund without a payment", "refund", keyed, {PATH: [_reply(_order("pix_get_paid", **bare))]}),
        ("refund answered without refunds", "refund", keyed, {PATH: [paid], refund: [_reply({"id": ORDER})]}),
        ("refund closed", "refund", keyed, {PATH: [paid], refund: [{"close": True}]}),
        ("refund not json", "refund", keyed, {PATH: [paid], refund: [{"status": 200, "body": "<"}]}),
        ("refund unknown order", "refund", keyed, {PATH: [_reply({}, 404)]}),
        ("refund in another state", "refund", keyed, {
            PATH: [paid, _reply(_order("pix_get_paid", refunds=failed))],
            refund: [_reply({"id": ORDER, "transactions": {"refunds": failed[:2]}})],
        }),
        ("refund zero", "refund", {**keyed, "amount": 0}, {}),
        ("refund negative", "refund", {**keyed, "amount": -5}, {}),
        *[(f"refunded {name}", "refunded", at, {PATH: [reply]}) for name, reply in (
            ("nothing", paid), ("part", after), ("all", spent), ("states", _reply(_order("pix_get_paid", refunds=failed))),
            ("bad amount", _reply(_order("pix_get_paid", refunds=[{"amount": "x"}]))),
            ("other shape", _reply(_order("pix_get_paid", refunds={"amount": "1"}))),
            ("no order", _reply({}, 404)),
        )],
    ]


def _paid(amount: str) -> dict[str, Any]:
    """Answer the paid Pix order with another ``paid_amount``.

    Args:
        amount (str): What the payment says was paid.

    Returns:
        dict[str, Any]: The scripted reply.
    """
    reply: dict[str, Any] = copy.deepcopy(_capture("pix_get_paid"))
    body: Any = json.loads(reply["body"])
    body["transactions"]["payments"][0]["paid_amount"] = amount
    reply["body"] = json.dumps(body)
    return reply


def _deviations() -> list[Call]:
    """List the calls whose answer does not say whether money moved.

    Returns:
        list[Call]: Python raises ``HTTPStatusError``, the error of a
        refusal, for each of them; the last ones are a blank and a padded
        reference, an id that is not one and a card refund of nothing.
    """
    calls: list[Call] = []
    paid: dict[str, Any] = _capture("pix_get_paid")
    spent: dict[str, Any] = _capture("pix_get_after_refund")
    card: dict[str, Any] = {
        "amount_cents": 10000, "reference": "order-1042", "card_token": "tok_123", "payment_method_id": "visa",
    }
    unsure: list[tuple[str, dict[str, Any], int]] = [
        *[(str(status), _reply({}, status), 1) for status in (408, 409, 425, 429, 500, 502, 503, 504)],
        ("409 not yet", _reply(NOT_YET, 409), 4),
        ("409 unknown", _reply({"errors": [{"code": "order_locked"}]}, 409), 1),
        ("302", _reply({}, 302), 1),
    ]
    for name, reply, times in unsure:
        calls += [
            (f"refund {name}", "refund", {"id": ORDER, "amount": 300, "reference": "ticket-1"}, {
                PATH: [paid], f"{PATH}/refund": [reply] * times,
            }),
            (f"refund above the balance {name}", "refund", {"id": ORDER, "amount": None, "reference": "ticket-1"}, {
                PATH: [spent], f"{PATH}/refund": [reply] * times,
            }),
            (f"card refund {name}", "card_refund", {"id": ORDER, "amount": None}, {f"{PATH}/refund": [reply] * times}),
            (f"capture {name}", "capture", {"id": ORDER}, {f"{PATH}/capture": [reply] * times}),
        ]
        if times == 1:
            calls.append((f"card create {name}", "card_create", card, {ORDERS: [reply]}))
    calls += [
        ("card create 402 not json", "card_create", card, {ORDERS: [{"status": 402, "body": "x"}]}),
        *[(f"paid {name}", "pix_get", {"id": ORDER}, {PATH: [_paid(value)]})
          for name, value in (("short", "19.89"), ("nothing", "0.00"), ("unreadable", "abc"))],
        ("refund refused after it was read as paid", "refund", {"id": ORDER, "amount": None, "reference": "ticket-1"}, {
            PATH: [paid], f"{PATH}/refund": [_reply(NOT_PAID, 409)],
        }),
        ("refund not yet, then refused", "refund", {"id": ORDER, "amount": None, "reference": "ticket-1"}, {
            PATH: [spent], f"{PATH}/refund": [_reply(NOT_YET, 409), _reply(NOT_PAID, 409)],
        }),
        ("card refund not yet, then refused", "card_refund", {"id": ORDER, "amount": None}, {
            f"{PATH}/refund": [_reply(NOT_YET, 409), _reply(NOT_PAID, 409)],
        }),
        ("refund not read back", "refund", {"id": ORDER, "amount": 300, "reference": "ticket-1"}, {
            PATH: [paid, _reply({}, 404)], f"{PATH}/refund": [_capture("pix_refund_partial")],
        }),
        ("capture not read back", "capture", {"id": ORDER}, {
            PATH: [_reply({}, 404)], f"{PATH}/capture": [_capture("card_capture")],
        }),
        ("card refund not read back", "card_refund", {"id": ORDER, "amount": None}, {
            PATH: [_reply({}, 401)], f"{PATH}/refund": [_capture("card_refund_rest")],
        }),
        ("refund padded reference", "refund", {"id": ORDER, "amount": None, "reference": " ticket-1\n"}, {
            PATH: [paid, spent], f"{PATH}/refund": [_capture("pix_refund_rest")],
        }),
        ("refund blank reference", "refund", {"id": ORDER, "amount": None, "reference": " "}, {
            PATH: [paid, spent], f"{PATH}/refund": [_capture("pix_refund_rest")],
        }),
        ("odd id", "pix_get", {"id": "a/b?c#d é"}, {
            f"{ORDERS}/a%2Fb%3Fc%23d%20%C3%A9": [_reply({}, 404)], f"{ORDERS}/a/b": [_reply({}, 404)],
        }),
        ("card refund zero", "card_refund", {"id": ORDER, "amount": 0}, {
            PATH: [_capture("card_approved"), _capture("card_get_after_refund")],
            f"{PATH}/refund": [_capture("card_refund_partial")],
        }),
    ]
    return calls


async def _run(op: str, args: dict[str, Any], http: HTTPClient) -> Any:
    """Call the adapter.

    Args:
        op (str): The method.
        args (dict[str, Any]): Its arguments.
        http (HTTPClient): The transport.

    Returns:
        Any: What it answered, as JSON.
    """
    delays: tuple[float, ...] = (0.0, 0.0, 0.0)
    pix: MercadoPagoPixProvider = MercadoPagoPixProvider(http, action_retry_delays=delays)
    card: MercadoPagoCardProvider = MercadoPagoCardProvider(http, action_retry_delays=delays)
    answer: Any
    if op == "refunded":
        return await pix.get_refunded_cents(args["id"])
    if op == "pix_create":
        window: float | None = args.get("expires_in")
        expires_in: timedelta | None = None if window is None else timedelta(seconds=window)
        answer = await pix.create_pix_charge(PixChargeRequest(**{**args, "expires_in": expires_in}))
    elif op == "card_create":
        answer = await card.create_card_charge(CardChargeRequest(**args))
    elif op == "refund":
        answer = await pix.refund_pix_charge(args["id"], args["amount"], refund_reference=args["reference"])
    elif op == "card_refund":
        answer = await card.refund_card_charge(args["id"], args["amount"])
    else:
        method: Any = {
            "pix_get": pix.get_pix_charge, "pix_cancel": pix.cancel_pix_charge, "card_get": card.get_card_charge,
            "card_cancel": card.cancel_card_charge, "capture": card.capture_card_charge,
        }[op]
        answer = await method(args["id"])
    return answer.model_dump(mode="json")


def _failure(error: Exception) -> dict[str, Any]:
    """Name an exception so that both SDKs spell it the same way.

    Args:
        error (Exception): What the call raised.

    Returns:
        dict[str, Any]: One key saying the kind, with its detail.
    """
    if isinstance(error, PixRefundExceedsBalanceException):
        return {"exceeds": [error.charge_id, error.requested_cents, error.refundable_cents]}
    if isinstance(error, PixRefundReferenceConflictException):
        return {"conflict": [error.charge_id, error.refund_reference]}
    if isinstance(error, httpx.HTTPStatusError):
        return {"status": error.response.status_code}
    if isinstance(error, (httpx.HTTPError, ValidationError, json.JSONDecodeError)):
        return {"failed": True}
    if isinstance(error, (ValueError, TypeError)):
        return {"value_error": str(error)}
    raise error


def _anonymous(requests: dict[str, list[dict[str, Any]]]) -> dict[str, list[dict[str, Any]]]:
    """Replace the random keys, which are ``uuid4``, by their order.

    Args:
        requests (dict[str, list[dict[str, Any]]]): What the server received.

    Returns:
        dict[str, list[dict[str, Any]]]: The same, comparable.
    """
    seen: list[str] = []
    for received in requests.values():
        for request in received:
            for header in request["headers"]:
                with contextlib.suppress(ValueError):
                    if header[0] == "x-idempotency-key" and uuid.UUID(header[1]).version == 4:
                        seen += [] if header[1] in seen else [header[1]]
                        header[1] = f"random {seen.index(header[1])}"
    return requests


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
        "outcome": outcome, "requests": _anonymous(server.requests),
    }


async def _deliver(name: str, topic: str, data_id: str, payload: dict[str, Any], replies: list[dict[str, Any]]) -> dict[str, Any]:
    """Read the order of a notification and map it.

    Args:
        name (str): The case.
        topic (str): The notification's topic.
        data_id (str): Its signed id.
        payload (dict[str, Any]): Its body.
        replies (list[dict[str, Any]]): What the order's path answers.

    Returns:
        dict[str, Any]: The case, the order's state, the Pix event, the card
        charge and how many reads were made.
    """
    path: str = f"{ORDERS}/{data_id}"
    server: FakeHttp = FakeHttp({path: replies})
    port: int = await server.start()
    http: HTTPClient = HTTPClient(base_url=f"http://127.0.0.1:{port}", retry_policy=RetryPolicy(max_attempts=1))
    pix: MercadoPagoPixProvider = MercadoPagoPixProvider(http)
    card: MercadoPagoCardProvider = MercadoPagoCardProvider(http)
    notification: MercadoPagoWebhookEvent = MercadoPagoWebhookEvent(
        topic=topic, event=None, data_id=data_id, payload=payload, body=json.dumps(payload).encode(),
    )
    outcome: dict[str, Any]
    try:
        delivery: Any = await pix.read_delivery(notification)
        charge: Any = card.charge_from_delivery(delivery)
        outcome = {
            "read": delivery.order is not None,
            "event": pix.parse_webhook(delivery).model_dump(mode="json"),
            "card": None if charge is None else charge.model_dump(mode="json"),
        }
    except Exception as error:
        outcome = {"error": _failure(error)}
    finally:
        await http.aclose()
        await server.stop()
    return {
        "name": name, "topic": topic, "data_id": data_id, "payload": payload, "replies": replies,
        "outcome": outcome, "reads": len(server.requests.get(path, [])),
    }


async def _deliveries() -> list[dict[str, Any]]:
    """Read every notification.

    Returns:
        list[dict[str, Any]]: The cases.
    """
    about: dict[str, Any] = {"action": "order.processed", "type": "order", "data": {"id": ORDER, "status": "processed"}}
    paid: dict[str, Any] = _capture("pix_get_paid")
    cases: list[tuple[str, str, str, dict[str, Any], list[dict[str, Any]]]] = [
        *[(capture, "order", ORDER, about, [_capture(capture)]) for capture in (
            "pix_get", "pix_get_paid", "pix_get_expired", "pix_get_after_cancel", "pix_get_after_partial_refund",
            "pix_get_after_refund", "card_approved", "card_installments_get", "card_manual",
        )],
        *[(f"state {status}", "order", ORDER, about, [_reply(_order("pix_get", status=status, status_detail=detail))])
          for status, detail in (("processing", None), ("failed", "failed"), ("charged_back", "x"), ("created", None))],
        ("the body says paid, the order does not", "order", ORDER, about, [_capture("pix_get")]),
        ("by the action", "", ORDER, about, [paid]),
        ("another resource", "payment", ORDER, {"action": "payment.updated"}, []),
        ("no resource", "", ORDER, {}, []),
        ("an action of another type", "payment", ORDER, {"action": 3}, []),
        *[(f"id {identifier!r}", "order", identifier, about, []) for identifier in ("a/b", "..", "", "ORD 1", "é", "ORD1\n")],
        ("404", "order", ORDER, about, [_reply({}, 404)]),
        ("500", "order", ORDER, about, [_reply({}, 500)]),
        ("401", "order", ORDER, about, [_reply({}, 401)]),
        ("closed", "order", ORDER, about, [{"close": True}]),
        ("unreadable amount", "order", ORDER, about, [_reply(_order("pix_get_paid", total_amount="x"))]),
    ]
    return [await _deliver(*case) for case in cases]


async def _record() -> dict[str, Any]:
    """Run every case.

    Returns:
        dict[str, Any]: The fixture.
    """
    references: list[str] = ["order-1042", "1", "pedido-é-🙂", "a b", "A" * 300, "00000000-0000-0000-0000-000000000000"]
    return {
        "keys": {reference: reference_idempotency_key(reference) for reference in references},
        "calls": [await _call(call) for call in [*_reads(), *_creates(), *_actions()]],
        "deliveries": await _deliveries(),
        "deviations": [await _call(call) for call in _deviations()],
    }


def record_payment_adapters_mercado_pago() -> dict[str, Any]:
    """Record the Mercado Pago adapters.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
