"""Record the Python payment contract for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/payment.json``. Sections:

- ``enums``: every member and value of the canonical vocabularies.
- ``exceptions``: the response body of the refund exceptions.
- ``bodies``: what each schema accepts and refuses, and how it is dumped.
- ``rollouts``: the ``ValueError`` of a bad router configuration.
- ``buckets``: the slice of many references.
- ``routes``: the provider picked per percentage.
- ``calls``: router calls over two scripted providers, with what each
  provider received.
- ``confirmations``: ``confirm_pix_payment`` over every status and mismatch.

No request leaves the process: the providers are local objects.
"""

import asyncio
from datetime import datetime, timezone
from typing import Any

from pydantic import BaseModel, ValidationError

from tempest_fastapi_sdk.exceptions import (
    AppException,
    PixRefundExceedsBalanceException,
    PixRefundReferenceConflictException,
)
from tempest_fastapi_sdk.integrations.payment import (
    CardCharge,
    CardChargeRequest,
    PaymentStatusEnum,
    PayoutRequest,
    PayoutResult,
    PayoutStatusEnum,
    PixCharge,
    PixChargeRequest,
    PixConfirmationOutcomeEnum,
    PixEventTypeEnum,
    PixPayer,
    PixPaymentEvent,
    PixProviderRouter,
    PixRefund,
    PixRefundStatusEnum,
    confirm_pix_payment,
)
from tempest_fastapi_sdk.integrations.payment.routing import BUCKETS

ENUMS: tuple[type[Any], ...] = (
    PaymentStatusEnum,
    PixEventTypeEnum,
    PixRefundStatusEnum,
    PayoutStatusEnum,
    PixConfirmationOutcomeEnum,
)

SCHEMAS: dict[str, type[BaseModel]] = {
    schema.__name__: schema
    for schema in (PixPayer, PixChargeRequest, PixCharge, PixRefund, CardChargeRequest, CardCharge, PayoutRequest, PayoutResult)
}

ORDER: dict[str, Any] = {"amount_cents": 1990, "reference": " order-1042 "}
CHARGE: dict[str, Any] = {
    "provider": "openpix", "provider_charge_id": " ch_1 ", "reference": "order-1",
    "amount_cents": 1990, "status": "paid", "provider_status": "COMPLETED",
}
REFUND: dict[str, Any] = {
    "provider": "openpix", "provider_charge_id": "ch_1", "refund_reference": "r-1",
    "amount_cents": 40, "refunded_cents": 90, "status": "pending", "provider_status": "IN_PROCESSING",
}
CARD: dict[str, Any] = {**ORDER, "card_token": "tok_test", "payment_method_id": "visa"}
PAYOUT: dict[str, Any] = {
    "amount_cents": 500, "pix_key": " ana@example.com ", "pix_key_type": "email", "correlation_id": "w-1",
}

