"""What the generator cannot read from the Python modules."""

import dataclasses
import re


@dataclasses.dataclass(frozen=True)
class Provider:
    """One payment provider.

    Attributes:
        name (str): The Python package and Rust module under
            ``integrations/payment``.
        client (str): The client class.
        modules (dict[str, str]): First meaningful segment of a route to the
            Rust file its operations go in, where the segment itself is not a
            good name.
        nested (frozenset[str]): First segments that say too little, so the
            second one names the file.
        secrets (frozenset[str]): ``Class.field`` of every credential and
            every piece of personal or card data, or ``*.field`` for a field
            that is one wherever it appears. ``Debug`` hides them.
        public (frozenset[str]): Fields, written the same way, that look like
            a credential to :data:`SUSPECT` and are not.
    """

    name: str
    client: str
    modules: dict[str, str]
    nested: frozenset[str]
    secrets: frozenset[str]
    public: frozenset[str]


_OPENPIX_PERSONAL: frozenset[str] = frozenset(
    {
        "*.name",
        "*.official_name",
        "*.trade_name",
        "*.name_friendly",
        "*.first_name",
        "*.last_name",
        "*.account_name",
        "*.merchant_name",
        "*.email",
        "*.notify_email",
        "*.notify_phone",
        "*.phone",
        "*.phone_number",
        "*.tax_id",
        "*.beneficiary_tax_id",
        "*.cpf",
        "*.cnpj",
        "*.municipal_subscription",
        "*.address",
        "*.street",
        "*.number",
        "*.complement",
        "*.neighborhood",
        "*.zipcode",
        "*.city",
        "*.merchant_city",
        "*.state",
        "*.coordinates",
    }
)
"""What identifies a person or a company."""

_OPENPIX_BANK: frozenset[str] = frozenset(
    {
        "*.account",
        "*.branch",
        "*.pix_key",
        "*.from_pix_key",
        "*.to_pix_key",
        "*.destination_alias",
        "*.key",
        "*.subaccount",
        "*.destination_wallet_address",
        "*.barcode",
        "*.boleto_barcode",
        "*.boleto_digitable",
        "*.digitable",
        "*.br_code",
        "*.qr_code",
        "*.qr_code_image",
        "*.emv",
        "*.image_base64",
        "*.payment_link_url",
    }
)
"""Accounts, Pix keys and what pays or opens a charge."""

_OPENPIX_FREE_FORM: frozenset[str] = frozenset(
    {
        "*.comment",
        "*.info_pagador",
        "*.pix_message",
        "*.description",
        "*.details",
        "*.report_details",
        "*.reference_label",
        "*.additional_info",
        "*.addtional_info",
        "*.additional_information",
        "*.metadata",
        "*.customer",
        "*.file_name",
    }
)
"""Untyped objects and text a person wrote: nobody can say what they hold."""

SUSPECT: re.Pattern[str] = re.compile(
    r"secret|token|passw|passphrase|authorization|cvv|security_code|credential|app_id"
    r"|code_verifier|card_number|pcks|certificate|private|api_key|webhook_key|signature"
)
"""The field names somebody has to classify as secret or public."""

_MERCADO_PAGO_CREDENTIALS: frozenset[str] = frozenset(
    {
        "*.access_token",
        "*.refresh_token",
        "*.client_secret",
        "*.client_token",
        "*.payer_token",
        "*.type_token",
        "*.token",
        "*.card_token_id",
        "*.card_token_id_secondary",
        "*.wallet_id",
        "*.verification_code",
        "*.agreement_uri",
        "*.approval_uri",
        "*.download_url",
        "*.ticket_url",
        "*.coupon",
        "*.username",
        "CardToken.id",
        "CreateOAuthTokenBody.code",
        "CreateOAuthTokenBody.code_verifier",
        "CreateWalletPayerTokenBody.code",
        "GetWalletAgreementResponse.validation_code",
        "WebhookSignatureHeader.v1",
    }
)
"""What authorizes something, links that open without a login included."""

