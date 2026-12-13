//! Pagination: request filters and response envelopes.
//!
//! Python customizes a filter per subclass with class variables
//! (`orderable_columns`, `max_page_size`). Here those become associated
//! constants of a config type, passed to `validate_with`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::exceptions::{AppError, OrderByNotAllowedException};
use crate::schemas::base::{BaseSchema, ToDictOptions, strip_whitespace};
use crate::schemas::datetime::utc_datetime;
use crate::schemas::validation::{
    Validate, ValidateError, ValidationErrorItem, ge, le, validation_result,
};

/// Default ceiling on `page_size`.
///
/// Without one, a single request reads the whole table and pays for mapping
/// every row on the way out.
pub const DEFAULT_MAX_PAGE_SIZE: i64 = 100;

/// Default ceiling on a cursor filter's `limit`.
pub const DEFAULT_MAX_CURSOR_LIMIT: i64 = 500;

/// Ceiling on [`SyncFilterSchema::limit`]. Fixed, as in Python.
const SYNC_MAX_LIMIT: i64 = 500;

/// Per-endpoint settings of an offset pagination filter.
///
/// ```
/// use tempest_rust_sdk::PaginationFilterConfig;
///
/// struct ProductPagination;
///
/// impl PaginationFilterConfig for ProductPagination {
///     const ORDERABLE_COLUMNS: Option<&'static [&'static str]> = Some(&["name", "created_at"]);
///     const MAX_PAGE_SIZE: Option<i64> = Some(50);
/// }
/// ```
pub trait PaginationFilterConfig {
    /// Columns `order_by` may name. `None` accepts any column.
    const ORDERABLE_COLUMNS: Option<&'static [&'static str]> = None;
    /// Largest `page_size` accepted. `None` removes the ceiling.
    const MAX_PAGE_SIZE: Option<i64> = Some(DEFAULT_MAX_PAGE_SIZE);
}

/// The Python defaults: any column, `page_size` up to 100.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DefaultPaginationFilterConfig;

impl PaginationFilterConfig for DefaultPaginationFilterConfig {}

/// Per-endpoint settings of a cursor pagination filter.
pub trait CursorPaginationFilterConfig {
    /// Columns `order_by` may name. `None` accepts any column.
    const ORDERABLE_COLUMNS: Option<&'static [&'static str]> = None;
    /// Largest `limit` accepted. `None` removes the ceiling.
    const MAX_LIMIT: Option<i64> = Some(DEFAULT_MAX_CURSOR_LIMIT);
}

/// The Python defaults: any column, `limit` up to 500.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DefaultCursorPaginationFilterConfig;

impl CursorPaginationFilterConfig for DefaultCursorPaginationFilterConfig {}

/// The `order_by` check shared by both filter kinds.
///
/// # Errors
///
/// [`ValidateError::App`] with [`OrderByNotAllowedException`] when
/// `allowed` is set and does not hold `order_by`.
fn check_order_by(order_by: &str, allowed: Option<&[&str]>) -> Result<(), ValidateError> {
    match allowed {
        Some(columns) if !columns.contains(&order_by) => Err(ValidateError::from(AppError::from(
            OrderByNotAllowedException {
                order_by: order_by.to_owned(),
                allowed: Some(columns.iter().map(|column| (*column).to_owned()).collect()),
                reason: None,
            },
        ))),
        _ => Ok(()),
    }
}

/// The page and page-size checks shared by the offset filters.
///
/// # Errors
///
/// [`ValidateError::Fields`] for a page or page size out of bounds, or
/// [`ValidateError::App`] for a forbidden `order_by`.
fn validate_offset<C: PaginationFilterConfig>(
    page: i64,
    page_size: i64,
    page_size_loc: &str,
    order_by: Option<&str>,
) -> Result<(), ValidateError> {
    let mut errors: Vec<ValidationErrorItem> = Vec::new();
    errors.extend(ge("page", page, 1));
    errors
        .extend(ge(page_size_loc, page_size, 1).or_else(|| {
            C::MAX_PAGE_SIZE.and_then(|ceiling| le(page_size_loc, page_size, ceiling))
        }));
    if let Some(order_by) = order_by {
        check_order_by(order_by, C::ORDERABLE_COLUMNS)?;
    }
    validation_result(errors)
}

