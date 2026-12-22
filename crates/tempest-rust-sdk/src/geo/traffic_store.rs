//! What the traffic aggregator publishes and where it lives: the schemas and
//! the snapshot stores of `tempest_fastapi_sdk.geo.traffic`.

use std::fmt;
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::match_quality_schemas::{MatchQualitySnapshotSchema, require_aware};
use super::schemas::{BoundingBox, Coordinate};
#[cfg(feature = "cache")]
use crate::cache::RedisClient;
use crate::core::{BoxFuture, Clock, monotonic_clock};
use crate::exceptions::AppError;
#[cfg(feature = "cache")]
use crate::schemas::Schema;
use crate::schemas::utc_datetime;

/// Redis key `RedisTrafficSnapshotStore` writes the snapshot under:
/// `DEFAULT_TRAFFIC_SNAPSHOT_KEY`.
pub const DEFAULT_TRAFFIC_SNAPSHOT_KEY: &str = "geo:traffic:snapshot";

/// Traffic on one directed road edge in the window: `TrafficEdgeSchema`.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct TrafficEdgeSchema {
    /// [`RoadGraph::edge_key`](super::RoadGraph::edge_key): the edge `id`,
    /// with a trailing `~` when driven against its drawing order.
    #[schema(title = "Edge id")]
    pub edge_id: String,
    /// Where the directed edge starts.
    #[schema(title = "Start")]
    pub start: Coordinate,
    /// Where it ends.
    #[schema(title = "End")]
    pub end: Coordinate,
    /// Median speed in the window, in km/h.
    #[schema(title = "Speed (km/h)", ge = 0)]
    pub speed_kmh: f64,
    /// Distinct devices in the window (a lower bound), at least the
    /// aggregator's `min_devices`.
    #[schema(title = "Devices", ge = 2)]
    pub devices: u64,
    /// The edge's numeric `maxspeed` tag, when it has one.
    #[schema(title = "Speed limit (km/h)", ge = 0)]
    pub speed_limit_kmh: Option<f64>,
}

/// What the aggregator publishes, the k-anonymous edges of a window:
/// `TrafficSnapshotSchema`.
///
/// The default is the empty answer the router gives before any snapshot was
/// published, or after the last one expired.
#[derive(Debug, Clone, PartialEq, Default, Serialize, crate::Schema)]
pub struct TrafficSnapshotSchema {
    /// When the snapshot was computed; `None` before the first.
    #[schema(title = "Generated at", before = require_aware)]
    #[serde(with = "utc_datetime::option")]
    pub generated_at: Option<DateTime<Utc>>,
    /// Length of the window it covers, in seconds.
    #[schema(title = "Window (s)", ge = 1)]
    pub window_seconds: Option<u32>,
    /// The k it was published under.
    #[schema(title = "k", ge = 2)]
    pub min_devices: Option<u64>,
    /// Edges with at least `min_devices` devices.
    #[schema(title = "Edges", default)]
    pub edges: Vec<TrafficEdgeSchema>,
    /// The map-matching quality of the last closed quality window, when the
    /// aggregator measures it. [`within`](Self::within) leaves it out.
    #[schema(title = "Map-matching quality")]
    pub quality: Option<MatchQualitySnapshotSchema>,
}

impl TrafficSnapshotSchema {
    /// The same snapshot restricted to edges with an end inside `bbox`, and
    /// without `quality`, which is city-wide and has its own route.
    #[must_use]
    pub fn within(&self, bbox: &BoundingBox) -> Self {
        Self {
            edges: self
                .edges
                .iter()
                .filter(|edge| bbox.contains(&edge.start) || bbox.contains(&edge.end))
                .cloned()
                .collect(),
            quality: None,
            ..*self
        }
    }
}

/// Where the published snapshot lives for readers on any worker:
/// `TrafficSnapshotStore`.
pub trait TrafficSnapshotStore: Send + Sync {
    /// Replace the snapshot. It stays readable for `ttl_seconds` without a
    /// newer one.
    fn save<'a>(
        &'a self,
        snapshot: &'a TrafficSnapshotSchema,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<(), AppError>>;

    /// The current snapshot, or `None` when there is none or it expired.
    fn load(&self) -> BoxFuture<'_, Result<Option<TrafficSnapshotSchema>, AppError>>;
}