BODIES: list[tuple[str, Any]] = [
    ("PixPayer", {}),
    ("PixPayer", {"name": " Ana ", "tax_id": "123.456.789-09", "email": "a@b.co", "phone": None, "other": 1}),
    ("PixChargeRequest", ORDER),
    ("PixChargeRequest", {**ORDER, "description": "x", "payer": {"name": "Ana"}, "expires_in": "PT30M"}),
    ("PixChargeRequest", {"amount_cents": 0, "reference": "  "}),
    ("PixChargeRequest", {"amount_cents": -1, "reference": None}),
    ("PixChargeRequest", {"amount_cents": 19.9, "reference": "a"}),
    ("PixChargeRequest", {}),
    ("PixChargeRequest", []),
    *[
        ("PixChargeRequest", {"amount_cents": 1, "reference": "a", "expires_in": value})
        for value in (
            "00:30:00", 1800, 1.5, 0.1234567, 0, -5, True, "-P1DT2H", "P400D",
            "1 day, 02:03:04.5", "PT0.000001S", None, "x", "", "1800", [], {}, "30 minutes",
        )
    ],
    ("PixCharge", CHARGE),
    ("PixCharge", {
        **CHARGE, "currency": "USD", "br_code": "000201", "qr_code_base64": "aGk=",
        "qr_code_image_url": "https://qr.example.com/1.png", "end_to_end_id": "E1",
        "expires_at": "2026-01-02T03:04:05.678Z", "paid_at": "2026-01-02T03:04:05Z",
        "raw": {"paymentLinkUrl": " https://x ", "nested": {"value": 1.5}},
    }),
    ("PixCharge", {**CHARGE, "status": "COMPLETED"}),
    ("PixCharge", {"status": None}),
    ("PixRefund", REFUND),
    ("PixRefund", {**REFUND, "provider_refund_id": "rf_1", "end_to_end_id": "D1", "raw": {"a": 1}}),
    ("PixRefund", {**REFUND, "status": "CONFIRMED", "refunded_cents": "x"}),
    ("CardChargeRequest", CARD),
    ("CardChargeRequest", {**CARD, "installments": 3, "capture": False, "payer": {"email": "a@b.co"}}),
    ("CardChargeRequest", {"amount_cents": 0, "reference": "", "card_token": " ", "payment_method_id": "", "installments": 0}),
    ("CardCharge", CHARGE),
    ("CardCharge", {
        **CHARGE, "refunded_cents": 10, "status": "failed", "status_detail": "rejected_by_issuer",
        "payment_method_id": "master", "installments": 3, "installment_amount_cents": 700,
        "payer_total_cents": 2100,
    }),
    ("PayoutRequest", PAYOUT),
    ("PayoutRequest", {**PAYOUT, "amount_cents": 0, "pix_key": "", "pix_key_type": "iban", "correlation_id": ""}),
    ("PayoutResult", {"correlation_id": "w-1", "status": "pending", "provider": "openpix"}),
    ("PayoutResult", {"correlation_id": "w-1", "status": "refused", "provider": "openpix", "provider_status": "DENIED"}),
]

REFERENCES: list[str] = [*(f"order-{number}" for number in range(300)), "", "pedido-ção", "order-1042"]


class Provider:
    """A Pix provider that answers fixed charges and keeps its calls.

    Attributes:
        provider_name (str): The name the router registers.
        calls (list[list[Any]]): Every call received, with its arguments.
    """

    def __init__(self, provider_name: str) -> None:
        """Start with no call.

        Args:
            provider_name (str): The provider's name.
        """
        self.provider_name: str = provider_name
        self.calls: list[list[Any]] = []

    def _charge(self, charge_id: str, status: PaymentStatusEnum) -> PixCharge:
        """Build the answer to a call.

        Args:
            charge_id (str): The charge's id.
            status (PaymentStatusEnum): The state to report.

        Returns:
            PixCharge: The charge.
        """
        return PixCharge(
            provider=self.provider_name, provider_charge_id=charge_id, reference="order-1",
            amount_cents=100, status=status, provider_status=status.value.upper(),
        )

    async def create_pix_charge(self, request: PixChargeRequest) -> PixCharge:
        """Answer a pending charge.

        Args:
            request (PixChargeRequest): The request.

        Returns:
            PixCharge: The charge.
        """
        self.calls.append(["create_pix_charge", request.reference])
        return self._charge("c-1", PaymentStatusEnum.PENDING)

    async def get_pix_charge(self, charge_id: str) -> PixCharge:
        """Answer a paid charge.

        Args:
            charge_id (str): The charge's id.

        Returns:
            PixCharge: The charge.
        """
        self.calls.append(["get_pix_charge", charge_id])
        return self._charge(charge_id, PaymentStatusEnum.PAID)

    async def cancel_pix_charge(self, charge_id: str) -> PixCharge:
        """Answer a cancelled charge.

        Args:
            charge_id (str): The charge's id.

        Returns:
            PixCharge: The charge.
        """
        self.calls.append(["cancel_pix_charge", charge_id])
        return self._charge(charge_id, PaymentStatusEnum.CANCELLED)

    def parse_webhook(self, event: object) -> PixPaymentEvent:
        """Answer an unclassified event.

        Args:
            event (object): Ignored.

        Returns:
            PixPaymentEvent: The event.
        """
        return PixPaymentEvent(
            provider=self.provider_name, type=PixEventTypeEnum.UNKNOWN,
            provider_event_name="legacy.event", raw={"a": 1},
        )


