//! The offline travel estimate, Haversine × circuity factor at an average
//! speed: the port of `tempest_fastapi_sdk.geo.estimate`.
//!
//! No network: a fast, rough estimate for when no routing server is
//! reachable, or the fallback after one fails.

use std::fmt;

use super::distance::haversine_km;
use super::enums::TravelModeEnum;
use super::schemas::{Coordinate, RouteThroughResult, TravelEstimate};
use super::support::python_sum;

/// How much longer a real road is than the straight line between two
/// points: `DEFAULT_CIRCUITY_FACTOR`. Empirical factors sit around 1.2 to
/// 1.4.
pub const DEFAULT_CIRCUITY_FACTOR: f64 = 1.3;

/// Blended average car speed in km/h, urban and highway:
/// `DEFAULT_CAR_SPEED_KMH`.
pub const DEFAULT_CAR_SPEED_KMH: f64 = 50.0;

/// Duration multipliers relative to a car: `DEFAULT_MODE_DURATION_FACTORS`.
///
/// A bus is slower because of its stops, a motorcycle slightly faster
/// (lane filtering), a bicycle averages about 15 km/h and a pedestrian
/// about 5 km/h. Python's `dict` becomes a slice of pairs.
pub const DEFAULT_MODE_DURATION_FACTORS: &[(TravelModeEnum, f64)] = &[
    (TravelModeEnum::Car, 1.0),
    (TravelModeEnum::Motorcycle, 0.95),
    (TravelModeEnum::Bus, 1.6),
    (TravelModeEnum::Bicycle, 3.3),
    (TravelModeEnum::Pedestrian, 10.0),
];

/// An argument out of its domain: Python's `ValueError`, with its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateError {
    /// `car_speed_kmh` is zero or negative.
    CarSpeed,
    /// `circuity_factor` is zero or negative.
    CircuityFactor,
    /// A route through fewer than two points.
    TooFewPoints,
}

impl fmt::Display for EstimateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::CarSpeed => "car_speed_kmh must be positive",
            Self::CircuityFactor => "circuity_factor must be positive",
            Self::TooFewPoints => "a route needs at least two points",
        })
    }
}

impl std::error::Error for EstimateError {}

/// The keyword arguments of [`estimate_travel`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EstimateTravelOptions<'a> {
    /// Ratio of road distance to straight-line distance; must be positive.
    pub circuity_factor: f64,
    /// Blended average car speed in km/h; must be positive.
    pub car_speed_kmh: f64,
    /// Per-mode duration multipliers in place of
    /// [`DEFAULT_MODE_DURATION_FACTORS`]; a mode missing from them gets
    /// `1.0`.
    pub mode_duration_factors: Option<&'a [(TravelModeEnum, f64)]>,
}

impl Default for EstimateTravelOptions<'_> {
    fn default() -> Self {
        Self {
            circuity_factor: DEFAULT_CIRCUITY_FACTOR,
            car_speed_kmh: DEFAULT_CAR_SPEED_KMH,
            mode_duration_factors: None,
        }
    }
}

/// The keyword arguments of [`estimate_route_through`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EstimateRouteThroughOptions<'a> {
    /// Fill [`RouteThroughResult::geometry`] with the points themselves:
    /// straight lines, since there is no road network offline.
    pub with_geometry: bool,
    /// As [`EstimateTravelOptions::circuity_factor`].
    pub circuity_factor: f64,
    /// As [`EstimateTravelOptions::car_speed_kmh`].
    pub car_speed_kmh: f64,
    /// As [`EstimateTravelOptions::mode_duration_factors`].
    pub mode_duration_factors: Option<&'a [(TravelModeEnum, f64)]>,
}

impl Default for EstimateRouteThroughOptions<'_> {
    fn default() -> Self {
        Self {
            with_geometry: false,
            circuity_factor: DEFAULT_CIRCUITY_FACTOR,
            car_speed_kmh: DEFAULT_CAR_SPEED_KMH,
            mode_duration_factors: None,
        }
    }
}

