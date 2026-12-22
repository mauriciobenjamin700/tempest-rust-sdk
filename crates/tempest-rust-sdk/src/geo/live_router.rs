//! The route that receives live positions for a [`LivePositionStore`]: the
//! port of `tempest_fastapi_sdk.geo.live_router`.
//!
//! One route, `POST <prefix>/{channel_id}/position`. Who may publish and
//! whether the channel accepts positions now are arguments with no default.
//! The answer says only whether the position was accepted; the position
//! reaches viewers through the store's audience, nowhere else.

use std::fmt;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::Serialize;
use serde_json::Value;

use super::live::LivePositionStore;
use super::live_schemas::LivePositionSchema;
use crate::api::extract::{body_value, reject};
use crate::core::BoxFuture;
use crate::exceptions::{AppError, ConflictException};
use crate::schemas::input::parse_input;
use crate::schemas::{Loc, ValidateError};

/// Message of the `409` answered when `channel_active` says `false`:
/// `LIVE_POSITION_INACTIVE_ERROR`.
pub const LIVE_POSITION_INACTIVE_ERROR: &str = "Channel is not accepting positions";

/// Refuses, with its error, a caller who may not publish on the channel
/// (the second argument): Python's `authorize` dependency.
///
/// Clone what the future needs out of the request parts: it must be
/// `'static`.
pub type LivePositionAuthorize =
    Arc<dyn Fn(&Parts, String) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

/// Answers whether the channel (the second argument) accepts positions now:
/// Python's `channel_active` dependency.
pub type LivePositionChannelActive =
    Arc<dyn Fn(&Parts, String) -> BoxFuture<'static, Result<bool, AppError>> + Send + Sync>;

/// What `POST <prefix>/{channel_id}/position` answers:
/// `LivePositionPublishResponseSchema`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, crate::Schema)]
pub struct LivePositionPublishResponseSchema {
    /// Whether the store kept the position. `false` is not an error: it was
    /// throttled, too close to the last one, or older than it.
    #[schema(title = "Accepted")]
    pub accepted: bool,
}

/// The keyword arguments of [`make_live_position_router`].
///
/// Python's `tag` and `docs_locale` document the route in OpenAPI, which
/// the Rust router does not have yet; `traffic` and `traffic_dimensions`
/// come with the fleet traffic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePositionRouterOptions {
    /// URL prefix. Default `"/live"`.
    pub prefix: String,
}

impl Default for LivePositionRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/live".to_owned(),
        }
    }
}

#[derive(Clone)]
struct LivePositionState {
    store: LivePositionStore,
    authorize: LivePositionAuthorize,
    channel_active: LivePositionChannelActive,
}

impl fmt::Debug for LivePositionState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LivePositionState")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

/// Build the router that receives positions for `store`: Python's
/// `make_live_position_router`.
///
/// Mounts `POST <prefix>/{channel_id}/position`, body
/// [`LivePositionSchema`], answering [`LivePositionPublishResponseSchema`].
/// `authorize` runs first and refuses with its error (a `403`);
/// `channel_active` runs next, and `false` answers `409` and stores
/// nothing. An invalid position is a `422`, sent only to a caller
/// `authorize` let through.
pub fn make_live_position_router(
    store: LivePositionStore,
    authorize: LivePositionAuthorize,
    channel_active: LivePositionChannelActive,
    options: &LivePositionRouterOptions,
) -> Router {
    Router::new()
        .route(
            &format!("{}/{{channel_id}}/position", options.prefix),
            post(publish_position),
        )
        .with_state(LivePositionState {
            store,
            authorize,
            channel_active,
        })
}

/// `POST {prefix}/{channel_id}/position`, in FastAPI's order: a body that is
/// not JSON, the two dependencies, the schema, the handler.
async fn publish_position(
    State(state): State<LivePositionState>,
    Path(channel_id): Path<String>,
    parts: Parts,
    bytes: Bytes,
) -> Response {
    let body: Result<Value, ValidateError> = body_value(&parts.headers, &bytes);
    let body: Result<Value, ValidateError> = match body {
        Err(error) if !bytes.is_empty() => return reject(error),
        other => other,
    };
    if let Err(error) = (state.authorize)(&parts, channel_id.clone()).await {
        return error.into_response();
    }
    let active: bool = match (state.channel_active)(&parts, channel_id.clone()).await {
        Ok(active) => active,
        Err(error) => return error.into_response(),
    };
    let position: LivePositionSchema = match body
        .and_then(|value| parse_input::<LivePositionSchema>(&value, &[Loc::from("body")]))
    {
        Ok(position) => position,
        Err(error) => return reject(error),
    };
    if !active {
        return AppError::from(ConflictException {
            message: Some(LIVE_POSITION_INACTIVE_ERROR.to_owned()),
            ..ConflictException::default()
        })
        .into_response();
    }
    match state.store.publish(&channel_id, &position).await {
        Ok(accepted) => axum::Json(LivePositionPublishResponseSchema { accepted }).into_response(),
        Err(error) => error.into_response(),
    }
}
