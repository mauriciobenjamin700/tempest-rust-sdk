//! Event types shared by every event store: the port of
//! `tempest_fastapi_sdk.eventsourcing.events`.

use std::any::{Any, TypeId};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use sea_orm::DbErr;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use crate::core::BoxError;
use crate::exceptions::{AppError, ExpectedVersionLabel, WrongExpectedVersionException};
use crate::python::{isoformat, repr_str};

/// Expected stream states that are not an exact version number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StreamStateEnum {
    /// Append whatever the stream holds (no concurrency check).
    Any,
    /// The stream must not exist yet (creating an aggregate).
    NoStream,
    /// The stream must exist, at any version.
    Exists,
}

impl StreamStateEnum {
    /// The plain value: `any`, `no_stream` or `exists`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::NoStream => "no_stream",
            Self::Exists => "exists",
        }
    }
}

/// What an append expects of the stream: Python's
/// `int | StreamStateEnum`.
///
/// The string forms Python also accepts (`"exists"`) and its `TypeError`
/// for anything else do not exist: the type closes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExpectedVersion {
    /// The stream's current last version.
    Exact(i64),
    /// A stream state condition.
    State(StreamStateEnum),
}

impl ExpectedVersion {
    /// Refuse a negative version, as Python's `ValueError`.
    pub(crate) fn check(self) -> Result<Self, EventStoreError> {
        match self {
            Self::Exact(version) if version < 0 => Err(EventStoreError::InvalidArgument(
                "expected_version must be >= 0; use StreamStateEnum.NO_STREAM for a stream that does not exist yet".to_owned(),
            )),
            other => Ok(other),
        }
    }

    /// The value the conflict error reports.
    pub(crate) const fn label(self) -> ExpectedVersionLabel {
        match self {
            Self::Exact(version) => ExpectedVersionLabel::Version(version),
            Self::State(state) => ExpectedVersionLabel::State(state.as_str()),
        }
    }
}

impl From<StreamStateEnum> for ExpectedVersion {
    fn from(state: StreamStateEnum) -> Self {
        Self::State(state)
    }
}

impl From<i64> for ExpectedVersion {
    fn from(version: i64) -> Self {
        Self::Exact(version)
    }
}

/// The typed payload of an event: Python's `DomainEvent`.
///
/// One type per event, registered in an [`EventRegistry`]. The stored type
/// name is [`EVENT_TYPE`](Self::EVENT_TYPE); declare it once and never
/// rename it, or the rows written under the old name are orphaned. The
/// payload is the `serde` form of the type, a JSON object; unknown fields
/// are ignored on decode (serde's default), so removing a field keeps old
/// events readable, and an added field needs a `#[serde(default)]`.
///
/// ```
/// use serde::{Deserialize, Serialize};
/// use tempest_rust_sdk::eventsourcing::DomainEvent;
///
/// #[derive(Debug, Serialize, Deserialize)]
/// struct OrderPlaced {
///     order_id: String,
///     total_cents: i64,
/// }
///
/// impl DomainEvent for OrderPlaced {
///     const EVENT_TYPE: &'static str = "order.placed";
/// }
/// ```
pub trait DomainEvent: Serialize + DeserializeOwned + fmt::Debug + Send + Sync + 'static {
    /// The name the event is stored under.
    const EVENT_TYPE: &'static str;
}

/// Any [`DomainEvent`], erased: what a read hands back. Downcast it to the
/// concrete type, as Python checks `isinstance`.
///
/// ```
/// # use serde::{Deserialize, Serialize};
/// # use tempest_rust_sdk::eventsourcing::{AnyDomainEvent, DomainEvent};
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct OrderPlaced { total_cents: i64 }
/// # impl DomainEvent for OrderPlaced { const EVENT_TYPE: &'static str = "order.placed"; }
/// let event: &dyn AnyDomainEvent = &OrderPlaced { total_cents: 990 };
/// assert_eq!(event.downcast_ref::<OrderPlaced>().map(|placed| placed.total_cents), Some(990));
/// ```
pub trait AnyDomainEvent: Any + fmt::Debug + Send + Sync {
    /// The stored type name.
    fn event_type(&self) -> &'static str;

