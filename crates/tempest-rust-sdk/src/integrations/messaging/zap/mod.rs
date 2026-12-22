//! zap-api: a self-hosted `WhatsApp` gateway.
//!
//! Port of `tempest_fastapi_sdk.integrations.messaging.zap`, behind the
//! `http` Cargo feature, the Python `http` extra the client needs.
//!
//! - **[`ZapClient`]** — every route of the gateway, built over
//!   [`zap_http_client`]. A send answers the outbox row, not a delivery.
//! - **The webhook** — [`webhook_verifier`] checks `x-zap-signature`; with
//!   `api`, [`ZapWebhookDelivery`] extracts a verified, typed delivery from an
//!   `Extension(ZapWebhookVerification)` (D15).

mod client;
mod http_client;
mod outcomes;
mod schemas;
mod webhooks;

pub use client::{DEFAULT_BASE_URL, ZapClient, ZapClientError};
pub use http_client::{ZAP_API_KEY_HEADER, ZapHttpClientOptions, zap_http_client};
pub use outcomes::{
    DEFAULT_ACCEPTED_SERVERS, REPLYABLE_OUTCOMES, ZapDeliveryResponseSchema,
    ZapInboundMessageResponseSchema, ZapInboundOutcomeEnum, ZapStatusOutcomeEnum,
    ZapWebhookOutcome, ZapWebhookResponseSchema, is_replyable,
};
pub use schemas::{
    AcceptedResponse, AcceptedResponseStatus, CheckNumberResponse, ErrorResponse, HistoryMessage,
    HistoryMessageDirection, HistoryResponse, QrResponse, ReactionRequest, ReadRequest,
    SendAudioBase64Request, SendAudioRequest, SendDocumentBase64Request, SendDocumentRequest,
    SendImageBase64Request, SendImageRequest, SendTextRequest, SendVideoBase64Request,
    SendVideoRequest, SessionStartResponse, SessionStatusResponse, SessionStatusResponseStatus,
    TypingRequest, TypingRequestState, UploadAudioForm, UploadDocumentForm, UploadImageForm,
    UploadVideoForm,
};
#[cfg(feature = "api")]
pub use webhooks::{INVALID_ZAP_SIGNATURE_MESSAGE, ZapWebhookVerification};
pub use webhooks::{
    ZAP_INBOUND_EVENT, ZAP_WEBHOOK_SIGNATURE_HEADER, ZAP_WEBHOOK_SIGNATURE_PREFIX,
    ZapInboundMediaTypeEnum, ZapInboundMessage, ZapJidServerEnum, ZapOutboundKindEnum,
    ZapStatusCallback, ZapWebhookContent, ZapWebhookDelivery, ZapWebhookEventEnum,
    is_forward_transition, webhook_verifier,
};
