//! Live position: throttle, keep the latest and deliver to an audience. The
//! port of `tempest_fastapi_sdk.geo.live`.
//!
//! [`LivePositionStore`] keeps **only the latest** position per channel in
//! Redis, with a TTL, and decides whether a new one is worth keeping. An
//! accepted position is published on an [`SseBroker`] to the recipients the
//! audience callback names, optionally with each one's ETA.
//!
//! Who may see a position is never the SDK's decision: the broker and the
//! audience travel together in [`LivePositionDelivery`], so "deliver to
//! everyone" cannot happen by omission.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Value, json};

use super::distance::haversine_km;
use super::enums::TravelModeEnum;
use super::estimate::{EstimateTravelOptions, estimate_travel};
use super::live_schemas::{
    DEFAULT_LIVE_POSITION_CLEARED_EVENT, DEFAULT_LIVE_POSITION_EVENT,
    DEFAULT_LIVE_POSITION_INTERVAL_SECONDS, DEFAULT_LIVE_POSITION_KEY_PREFIX,
    DEFAULT_LIVE_POSITION_MIN_DISTANCE_M, DEFAULT_LIVE_POSITION_TTL_SECONDS, LiveEtaSchema,
    LivePositionEventSchema, LivePositionSchema,
};
use super::routing::{RoutingBackend, RoutingError};
use super::schemas::{Coordinate, DistanceMatrix, TravelEstimate};
use crate::cache::RedisClient;
use crate::core::{BoxFuture, Clock, unix_clock};
use crate::exceptions::AppError;
use crate::python::{dumps_ascii, parse_float, strip};
use crate::schemas::Schema;
use crate::sse::{PublishOptions, SseBroker, SseData};

/// Maps a channel id to the SSE channels (usually user ids) that may see
/// it: Python's `AudienceResolver`. An empty answer delivers to nobody.
pub type AudienceResolver =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<String>, AppError>> + Send + Sync>;

/// Maps a channel id to each recipient's target point: Python's
/// `EtaTargetsResolver`.
pub type EtaTargetsResolver = Arc<
    dyn Fn(String) -> BoxFuture<'static, Result<BTreeMap<String, Coordinate>, AppError>>
        + Send
        + Sync,
>;

/// How each recipient's ETA is computed: Python's `eta_targets=` and
/// `routing=`.
#[derive(Clone)]
pub struct LivePositionEta {
    /// Each recipient's target point. One the audience does not name is
    /// ignored: the audience is the only authority on who sees what.
    pub targets: EtaTargetsResolver,
    /// Backend whose `matrix` answers every target in one request. `None`,
    /// or a failing backend, falls back to [`estimate_travel`].
    pub routing: Option<Arc<dyn RoutingBackend>>,
}

impl fmt::Debug for LivePositionEta {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LivePositionEta")
            .field("routing", &self.routing.is_some())
            .finish_non_exhaustive()
    }
}

/// Where accepted positions go and who may see them: Python's `broker=` and
/// `audience=`, which only exist together.
#[derive(Clone)]
pub struct LivePositionDelivery {
    /// Where accepted positions are published.
    pub broker: SseBroker,
    /// Asked on every delivery who may see the channel. The names are
    /// broker channels: the user id, with `make_sse_router`'s default.
    pub audience: AudienceResolver,
    /// Adds each recipient's ETA to the event. `None` sends no ETA.
    pub eta: Option<LivePositionEta>,
}

impl fmt::Debug for LivePositionDelivery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LivePositionDelivery")
            .field("broker", &self.broker)
            .field("eta", &self.eta)
            .finish_non_exhaustive()
    }
}

/// The keyword arguments of Python's `LivePositionStore(...)`.
#[derive(Clone)]
pub struct LivePositionStoreOptions {
    /// First segment of every key (`<prefix>:<channel_id>`). Give each
    /// service its own when they share a Redis.
    pub key_prefix: String,
    /// Lifetime of the latest position, at least 1. Renewed by every
    /// accepted position and by every one refused as too close, so a sender
    /// standing still stays visible.
    pub ttl_seconds: u64,
    /// Least server time between two accepted positions on one channel;
    /// `0` disables the throttle.
    pub min_interval_seconds: f64,
    /// Least movement from the latest accepted position, in meters; `0`
    /// disables the check.
    pub min_distance_m: f64,
    /// Delivery to viewers. `None` keeps the store silent (Redis only).
    pub delivery: Option<LivePositionDelivery>,
    /// SSE event name of an accepted position.
    pub event_name: String,
    /// SSE event name [`LivePositionStore::clear`] sends.
    pub cleared_event_name: String,
    /// Travel mode of the ETA.
    pub mode: TravelModeEnum,
    /// Server time in seconds since the epoch, for the throttle. The
    /// default is the wall clock, comparable across workers.
    pub clock: Clock,
}