    /// The payload, as Pydantic's `model_dump(mode="json")`.
    ///
    /// # Errors
    ///
    /// The `serde_json` error when the type does not serialize.
    fn to_json(&self) -> Result<Json, serde_json::Error>;

    /// The event as [`Any`], for the downcast.
    fn as_any(&self) -> &dyn Any;
}

impl<E: DomainEvent> AnyDomainEvent for E {
    fn event_type(&self) -> &'static str {
        E::EVENT_TYPE
    }

    fn to_json(&self) -> Result<Json, serde_json::Error> {
        serde_json::to_value(self)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl dyn AnyDomainEvent {
    /// The event as `E`, when it is one.
    #[must_use]
    pub fn downcast_ref<E: DomainEvent>(&self) -> Option<&E> {
        self.as_any().downcast_ref::<E>()
    }
}

/// A stored event's type that is not registered: Python's
/// `UnknownEventTypeError`.
///
/// Reading a stream decodes every event, so a stream holding a type the
/// service no longer registers fails loudly instead of replaying a partial
/// history. `read_all` never raises it: it only returns registered types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownEventTypeError {
    /// The unregistered type name.
    pub event_type: String,
}

impl fmt::Display for UnknownEventTypeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "event type {} is not registered",
            repr_str(&self.event_type)
        )
    }
}

impl std::error::Error for UnknownEventTypeError {}

/// What an event store operation can fail with.
#[derive(Debug)]
pub enum EventStoreError {
    /// The stream does not match `expected_version` (`409`).
    WrongExpectedVersion(WrongExpectedVersionException),
    /// A type is not registered.
    UnknownEventType(UnknownEventTypeError),
    /// A bad argument: Python's `ValueError`, with its message.
    InvalidArgument(String),
    /// The store lacks a table the call needs: Python's `RuntimeError`.
    NotConfigured(String),
    /// A payload that does not encode or decode as its type: Pydantic's
    /// `ValidationError` on decode.
    Payload {
        /// The event type.
        event_type: String,
        /// The `serde_json` error.
        error: String,
    },
    /// The projection handler failed.
    Handler(BoxError),
    /// The database failed.
    Database(DbErr),
}

impl fmt::Display for EventStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongExpectedVersion(error) => error.fmt(formatter),
            Self::UnknownEventType(error) => error.fmt(formatter),
            Self::InvalidArgument(message) | Self::NotConfigured(message) => {
                formatter.write_str(message)
            }
            Self::Payload { event_type, error } => {
                write!(formatter, "event type {}: {error}", repr_str(event_type))
            }
            Self::Handler(error) => error.fmt(formatter),
            Self::Database(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for EventStoreError {}

impl From<DbErr> for EventStoreError {
    fn from(error: DbErr) -> Self {
        Self::Database(error)
    }
}

impl From<WrongExpectedVersionException> for EventStoreError {
    fn from(error: WrongExpectedVersionException) -> Self {
        Self::WrongExpectedVersion(error)
    }
}

impl From<UnknownEventTypeError> for EventStoreError {
    fn from(error: UnknownEventTypeError) -> Self {
        Self::UnknownEventType(error)
    }
}

impl From<EventStoreError> for AppError {
    /// The conflict is its `409`; anything else is a `500` with the cause
    /// in the log, as the unhandled Python error.
    fn from(error: EventStoreError) -> Self {
        match error {
            EventStoreError::WrongExpectedVersion(conflict) => conflict.into(),
            EventStoreError::Database(cause) => cause.into(),
            other => {
                tracing::error!(error = %other, "event store error");
                Self::default()
            }
        }
    }
}

/// Decodes a stored payload into its registered type.
type Decoder = fn(Json) -> Result<Arc<dyn AnyDomainEvent>, serde_json::Error>;

/// One registered type.
#[derive(Clone)]
struct Registered {
    type_id: TypeId,
    type_name: &'static str,
    decode: Decoder,
}

/// Decode `data` as `E`.
fn decode_as<E: DomainEvent>(data: Json) -> Result<Arc<dyn AnyDomainEvent>, serde_json::Error> {
    Ok(Arc::new(serde_json::from_value::<E>(data)?))
}

/// The event types a store reads and writes, by stored name: Python's
/// `EventRegistry`.
///
/// ```
/// # use serde::{Deserialize, Serialize};
/// # use tempest_rust_sdk::eventsourcing::{DomainEvent, EventRegistry};
/// # #[derive(Debug, Serialize, Deserialize)]
/// # struct OrderPlaced { total_cents: i64 }
/// # impl DomainEvent for OrderPlaced { const EVENT_TYPE: &'static str = "order.placed"; }
/// let registry = EventRegistry::new().register::<OrderPlaced>().unwrap();
/// assert!(registry.contains("order.placed"));
/// ```
#[derive(Clone, Default)]
pub struct EventRegistry {
    by_name: IndexMap<&'static str, Registered>,
}

impl fmt::Debug for EventRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_set().entries(self.by_name.keys()).finish()
    }
}

