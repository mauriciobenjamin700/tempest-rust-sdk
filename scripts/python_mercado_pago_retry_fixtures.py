"""Record what the Mercado Pago client resends, for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/mercado_pago_retry.json``. Each case
runs one operation that moves money against the scripted local server of
``python_http_fixtures`` and records every request that arrived: the
idempotency key must be the same on all of them. Python sends an operation
without a key again all the same; Rust sends it once.
"""

import asyncio
import json
from typing import Any
from uuid import UUID

import httpx
from python_http_fixtures import FakeHttp

from tempest_fastapi_sdk.integrations.payment.mercado_pago import MercadoPagoClient
from tempest_fastapi_sdk.integrations.payment.mercado_pago.schemas import (
    CreatePayoutBody,
    CreatePointRefundIntentBody,
    OrderPayer,
    OrderPayment,
    OrderPaymentMethod,
    OrderRequest,
    OrderTransactions,
)
from tempest_fastapi_sdk.utils import HTTPClient, RetryPolicy

KEY: UUID = UUID("0f0e0d0c-0b0a-4908-8706-050403020100")
"""The idempotency key of every call that takes one."""

PATHS: dict[str, str] = {
    "create_order": "/v1/orders",
    "refund_order": "/v1/orders/ORD1/refund",
    "create_payout": "/v1/payouts",
    "create_point_refund_intent": "/point/integration-api/devices/DEV1/refund",
}
"""The route of each operation."""

CREATED: dict[str, Any] = {"status": 201, "body": json.dumps({"id": "ORD1"})}
"""An accepted call."""

CASES: list[tuple[str, str, int, list[dict[str, Any]]]] = [
    ("overloaded", "create_order", 3, [{"status": 503}, {"status": 500}, CREATED]),
    ("connection_cut", "create_order", 3, [{"close": True}, CREATED]),
    ("timeout", "create_order", 2, [{"delay": 1.5, "status": 201}, CREATED]),
    ("gives_up", "create_order", 2, [{"status": 503}, {"status": 503}]),
    ("conflict", "create_order", 3, [{"status": 409}]),
    ("refund_without_body", "refund_order", 2, [{"status": 502}, CREATED]),
    ("payout_has_no_key", "create_payout", 3, [{"status": 503}, CREATED]),
    ("point_refund_has_no_key", "create_point_refund_intent", 3, [{"status": 504}, CREATED]),
    ("payout_once", "create_payout", 1, [{"status": 503}]),
]
"""Name, operation, attempts allowed and replies of every case."""


async def _call(client: MercadoPagoClient, operation: str) -> None:
    """Run one operation with fixed arguments.

    Args:
        client (MercadoPagoClient): The client.
        operation (str): A key of ``PATHS``.
    """
    if operation == "create_order":
        payment: OrderPayment = OrderPayment(
            amount="19.90", payment_method=OrderPaymentMethod(id="pix", type="bank_transfer")
        )
        body: OrderRequest = OrderRequest(
            type="online",
            total_amount="19.90",
            payer=OrderPayer(email="comprador@example.com"),
            transactions=OrderTransactions(payments=[payment]),
        )
        await client.create_order(body=body, x_idempotency_key=KEY)
    elif operation == "refund_order":
        await client.refund_order("ORD1", x_idempotency_key=KEY)
    elif operation == "create_payout":
        await client.create_payout(body=CreatePayoutBody(external_reference="P1"))
    else:
        await client.create_point_refund_intent("DEV1", body=CreatePointRefundIntentBody(payment_id=7))


async def _run(operation: str, attempts: int, replies: list[dict[str, Any]]) -> dict[str, Any]:
    """Run one case.

    Args:
        operation (str): The operation.
        attempts (int): The policy's ``max_attempts``.
        replies (list[dict[str, Any]]): What the server answers.

    Returns:
        dict[str, Any]: The status the call ended in, or ``None`` when it was
        accepted, and the requests received.
    """
    server: FakeHttp = FakeHttp({PATHS[operation]: replies})
    port: int = await server.start()
    http: HTTPClient = HTTPClient(
        base_url=f"http://127.0.0.1:{port}",
        timeout=0.5,
        retry_policy=RetryPolicy(max_attempts=attempts, backoff_initial_seconds=0.0),
    )
    refused: int | None = None
    try:
        await _call(MercadoPagoClient(http), operation)
    except httpx.HTTPStatusError as error:
        refused = error.response.status_code
    finally:
        await http.aclose()
        await server.stop()
    return {"refused": refused, "requests": server.requests[PATHS[operation]]}


def record_mercado_pago_retry() -> list[dict[str, Any]]:
    """Run every case.

    Returns:
        list[dict[str, Any]]: The cases, with what arrived.
    """
    return [
        {
            "name": name,
            "operation": operation,
            "path": PATHS[operation],
            "attempts": attempts,
            "replies": replies,
            **asyncio.run(_run(operation, attempts, [dict(reply) for reply in replies])),
        }
        for name, operation, attempts, replies in CASES
    ]