/// The arguments an offset filter hands to the repository's `paginate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaginationConditions {
    /// The page to read, 1-indexed.
    pub page: i64,
    /// Items per page.
    pub page_size: i64,
    /// Column to order by. `None` uses the repository default.
    pub order_by: Option<String>,
    /// Whether to order ascending.
    pub ascending: bool,
}

/// A request schema that carries offset pagination.
///
/// Port of the Python methods every pagination filter inherits. A filter of
/// your own embeds [`BasePaginationFilterSchema`] with `#[serde(flatten)]`
/// and implements the one required method:
///
/// ```
/// use serde::{Deserialize, Serialize};
/// use tempest_rust_sdk::{BasePaginationFilterSchema, PaginationConditions, PaginationFilter};
///
/// #[derive(Serialize, Deserialize)]
/// struct ProductFilterSchema {
///     #[serde(flatten)]
///     pagination: BasePaginationFilterSchema,
///     category: Option<String>,
/// }
///
/// impl PaginationFilter for ProductFilterSchema {
///     fn get_pagination_conditions(&self) -> PaginationConditions {
///         self.pagination.get_pagination_conditions()
///     }
/// }
///
/// let filter: ProductFilterSchema =
///     serde_json::from_str(r#"{"page": 2, "category": "books"}"#).unwrap();
/// assert_eq!(filter.get_pagination_conditions().page, 2);
/// assert_eq!(serde_json::Value::Object(filter.get_conditions()), serde_json::json!({"category": "books"}));
/// ```
pub trait PaginationFilter: Serialize {
    /// Keys that hold pagination and never become a filter.
    const PAGINATION_FIELDS: &'static [&'static str] =
        &["page", "page_size", "order_by", "ascending"];

    /// The pagination arguments.
    fn get_pagination_conditions(&self) -> PaginationConditions;

    /// Every other non-null field: the filters for the repository.
    fn get_conditions(&self) -> Map<String, Value> {
        self.to_dict(&ToDictOptions {
            exclude: Self::PAGINATION_FIELDS
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
            ..Default::default()
        })
    }
}

/// Default of `page`.
const fn default_page() -> i64 {
    1
}

/// Default of `page_size` and of a cursor filter's `limit`.
const fn default_page_size() -> i64 {
    20
}

/// Default `true`, for serde.
const fn default_true() -> bool {
    true
}

/// Query parameters of an offset-paginated listing.
///
/// `order_by` is stripped, and an empty value means "repository default".
/// [`Validate`] applies [`DefaultPaginationFilterConfig`]; for other
/// limits, call [`validate_with`](Self::validate_with).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasePaginationFilterSchema {
    /// The page to read, 1-indexed.
    #[serde(default = "default_page")]
    pub page: i64,
    /// Items per page.
    #[serde(default = "default_page_size")]
    pub page_size: i64,
    /// Column to order by. `None` uses the repository default
    /// (`created_at` descending).
    #[serde(default, deserialize_with = "strip_whitespace::option_empty_as_none")]
    pub order_by: Option<String>,
    /// Whether to order ascending.
    #[serde(default = "default_true")]
    pub ascending: bool,
    /// Filter by active status. `None` returns both.
    #[serde(default)]
    pub is_active: Option<bool>,
}

impl Default for BasePaginationFilterSchema {
    fn default() -> Self {
        Self {
            page: default_page(),
            page_size: default_page_size(),
            order_by: None,
            ascending: true,
            is_active: None,
        }
    }
}

impl BasePaginationFilterSchema {
    /// Validate against an endpoint's [`PaginationFilterConfig`].
    ///
    /// # Errors
    ///
    /// [`ValidateError::Fields`] for `page` or `page_size` out of bounds,
    /// [`ValidateError::App`] for a forbidden `order_by`.
    pub fn validate_with<C: PaginationFilterConfig>(&self) -> Result<(), ValidateError> {
        validate_offset::<C>(
            self.page,
            self.page_size,
            "page_size",
            self.order_by.as_deref(),
        )
    }
}

impl Validate for BasePaginationFilterSchema {
    fn validate(&self) -> Result<(), ValidateError> {
        self.validate_with::<DefaultPaginationFilterConfig>()
    }
}

impl PaginationFilter for BasePaginationFilterSchema {
    fn get_pagination_conditions(&self) -> PaginationConditions {
        PaginationConditions {
            page: self.page,
            page_size: self.page_size,
            order_by: self.order_by.clone(),
            ascending: self.ascending,
        }
    }
}

