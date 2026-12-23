"""Record the Python SDK's payment fakes for Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/payment_fakes.json``. ``pix``,
``card`` and ``payout`` hold the steps driven over one fake each, with what
every step answered. ``cancel_paid`` is the one step the Rust port answers
differently on purpose.

No request leaves the process: the fakes are local objects.
"""

import asyncio
from collections.abc import Awaitable, Callable
from typing import Any

from python_testing_fakes_support import plain
from tempest_fastapi_sdk.exceptions import (
    PixRefundExceedsBalanceException,
    PixRefundReferenceConflictException,
)
from tempest_fastapi_sdk.integrations.payment import (
    CardChargeRequest,
    PaymentStatusEnum,
    PayoutRequest,
    PayoutStatusEnum,
    PixChargeRequest,
)
from tempest_fastapi_sdk.testing.fakes import FakeCardProvider, FakePayoutProvider, FakePixProvider

Step = tuple[str, list[Any]]


def _failure(error: Exception) -> dict[str, Any]:
    """Name an exception so that both SDKs spell it the same way.

    Args:
        error (Exception): What the step raised.

    Returns:
        dict[str, Any]: One key saying the kind, with its detail.
    """
    if isinstance(error, PixRefundExceedsBalanceException):
        return {"exceeds": [error.charge_id, error.requested_cents, error.refundable_cents]}
    if isinstance(error, PixRefundReferenceConflictException):
        return {"conflict": [error.charge_id, error.refund_reference]}
    if isinstance(error, KeyError):
        return {"unknown": True}
    if isinstance(error, ValueError):
        return {"value_error": str(error)}
    return {"queued": str(error)}


async def _drive(operations: dict[str, Callable[..., Any]], steps: list[Step]) -> list[dict[str, Any]]:
    """Run ``steps`` and record what each one answered.

    Args:
        operations (dict[str, Callable[..., Any]]): What each ``op`` does.
        steps (list[Step]): The steps, in order.

    Returns:
        list[dict[str, Any]]: The steps with their results.
    """
    recorded: list[dict[str, Any]] = []
    for op, args in steps:
        result: dict[str, Any]
        try:
            answer: Any = operations[op](*args)
            result = {"ok": plain(await answer if isinstance(answer, Awaitable) else answer)}
        except Exception as error:
            result = {"error": _failure(error)}
        recorded.append({"op": op, "args": args, "result": result})
    return recorded


def _pix() -> tuple[dict[str, Callable[..., Any]], list[Step]]:
    """Build the Pix fake and its steps.

    Returns:
        tuple[dict[str, Callable[..., Any]], list[Step]]: Operations and steps.
    """
    fake: FakePixProvider = FakePixProvider(provider_name="openpix")
    operations: dict[str, Callable[..., Any]] = {
        "create": lambda body: fake.create_pix_charge(PixChargeRequest(**body)),
        "get": fake.get_pix_charge,
        "cancel": fake.cancel_pix_charge,
        "refund": lambda charge, amount, reference: fake.refund_pix_charge(charge, amount, refund_reference=reference),
        "refunded": fake.get_refunded_cents,
        "advance": lambda charge, status: fake.advance(charge, PaymentStatusEnum(status)),
        "webhook": lambda charge, status: fake.parse_webhook({"charge_id": charge, "status": status}),
        "fail_next": lambda text: fake.fail_next(RuntimeError(text)),
        "fail_after_next_refund": lambda text: fake.fail_after_next_refund(TimeoutError(text)),
        "charges": lambda: dict(fake.charges),
        "refunds": lambda: {charge: items for charge, items in fake.refunds.items() if items},
        "calls": lambda: list(fake.calls),
    }
    order: dict[str, Any] = {"amount_cents": 1000, "reference": " order-1 "}
    first: str = "openpix-1"
    second: str = "openpix-2"
    steps: list[Step] = [
        ("create", [order]),
        ("create", [{**order, "amount_cents": 5, "description": "again"}]),
        ("create", [{**order, "reference": "order-2"}]),
        ("get", [first]),
        ("get", ["nope"]),
        ("refund", [first, None, "r-1"]),
        ("refund", [first, 0, "r-1"]),
        ("refund", ["nope", 1, "r-1"]),
        ("refunded", ["nope"]),
        ("refunded", [first]),
        ("webhook", [first, "paid"]),
        ("webhook", ["nope", "paid"]),
        ("fail_next", ["down"]),
        ("advance", [first, "paid"]),
        ("refund", [first, 100, "r-1"]),
        ("refunds", []),
        ("refund", [first, 100, "r-1"]),
        ("refund", [first, 100, "r-1"]),
        ("refund", [first, 200, "r-1"]),
        ("fail_after_next_refund", ["lost"]),
        ("refund", [first, None, "r-1"]),
        ("refund", [first, 300, "r-2"]),
        ("refund", [first, 300, "r-2"]),
        ("refunded", [first]),
        ("get", [first]),
        ("refund", [first, 601, "r-3"]),
        ("refund", [first, None, "r-3"]),
        ("get", [first]),
        ("refund", [first, None, "r-3"]),
        ("refund", [first, None, "r-4"]),
        ("cancel", [second]),
        ("cancel", [second]),
        ("cancel", ["nope"]),
        ("refund", [second, None, "r-1"]),
        ("create", [{**order, "reference": "order-2"}]),
        *[("advance", [second, status.value]) for status in PaymentStatusEnum],
        ("refund", [second, None, "r-1"]),
        ("advance", ["nope", "paid"]),
        ("webhook", [second, "charged_back"]),
        ("fail_next", ["one"]),
        ("fail_next", ["two"]),
        ("get", [second]),
        ("webhook", [second, "paid"]),
        ("get", [second]),
        ("charges", []),
        ("refunds", []),
        ("calls", []),
    ]
    return operations, steps