impl Default for LivePositionStoreOptions {
    fn default() -> Self {
        Self {
            key_prefix: DEFAULT_LIVE_POSITION_KEY_PREFIX.to_owned(),
            ttl_seconds: DEFAULT_LIVE_POSITION_TTL_SECONDS,
            min_interval_seconds: DEFAULT_LIVE_POSITION_INTERVAL_SECONDS,
            min_distance_m: DEFAULT_LIVE_POSITION_MIN_DISTANCE_M,
            delivery: None,
            event_name: DEFAULT_LIVE_POSITION_EVENT.to_owned(),
            cleared_event_name: DEFAULT_LIVE_POSITION_CLEARED_EVENT.to_owned(),
            mode: TravelModeEnum::Car,
            clock: unix_clock(),
        }
    }
}

impl fmt::Debug for LivePositionStoreOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LivePositionStoreOptions")
            .field("key_prefix", &self.key_prefix)
            .field("ttl_seconds", &self.ttl_seconds)
            .field("min_interval_seconds", &self.min_interval_seconds)
            .field("min_distance_m", &self.min_distance_m)
            .field("delivery", &self.delivery)
            .field("event_name", &self.event_name)
            .field("cleared_event_name", &self.cleared_event_name)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// Why [`LivePositionStore::new`] refused its options: Python's
/// `ValueError`, with the same messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivePositionStoreError {
    /// `ttl_seconds` is lower than 1.
    Ttl,
    /// `min_interval_seconds` or `min_distance_m` is negative.
    Threshold,
}

impl fmt::Display for LivePositionStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Ttl => "ttl_seconds must be at least 1",
            Self::Threshold => "min_interval_seconds and min_distance_m must be >= 0",
        })
    }
}

impl std::error::Error for LivePositionStoreError {}

/// Latest position per channel in Redis, delivered to a resolved audience:
/// Python's `LivePositionStore`.
///
/// Pass [`AsyncRedisManager::client_proxy`](crate::cache::AsyncRedisManager::client_proxy)
/// to build the store before the manager connects. Clones share the client
/// and the broker.
///
/// The acceptance check reads the previous position and then writes the new
/// one, with no lock between them. Two positions of one channel arriving at
/// the same instant can both pass the throttle: that costs one extra event,
/// never a wrong position.
#[derive(Debug, Clone)]
pub struct LivePositionStore {
    redis: RedisClient,
    options: Arc<LivePositionStoreOptions>,
}

