"""Which writes a payment client may send again after a failure.

A repeated ``GET`` or ``DELETE`` changes nothing more. Any other operation is
in exactly one of the three tables of its provider, with the reason, and
:func:`check_writes` refuses to generate a client otherwise: an operation the
provider adds needs a decision first.

The rule: a write is sent again only when the provider documents that it
answers the first result, when it sets a state that repeating does not change,
or when it only reads. Everything else is sent once, moving money or not. When
in doubt, once: the caller can always repeat it, and cannot undo it.
"""

import dataclasses

from payment_codegen.text import UnknownConstructError


@dataclasses.dataclass(frozen=True)
class Key:
    """What a call must carry for the provider to recognize a repetition.

    Attributes:
        place (str): ``query``, ``header``, ``form`` or ``body``.
        name (str): The name in the request.
        value (str): The only value that counts; empty for any that is not.
        reason (str): What the provider documents.
    """

    place: str
    name: str
    value: str
    reason: str


@dataclasses.dataclass(frozen=True)
class Writes:
    """The writes of one provider, each table by method name.

    Attributes:
        once (dict[str, str]): Sent a single time, and why.
        keyed (dict[str, Key]): Sent again only when the key is there.
        repeatable (dict[str, str]): Sent again as Python does, and why.
    """

    once: dict[str, str]
    keyed: dict[str, Key]
    repeatable: dict[str, str]


STATE: str = "sets a state: repeating ends in the same one"
READS: str = "only reads"
CREATES: str = "creates another one each time"
MOVES: str = "moves money, and no document says a repetition is recognized"
SINGLE_USE: str = "takes a value that works once"

_MERCADO_PAGO_KEY: Key = Key("header", "X-Idempotency-Key", "", "the same key answers the first result")
"""Measured by the Python SDK on the order create (2026-10-10)."""