impl EventRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `E`. Registering the same type twice is a no-op.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::InvalidArgument`] when another type is
    /// registered under the same name, with the Python message.
    pub fn register<E: DomainEvent>(mut self) -> Result<Self, EventStoreError> {
        if let Some(existing) = self.by_name.get(E::EVENT_TYPE)
            && existing.type_id != TypeId::of::<E>()
        {
            return Err(EventStoreError::InvalidArgument(format!(
                "event type {} is already registered to {}",
                repr_str(E::EVENT_TYPE),
                existing.type_name
            )));
        }
        self.by_name.insert(
            E::EVENT_TYPE,
            Registered {
                type_id: TypeId::of::<E>(),
                type_name: std::any::type_name::<E>(),
                decode: decode_as::<E>,
            },
        );
        Ok(self)
    }

    /// Every registered type name.
    #[must_use]
    pub fn types(&self) -> BTreeSet<&'static str> {
        self.by_name.keys().copied().collect()
    }

    /// Whether a type name is registered.
    #[must_use]
    pub fn contains(&self, event_type: &str) -> bool {
        self.by_name.contains_key(event_type)
    }

    /// The registered names, in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.by_name.keys().copied()
    }

    /// How many types are registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    /// Whether nothing is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    /// The type name and the JSON object of an event.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::UnknownEventType`] when its type is not
    /// registered (appending a type nobody can decode would poison the
    /// stream); [`EventStoreError::Payload`] when it does not serialize to
    /// a JSON object.
    pub fn encode(
        &self,
        event: &dyn AnyDomainEvent,
    ) -> Result<(&'static str, Map<String, Json>), EventStoreError> {
        let name: &'static str = event.event_type();
        match self.by_name.get(name) {
            Some(registered) if registered.type_id == event.as_any().type_id() => {}
            _ => {
                return Err(UnknownEventTypeError {
                    event_type: name.to_owned(),
                }
                .into());
            }
        }
        match event.to_json() {
            Ok(Json::Object(data)) => Ok((name, data)),
            Ok(other) => Err(EventStoreError::Payload {
                event_type: name.to_owned(),
                error: format!("expected a JSON object, got {other}"),
            }),
            Err(error) => Err(EventStoreError::Payload {
                event_type: name.to_owned(),
                error: error.to_string(),
            }),
        }
    }

    /// Decode a stored payload back into its type.
    ///
    /// # Errors
    ///
    /// [`EventStoreError::UnknownEventType`] when `event_type` is not
    /// registered; [`EventStoreError::Payload`] when `data` does not
    /// decode as the type.
    pub fn decode(
        &self,
        event_type: &str,
        data: Json,
    ) -> Result<Arc<dyn AnyDomainEvent>, EventStoreError> {
        let registered: &Registered =
            self.by_name
                .get(event_type)
                .ok_or_else(|| UnknownEventTypeError {
                    event_type: event_type.to_owned(),
                })?;
        (registered.decode)(data).map_err(|error| EventStoreError::Payload {
            event_type: event_type.to_owned(),
            error: error.to_string(),
        })
    }
}

