//! Errors the client application reports back to the service: the port
//! of `tempest_fastapi_sdk.app_errors`.
//!
//! A mobile app or SPA that breaks in a user's hand has nowhere to put the
//! stack trace unless the backend offers one. Two rules shape everything
//! here:
//!
//! - **A truncated report beats a lost report.** A payload over the column
//!   limit is shortened with a marker ([`truncate`]), never refused: the
//!   sender has just crashed and cannot handle a `422`.
//! - **`user_id` comes from the token, never from the body.** Letting the
//!   client say whose error it is would allow attributing a report to
//!   somebody else's account.
//!
//! The pieces:
//!
//! - the constants and schemas, always compiled ([`AppPlatformEnum`],
//!   [`AppErrorReportSchema`], [`AppErrorResponseSchema`],
//!   [`AppErrorFilterSchema`]);
//! - the table, declared by the service with `#[model(..., app_error)]`
//!   ([`BaseAppErrorModel`], [`app_error_created_at_index`]), and
//!   [`AppErrorService`], with the `db` feature;
//! - [`make_app_error_router`], with `api` + `db`.
//!
//! The alert a stored report raises is
//! [`app_error_alert`](crate::alerts::app_error_alert).

mod constants;
#[cfg(feature = "db")]
mod models;
#[cfg(all(feature = "api", feature = "db"))]
mod router;
mod schemas;
#[cfg(feature = "db")]
mod service;

pub use crate::core::AppErrorSeverityEnum;
pub use constants::{
    APP_ERROR_CODE_MAX_LENGTH, APP_ERROR_DEVICE_TEXT_FIELDS, APP_ERROR_MESSAGE_MAX_LENGTH,
    APP_ERROR_TEXT_FIELD_MAX_LENGTH, APP_ERROR_TRUNCATION_SUFFIX,
};
#[cfg(feature = "db")]
pub use models::{BaseAppErrorModel, app_error_created_at_index};
#[cfg(all(feature = "api", feature = "db"))]
pub use router::{
    AppErrorRouterOptions, AppErrorServiceFactory, AppErrorsCurrentUserId, make_app_error_router,
};
pub use schemas::{
    AppErrorCreateSchema, AppErrorDeviceSchema, AppErrorFilterSchema, AppErrorReportSchema,
    AppErrorResponseSchema, AppPlatformEnum,
};
#[cfg(feature = "db")]
pub use service::{AppErrorService, AppErrorServiceOptions, truncate};