_MERCADO_PAGO_PERSONAL: frozenset[str] = frozenset(
    {
        "*.card_number",
        "*.cvv",
        "*.expiration_month",
        "*.expiration_year",
        "*.expiry_month",
        "*.expiry_year",
        "*.first_six_digits",
        "*.last_four_digits",
        "*.last_four",
        "*.cardholder_name",
        "CardTokenRequest.security_code",
        "CardCardholder.name",
        "CardTokenCardholder.name",
        "CardTokenRequestCardholder.name",
        "UpdateCardRequestCardholder.name",
        "*.account_number",
        "*.routing_number",
        "*.number",
        "*.identification",
        "*.phone",
        "*.email",
        "*.payer_email",
        "*.secure_email",
        "*.notification_email_list",
        "*.first_name",
        "*.last_name",
        "*.surname",
        "*.nickname",
        "*.corporate_name",
        "*.city_tax_id",
        "*.state_tax_id",
        "*.ip_address",
        "*.address",
        "*.receiver_address",
        "*.street_name",
        "*.street_number",
        "*.zip_code",
        "*.neighborhood",
        "*.complement",
        "PreferencePayer.name",
    }
)
"""Card data and what identifies a person."""

_MERCADO_PAGO_FREE_FORM: frozenset[str] = frozenset(
    {
        "*.beneficiary",
        "*.disbursements",
        "*.documentation",
        "*.dte_data",
        "*.metadata",
        "*.payouts",
        "*.receiver",
        "*.shipments",
        "*.shipping",
        "CaptureOrderResponse.transactions",
        "ChargebackSearchResponse.results",
        "ClaimMessage.message",
        "CreateAdvancedPaymentResponse.payments",
        "CreateMerchantOrderResponse.payments",
        "ErrorCause.data",
        "GetAdvancedPaymentResponse.payments",
        "GetChargebackResponse.payments",
        "GetMerchantOrderResponse.payments",
        "RefundOrderResponse.transactions",
        "SearchMerchantOrdersResponse.payments",
        "SendMessageRequest.message",
        "UpdateAdvancedPaymentResponse.payments",
        "ValidateWalletCouponResponse.detail",
        "WebhookEvent.data",
    }
)
"""Untyped objects and text a person wrote: nobody can say what they hold."""

PROVIDERS: dict[str, Provider] = {
    "openpix": Provider(
        name="openpix",
        client="OpenPixClient",
        modules={
            "image": "charge",
            "openpix": "charge",
            "limits": "account",
            "statement": "account",
            "company": "account",
            "boleto": "boleto_transaction",
            "decode": "payment",
            "psp": "payment",
            "receipt": "payment",
            "kyc": "kyc_validation",
        },
        nested=frozenset(),
        secrets=frozenset(
            {
                "*.app_id",
                "*.authorization",
                "*.client_secret",
                "UploadInvoiceIntegrationCertificateBody.pcks12",
                "UploadInvoiceIntegrationCertificateBody.passphrase",
                "*.url",
                "*.link_onboarding",
            }
        )
        | _OPENPIX_PERSONAL
        | _OPENPIX_BANK
        | _OPENPIX_FREE_FORM,
        public=frozenset(
            {
                "PixKeyTokens.tokens",
                "PixKeyTokens.max_tokens",
                "PixKeyTokens.tokens_after_refresh",
                "TokenBucketLog.tokens",
                "TokenBucketLog.tokens_before",
                "TokenBucketLog.tokens_after",
            }
        ),
    ),
    "mercado_pago": Provider(
        name="mercado_pago",
        client="MercadoPagoClient",
        modules={
            "checkout": "preferences",
            "post-purchase": "claims",
            "preapproval": "subscriptions",
            "preapproval_plan": "subscription_plans",
            "authorized_payments": "subscriptions",
            "instore": "pos",
            "users": "stores",
        },
        nested=frozenset({"account"}),
        secrets=_MERCADO_PAGO_CREDENTIALS | _MERCADO_PAGO_PERSONAL | _MERCADO_PAGO_FREE_FORM,
        public=frozenset({"*.token_type", "Card.security_code"}),
    ),
}
"""Every provider by name."""
