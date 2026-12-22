//! The refund errors every `PixRefundProvider` answers alike: Python's
//! `exceptions.payment`.

use crate::exceptions::{AppException, Details};

/// 409: a refund asks for more than the charge has left.
///
/// "Left" is the charge's amount minus what
/// [`get_refunded_cents`](crate::integrations::payment::PixRefundProvider::get_refunded_cents)
/// counts, so a refund still in flight already reduces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixRefundExceedsBalanceException {
    /// The charge the refund was addressed to.
    pub charge_id: String,
    /// What was asked for; `None` for a full refund, sent as `null`.
    pub requested_cents: Option<i64>,
    /// What the charge had left.
    pub refundable_cents: i64,
}

impl AppException for PixRefundExceedsBalanceException {
    const STATUS_CODE: u16 = 409;
    const CODE: &'static str = "PIX_REFUND_EXCEEDS_BALANCE";
    const MESSAGE: &'static str = "The refund exceeds what is left of the charge";
    const SUMMARY: &'static str = "Raised when a refund asks for more than the charge has left.";

    fn details_example() -> Details {
        Self {
            charge_id: "ORD01JABCDEF".to_owned(),
            requested_cents: Some(2000),
            refundable_cents: 1500,
        }
        .details()
    }

    fn details(&self) -> Details {
        let mut details: Details = Details::new();
        details.insert("charge_id".to_owned(), self.charge_id.clone().into());
        details.insert("requested_cents".to_owned(), self.requested_cents.into());
        details.insert("refundable_cents".to_owned(), self.refundable_cents.into());
        details
    }
}

impl std::fmt::Display for PixRefundExceedsBalanceException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(Self::MESSAGE)
    }
}

impl std::error::Error for PixRefundExceedsBalanceException {}

impl axum::response::IntoResponse for PixRefundExceedsBalanceException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}

/// 409: a refund reference was reused for another amount.
///
/// The reference is the refund's idempotency key: the same reference with
/// the same amount answers the refund that already exists.
#[derive(Debug, Clone, PartialEq, Eq, crate::AppException)]
#[app_exception(
    status = 409,
    code = "PIX_REFUND_REFERENCE_CONFLICT",
    message = "The refund reference was already used for another amount",
    summary = "Raised when a refund reference is reused for a different refund.",
    details_example = r#"{"charge_id": "ORD01JABCDEF", "refund_reference": "ticket-42-refund"}"#
)]
pub struct PixRefundReferenceConflictException {
    /// The charge the refund was addressed to.
    pub charge_id: String,
    /// The reused reference.
    pub refund_reference: String,
}