/// The duration multiplier of `mode` relative to a car: `duration_factor`.
///
/// Looks `mode` up in `factors`, or in [`DEFAULT_MODE_DURATION_FACTORS`]
/// when `None`, and falls back to `1.0`.
#[must_use]
pub fn duration_factor(mode: TravelModeEnum, factors: Option<&[(TravelModeEnum, f64)]>) -> f64 {
    factors
        .unwrap_or(DEFAULT_MODE_DURATION_FACTORS)
        .iter()
        .find(|(candidate, _)| *candidate == mode)
        .map_or(1.0, |(_, factor)| *factor)
}

/// Road distance and travel time for one mode, offline: `estimate_travel`.
///
/// The distance is the Haversine distance times the circuity factor; the
/// time is that distance at the car's average speed, times the mode's
/// [`duration_factor`]. The result has `source = "heuristic"`.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, EstimateTravelOptions, TravelModeEnum, estimate_travel};
///
/// let sao_paulo = Coordinate::new(-23.5505, -46.6333);
/// let rio = Coordinate::new(-22.9068, -43.1729);
/// let estimate = estimate_travel(&sao_paulo, &rio, TravelModeEnum::Bus, &EstimateTravelOptions::default())
///     .expect("positive options");
/// assert_eq!(estimate.distance_km.round(), 469.0);
/// assert_eq!(estimate.source, "heuristic");
/// ```
///
/// # Errors
///
/// [`EstimateError::CarSpeed`] or [`EstimateError::CircuityFactor`] when
/// the option is not positive.
pub fn estimate_travel(
    origin: &Coordinate,
    destination: &Coordinate,
    mode: TravelModeEnum,
    options: &EstimateTravelOptions<'_>,
) -> Result<TravelEstimate, EstimateError> {
    if options.car_speed_kmh <= 0.0 {
        return Err(EstimateError::CarSpeed);
    }
    if options.circuity_factor <= 0.0 {
        return Err(EstimateError::CircuityFactor);
    }
    let distance_km: f64 = haversine_km(origin, destination) * options.circuity_factor;
    let car_minutes: f64 = distance_km / options.car_speed_kmh * 60.0;
    let duration_minutes: f64 = car_minutes * duration_factor(mode, options.mode_duration_factors);
    Ok(TravelEstimate {
        mode,
        distance_km,
        duration_minutes,
        source: "heuristic".to_owned(),
        geometry: Vec::new(),
    })
}

/// A route through several points, offline and leg by leg:
/// `estimate_route_through`.
///
/// Each consecutive pair goes through [`estimate_travel`]; the totals are
/// the sums of the legs, added as Python's `sum()`.
///
/// # Errors
///
/// [`EstimateError::TooFewPoints`] with fewer than two points, then the
/// errors of [`estimate_travel`].
pub fn estimate_route_through(
    points: &[Coordinate],
    mode: TravelModeEnum,
    options: &EstimateRouteThroughOptions<'_>,
) -> Result<RouteThroughResult, EstimateError> {
    if points.len() < 2 {
        return Err(EstimateError::TooFewPoints);
    }
    let travel: EstimateTravelOptions<'_> = EstimateTravelOptions {
        circuity_factor: options.circuity_factor,
        car_speed_kmh: options.car_speed_kmh,
        mode_duration_factors: options.mode_duration_factors,
    };
    let legs: Vec<TravelEstimate> = points
        .windows(2)
        .map(|pair| estimate_travel(&pair[0], &pair[1], mode, &travel))
        .collect::<Result<_, _>>()?;
    Ok(RouteThroughResult {
        mode,
        distance_km: python_sum(legs.iter().map(|leg| leg.distance_km)),
        duration_minutes: python_sum(legs.iter().map(|leg| leg.duration_minutes)),
        source: "heuristic".to_owned(),
        geometry: if options.with_geometry {
            points.to_vec()
        } else {
            Vec::new()
        },
        legs,
    })
}