/// Metadata appended alongside every event of one `append` call: Python's
/// `EventMetadata`.
///
/// `correlation_id` ties together everything one request or workflow
/// caused; `causation_id` names the message that directly caused the
/// event. The recording time is set by the store.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventMetadata {
    /// The workflow the event belongs to.
    pub correlation_id: Option<String>,
    /// The message that caused the event.
    pub causation_id: Option<String>,
    /// Any other JSON metadata.
    pub extra: Map<String, Json>,
}

/// An event as stored, returned by every read: Python's `RecordedEvent`.
#[derive(Debug, Clone)]
pub struct RecordedEvent {
    /// The event's unique id.
    pub event_id: Uuid,
    /// The stream it belongs to.
    pub stream_id: String,
    /// Its 0-based position in the stream.
    pub version: i64,
    /// Its position in the store-wide log (`$all`): `1, 2, 3, ...` in the
    /// SQL store.
    pub position: i64,
    /// The registered type name.
    pub event_type: String,
    /// The decoded payload.
    pub event: Arc<dyn AnyDomainEvent>,
    /// Correlation, causation and extras.
    pub metadata: EventMetadata,
    /// When the store recorded it.
    pub recorded_at: Option<DateTime<Utc>>,
}

impl RecordedEvent {
    /// The whole record as JSON: Python's `to_payload`, the body the SQL
    /// store writes to the outbox.
    ///
    /// Keys `event_id`, `stream_id`, `version`, `position`, `event_type`,
    /// `data`, `metadata` and `recorded_at` (`isoformat()`, or `null`).
    ///
    /// # Errors
    ///
    /// [`EventStoreError::Payload`] when the event does not serialize.
    pub fn to_payload(&self) -> Result<Map<String, Json>, EventStoreError> {
        let data: Json = self
            .event
            .to_json()
            .map_err(|error| EventStoreError::Payload {
                event_type: self.event_type.clone(),
                error: error.to_string(),
            })?;
        let mut payload: Map<String, Json> = Map::new();
        payload.insert(
            "event_id".to_owned(),
            Json::from(self.event_id.hyphenated().to_string()),
        );
        payload.insert("stream_id".to_owned(), Json::from(self.stream_id.as_str()));
        payload.insert("version".to_owned(), Json::from(self.version));
        payload.insert("position".to_owned(), Json::from(self.position));
        payload.insert(
            "event_type".to_owned(),
            Json::from(self.event_type.as_str()),
        );
        payload.insert("data".to_owned(), data);
        payload.insert(
            "metadata".to_owned(),
            serde_json::to_value(&self.metadata).unwrap_or(Json::Null),
        );
        payload.insert(
            "recorded_at".to_owned(),
            self.recorded_at
                .as_ref()
                .map_or(Json::Null, |at| Json::from(isoformat(at))),
        );
        Ok(payload)
    }
}

/// What an append wrote: Python's `AppendResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendResult {
    /// The stream version of the last appended event: the
    /// `expected_version` of the next append.
    pub version: i64,
    /// The `$all` position of the last appended event.
    pub position: i64,
    /// The ids given to the appended events, in order.
    pub event_ids: Vec<Uuid>,
}

/// A saved aggregate state, to skip replaying a long stream: Python's
/// `Snapshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The stream the state was built from.
    pub stream_id: String,
    /// The last stream version folded into `state`.
    pub version: i64,
    /// The JSON state.
    pub state: Map<String, Json>,
}