/// [`BasePaginationFilterSchema`] that reads the page size from `size`.
///
/// `page_size` is accepted too, and validation errors point at `size`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactPaginationFilterSchema {
    /// The page to read, 1-indexed.
    #[serde(default = "default_page")]
    pub page: i64,
    /// Items per page, sent as `size`.
    #[serde(
        default = "default_page_size",
        rename(deserialize = "size"),
        alias = "page_size"
    )]
    pub page_size: i64,
    /// Column to order by. `None` uses the repository default.
    #[serde(default, deserialize_with = "strip_whitespace::option_empty_as_none")]
    pub order_by: Option<String>,
    /// Whether to order ascending.
    #[serde(default = "default_true")]
    pub ascending: bool,
    /// Filter by active status. `None` returns both.
    #[serde(default)]
    pub is_active: Option<bool>,
}

impl Default for CompactPaginationFilterSchema {
    fn default() -> Self {
        Self {
            page: default_page(),
            page_size: default_page_size(),
            order_by: None,
            ascending: true,
            is_active: None,
        }
    }
}

impl CompactPaginationFilterSchema {
    /// Validate against an endpoint's [`PaginationFilterConfig`].
    ///
    /// # Errors
    ///
    /// As [`BasePaginationFilterSchema::validate_with`], with `size` as the
    /// error location of the page size.
    pub fn validate_with<C: PaginationFilterConfig>(&self) -> Result<(), ValidateError> {
        validate_offset::<C>(self.page, self.page_size, "size", self.order_by.as_deref())
    }
}

impl Validate for CompactPaginationFilterSchema {
    fn validate(&self) -> Result<(), ValidateError> {
        self.validate_with::<DefaultPaginationFilterConfig>()
    }
}

impl PaginationFilter for CompactPaginationFilterSchema {
    fn get_pagination_conditions(&self) -> PaginationConditions {
        PaginationConditions {
            page: self.page,
            page_size: self.page_size,
            order_by: self.order_by.clone(),
            ascending: self.ascending,
        }
    }
}

/// One page of an offset-paginated listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasePaginationSchema<T> {
    /// The items on this page.
    #[serde(default = "Vec::new")]
    pub items: Vec<T>,
    /// Items across every page.
    pub total: i64,
    /// This page, 1-indexed.
    pub page: i64,
    /// Items per page.
    pub page_size: i64,
    /// Number of pages.
    pub pages: i64,
}

/// [`BasePaginationSchema`] that sends the page size as `size`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactPaginationSchema<T> {
    /// The items on this page.
    #[serde(default = "Vec::new")]
    pub items: Vec<T>,
    /// Items across every page.
    pub total: i64,
    /// This page, 1-indexed.
    pub page: i64,
    /// Items per page, sent as `size`.
    #[serde(rename = "size", alias = "page_size")]
    pub page_size: i64,
    /// Number of pages.
    pub pages: i64,
}

/// The arguments a cursor filter hands to the repository's
/// `cursor_paginate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorPaginationConditions {
    /// The opaque cursor of the previous page. `None` starts over.
    pub cursor: Option<String>,
    /// Items per page.
    pub limit: i64,
    /// Column to order by.
    pub order_by: String,
    /// Whether to order ascending.
    pub ascending: bool,
}

/// A request schema that carries cursor pagination.
///
/// The cursor counterpart of [`PaginationFilter`].
pub trait CursorPaginationFilter: Serialize {
    /// Keys that hold pagination and never become a filter.
    const PAGINATION_FIELDS: &'static [&'static str] =
        &["cursor", "limit", "order_by", "ascending"];

    /// The pagination arguments.
    fn get_pagination_conditions(&self) -> CursorPaginationConditions;

    /// Every other non-null field: the filters for the repository.
    fn get_conditions(&self) -> Map<String, Value> {
        self.to_dict(&ToDictOptions {
            exclude: Self::PAGINATION_FIELDS
                .iter()
                .map(|key| (*key).to_owned())
                .collect(),
            ..Default::default()
        })
    }
}

/// Default of a cursor filter's `order_by`.
fn default_cursor_order_by() -> String {
    "created_at".to_owned()
}

