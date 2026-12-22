//! The route that receives live positions for a [`LivePositionStore`]: the
//! port of `tempest_fastapi_sdk.geo.live_router`.
//!
//! One route, `POST <prefix>/{channel_id}/position`. Who may publish and
//! whether the channel accepts positions now are arguments with no default.
//! The answer says only whether the position was accepted; the position
//! reaches viewers through the store's audience, nowhere else.

use std::collections::BTreeMap;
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
use super::traffic::TrafficAggregator;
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

/// Answers the coarse quality dimensions of the trip (`{"os": "android"}`,
/// read from a header the app sends), or `None`: Python's
/// `TrafficDimensionsResolver`.
pub type TrafficDimensionsResolver = Arc<
    dyn Fn(&Parts, String) -> BoxFuture<'static, Result<Option<BTreeMap<String, String>>, AppError>>
        + Send
        + Sync,
>;

/// The aggregator the router also feeds: Python's `traffic=` and
/// `traffic_dimensions=`.
#[derive(Clone)]
pub struct LivePositionTraffic {
    /// Gets every authorized position of an active channel, the channel id
    /// as the device, throttled or not, since the matcher wants every fix.
    /// It hashes the id at once and publishes only k-anonymous traffic.
    pub aggregator: Arc<TrafficAggregator>,
    /// The quality dimensions of the trip; needs an aggregator that
    /// measures quality. Values it refuses are dropped with a warning and
    /// the position is still aggregated.
    pub dimensions: Option<TrafficDimensionsResolver>,
}

impl fmt::Debug for LivePositionTraffic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LivePositionTraffic")
            .field("aggregator", &self.aggregator)
            .field("dimensions", &self.dimensions.is_some())
            .finish()
    }
}

/// The keyword arguments of [`make_live_position_router`].
///
/// Python's `tag` and `docs_locale` document the route in OpenAPI, which
/// the Rust router does not have yet.
#[derive(Debug, Clone)]
pub struct LivePositionRouterOptions {
    /// URL prefix. Default `"/live"`.
    pub prefix: String,
    /// Also hands the positions to the fleet traffic. Default `None`.
    pub traffic: Option<LivePositionTraffic>,
}

impl Default for LivePositionRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/live".to_owned(),
            traffic: None,
        }
    }
}

#[derive(Clone)]
struct LivePositionState {
    store: LivePositionStore,
    authorize: LivePositionAuthorize,
    channel_active: LivePositionChannelActive,
    traffic: Option<LivePositionTraffic>,
}

impl LivePositionState {
    /// Hand a position to the fleet traffic; dimensions it refuses are
    /// dropped, never the position.
    fn feed(
        &self,
        channel_id: &str,
        position: &LivePositionSchema,
        dimensions: Option<&BTreeMap<String, String>>,
    ) {
        let Some(LivePositionTraffic { aggregator, .. }) = &self.traffic else {
            return;
        };
        if aggregator
            .add_position(channel_id, position, dimensions)
            .is_err()
        {
            tracing::warn!(
                target: "tempest_rust_sdk.geo",
                "live position: quality dimensions refused, dropped"
            );
            let _ = aggregator.add_position(channel_id, position, None);
        }
    }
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
            traffic: options.traffic.clone(),
        })
}

/// `POST {prefix}/{channel_id}/position`, in FastAPI's order: a body that is
/// not JSON, the dependencies, the schema, the handler.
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
    let resolver: Option<&TrafficDimensionsResolver> = state
        .traffic
        .as_ref()
        .and_then(|traffic| traffic.dimensions.as_ref());
    let dimensions: Option<BTreeMap<String, String>> = match resolver {
        None => None,
        Some(resolver) => match resolver(&parts, channel_id.clone()).await {
            Ok(dimensions) => dimensions,
            Err(error) => return error.into_response(),
        },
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
    state.feed(&channel_id, &position, dimensions.as_ref());
    match state.store.publish(&channel_id, &position).await {
        Ok(accepted) => axum::Json(LivePositionPublishResponseSchema { accepted }).into_response(),
        Err(error) => error.into_response(),
    }
}
