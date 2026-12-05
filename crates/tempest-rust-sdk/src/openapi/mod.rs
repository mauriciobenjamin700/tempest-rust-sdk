//! OpenAPI documentation of the error contract, and the docs pages.
//!
//! Port of `tempest_fastapi_sdk.api.error_docs`. FastAPI documents the
//! success response of a route and the 422 it generates, never the 404 or
//! 409 a handler raises; [`Raises`] and [`error_responses`] document those,
//! grouped by status with one example per code. [`docs_router`] serves the
//! document with Swagger UI and `ReDoc`, as a FastAPI app does.
//!
//! Built on [`utoipa`]: describe the routes with `#[utoipa::path]` and
//! `#[derive(OpenApi)]`, as the utoipa documentation teaches.

mod docs;
mod errors;

pub use docs::{
    DOCS_FAVICON_URL, DocsOptions, REDOC_JS_URL, SWAGGER_CSS_URL, SWAGGER_JS_URL,
    SWAGGER_UI_OAUTH2_REDIRECT_HTML, docs_router, redoc_html, swagger_ui_html,
};
pub use errors::{ErrorDoc, ErrorResponsesOptions, ErrorSet, Raises, error_responses};