/// Query parameters of a cursor-paginated listing.
///
/// Newest first by default (`ascending: false`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorPaginationFilterSchema {
    /// The opaque cursor of the previous page. `None` starts over.
    #[serde(default, deserialize_with = "strip_whitespace::option")]
    pub cursor: Option<String>,
    /// Items per page.
    #[serde(default = "default_page_size")]
    pub limit: i64,
    /// Column to order by.
    #[serde(
        default = "default_cursor_order_by",
        deserialize_with = "strip_whitespace::string"
    )]
    pub order_by: String,
    /// Whether to order ascending.
    #[serde(default)]
    pub ascending: bool,
}

impl Default for CursorPaginationFilterSchema {
    fn default() -> Self {
        Self {
            cursor: None,
            limit: default_page_size(),
            order_by: default_cursor_order_by(),
            ascending: false,
        }
    }
}

impl CursorPaginationFilterSchema {
    /// Validate against an endpoint's [`CursorPaginationFilterConfig`].
    ///
    /// # Errors
    ///
    /// [`ValidateError::Fields`] for `limit` out of bounds,
    /// [`ValidateError::App`] for a forbidden `order_by`.
    pub fn validate_with<C: CursorPaginationFilterConfig>(&self) -> Result<(), ValidateError> {
        let mut errors: Vec<ValidationErrorItem> = Vec::new();
        errors.extend(
            ge("limit", self.limit, 1)
                .or_else(|| C::MAX_LIMIT.and_then(|ceiling| le("limit", self.limit, ceiling))),
        );
        check_order_by(&self.order_by, C::ORDERABLE_COLUMNS)?;
        validation_result(errors)
    }
}

impl Validate for CursorPaginationFilterSchema {
    fn validate(&self) -> Result<(), ValidateError> {
        self.validate_with::<DefaultCursorPaginationFilterConfig>()
    }
}

impl CursorPaginationFilter for CursorPaginationFilterSchema {
    fn get_pagination_conditions(&self) -> CursorPaginationConditions {
        CursorPaginationConditions {
            cursor: self.cursor.clone(),
            limit: self.limit,
            order_by: self.order_by.clone(),
            ascending: self.ascending,
        }
    }
}

/// One page of a cursor-paginated listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorPaginationSchema<T> {
    /// The items on this page.
    #[serde(default = "Vec::new")]
    pub items: Vec<T>,
    /// Cursor of the next page. `null` when exhausted.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Whether another page exists.
    #[serde(default)]
    pub has_more: bool,
    /// The page size used.
    pub limit: i64,
}

/// Default of [`SyncFilterSchema::limit`].
const fn default_sync_limit() -> i64 {
    50
}

/// Query parameters of a delta sync: what changed since a watermark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFilterSchema {
    /// Only rows changed strictly after this instant. `None` is a full
    /// sync.
    #[serde(default, with = "utc_datetime::option")]
    pub since: Option<DateTime<Utc>>,
    /// The opaque cursor of the previous page. `None` starts over.
    #[serde(default, deserialize_with = "strip_whitespace::option")]
    pub cursor: Option<String>,
    /// Items per page, at most 500.
    #[serde(default = "default_sync_limit")]
    pub limit: i64,
    /// Whether soft-deleted rows come back as tombstones, so the client can
    /// mirror deletions.
    #[serde(default = "default_true")]
    pub include_deleted: bool,
}

impl Default for SyncFilterSchema {
    fn default() -> Self {
        Self {
            since: None,
            cursor: None,
            limit: default_sync_limit(),
            include_deleted: true,
        }
    }
}

impl Validate for SyncFilterSchema {
    fn validate(&self) -> Result<(), ValidateError> {
        validation_result(
            ge("limit", self.limit, 1)
                .or_else(|| le("limit", self.limit, SYNC_MAX_LIMIT))
                .into_iter()
                .collect(),
        )
    }
}

/// One page of a delta sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPaginationSchema<T> {
    /// The changed rows on this page.
    #[serde(default = "Vec::new")]
    pub items: Vec<T>,
    /// Cursor of the next page. `null` when exhausted.
    #[serde(default)]
    pub next_cursor: Option<String>,
    /// Whether another page exists.
    #[serde(default)]
    pub has_more: bool,
    /// The page size used.
    pub limit: i64,
    /// When the query started. The client stores it as the next `since`.
    #[serde(with = "utc_datetime")]
    pub server_time: DateTime<Utc>,
}