def _card() -> tuple[dict[str, Callable[..., Any]], list[Step]]:
    """Build the card fake and its steps.

    Returns:
        tuple[dict[str, Callable[..., Any]], list[Step]]: Operations and steps.
    """
    fake: FakeCardProvider = FakeCardProvider()
    operations: dict[str, Callable[..., Any]] = {
        "create": lambda body: fake.create_card_charge(CardChargeRequest(**body)),
        "get": fake.get_card_charge,
        "capture": fake.capture_card_charge,
        "cancel": fake.cancel_card_charge,
        "refund": fake.refund_card_charge,
        "decline": lambda *reason: fake.decline_next(*reason),
        "fail_next": lambda text: fake.fail_next(RuntimeError(text)),
        "advance": lambda charge, status, detail: fake.advance(charge, PaymentStatusEnum(status), status_detail=detail),
        "charges": lambda: dict(fake.charges),
        "calls": lambda: list(fake.calls),
    }
    order: dict[str, Any] = {
        "amount_cents": 1000, "reference": "order-1", "card_token": "tok_test", "payment_method_id": "visa",
    }
    steps: list[Step] = [
        ("create", [{**order, "installments": 3}]),
        ("create", [{**order, "capture": False}]),
        ("create", [{**order, "capture": False}]),
        ("decline", []),
        ("decline", ["insufficient_funds"]),
        ("create", [order]),
        ("create", [{**order, "capture": False}]),
        ("get", ["fake-4"]),
        ("get", ["nope"]),
        ("capture", ["fake-1"]),
        ("cancel", ["fake-1"]),
        ("refund", ["fake-2", None]),
        ("capture", ["fake-2"]),
        ("cancel", ["fake-3"]),
        ("cancel", ["fake-3"]),
        ("refund", ["fake-1", 0]),
        ("refund", ["fake-1", -1]),
        ("refund", ["fake-1", 1001]),
        ("refund", ["fake-1", 400]),
        ("refund", ["fake-1", 601]),
        ("refund", ["fake-1", None]),
        ("refund", ["fake-1", None]),
        ("refund", ["nope", None]),
        ("advance", ["fake-2", "charged_back", "dispute"]),
        ("advance", ["fake-2", "in_analysis", None]),
        ("advance", ["nope", "paid", None]),
        ("fail_next", ["down"]),
        ("create", [order]),
        ("create", [order]),
        ("charges", []),
        ("calls", []),
    ]
    return operations, steps


def _payout(status: PayoutStatusEnum) -> tuple[dict[str, Callable[..., Any]], list[Step]]:
    """Build a payout fake and its steps.

    Args:
        status (PayoutStatusEnum): What it answers.

    Returns:
        tuple[dict[str, Callable[..., Any]], list[Step]]: Operations and steps.
    """
    fake: FakePayoutProvider = FakePayoutProvider(status=status)
    operations: dict[str, Callable[..., Any]] = {
        "transfer": lambda body: fake.transfer_to_pix_key(PayoutRequest(**body)),
        "fail_next": lambda text: fake.fail_next(RuntimeError(text)),
        "transfers": lambda: list(fake.transfers),
        "calls": lambda: list(fake.calls),
    }
    request: dict[str, Any] = {
        "amount_cents": 500, "pix_key": "ana@example.com", "pix_key_type": "email", "correlation_id": "w-1",
    }
    steps: list[Step] = [
        ("transfer", [request]),
        ("fail_next", ["down"]),
        ("transfer", [{**request, "correlation_id": "w-2"}]),
        ("transfer", [request]),
        ("transfers", []),
        ("calls", []),
    ]
    return operations, steps


async def _record() -> dict[str, Any]:
    """Drive every fake.

    Returns:
        dict[str, Any]: The fixture.
    """
    cancelled: FakePixProvider = FakePixProvider()
    charge: Any = await cancelled.create_pix_charge(PixChargeRequest(amount_cents=1, reference="order-1"))
    cancelled.advance(charge.provider_charge_id, PaymentStatusEnum.PAID)
    return {
        "pix": await _drive(*_pix()),
        "card": await _drive(*_card()),
        "payout": {status.value: await _drive(*_payout(status)) for status in PayoutStatusEnum},
        "cancel_paid": plain(await cancelled.cancel_pix_charge(charge.provider_charge_id)),
    }


def record_payment_fakes() -> dict[str, Any]:
    """Record the payment fakes.

    Returns:
        dict[str, Any]: The fixture.
    """
    return asyncio.run(_record())