/// A [`TrafficSnapshotStore`] in this process, for tests and a single
/// worker: `InMemoryTrafficSnapshotStore`.
pub struct InMemoryTrafficSnapshotStore {
    clock: Clock,
    entry: Mutex<Option<(f64, TrafficSnapshotSchema)>>,
}

impl fmt::Debug for InMemoryTrafficSnapshotStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InMemoryTrafficSnapshotStore")
            .finish_non_exhaustive()
    }
}

impl Default for InMemoryTrafficSnapshotStore {
    fn default() -> Self {
        Self::new()
    }
}

impl InMemoryTrafficSnapshotStore {
    /// An empty store on the monotonic clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(monotonic_clock())
    }

    /// An empty store whose TTL reads `clock`, in seconds.
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            clock,
            entry: Mutex::new(None),
        }
    }
}

impl TrafficSnapshotStore for InMemoryTrafficSnapshotStore {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a TTL is far below 2^53 seconds"
    )]
    fn save<'a>(
        &'a self,
        snapshot: &'a TrafficSnapshotSchema,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            let expires: f64 = (self.clock)() + ttl_seconds as f64;
            *self.entry.lock().unwrap_or_else(PoisonError::into_inner) =
                Some((expires, snapshot.clone()));
            Ok(())
        })
    }

    fn load(&self) -> BoxFuture<'_, Result<Option<TrafficSnapshotSchema>, AppError>> {
        Box::pin(async move {
            let now: f64 = (self.clock)();
            Ok(self
                .entry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .filter(|(expires, _)| now < *expires)
                .map(|(_, snapshot)| snapshot.clone()))
        })
    }
}

/// A [`TrafficSnapshotStore`] over an async Redis client, one key:
/// `RedisTrafficSnapshotStore`.
///
/// Only the snapshot is written: no position, no trip, no hash. Pass
/// [`AsyncRedisManager::client_proxy`](crate::cache::AsyncRedisManager::client_proxy)
/// to build it before the manager connects.
#[cfg(feature = "cache")]
#[derive(Debug, Clone)]
pub struct RedisTrafficSnapshotStore {
    redis: RedisClient,
    key: String,
}

#[cfg(feature = "cache")]
impl RedisTrafficSnapshotStore {
    /// A store on [`DEFAULT_TRAFFIC_SNAPSHOT_KEY`].
    #[must_use]
    pub fn new(redis: RedisClient) -> Self {
        Self::with_key(redis, DEFAULT_TRAFFIC_SNAPSHOT_KEY)
    }

    /// A store on a key of your own. Give each service its own when they
    /// share a Redis.
    #[must_use]
    pub fn with_key(redis: RedisClient, key: impl Into<String>) -> Self {
        Self {
            redis,
            key: key.into(),
        }
    }

    /// The Redis key.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }
}

#[cfg(feature = "cache")]
impl TrafficSnapshotStore for RedisTrafficSnapshotStore {
    /// Write the snapshot as JSON with `EX ttl_seconds`.
    fn save<'a>(
        &'a self,
        snapshot: &'a TrafficSnapshotSchema,
        ttl_seconds: u64,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            let value: String = serde_json::to_string(snapshot).map_err(|error| {
                tracing::error!(target: "tempest_rust_sdk.geo", error = %error, "traffic snapshot not saved");
                AppError::default()
            })?;
            self.redis
                .query::<redis::Value>(
                    redis::cmd("SET")
                        .arg(&self.key)
                        .arg(value)
                        .arg("EX")
                        .arg(ttl_seconds),
                )
                .await?;
            Ok(())
        })
    }

    /// Read and validate the snapshot. A value that does not validate is
    /// logged, without its content, and treated as absent.
    fn load(&self) -> BoxFuture<'_, Result<Option<TrafficSnapshotSchema>, AppError>> {
        Box::pin(async move {
            let raw: Option<Vec<u8>> = self.redis.query(redis::cmd("GET").arg(&self.key)).await?;
            let Some(raw) = raw else {
                return Ok(None);
            };
            let snapshot: Option<TrafficSnapshotSchema> = serde_json::from_slice(&raw)
                .ok()
                .and_then(|value| TrafficSnapshotSchema::model_validate(&value).ok());
            if snapshot.is_none() {
                tracing::warn!(
                    target: "tempest_rust_sdk.geo",
                    "RedisTrafficSnapshotStore ignored an undecodable value"
                );
            }
            Ok(snapshot)
        })
    }
}