impl LivePositionStore {
    /// A store over `redis`.
    ///
    /// # Errors
    ///
    /// [`LivePositionStoreError`] when `ttl_seconds` is `0` or a threshold
    /// is negative.
    pub fn new(
        redis: RedisClient,
        options: LivePositionStoreOptions,
    ) -> Result<Self, LivePositionStoreError> {
        if options.ttl_seconds < 1 {
            return Err(LivePositionStoreError::Ttl);
        }
        if options.min_interval_seconds < 0.0 || options.min_distance_m < 0.0 {
            return Err(LivePositionStoreError::Threshold);
        }
        Ok(Self {
            redis,
            options: Arc::new(options),
        })
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &LivePositionStoreOptions {
        &self.options
    }

    fn key(&self, channel_id: &str) -> String {
        format!("{}:{channel_id}", self.options.key_prefix)
    }

    /// The stored position and the server time it was accepted. A value
    /// that does not decode is logged (channel only, never the payload) and
    /// treated as absent, so the next position overwrites it.
    async fn read(&self, channel_id: &str) -> Result<Option<(LivePositionSchema, f64)>, AppError> {
        let raw: Option<Vec<u8>> = self
            .redis
            .query(redis::cmd("GET").arg(self.key(channel_id)))
            .await?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let stored: Option<(LivePositionSchema, f64)> = decode(&raw);
        if stored.is_none() {
            tracing::warn!(
                target: "tempest_rust_sdk.geo",
                "LivePositionStore ignored an undecodable value for {channel_id:?}"
            );
        }
        Ok(stored)
    }

    /// The latest accepted position of `channel_id`, or `None` when there is
    /// none (never sent, cleared, or expired).
    ///
    /// # Errors
    ///
    /// A `500` when Redis fails.
    pub async fn latest(&self, channel_id: &str) -> Result<Option<LivePositionSchema>, AppError> {
        Ok(self.read(channel_id).await?.map(|(position, _)| position))
    }

    /// Keep `position` as the latest of `channel_id` when it is worth it,
    /// answering whether it was accepted.
    ///
    /// Refused, in order, when it is not newer than the stored one; when
    /// less than `min_interval_seconds` passed since the last accepted one;
    /// when it moved less than `min_distance_m`, which still renews the TTL.
    /// An accepted position is written and then delivered to the audience.
    ///
    /// # Errors
    ///
    /// A `500` when Redis or the broker's bus fails, or the error of a
    /// resolver. The position is already stored when delivery fails.
    pub async fn publish(
        &self,
        channel_id: &str,
        position: &LivePositionSchema,
    ) -> Result<bool, AppError> {
        let options: &LivePositionStoreOptions = &self.options;
        let now: f64 = (options.clock)();
        let key: String = self.key(channel_id);
        if let Some((previous, received_at)) = self.read(channel_id).await? {
            if position.recorded_at <= previous.recorded_at
                || now - received_at < options.min_interval_seconds
            {
                return Ok(false);
            }
            let moved_m: f64 =
                haversine_km(&previous.coordinate(), &position.coordinate()) * 1000.0;
            if moved_m < options.min_distance_m {
                self.redis
                    .query::<redis::Value>(redis::cmd("EXPIRE").arg(&key).arg(options.ttl_seconds))
                    .await?;
                return Ok(false);
            }
        }
        let value: Value = json!({"position": to_json(position)?, "received_at": now});
        self.redis
            .query::<redis::Value>(
                redis::cmd("SET")
                    .arg(&key)
                    .arg(dumps_ascii(&value, false))
                    .arg("EX")
                    .arg(options.ttl_seconds),
            )
            .await?;
        if let Some(delivery) = &options.delivery {
            self.deliver(delivery, channel_id, position).await?;
        }
        Ok(true)
    }

    /// End tracking of `channel_id`: forget the position and tell the
    /// audience.
    ///
    /// Call it when the trip ends. Every recipient gets
    /// `cleared_event_name` with `{"channel_id": ...}`, so the client
    /// removes the marker.
    ///
    /// # Errors
    ///
    /// A `500` when Redis or the broker's bus fails, or the audience's
    /// error.
    pub async fn clear(&self, channel_id: &str) -> Result<(), AppError> {
        self.redis
            .query::<redis::Value>(redis::cmd("DEL").arg(self.key(channel_id)))
            .await?;
        let Some(delivery) = &self.options.delivery else {
            return Ok(());
        };
        for recipient in recipients(delivery, channel_id).await? {
            send(
                &delivery.broker,
                &recipient,
                json!({"channel_id": channel_id}),
                &self.options.cleared_event_name,
            )
            .await?;
        }
        Ok(())
    }

    /// Publish an accepted position to each recipient, with its ETA.
    async fn deliver(
        &self,
        delivery: &LivePositionDelivery,
        channel_id: &str,
        position: &LivePositionSchema,
    ) -> Result<(), AppError> {
        let recipients: Vec<String> = recipients(delivery, channel_id).await?;
        if recipients.is_empty() {
            return Ok(());
        }
        let mut etas: HashMap<String, LiveEtaSchema> = match &delivery.eta {
            Some(eta) => self.etas(eta, channel_id, position, &recipients).await?,
            None => HashMap::new(),
        };
        for recipient in recipients {
            let event: LivePositionEventSchema = LivePositionEventSchema {
                channel_id: strip(channel_id).to_owned(),
                position: position.clone(),
                eta: etas.remove(&recipient),
            };
            send(
                &delivery.broker,
                &recipient,
                to_json(&event)?,
                &self.options.event_name,
            )
            .await?;
        }
        Ok(())
    }

    /// Each recipient's ETA to their own target. One `matrix` request covers
    /// every distinct target; when the backend is absent or fails,
    /// [`estimate_travel`] answers and the kind of failure is logged.
    async fn etas(
        &self,
        eta: &LivePositionEta,
        channel_id: &str,
        position: &LivePositionSchema,
        recipients: &[String],
    ) -> Result<HashMap<String, LiveEtaSchema>, AppError> {
        let allowed: HashSet<&str> = recipients.iter().map(String::as_str).collect();
        let mut targets: BTreeMap<String, Coordinate> =
            (eta.targets)(channel_id.to_owned()).await?;
        targets.retain(|recipient, _| allowed.contains(recipient.as_str()));
        if targets.is_empty() {
            return Ok(HashMap::new());
        }
        let mut points: Vec<Coordinate> = Vec::new();
        let mut index_of: HashMap<(u64, u64), usize> = HashMap::new();
        for target in targets.values() {
            index_of.entry(point_key(target)).or_insert_with(|| {
                points.push(*target);
                points.len() - 1
            });
        }
        let origin: Coordinate = position.coordinate();
        let routed: Option<Vec<LiveEtaSchema>> = match &eta.routing {
            None => None,
            Some(routing) => match self.routed(routing.as_ref(), origin, &points).await {
                Ok(etas) => Some(etas),
                Err(kind) => {
                    tracing::warn!(
                        target: "tempest_rust_sdk.geo",
                        "LivePositionStore ETA fell back to estimate_travel: {kind}"
                    );
                    None
                }
            },
        };
        let per_point: Vec<LiveEtaSchema> = match routed {
            Some(etas) => etas,
            None => self.estimated(origin, &points)?,
        };
        Ok(targets
            .into_iter()
            .filter_map(|(recipient, target)| {
                let index: usize = *index_of.get(&point_key(&target))?;
                Some((recipient, per_point.get(index)?.clone()))
            })
            .collect())
    }

    /// The ETA of every point from one `matrix` request, or the kind of
    /// failure: the message may carry the coordinates, so it is not logged.
    async fn routed(
        &self,
        routing: &dyn RoutingBackend,
        origin: Coordinate,
        points: &[Coordinate],
    ) -> Result<Vec<LiveEtaSchema>, &'static str> {
        let matrix: DistanceMatrix = routing
            .matrix(&[origin], Some(points), self.options.mode)
            .await
            .map_err(|error| match error {
                RoutingError::InvalidInput(_) => "InvalidInput",
                RoutingError::Backend(_) => "Backend",
            })?;
        let cell = |grid: &[Vec<f64>], index: usize| -> Option<f64> {
            grid.first()?
                .get(index)
                .copied()
                .filter(|value| value.is_finite() && *value >= 0.0)
        };
        points
            .iter()
            .enumerate()
            .map(|(index, target)| {
                Some(LiveEtaSchema {
                    target: *target,
                    distance_km: cell(&matrix.distances_km, index)?,
                    duration_minutes: cell(&matrix.durations_minutes, index)?,
                    source: matrix.source_label.clone(),
                })
            })
            .collect::<Option<Vec<LiveEtaSchema>>>()
            .ok_or("InvalidMatrix")
    }

