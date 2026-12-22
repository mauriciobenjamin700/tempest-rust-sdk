//! The routes the app reads traffic, graph tiles and the map-matching
//! quality from: the port of `tempest_fastapi_sdk.geo.traffic_router`.
//!
//! `authorize` is an argument with no default: who may read traffic is the
//! service's decision. The update notice goes over SSE from
//! [`TrafficAggregator::flush`](super::TrafficAggregator::flush); the client
//! re-reads its box on it.

use std::fmt;
use std::sync::Arc;

use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{Map, Value};

use super::match_quality_schemas::{MatchQualityReportSchema, match_quality_references};
use super::road_graph::{RoadEdge, RoadGraph};
use super::schemas::{BoundingBox, Coordinate};
use super::traffic_store::{TrafficSnapshotSchema, TrafficSnapshotStore};
use crate::api::extract::reject;
use crate::core::BoxFuture;
use crate::exceptions::{AppError, ValidationException};
use crate::schemas::ValidateError;
use crate::schemas::input::parse_query;

/// Message of the `422` answered for an inverted bounding box:
/// `TRAFFIC_INVALID_BBOX_ERROR`.
pub const TRAFFIC_INVALID_BBOX_ERROR: &str =
    "min_latitude must not exceed max_latitude, nor min_longitude max_longitude";

/// Refuses, with its error, a caller who may not read: Python's `authorize`
/// dependency.
///
/// Clone what the future needs out of the request parts: it must be
/// `'static`.
pub type TrafficAuthorize =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

/// A tile of the road network, in the input shape of `tempest-react-sdk`'s
/// `createRoadGraph`: `RoadGraphTileSchema`.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct RoadGraphTileSchema {
    /// Road vertices; edges refer to them by index.
    pub nodes: Vec<Coordinate>,
    /// Edges as `{"from", "to", "twoWay"?, "id"?, ...}`.
    pub edges: Vec<Map<String, Value>>,
    /// Default of the edges without `twoWay`; `twoWay` on the wire.
    #[serde(rename = "twoWay")]
    pub two_way: bool,
}

impl From<&RoadGraph> for RoadGraphTileSchema {
    fn from(graph: &RoadGraph) -> Self {
        Self {
            nodes: graph.nodes().to_vec(),
            edges: graph.edges().iter().map(RoadEdge::to_dict).collect(),
            two_way: graph.two_way(),
        }
    }
}

/// The keyword arguments of [`make_traffic_router`].
///
/// Python's `tag` and `docs_locale` document the routes in OpenAPI, which
/// the Rust router does not have yet.
#[derive(Debug, Clone)]
pub struct TrafficRouterOptions {
    /// When given, also mounts `GET <prefix>/graph`, serving tiles of it.
    pub graph: Option<Arc<RoadGraph>>,
    /// URL prefix. Default `"/traffic"`.
    pub prefix: String,
}

impl Default for TrafficRouterOptions {
    fn default() -> Self {
        Self {
            graph: None,
            prefix: "/traffic".to_owned(),
        }
    }
}

/// The keyword arguments of [`make_match_quality_router`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchQualityRouterOptions {
    /// URL prefix. Default `"/traffic/quality"`.
    pub prefix: String,
}

impl Default for MatchQualityRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/traffic/quality".to_owned(),
        }
    }
}

#[derive(Clone)]
struct TrafficState {
    store: Arc<dyn TrafficSnapshotStore>,
    authorize: TrafficAuthorize,
    graph: Option<Arc<RoadGraph>>,
}

impl fmt::Debug for TrafficState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TrafficState")
            .finish_non_exhaustive()
    }
}

/// The caller `authorize` let through: runs before any other extractor, as
/// the router's dependency in Python.
struct Authorized;

impl FromRequestParts<TrafficState> for Authorized {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &TrafficState,
    ) -> Result<Self, Self::Rejection> {
        (state.authorize)(parts).await.map(|()| Self)
    }
}