class RefundProvider(Provider):
    """A :class:`Provider` that also refunds."""

    async def refund_pix_charge(
        self, charge_id: str, amount_cents: int | None = None, *, refund_reference: str
    ) -> PixRefund:
        """Answer a completed refund.

        Args:
            charge_id (str): The charge's id.
            amount_cents (int | None): What to refund.
            refund_reference (str): The refund's key.

        Returns:
            PixRefund: The refund.

        Raises:
            PixRefundExceedsBalanceException: Above 100 cents.
        """
        self.calls.append(["refund_pix_charge", charge_id, amount_cents, refund_reference])
        amount: int = 100 if amount_cents is None else amount_cents
        if amount > 100:
            raise PixRefundExceedsBalanceException(charge_id, requested_cents=amount_cents, refundable_cents=100)
        return PixRefund(
            provider=self.provider_name, provider_charge_id=charge_id, refund_reference=refund_reference,
            amount_cents=amount, refunded_cents=amount, status=PixRefundStatusEnum.COMPLETED, provider_status="CONFIRMED",
        )

    async def get_refunded_cents(self, charge_id: str) -> int:
        """Answer a fixed total.

        Args:
            charge_id (str): The charge's id.

        Returns:
            int: ``40``.
        """
        self.calls.append(["get_refunded_cents", charge_id])
        return 40


ROLLOUTS: list[dict[str, Any]] = [
    {"primary": "stripe"},
    {"primary": "openpix", "candidate": "it's", "candidate_percent": 10},
    {"primary": "openpix", "candidate": "legacy", "candidate_percent": 101},
    {"primary": "openpix", "candidate_percent": 10},
    {"primary": "openpix"},
    {"primary": "openpix", "candidate": "legacy", "candidate_percent": 100},
]

CALLS: list[list[Any]] = [
    ["create_pix_charge", "order-1"],
    ["create_pix_charge", "order-2"],
    ["get_pix_charge", "legacy", "c-9"],
    ["get_pix_charge", "stripe", "c-9"],
    ["cancel_pix_charge", "openpix", "c-9"],
    ["refund_pix_charge", "openpix", "c-1", 40, "r-1"],
    ["refund_pix_charge", "openpix", "c-1", None, "r-2"],
    ["refund_pix_charge", "openpix", "c-1", 500, "r-3"],
    ["refund_pix_charge", "legacy", "c-1", 40, "r-4"],
    ["refund_pix_charge", "stripe", "c-1", 40, "r-5"],
    ["get_refunded_cents", "openpix", "c-1"],
    ["get_refunded_cents", "legacy", "c-1"],
]


def _body(name: str, body: Any) -> Any:
    """Validate one body.

    Args:
        name (str): The schema's name.
        body (Any): The payload.

    Returns:
        Any: The JSON dump, or ``{"errors": [...]}``.
    """
    try:
        return SCHEMAS[name].model_validate(body).model_dump(mode="json")
    except ValidationError as error:
        return {"errors": error.errors(include_url=False)}


def _envelope(error: AppException) -> dict[str, Any]:
    """Read what an exception answers.

    Args:
        error (AppException): The exception.

    Returns:
        dict[str, Any]: Status, code, message, details and the example.
    """
    return {
        "status": error.status_code, "code": error.code, "message": error.message,
        "details": error.details, "example": type(error).details_example,
    }


def _rollout(options: dict[str, Any]) -> str | None:
    """Build a router from a configuration.

    Args:
        options (dict[str, Any]): The keyword arguments.

    Returns:
        str | None: The ``ValueError`` message, ``None`` when accepted.
    """
    try:
        PixProviderRouter([RefundProvider("openpix"), Provider("legacy")], **options)
    except ValueError as error:
        return str(error)
    return None


def _router(percent: int) -> PixProviderRouter:
    """Build a rollout of ``legacy`` over ``openpix``.

    Args:
        percent (int): The candidate's share.

    Returns:
        PixProviderRouter: The router.
    """
    return PixProviderRouter(
        [RefundProvider("openpix"), Provider("legacy")],
        primary="openpix", candidate="legacy", candidate_percent=percent,
    )


