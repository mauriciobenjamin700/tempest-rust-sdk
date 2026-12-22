//! What a moving device sends and what its viewers get: the schemas and
//! defaults of `tempest_fastapi_sdk.geo.live`.

use chrono::{DateTime, TimeDelta, Utc};
use serde::Serialize;
use serde_json::{Map, Value};

use super::schemas::Coordinate;
use crate::schemas::input::{
    AwareDatetime, FromInput, InputErrors, Schema, SchemaField, SchemaFields, not_an_object,
};
use crate::schemas::{Loc, utc_datetime};

/// How far in the future `recorded_at` may be before it is refused:
/// `LIVE_POSITION_MAX_CLOCK_SKEW`.
///
/// A phone's clock drifts a few seconds from the server's. Thirty seconds
/// absorbs that drift and still refuses a timestamp that is plainly wrong.
pub const LIVE_POSITION_MAX_CLOCK_SKEW: TimeDelta = TimeDelta::seconds(30);

/// First segment of every Redis key the store writes:
/// `DEFAULT_LIVE_POSITION_KEY_PREFIX`.
pub const DEFAULT_LIVE_POSITION_KEY_PREFIX: &str = "geo:live";

/// How long the latest position lives without a new one, five minutes:
/// `DEFAULT_LIVE_POSITION_TTL_SECONDS`.
///
/// Long enough to survive a tunnel, short enough that a phone that stopped
/// sending does not leave a stale marker behind.
pub const DEFAULT_LIVE_POSITION_TTL_SECONDS: u64 = 300;

/// Least time between two accepted positions on one channel:
/// `DEFAULT_LIVE_POSITION_INTERVAL_SECONDS`.
pub const DEFAULT_LIVE_POSITION_INTERVAL_SECONDS: f64 = 5.0;

/// Least movement, in meters, for a new position to be accepted:
/// `DEFAULT_LIVE_POSITION_MIN_DISTANCE_M`.
///
/// About the accuracy of a phone GPS in the open; below it, the movement is
/// mostly noise.
pub const DEFAULT_LIVE_POSITION_MIN_DISTANCE_M: f64 = 10.0;

/// SSE event name of an accepted position: `DEFAULT_LIVE_POSITION_EVENT`.
pub const DEFAULT_LIVE_POSITION_EVENT: &str = "live_position";

/// SSE event name sent when a channel is cleared:
/// `DEFAULT_LIVE_POSITION_CLEARED_EVENT`.
pub const DEFAULT_LIVE_POSITION_CLEARED_EVENT: &str = "live_position_cleared";

/// Python's `_not_in_future`.
fn not_in_future(value: AwareDatetime) -> Result<AwareDatetime, String> {
    if value.0 > Utc::now() + LIVE_POSITION_MAX_CLOCK_SKEW {
        return Err("recorded_at is in the future".to_owned());
    }
    Ok(value)
}

/// The fields as they arrive: `recorded_at` must carry a timezone, which
/// `DateTime<Utc>` alone cannot tell.
#[derive(crate::Schema)]
struct RawLivePosition {
    #[schema(title = "Latitude", ge = -90, le = 90)]
    lat: f64,
    #[schema(title = "Longitude", ge = -180, le = 180)]
    lng: f64,
    #[schema(title = "Accuracy (m)", ge = 0)]
    accuracy_m: Option<f64>,
    #[schema(title = "Speed (km/h)", ge = 0)]
    speed_kmh: Option<f64>,
    #[schema(title = "Heading", ge = 0, lt = 360)]
    heading: Option<f64>,
    #[schema(title = "Recorded at", validate = not_in_future)]
    recorded_at: AwareDatetime,
}

/// One position reported by a moving device: `LivePositionSchema`.
///
/// Parsed from input, the coordinate, the heading and the speed must be in
/// range, and `recorded_at` must carry a timezone and not be more than
/// [`LIVE_POSITION_MAX_CLOCK_SKEW`] ahead of the server clock. Built in
/// code, the fields are taken as given.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::geo::LivePositionSchema;
///
/// let sent = json!({"lat": -5.0892, "lng": -42.8019, "recorded_at": "2026-01-01T09:00:00-03:00"});
/// let position = LivePositionSchema::model_validate(&sent).unwrap();
/// assert_eq!(position.recorded_at.to_rfc3339(), "2026-01-01T12:00:00+00:00");
///
/// let naive = json!({"lat": -5.0892, "lng": -42.8019, "recorded_at": "2026-01-01T09:00:00"});
/// assert!(LivePositionSchema::model_validate(&naive).is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LivePositionSchema {
    /// Latitude in decimal degrees, within `[-90, 90]`.
    pub lat: f64,
    /// Longitude in decimal degrees, within `[-180, 180]`.
    pub lng: f64,
    /// Horizontal accuracy radius reported by the device, in meters.
    pub accuracy_m: Option<f64>,
    /// Ground speed, in km/h.
    pub speed_kmh: Option<f64>,
    /// Direction of travel in degrees clockwise from true north, within
    /// `[0, 360)`.
    pub heading: Option<f64>,
    /// When the device took the fix.
    #[serde(with = "utc_datetime")]
    pub recorded_at: DateTime<Utc>,
}

impl LivePositionSchema {
    /// The position as a [`Coordinate`].
    #[must_use]
    pub const fn coordinate(&self) -> Coordinate {
        Coordinate::new(self.lat, self.lng)
    }
}

impl Schema for LivePositionSchema {
    const FIELDS: &'static [(&'static str, bool)] = RawLivePosition::FIELDS;

    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self> {
        let raw: RawLivePosition =
            RawLivePosition::from_object(object, loc, errors, missing_input)?;
        Some(Self {
            lat: raw.lat,
            lng: raw.lng,
            accuracy_m: raw.accuracy_m,
            speed_kmh: raw.speed_kmh,
            heading: raw.heading,
            recorded_at: raw.recorded_at.0,
        })
    }
}

impl SchemaFields for LivePositionSchema {
    fn fields() -> Vec<SchemaField> {
        RawLivePosition::fields()
    }
}

impl FromInput for LivePositionSchema {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        match input {
            Value::Object(object) => Self::from_object(object, loc, errors, input),
            other => {
                not_an_object(loc, other, errors);
                None
            }
        }
    }
}

/// Distance and time from the live position to one recipient's target:
/// `LiveEtaSchema`.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct LiveEtaSchema {
    /// The recipient's target point (a boarding stop, a door).
    #[schema(title = "Target")]
    pub target: Coordinate,
    /// Road distance to the target, in kilometers.
    #[schema(title = "Distance (km)", ge = 0)]
    pub distance_km: f64,
    /// Travel time to the target, in minutes.
    #[schema(title = "Duration (min)", ge = 0)]
    pub duration_minutes: f64,
    /// `"osrm"` (or whatever the routing backend stamps) when the matrix
    /// answered; `"heuristic"` when there is no backend or it failed.
    #[schema(title = "Source")]
    pub source: String,
}

/// The SSE payload one recipient gets for an accepted position:
/// `LivePositionEventSchema`.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct LivePositionEventSchema {
    /// The channel (trip, delivery, vehicle) the position belongs to.
    #[schema(title = "Channel id")]
    pub channel_id: String,
    /// The accepted position.
    #[schema(title = "Position")]
    pub position: LivePositionSchema,
    /// This recipient's ETA to their own target, when computed.
    #[schema(title = "ETA")]
    pub eta: Option<LiveEtaSchema>,
}
