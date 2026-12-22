//! The privacy and cleaning rules of the fleet traffic, and what the
//! aggregator refuses: part of `tempest_fastapi_sdk.geo.traffic`.

use std::fmt;

use super::map_matching::RoadMatchError;
use super::match_quality::MatchQualityError;

/// Least `min_devices` accepted: `TRAFFIC_MIN_DEVICES_FLOOR`. One device per
/// edge is not anonymity.
pub const TRAFFIC_MIN_DEVICES_FLOOR: usize = 2;

/// The privacy and cleaning rules of a [`TrafficAggregator`](super::TrafficAggregator):
/// `TrafficPrivacy`.
///
/// The distinct-device count of an edge is taken per salt epoch (each one
/// `window_seconds` long, with its own salt) and the window's count is the
/// largest of the epochs it overlaps: hashes of two epochs never match, so
/// adding them would count a device twice; the maximum can only
/// under-count.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrafficPrivacy {
    /// The k: an edge is published only when this many distinct devices
    /// drove it in the window.
    pub min_devices: usize,
    /// Sliding window of the snapshot, and the life of each hash salt, in
    /// seconds.
    pub window_seconds: u32,
    /// Positions this close to the start of a trip, or to where the device
    /// is when the trip ends, are never aggregated.
    pub trim_radius_m: f64,
    /// Silence after which a device's trip is over (its pending stretch is
    /// dropped) and the next position starts a new one.
    pub trip_gap_seconds: f64,
    /// Positions reporting a worse `accuracy_m` are dropped.
    pub max_accuracy_m: f64,
    /// A position implying a faster move from the previous kept one is
    /// dropped as an outlier; speed samples above it are discarded.
    pub max_speed_kmh: f64,
    /// Least distance driven on an edge for a pass to become a speed
    /// sample.
    pub min_edge_coverage_m: f64,
}

/// k 5, 5-minute window, 200 m trim, 5-minute trip gap, 50 m accuracy:
/// `DEFAULT_TRAFFIC_PRIVACY`.
pub const DEFAULT_TRAFFIC_PRIVACY: TrafficPrivacy = TrafficPrivacy {
    min_devices: 5,
    window_seconds: 300,
    trim_radius_m: 200.0,
    trip_gap_seconds: 300.0,
    max_accuracy_m: 50.0,
    max_speed_kmh: 200.0,
    min_edge_coverage_m: 10.0,
};

impl Default for TrafficPrivacy {
    fn default() -> Self {
        DEFAULT_TRAFFIC_PRIVACY
    }
}

impl TrafficPrivacy {
    /// Check the rules. [`TrafficAggregator::new`](super::TrafficAggregator::new) does it too.
    ///
    /// # Errors
    ///
    /// [`TrafficError::InvalidPrivacy`] when `min_devices` is below
    /// [`TRAFFIC_MIN_DEVICES_FLOOR`], `window_seconds` is `0`, or a
    /// distance, speed or time is not positive.
    pub fn validate(&self) -> Result<(), TrafficError> {
        let refuse = |message: String| Err(TrafficError::InvalidPrivacy(message));
        if self.min_devices < TRAFFIC_MIN_DEVICES_FLOOR {
            return refuse(format!(
                "min_devices must be at least {TRAFFIC_MIN_DEVICES_FLOOR}: one device per edge is \
                 a trace, not traffic"
            ));
        }
        if self.window_seconds < 1 {
            return refuse("window_seconds must be at least 1".to_owned());
        }
        for (name, value) in [
            ("trim_radius_m", self.trim_radius_m),
            ("trip_gap_seconds", self.trip_gap_seconds),
            ("max_accuracy_m", self.max_accuracy_m),
            ("max_speed_kmh", self.max_speed_kmh),
        ] {
            if value.is_nan() || value <= 0.0 {
                return refuse(format!("{name} must be positive"));
            }
        }
        if self.min_edge_coverage_m < 0.0 {
            return refuse("min_edge_coverage_m must be >= 0".to_owned());
        }
        Ok(())
    }
}

/// Why the aggregator refused its options or a trip's dimensions: Python's
/// `ValueError`, with the same messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrafficError {
    /// A privacy rule out of its domain.
    InvalidPrivacy(String),
    /// The map-matching options are not valid.
    Matching(RoadMatchError),
    /// The quality options, or a trip's dimensions, are not valid.
    Quality(MatchQualityError),
    /// Dimensions came to an aggregator that does not measure quality.
    DimensionsWithoutQuality,
}

impl fmt::Display for TrafficError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPrivacy(message) => formatter.write_str(message),
            Self::Matching(error) => error.fmt(formatter),
            Self::Quality(error) => error.fmt(formatter),
            Self::DimensionsWithoutQuality => {
                formatter.write_str("dimensions need TrafficAggregator(quality=...)")
            }
        }
    }
}

impl std::error::Error for TrafficError {}

impl From<RoadMatchError> for TrafficError {
    fn from(error: RoadMatchError) -> Self {
        Self::Matching(error)
    }
}

impl From<MatchQualityError> for TrafficError {
    fn from(error: MatchQualityError) -> Self {
        Self::Quality(error)
    }
}
