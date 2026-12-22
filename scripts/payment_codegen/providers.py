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
        secrets (frozenset[str]): ``Class.field`` of every credential, or
            ``*.field`` for a field that is one wherever it appears. ``Debug``
            hides them.
        public (frozenset[str]): Fields, written the same way, that look like
            a credential to :data:`SUSPECT` and are not.
    """

    name: str
    client: str
    modules: dict[str, str]
    nested: frozenset[str]
    secrets: frozenset[str]
    public: frozenset[str]


SUSPECT: re.Pattern[str] = re.compile(
    r"secret|token|passw|passphrase|authorization|cvv|security_code|credential|app_id"
    r"|code_verifier|card_number|pcks|certificate|private|api_key|webhook_key|signature"
)
"""The field names somebody has to classify as secret or public."""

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
            }
        ),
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
        secrets=frozenset(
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
                "*.card_number",
                "*.cvv",
                "CardDetails.number",
                "CardTokenRequest.security_code",
                "CreateOAuthTokenBody.code",
                "CreateOAuthTokenBody.code_verifier",
                "CreateWalletPayerTokenBody.code",
                "GetWalletAgreementResponse.validation_code",
            }
        ),
        public=frozenset({"*.token_type", "Card.security_code"}),
    ),
}
"""Every provider by name."""