/// The error as FastAPI words it for parameters declared one by one, not as
/// a model: a missing one has no `input`.
fn without_input(error: ValidateError) -> ValidateError {
    match error {
        ValidateError::Fields(mut items) => {
            for item in items.iter_mut().filter(|item| item.error_type == "missing") {
                item.input = Value::Null;
            }
            ValidateError::Fields(items)
        }
        other @ ValidateError::App(_) => other,
    }
}

/// The bounding box of the query string, in range and not inverted.
struct Bbox(BoundingBox);

impl FromRequestParts<TrafficState> for Bbox {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &TrafficState,
    ) -> Result<Self, Self::Rejection> {
        let bbox: BoundingBox =
            parse_query(parts.uri.query()).map_err(|error| reject(without_input(error)))?;
        if bbox.min_latitude > bbox.max_latitude || bbox.min_longitude > bbox.max_longitude {
            return Err(AppError::from(ValidationException {
                message: Some(TRAFFIC_INVALID_BBOX_ERROR.to_owned()),
                ..ValidationException::default()
            })
            .into_response());
        }
        Ok(Self(bbox))
    }
}

/// Build the router that serves traffic from `store`: Python's
/// `make_traffic_router`.
///
/// `GET <prefix>` answers the current [`TrafficSnapshotSchema`] restricted
/// to a box (`min_latitude`, `max_latitude`, `min_longitude`,
/// `max_longitude`); with no snapshot, an empty one whose `generated_at` is
/// `null`. With a graph, `GET <prefix>/graph` answers the edges with an end
/// inside the box ([`RoadGraphTileSchema`]), keyed as the traffic is.
/// `authorize` runs first on both.
pub fn make_traffic_router(
    store: Arc<dyn TrafficSnapshotStore>,
    authorize: TrafficAuthorize,
    options: &TrafficRouterOptions,
) -> Router {
    let mut router: Router<TrafficState> = Router::new().route(&options.prefix, get(read_traffic));
    if options.graph.is_some() {
        router = router.route(&format!("{}/graph", options.prefix), get(read_graph_tile));
    }
    router.with_state(TrafficState {
        store,
        authorize,
        graph: options.graph.clone(),
    })
}

/// Build the router that serves the map-matching quality from `store`:
/// Python's `make_match_quality_router`.
///
/// `GET <prefix>` answers a [`MatchQualityReportSchema`]: the last closed
/// window [`TrafficAggregator::flush`](super::TrafficAggregator::flush)
/// saved in the snapshot, empty when there is none, and the reference
/// measurements. It is a separate router so the operations team can read it
/// under a narrower `authorize` than traffic.
pub fn make_match_quality_router(
    store: Arc<dyn TrafficSnapshotStore>,
    authorize: TrafficAuthorize,
    options: &MatchQualityRouterOptions,
) -> Router {
    Router::new()
        .route(&options.prefix, get(read_match_quality))
        .with_state(TrafficState {
            store,
            authorize,
            graph: None,
        })
}

async fn read_traffic(
    State(state): State<TrafficState>,
    _: Authorized,
    Bbox(bbox): Bbox,
) -> Result<Json<TrafficSnapshotSchema>, AppError> {
    let snapshot: Option<TrafficSnapshotSchema> = state.store.load().await?;
    Ok(Json(
        snapshot.map_or_else(TrafficSnapshotSchema::default, |snapshot| {
            snapshot.within(&bbox)
        }),
    ))
}

async fn read_graph_tile(
    State(state): State<TrafficState>,
    _: Authorized,
    Bbox(bbox): Bbox,
) -> Json<RoadGraphTileSchema> {
    Json(
        state
            .graph
            .map_or_else(RoadGraphTileSchema::default, |graph| {
                RoadGraphTileSchema::from(&graph.extract(&bbox))
            }),
    )
}

async fn read_match_quality(
    State(state): State<TrafficState>,
    _: Authorized,
) -> Result<Json<MatchQualityReportSchema>, AppError> {
    let snapshot: Option<TrafficSnapshotSchema> = state.store.load().await?;
    Ok(Json(MatchQualityReportSchema {
        snapshot: snapshot
            .and_then(|snapshot| snapshot.quality)
            .unwrap_or_default(),
        references: match_quality_references(),
    }))
}