WRITES: dict[str, Writes] = {
    "openpix": Writes(
        once={
            "duplicate_account": CREATES,
            "withdraw_from_account": MOVES,
            "create_application": CREATES,
            "refund_charge": f"{MOVES}; the correlationID was not measured",
            "create_customer": CREATES,
            "upload_dispute_evidence": CREATES,
            "create_funds_recovery": "one per transaction: a repetition is refused and hides the first answer",
            "create_installment_cobr": MOVES,
            "retry_installment_cobr": MOVES,
            "create_invoice": CREATES,
            "test_invoice_integration": "issues an invoice",
            "create_partner_application": CREATES,
            "create_partner_company": CREATES,
            "create_payment": f"{MOVES}; the correlationID is only called unique",
            "approve_payment": MOVES,
            "create_pix_key": CREATES,
            "create_static_qr_code": CREATES,
            "create_refund": f"{MOVES}; the correlationID is only called unique",
            "approve_stablecoin_deposit": f"{MOVES}; a repetition is refused and hides the first answer",
            "create_subaccount": CREATES,
            "transfer_between_subaccounts": MOVES,
            "credit_subaccount": MOVES,
            "debit_subaccount": MOVES,
            "withdraw_from_subaccount": MOVES,
            "create_subscription": MOVES,
            "create_transfer": MOVES,
            "create_webhook": CREATES,
        },
        keyed={
            "create_anticipation_beneficiary": Key(
                "query", "return_existing", "true", "documented to answer the existing beneficiary"
            ),
            "create_charge": Key("query", "return_existing", "true", "documented to answer the existing charge"),
            "upload_file": Key("form", "correlationID", "", "documented as safe to retry"),
            "create_stablecoin_deposit": Key("body", "correlationId", "", "documented as the idempotency key"),
            "create_stablecoin_payout": Key("body", "correlationId", "", "documented as the idempotency key"),
        },
        repeatable={
            "sync_anticipation_balances": "sets absolute amounts",
            "activate_anticipation_beneficiary": STATE,
            "deactivate_anticipation_beneficiary": STATE,
            "approve_anticipation": "documented as idempotent",
            "reject_anticipation": "documented as idempotent",
            "validate_boleto": READS,
            "create_cashback_fidelity": "documented to answer the pending cashback",
            "update_charge": STATE,
            "update_customer": STATE,
            "decode_emv": READS,
            "cancel_funds_recovery": STATE,
            "upsert_invoice_integration": STATE,
            "update_invoice_integration_tax_fields": STATE,
            "set_invoice_integration_status": STATE,
            "upload_invoice_integration_certificate": STATE,
            "cancel_invoice": STATE,
            "create_kyc_validation": "documented as idempotent by correlationID, which is required",
            "create_kyc_onboarding": "documented as idempotent by correlationID, or by the CNPJ without one",
            "check_pix_key": READS,
            "set_default_pix_key": STATE,
            "create_stablecoin_subaccount": "documented as idempotent by accountRegisterId, which is required",
            "cancel_subscription": STATE,
            "update_subscription_value": STATE,
        },
    ),
    "mercado_pago": Writes(
        once={
            "create_preference": CREATES,
            "confirm_cashout_qr": MOVES,
            "create_merchant_order": CREATES,
            "create_o_auth_token": SINGLE_USE,
            "create_point_payment_intent": f"{MOVES}: the key it documents is not an argument",
            "create_point_refund_intent": MOVES,
            "create_pos": CREATES,
            "upload_shipping_evidence": CREATES,
            "request_claim_mediation": "not documented what a repetition does",
            "send_claim_message": CREATES,
            "attach_claim_file": CREATES,
            "create_subscription": MOVES,
            "create_subscription_plan": CREATES,
            "update_subscription": f"{SINGLE_USE}: the card token",
            "create_terminal_action": "prints again",
            "create_store": CREATES,
            "create_release_report": CREATES,
            "create_release_report_config": CREATES,
            "create_settlement_report": CREATES,
            "create_settlement_report_config": CREATES,
            "update_advanced_payment": f"{MOVES}: it captures",
            "create_disbursement_refund": MOVES,
            "update_advanced_payment_release_date": "releases money, and its body is not documented",
            "create_disbursement_refunds": MOVES,
            "create_card_token": CREATES,
            "update_chargeback": CREATES,
            "create_customer": CREATES,
            "create_customer_address": CREATES,
            "save_card": SINGLE_USE,
            "create_payout": MOVES,
            "process_transaction_intent": MOVES,
            "create_wallet_agreement": CREATES,
            "create_wallet_payer_token": SINGLE_USE,
            "create_wallet_discount": CREATES,
        },
        keyed=dict.fromkeys(
            (
                "create_advanced_payment",
                "create_order",
                "cancel_order",
                "capture_order",
                "process_order",
                "refund_order",
                "add_order_transaction",
                "update_order_transaction",
            ),
            _MERCADO_PAGO_KEY,
        ),
        repeatable={
            "update_preference": STATE,
            "put_checkout_preferences_by_id_expire": STATE,
            "create_qr_integrator_config": STATE,
            "update_merchant_order": STATE,
            "update_pos": STATE,
            "update_subscription_plan": STATE,
            "cancel_terminal_action": STATE,
            "update_terminal_operation_mode": STATE,
            "update_store": STATE,
            "update_release_report_config": STATE,
            "enable_release_report_schedule": STATE,
            "update_settlement_report_config": STATE,
            "enable_settlement_report_schedule": STATE,
            "update_customer_address": STATE,
            "update_card": STATE,
            "update_customer": STATE,
            "cancel_payout_transaction": STATE,
            "validate_wallet_coupon": READS,
        },
    ),
}
"""The writes of every provider by name."""


def check_writes(provider: str, methods: dict[str, str]) -> Writes:
    """Take the tables of a provider, if they cover its operations.

    Args:
        provider (str): The provider.
        methods (dict[str, str]): Every operation and its HTTP method.

    Returns:
        Writes: The tables.

    Raises:
        UnknownConstructError: When a write is in no table or in two, or a
            table names something that is not a write.
    """
    writes: Writes = WRITES[provider]
    named: list[str] = [*writes.once, *writes.keyed, *writes.repeatable]
    twice: set[str] = {name for name in named if named.count(name) > 1}
    expected: set[str] = {
        name for name, method in methods.items() if method not in ("GET", "HEAD", "DELETE")
    }
    if twice or set(named) != expected:
        raise UnknownConstructError(
            f"{provider}: writes to classify {sorted(expected - set(named))},"
            f" unknown {sorted(set(named) - expected)}, in two tables {sorted(twice)}"
        )
    return writes
