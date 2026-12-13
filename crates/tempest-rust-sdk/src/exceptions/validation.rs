//! The 422 exceptions raised by pagination and filtering.

use crate::exceptions::{AppException, Details, ValidationException};

/// 422: `order_by` names a column the endpoint does not allow.
///
/// `allowed`, when given, is sent sorted, so the client sees the same list
/// whatever order the server declared it in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrderByNotAllowedException {
    /// The rejected column.
    pub order_by: String,
    /// The columns the endpoint accepts.
    pub allowed: Option<Vec<String>>,
    /// Why a column the listing could otherwise sort by was refused (for
    /// example `"nullable"` in `cursor_paginate`).
    pub reason: Option<String>,
}

impl AppException for OrderByNotAllowedException {
    const STATUS_CODE: u16 = ValidationException::STATUS_CODE;
    const CODE: &'static str = "ORDER_BY_NOT_ALLOWED";
    const MESSAGE: &'static str = "Cannot order by this field";
    const FIELD: Option<&'static str> = Some("order_by");
    const SUMMARY: &'static str =
        "Raised when ``order_by`` names a column the listing does not sort by.";

    fn details_example() -> Details {
        let mut details: Details = Details::new();
        details.insert("order_by".to_owned(), "hashed_password".into());
        details.insert("allowed".to_owned(), vec!["created_at", "name"].into());
        details
    }

    fn details(&self) -> Details {
        let mut details: Details = Details::new();
        details.insert("order_by".to_owned(), self.order_by.clone().into());
        if let Some(allowed) = &self.allowed {
            let mut sorted: Vec<String> = allowed.clone();
            sorted.sort();
            details.insert("allowed".to_owned(), sorted.into());
        }
        if let Some(reason) = &self.reason {
            details.insert("reason".to_owned(), reason.clone().into());
        }
        details
    }
}

impl std::fmt::Display for OrderByNotAllowedException {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(Self::MESSAGE)
    }
}

impl std::error::Error for OrderByNotAllowedException {}

impl axum::response::IntoResponse for OrderByNotAllowedException {
    fn into_response(self) -> axum::response::Response {
        crate::exceptions::AppError::from(self).into_response()
    }
}

/// 422: `page_size` is above the endpoint's maximum.
#[derive(Debug, Clone, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ValidationException,
    code = "PAGE_SIZE_TOO_LARGE",
    message = "Page size is above the allowed maximum",
    field = "page_size",
    summary = "Raised when a repository is asked for a page above its ceiling.",
    details_example = r#"{"page_size": 500, "max_page_size": 100}"#
)]
pub struct PageSizeTooLargeException {
    /// The requested page size.
    pub page_size: u64,
    /// The largest page size the endpoint allows.
    pub max_page_size: u64,
}

/// 422: a filter names a column the model does not have.
#[derive(Debug, Clone, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ValidationException,
    code = "UNKNOWN_FILTER_KEY",
    message = "Unknown filter field",
    field = "filters",
    summary = "Raised when a ``filters`` key names no column or no operator.",
    details_example = r#"{"filter": "usr_id"}"#
)]
pub struct UnknownFilterKeyException {
    /// The unknown filter key, sent as `details.filter`.
    #[app_exception(rename = "filter")]
    pub filter_key: String,
}

/// Longest rendering of a rejected value in
/// [`InvalidFilterValueException`]'s `details.value`.
///
/// Ported from `tempest_fastapi_sdk`'s `_VALUE_RENDER_CAP`.
pub const VALUE_RENDER_CAP: usize = 64;

/// 422: a filter value cannot express its operator.
///
/// `between` needs an ordered two-item `[lo, hi]` array. A value that does
/// not fit is refused before any statement runs, because dropping the
/// condition would widen the query instead of narrowing it.
/// `details.value` is Python's `repr()` of the value, cut at
/// [`VALUE_RENDER_CAP`] characters with a trailing `...`.
#[derive(Debug, Clone, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ValidationException,
    code = "INVALID_FILTER_VALUE",
    message = "Invalid filter value",
    field = "filters",
    summary = "Raised when a ``filters`` value cannot express its operator.",
    details_example = r#"{"filter": "created_at__between", "value": "[1]"}"#
)]
pub struct InvalidFilterValueException {
    /// The rejected key, suffix included, sent as `details.filter`.
    #[app_exception(rename = "filter")]
    pub filter_key: String,
    /// The bounded `repr()` of the rejected value.
    pub value: String,
}

impl InvalidFilterValueException {
    /// Build the refusal from the key and the value as the caller sent it.
    #[must_use]
    pub fn new(filter_key: &str, value: &serde_json::Value) -> Self {
        let rendered: String = crate::python::repr_value(value);
        let value: String = if rendered.chars().count() > VALUE_RENDER_CAP {
            let cut: String = rendered.chars().take(VALUE_RENDER_CAP).collect();
            format!("{cut}...")
        } else {
            rendered
        };
        Self {
            filter_key: filter_key.to_owned(),
            value,
        }
    }
}

/// 422: a push subscription names an endpoint delivery would refuse.
///
/// The Web Push dispatcher only contacts `https` endpoints that resolve to
/// public addresses (unless built with `allow_private_networks`), so an
/// endpoint inside the server's own network is refused at registration
/// instead of being stored and refused on every send. `details` is empty
/// on purpose: the address the host resolved to is what a caller probing
/// the internal network wants to learn.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ValidationException,
    code = "PUSH_ENDPOINT_NOT_PUBLIC",
    message = "Push endpoint must be a public https URL",
    field = "endpoint",
    summary = "Raised when a push subscription names an endpoint delivery would refuse."
)]
pub struct PushEndpointNotPublicException;
