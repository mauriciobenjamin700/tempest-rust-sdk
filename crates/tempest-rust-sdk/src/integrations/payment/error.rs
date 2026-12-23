//! Why a call to a payment provider failed.

use std::fmt;

use crate::core::BoxError;
use crate::exceptions::{
    AppError, PixRefundExceedsBalanceException, PixRefundReferenceConflictException,
};

/// Why a call to a payment provider failed: the exceptions Python lets
/// propagate, as one closed type.
///
/// Turned into an [`AppError`], the refund exceptions keep their `409` and
/// everything else is a logged `500`, as an unhandled Python exception.
#[non_exhaustive]
pub enum PaymentError {
    /// An argument refused before the call, or a delivery or an answer that
    /// lacks what was asked for: Python's `ValueError`.
    Invalid(String),
    /// The provider answered a status that is not `2xx`:
    /// `httpx.HTTPStatusError`.
    Status {
        /// The HTTP status.
        status: u16,
        /// The URL that was requested.
        url: String,
        /// The response body, for the provider's error codes. Left out of
        /// `Display` and `Debug`, because it can carry the payer's data.
        body: String,
    },
    /// A refund asks for more than the charge has left.
    RefundExceedsBalance(PixRefundExceedsBalanceException),
    /// A refund reference was reused with another amount.
    RefundReferenceConflict(PixRefundReferenceConflictException),
    /// No provider with the stored name is registered in the
    /// [`PixProviderRouter`](super::PixProviderRouter): Python's `KeyError`.
    UnknownProvider(String),
    /// The provider of the charge does not implement
    /// [`PixRefundProvider`](super::PixRefundProvider): Python's `TypeError`.
    CannotRefund(String),
    /// Anything else (timeout, connection cut, a `2xx` whose body cannot be
    /// read): **the provider may have applied the call**. Look the operation
    /// up before sending it again, or it charges, refunds or pays twice.
    Failed(BoxError),
}

impl fmt::Display for PaymentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message)
            | Self::UnknownProvider(message)
            | Self::CannotRefund(message) => formatter.write_str(message),
            Self::Status { status, url, .. } => write!(formatter, "HTTP {status} from {url}"),
            Self::RefundExceedsBalance(error) => error.fmt(formatter),
            Self::RefundReferenceConflict(error) => error.fmt(formatter),
            Self::Failed(error) => write!(formatter, "payment provider call failed: {error}"),
        }
    }
}

impl fmt::Debug for PaymentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.debug_tuple("Invalid").field(message).finish(),
            Self::Status { status, url, .. } => formatter
                .debug_struct("Status")
                .field("status", status)
                .field("url", url)
                .finish_non_exhaustive(),
            Self::RefundExceedsBalance(error) => formatter
                .debug_tuple("RefundExceedsBalance")
                .field(error)
                .finish(),
            Self::RefundReferenceConflict(error) => formatter
                .debug_tuple("RefundReferenceConflict")
                .field(error)
                .finish(),
            Self::UnknownProvider(message) => formatter
                .debug_tuple("UnknownProvider")
                .field(message)
                .finish(),
            Self::CannotRefund(message) => formatter
                .debug_tuple("CannotRefund")
                .field(message)
                .finish(),
            Self::Failed(error) => formatter.debug_tuple("Failed").field(error).finish(),
        }
    }
}

impl std::error::Error for PaymentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::RefundExceedsBalance(error) => Some(error),
            Self::RefundReferenceConflict(error) => Some(error),
            Self::Failed(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<PixRefundExceedsBalanceException> for PaymentError {
    fn from(error: PixRefundExceedsBalanceException) -> Self {
        Self::RefundExceedsBalance(error)
    }
}

impl From<PixRefundReferenceConflictException> for PaymentError {
    fn from(error: PixRefundReferenceConflictException) -> Self {
        Self::RefundReferenceConflict(error)
    }
}

impl From<PaymentError> for AppError {
    fn from(error: PaymentError) -> Self {
        match error {
            PaymentError::RefundExceedsBalance(error) => error.into(),
            PaymentError::RefundReferenceConflict(error) => error.into(),
            other => {
                tracing::error!(error = %other, "payment provider call failed");
                Self::default()
            }
        }
    }
}

impl axum::response::IntoResponse for PaymentError {
    fn into_response(self) -> axum::response::Response {
        AppError::from(self).into_response()
    }
}