    /// The offline ETA of every point.
    fn estimated(
        &self,
        origin: Coordinate,
        points: &[Coordinate],
    ) -> Result<Vec<LiveEtaSchema>, AppError> {
        points
            .iter()
            .map(|target| {
                let estimate: TravelEstimate = estimate_travel(
                    &origin,
                    target,
                    self.options.mode,
                    &EstimateTravelOptions::default(),
                )
                .map_err(|error| internal(&error))?;
                Ok(LiveEtaSchema {
                    target: *target,
                    distance_km: estimate.distance_km,
                    duration_minutes: estimate.duration_minutes,
                    source: estimate.source,
                })
            })
            .collect()
    }
}

/// A `500` for a failure that is not the caller's, with the cause in the
/// log only.
fn internal(error: &dyn std::error::Error) -> AppError {
    tracing::error!(target: "tempest_rust_sdk.geo", error = %error, "live position failed");
    AppError::default()
}

fn to_json<T: Serialize>(value: &T) -> Result<Value, AppError> {
    serde_json::to_value(value).map_err(|error| internal(&error))
}

/// The audience of `channel_id`, deduplicated, in order.
async fn recipients(
    delivery: &LivePositionDelivery,
    channel_id: &str,
) -> Result<Vec<String>, AppError> {
    let mut recipients: Vec<String> = (delivery.audience)(channel_id.to_owned()).await?;
    let mut seen: HashSet<String> = HashSet::new();
    recipients.retain(|recipient| seen.insert(recipient.clone()));
    Ok(recipients)
}

async fn send(
    broker: &SseBroker,
    recipient: &str,
    data: Value,
    event: &str,
) -> Result<(), AppError> {
    broker
        .publish(
            recipient,
            SseData::Json(data),
            PublishOptions {
                event: Some(event.to_owned()),
                ..PublishOptions::default()
            },
        )
        .await?;
    Ok(())
}

/// A point as a map key; `-0.0` and `0.0` are one point, as in a Python
/// `dict`.
fn point_key(point: &Coordinate) -> (u64, u64) {
    (
        (point.latitude + 0.0).to_bits(),
        (point.longitude + 0.0).to_bits(),
    )
}

/// The stored JSON, or `None` when any part of it does not decode.
fn decode(raw: &[u8]) -> Option<(LivePositionSchema, f64)> {
    let payload: Value = serde_json::from_slice(raw).ok()?;
    let position: LivePositionSchema =
        LivePositionSchema::model_validate(payload.get("position")?).ok()?;
    let received_at: f64 = match payload.get("received_at")? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => parse_float(text)?,
        Value::Bool(flag) => f64::from(u8::from(*flag)),
        _ => return None,
    };
    Some((position, received_at))
}
