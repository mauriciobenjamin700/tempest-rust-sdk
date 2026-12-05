//! The 422 exceptions raised by pagination and filtering.

use crate::exceptions::{AppException, Details, ValidationException};

/// 422: `order_by` names a column the endpoint does not allow.
///
/// `allowed`, when given, is sent sorted, so the client sees the same list
/// whatever order the server declared it in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderByNotAllowedException {
    /// The rejected column.
    pub order_by: String,
    /// The columns the endpoint accepts.
    pub allowed: Option<Vec<String>>,
}

impl AppException for OrderByNotAllowedException {
    const STATUS_CODE: u16 = ValidationException::STATUS_CODE;
    const CODE: &'static str = "ORDER_BY_NOT_ALLOWED";
    const MESSAGE: &'static str = "Cannot order by this field";
    const FIELD: Option<&'static str> = Some("order_by");

    fn details(&self) -> Details {
        let mut details: Details = Details::new();
        details.insert("order_by".to_owned(), self.order_by.clone().into());
        if let Some(allowed) = &self.allowed {
            let mut sorted: Vec<String> = allowed.clone();
            sorted.sort();
            details.insert("allowed".to_owned(), sorted.into());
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
    field = "page_size"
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
    field = "filters"
)]
pub struct UnknownFilterKeyException {
    /// The unknown filter key, sent as `details.filter`.
    #[app_exception(rename = "filter")]
    pub filter_key: String,
}