async def _calls() -> list[Any]:
    """Run every scripted router call.

    Returns:
        list[Any]: ``[call, outcome, what each provider received]``.
    """
    found: list[Any] = []
    for name, *arguments in CALLS:
        router: PixProviderRouter = _router(50)
        outcome: dict[str, Any]
        try:
            answer: Any
            if name == "create_pix_charge":
                answer = await router.create_pix_charge(PixChargeRequest(amount_cents=100, reference=arguments[0]))
            elif name == "refund_pix_charge":
                answer = await router.refund_pix_charge(*arguments[:-1], refund_reference=arguments[-1])
            else:
                answer = await getattr(router, name)(*arguments)
            outcome = {"ok": answer.model_dump(mode="json") if isinstance(answer, BaseModel) else answer}
        except AppException as error:
            outcome = {"app": _envelope(error)}
        except (KeyError, TypeError) as error:
            outcome = {type(error).__name__: error.args[0]}
        received: dict[str, Any] = {name: router.provider_for(name).calls for name in ("openpix", "legacy")}
        found.append([[name, *arguments], outcome, received])
    return found


async def _confirmations() -> list[Any]:
    """Confirm a charge for every status, reference and amount.

    Returns:
        list[Any]: ``[charge status, reference, amount, dump, paid]``.
    """
    found: list[Any] = []

    class Reader(Provider):
        """A provider that reports the status under test."""

        status: PaymentStatusEnum = PaymentStatusEnum.PAID

        async def get_pix_charge(self, charge_id: str) -> PixCharge:
            """Answer the charge.

            Args:
                charge_id (str): The charge's id.

            Returns:
                PixCharge: The charge.
            """
            return self._charge(charge_id, self.status).model_copy(
                update={"paid_at": datetime(2026, 1, 2, tzinfo=timezone.utc)}
            )

    reader: Reader = Reader("openpix")
    cases: list[tuple[PaymentStatusEnum, str, int]] = [
        *((status, "order-1", 100) for status in PaymentStatusEnum),
        (PaymentStatusEnum.PAID, "order-1", 99),
        (PaymentStatusEnum.PENDING, "order-1", 99),
        (PaymentStatusEnum.PAID, "order-2", 100),
        (PaymentStatusEnum.PENDING, "order-2", 99),
        (PaymentStatusEnum.PAID, " order-1 ", 100),
    ]
    for status, reference, amount in cases:
        reader.status = status
        result = await confirm_pix_payment(reader, "c-1", reference=reference, amount_cents=amount)
        found.append([status.value, reference, amount, result.model_dump(mode="json"), result.paid])
    return found


def record_payment() -> dict[str, Any]:
    """Record every section.

    Returns:
        dict[str, Any]: The fixture.
    """
    return {
        "enums": {enum.__name__: [member.value for member in enum] for enum in ENUMS},
        "exceptions": [
            _envelope(PixRefundExceedsBalanceException("ch_1", requested_cents=None, refundable_cents=0)),
            _envelope(PixRefundExceedsBalanceException("ch_1", requested_cents=20, refundable_cents=10)),
            _envelope(PixRefundReferenceConflictException("ch_1", refund_reference="r-1")),
        ],
        "bodies": [[name, body, _body(name, body)] for name, body in BODIES],
        "event": Provider("legacy").parse_webhook(None).model_dump(mode="json"),
        "rollouts": [[options, _rollout(options)] for options in ROLLOUTS],
        "bucket_count": BUCKETS,
        "buckets": [[reference, PixProviderRouter.bucket(reference)] for reference in REFERENCES],
        "routes": {
            str(percent): [
                _router(percent).select(PixChargeRequest(amount_cents=1, reference=reference)).provider_name
                for reference in REFERENCES
                if reference
            ]
            for percent in (0, 1, 10, 50, 99, 100)
        },
        "calls": asyncio.run(_calls()),
        "confirmations": asyncio.run(_confirmations()),
    }
