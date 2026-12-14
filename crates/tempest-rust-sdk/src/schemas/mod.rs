//! Schema primitives: pagination, search, response mixins and validation.
//!
//! Port of `tempest_fastapi_sdk.schemas`. Every schema here serializes and
//! validates as the Python one does: same keys, same datetime format, same
//! Pydantic error items. The contract tests compare against fixtures
//! recorded from the Python SDK.

mod base;
mod cursor;
mod datetime;
mod errors;
pub mod input;
pub(crate) mod link_headers;
mod logs;
mod pagination;
mod response;
mod search;
mod validation;

pub use base::{BaseSchema, ToDictOptions, strip_whitespace};
pub use cursor::{InvalidCursorError, decode_cursor, encode_cursor};
pub use datetime::{format_utc, parse_utc, utc_datetime};
pub use errors::ErrorResponseSchema;
pub use input::{
    EmailStr, FromInput, InputKind, Schema, SchemaField, SchemaFields, parse_input, parse_query,
};
pub use link_headers::{LinkHeaderOptions, build_pagination_link_header};
pub use logs::{LogEntrySchema, LogFilesClearedSchema};
pub use pagination::{
    BasePaginationFilterSchema, BasePaginationSchema, CompactPaginationFilterSchema,
    CompactPaginationSchema, CursorPaginationConditions, CursorPaginationFilter,
    CursorPaginationFilterConfig, CursorPaginationFilterSchema, CursorPaginationSchema,
    DEFAULT_MAX_CURSOR_LIMIT, DEFAULT_MAX_PAGE_SIZE, DefaultCursorPaginationFilterConfig,
    DefaultPaginationFilterConfig, PaginationConditions, PaginationFilter, PaginationFilterConfig,
    SyncFilterSchema, SyncPaginationSchema,
};
pub use response::{
    ActiveFlagSchemaMixin, BaseResponseSchema, PrimaryKeySchemaMixin, TimestampSchemaMixin,
};
pub use search::{BaseSearchSchema, DEFAULT_MAX_SEARCH_TERM, DefaultSearchConfig, SearchConfig};
pub use tempest_rust_sdk_macros::Schema;
pub use validation::{Loc, Validate, ValidateError, ValidationErrorItem};

/// Pydantic constraints for hand-written [`Validate`] implementations.
///
/// Each returns the error item Pydantic would report, or `None` when the
/// value passes:
///
/// ```
/// use tempest_rust_sdk::schemas::constraints::{ge, validation_result};
/// use tempest_rust_sdk::{Validate, ValidateError};
///
/// struct Order {
///     quantity: i64,
/// }
///
/// impl Validate for Order {
///     fn validate(&self) -> Result<(), ValidateError> {
///         validation_result(ge("quantity", self.quantity, 1).into_iter().collect())
///     }
/// }
///
/// let Err(ValidateError::Fields(errors)) = (Order { quantity: 0 }).validate() else {
///     panic!("expected a field error");
/// };
/// assert_eq!(errors[0].msg, "Input should be greater than or equal to 1");
/// ```
pub mod constraints {
    pub use super::validation::{ge, le, max_length, min_length, validation_result};
}
