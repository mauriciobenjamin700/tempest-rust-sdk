//! Real road routing via OSRM: the port of `tempest_fastapi_sdk.geo.routing`.
//!
//! [`RoutingBackend`] and its schemas compile with `geo` alone; [`OsrmBackend`]
//! lives behind `http`, reusing the crate's [`HttpClient`](crate::http_client::HttpClient).
//! Because the public demo server at [`DEFAULT_OSRM_BASE_URL`] only exposes the
//! `driving` profile, non-car modes reuse the car's road distance and scale the
//! duration by [`duration_factor`](super::duration_factor).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use super::enums::TravelModeEnum;
use super::schemas::{Coordinate, DistanceMatrix, RouteThroughResult, TravelEstimate};

#[cfg(feature = "http")]
use serde_json::{Map, Value};

#[cfg(feature = "http")]
use super::estimate::duration_factor;
#[cfg(feature = "http")]
use super::polyline::{DEFAULT_POLYLINE_PRECISION, decode_polyline};
#[cfg(feature = "http")]
use crate::http_client::{HttpClient, RequestOptions};
#[cfg(feature = "http")]
use crate::python::{is_truthy, parse_float, repr_float, repr_value};

/// Public OSRM demo server: `DEFAULT_OSRM_BASE_URL`. Car profile only;
/// rate-limited, best-effort.
pub const DEFAULT_OSRM_BASE_URL: &str = "https://router.project-osrm.org";

/// OSRM profile serving each travel mode by default: `DEFAULT_MODE_PROFILES`.
///
/// The public demo only ships the `driving` profile, so every mode maps to it
/// and non-car modes are derived by scaling the car duration. Override on
/// [`OsrmBackendOptions::mode_profiles`] when self-hosting `foot`/`bike`
/// profiles.
pub const DEFAULT_MODE_PROFILES: &[(TravelModeEnum, &str)] = &[
    (TravelModeEnum::Car, "driving"),
    (TravelModeEnum::Motorcycle, "driving"),
    (TravelModeEnum::Bus, "driving"),
    (TravelModeEnum::Bicycle, "driving"),
    (TravelModeEnum::Pedestrian, "driving"),
];

/// Most points [`OsrmBackend`] sends in one `route_through` request:
/// `DEFAULT_OSRM_MAX_POINTS`.
///
/// Matches the public demo at `router.project-osrm.org` (500 coordinates
/// accepted, 501 refused with `TooBig`).
pub const DEFAULT_OSRM_MAX_POINTS: usize = 500;

/// Boxed future returned by [`RoutingBackend`] methods.
pub type RoutingFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, RoutingError>> + Send + 'a>>;

/// Why a routing call or backend configuration failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoutingError {
    /// An argument or configuration out of its domain: Python's `ValueError`.
    InvalidInput(String),
    /// Transport, HTTP status, or malformed OSRM response: Python's
    /// `RuntimeError`.
    Backend(String),
}

impl fmt::Display for RoutingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) | Self::Backend(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for RoutingError {}

/// Keyword arguments of [`RoutingBackend::route`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteOptions {
    /// Travel mode to estimate for. Default [`TravelModeEnum::Car`].
    pub mode: TravelModeEnum,
    /// Whether to decode and include the route geometry. Default `false`.
    pub with_geometry: bool,
}

impl Default for RouteOptions {
    fn default() -> Self {
        Self {
            mode: TravelModeEnum::Car,
            with_geometry: false,
        }
    }
}

/// Keyword arguments of [`RoutingBackend::route_through`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteThroughOptions {
    /// Travel mode to estimate for. Default [`TravelModeEnum::Car`].
    pub mode: TravelModeEnum,
    /// Whether to decode and include the route geometry. Default `false`.
    pub with_geometry: bool,
}

impl Default for RouteThroughOptions {
    fn default() -> Self {
        Self {
            mode: TravelModeEnum::Car,
            with_geometry: false,
        }
    }
}

/// A source of real road distance and duration between points: Python's
/// `RoutingBackend`.
pub trait RoutingBackend: Send + Sync {
    /// Return a road [`TravelEstimate`] from `origin` to `destination`.
    fn route<'a>(
        &'a self,
        origin: &'a Coordinate,
        destination: &'a Coordinate,
        options: RouteOptions,
    ) -> RoutingFuture<'a, TravelEstimate>;

    /// Return a route through two or more points, with one leg per stretch.
    fn route_through<'a>(
        &'a self,
        points: &'a [Coordinate],
        options: RouteThroughOptions,
    ) -> RoutingFuture<'a, RouteThroughResult>;

    /// Return a many-to-many distance/duration matrix.
    ///
    /// When `destinations` is `None`, the matrix is square (`sources` ×
    /// `sources`).
    fn matrix<'a>(
        &'a self,
        sources: &'a [Coordinate],
        destinations: Option<&'a [Coordinate]>,
        mode: TravelModeEnum,
    ) -> RoutingFuture<'a, DistanceMatrix>;
}

/// Keyword arguments of [`OsrmBackend::new`]: Python's `OSRMBackend`.
#[cfg(feature = "http")]
#[derive(Debug, Clone, PartialEq)]
pub struct OsrmBackendOptions {
    /// Root URL of the OSRM server (trailing slashes are stripped).
    pub base_url: String,
    /// Optional per-mode duration multiplier map applied to the car duration.
    pub mode_duration_factors: Option<Vec<(TravelModeEnum, f64)>>,
    /// Optional per-mode OSRM profile map; falls back to
    /// [`DEFAULT_MODE_PROFILES`].
    pub mode_profiles: Option<Vec<(TravelModeEnum, String)>>,
    /// Most points [`OsrmBackend::route_through`] accepts; must be at least 2.
    pub max_points: usize,
}

#[cfg(feature = "http")]
impl Default for OsrmBackendOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OSRM_BASE_URL.to_owned(),
            mode_duration_factors: None,
            mode_profiles: None,
            max_points: DEFAULT_OSRM_MAX_POINTS,
        }
    }
}

/// Route trips through an OSRM HTTP server: Python's `OSRMBackend`.
///
/// Uses an injected [`HttpClient`], so connection pooling, retries, circuit
/// breaking and timeouts are owned by the caller.
#[cfg(feature = "http")]
#[derive(Debug, Clone)]
pub struct OsrmBackend {
    http: HttpClient,
    base_url: String,
    factors: Option<Vec<(TravelModeEnum, f64)>>,
    profiles: Vec<(TravelModeEnum, String)>,
    max_points: usize,
}

#[cfg(feature = "http")]
impl OsrmBackend {
    /// Build a backend targeting an OSRM server over `http_client`.
    ///
    /// # Errors
    ///
    /// [`RoutingError::InvalidInput`] if `options.max_points` is lower than 2.
    pub fn new(http_client: HttpClient, options: OsrmBackendOptions) -> Result<Self, RoutingError> {
        if options.max_points < 2 {
            return Err(RoutingError::InvalidInput(
                "max_points must be at least 2".to_owned(),
            ));
        }
        let profiles: Vec<(TravelModeEnum, String)> = match options.mode_profiles {
            Some(custom) if !custom.is_empty() => custom,
            _ => DEFAULT_MODE_PROFILES
                .iter()
                .map(|(mode, name)| (*mode, (*name).to_owned()))
                .collect(),
        };
        Ok(Self {
            http: http_client,
            base_url: options.base_url.trim_end_matches('/').to_owned(),
            factors: options.mode_duration_factors,
            profiles,
            max_points: options.max_points,
        })
    }

    /// Root URL of the OSRM server, without trailing slashes.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Maximum number of points [`route_through`](RoutingBackend::route_through)
    /// sends in one request.
    #[must_use]
    pub const fn max_points(&self) -> usize {
        self.max_points
    }

    fn profile(&self, mode: TravelModeEnum) -> &str {
        self.profiles
            .iter()
            .find(|(candidate, _)| *candidate == mode)
            .map_or("driving", |(_, name)| name.as_str())
    }

    async fn fetch_json(
        &self,
        url: &str,
        params: Vec<(String, String)>,
        prefix: &str,
    ) -> Result<Map<String, Value>, RoutingError> {
        let response = self
            .http
            .get(
                url,
                RequestOptions {
                    params: Some(params),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| RoutingError::Backend(format!("{prefix}: {error}")))?;
        if !response.is_success() {
            return Err(RoutingError::Backend(format!(
                "{prefix}: HTTP {} from {}",
                response.status, response.url
            )));
        }
        let payload: Value = response
            .json()
            .map_err(|error| RoutingError::Backend(format!("{prefix}: {error}")))?;
        match payload {
            Value::Object(map) => Ok(map),
            _ => Err(RoutingError::Backend(format!(
                "{prefix}: expected JSON object"
            ))),
        }
    }

    async fn route_impl(
        &self,
        origin: &Coordinate,
        destination: &Coordinate,
        options: RouteOptions,
    ) -> Result<TravelEstimate, RoutingError> {
        let coords: String = format!(
            "{},{};{},{}",
            repr_float(origin.longitude),
            repr_float(origin.latitude),
            repr_float(destination.longitude),
            repr_float(destination.latitude)
        );
        let url: String = format!(
            "{}/route/v1/{}/{coords}",
            self.base_url,
            self.profile(options.mode)
        );
        let params: Vec<(String, String)> = vec![
            (
                "overview".to_owned(),
                if options.with_geometry {
                    "full"
                } else {
                    "false"
                }
                .to_owned(),
            ),
            ("geometries".to_owned(), "polyline".to_owned()),
        ];
        let payload: Map<String, Value> =
            self.fetch_json(&url, params, "OSRM request failed").await?;
        let route: &Map<String, Value> = first_route(&payload)?;
        let distance_km: f64 = required_float(route, "distance")? / 1000.0;
        let car_minutes: f64 = required_float(route, "duration")? / 60.0;
        let geometry: Vec<Coordinate> = decode_route_geometry(route, options.with_geometry)?;
        let duration_minutes: f64 =
            car_minutes * duration_factor(options.mode, self.factors.as_deref());
        Ok(TravelEstimate {
            mode: options.mode,
            distance_km,
            duration_minutes,
            source: "osrm".to_owned(),
            geometry,
        })
    }

    async fn route_through_impl(
        &self,
        points: &[Coordinate],
        options: RouteThroughOptions,
    ) -> Result<RouteThroughResult, RoutingError> {
        if points.len() < 2 {
            return Err(RoutingError::InvalidInput(
                "a route needs at least two points".to_owned(),
            ));
        }
        if points.len() > self.max_points {
            return Err(RoutingError::InvalidInput(format!(
                "route_through got {} points; this backend accepts at most {} (max_points)",
                points.len(),
                self.max_points
            )));
        }
        let coords: String = points
            .iter()
            .map(|point| {
                format!(
                    "{},{}",
                    repr_float(point.longitude),
                    repr_float(point.latitude)
                )
            })
            .collect::<Vec<String>>()
            .join(";");
        let url: String = format!(
            "{}/route/v1/{}/{coords}",
            self.base_url,
            self.profile(options.mode)
        );
        let params: Vec<(String, String)> = vec![
            (
                "overview".to_owned(),
                if options.with_geometry {
                    "full"
                } else {
                    "false"
                }
                .to_owned(),
            ),
            ("geometries".to_owned(), "polyline".to_owned()),
        ];
        let payload: Map<String, Value> =
            self.fetch_json(&url, params, "OSRM request failed").await?;
        let route: &Map<String, Value> = first_route(&payload)?;
        let raw_legs: &[Value] = match route.get("legs") {
            Some(Value::Array(items)) => items.as_slice(),
            None | Some(Value::Null) => &[],
            _ => {
                return Err(RoutingError::Backend(
                    "OSRM answered an unexpected route: invalid legs".to_owned(),
                ));
            }
        };
        if raw_legs.len() != points.len() - 1 {
            return Err(RoutingError::Backend(format!(
                "OSRM returned {} legs for {} points",
                raw_legs.len(),
                points.len()
            )));
        }
        let factor: f64 = duration_factor(options.mode, self.factors.as_deref());
        let mut legs: Vec<TravelEstimate> = Vec::with_capacity(raw_legs.len());
        for raw_leg in raw_legs {
            let leg_map: &Map<String, Value> = raw_leg.as_object().ok_or_else(|| {
                RoutingError::Backend(
                    "OSRM answered an unexpected route: leg is not an object".to_owned(),
                )
            })?;
            let leg_distance: f64 = required_float(leg_map, "distance")? / 1000.0;
            let leg_duration: f64 = required_float(leg_map, "duration")? / 60.0 * factor;
            legs.push(TravelEstimate {
                mode: options.mode,
                distance_km: leg_distance,
                duration_minutes: leg_duration,
                source: "osrm".to_owned(),
                geometry: Vec::new(),
            });
        }
        let geometry: Vec<Coordinate> = decode_route_geometry(route, options.with_geometry)?;
        let distance_km: f64 = required_float(route, "distance")? / 1000.0;
        let duration_minutes: f64 = required_float(route, "duration")? / 60.0 * factor;
        Ok(RouteThroughResult {
            mode: options.mode,
            distance_km,
            duration_minutes,
            source: "osrm".to_owned(),
            geometry,
            legs,
        })
    }

    async fn matrix_impl(
        &self,
        sources: &[Coordinate],
        destinations: Option<&[Coordinate]>,
        mode: TravelModeEnum,
    ) -> Result<DistanceMatrix, RoutingError> {
        if sources.is_empty() {
            return Err(RoutingError::InvalidInput(
                "sources must not be empty".to_owned(),
            ));
        }
        let targets: &[Coordinate] = destinations.unwrap_or(sources);
        let coords: String = sources
            .iter()
            .chain(targets.iter())
            .map(|point| {
                format!(
                    "{},{}",
                    repr_float(point.longitude),
                    repr_float(point.latitude)
                )
            })
            .collect::<Vec<String>>()
            .join(";");
        let source_idx: String = (0..sources.len())
            .map(|index| index.to_string())
            .collect::<Vec<String>>()
            .join(";");
        let dest_idx: String = (sources.len()..sources.len() + targets.len())
            .map(|index| index.to_string())
            .collect::<Vec<String>>()
            .join(";");
        let params: Vec<(String, String)> = vec![
            ("annotations".to_owned(), "distance,duration".to_owned()),
            ("sources".to_owned(), source_idx),
            ("destinations".to_owned(), dest_idx),
        ];
        let url: String = format!("{}/table/v1/{}/{coords}", self.base_url, self.profile(mode));
        let payload: Map<String, Value> = self
            .fetch_json(&url, params, "OSRM table request failed")
            .await?;
        let code: &Value = payload.get("code").unwrap_or(&Value::Null);
        if code.as_str() != Some("Ok") {
            return Err(RoutingError::Backend(format!(
                "OSRM returned no table (code={})",
                repr_value(code)
            )));
        }
        let factor: f64 = duration_factor(mode, self.factors.as_deref());
        let distances_km: Vec<Vec<f64>> =
            parse_matrix_grid(payload.get("distances"), |v| v / 1000.0)?;
        let durations_minutes: Vec<Vec<f64>> =
            parse_matrix_grid(payload.get("durations"), |v| v / 60.0 * factor)?;
        Ok(DistanceMatrix {
            sources: sources.to_vec(),
            destinations: targets.to_vec(),
            distances_km,
            durations_minutes,
            mode,
            source_label: "osrm".to_owned(),
        })
    }
}

#[cfg(feature = "http")]
impl RoutingBackend for OsrmBackend {
    fn route<'a>(
        &'a self,
        origin: &'a Coordinate,
        destination: &'a Coordinate,
        options: RouteOptions,
    ) -> RoutingFuture<'a, TravelEstimate> {
        Box::pin(self.route_impl(origin, destination, options))
    }

    fn route_through<'a>(
        &'a self,
        points: &'a [Coordinate],
        options: RouteThroughOptions,
    ) -> RoutingFuture<'a, RouteThroughResult> {
        Box::pin(self.route_through_impl(points, options))
    }

    fn matrix<'a>(
        &'a self,
        sources: &'a [Coordinate],
        destinations: Option<&'a [Coordinate]>,
        mode: TravelModeEnum,
    ) -> RoutingFuture<'a, DistanceMatrix> {
        Box::pin(self.matrix_impl(sources, destinations, mode))
    }
}

#[cfg(feature = "http")]
fn first_route(payload: &Map<String, Value>) -> Result<&Map<String, Value>, RoutingError> {
    let code: &Value = payload.get("code").unwrap_or(&Value::Null);
    let routes: Option<&Vec<Value>> = payload.get("routes").and_then(Value::as_array);
    if code.as_str() != Some("Ok") || routes.is_none_or(Vec::is_empty) {
        return Err(RoutingError::Backend(format!(
            "OSRM returned no route (code={})",
            repr_value(code)
        )));
    }
    routes
        .and_then(|list| list.first())
        .and_then(Value::as_object)
        .ok_or_else(|| {
            RoutingError::Backend(
                "OSRM answered an unexpected route: first route is not an object".to_owned(),
            )
        })
}

#[cfg(feature = "http")]
fn json_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => parse_float(text),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

#[cfg(feature = "http")]
fn required_float(map: &Map<String, Value>, field: &str) -> Result<f64, RoutingError> {
    let value: &Value = map.get(field).ok_or_else(|| {
        RoutingError::Backend(format!(
            "OSRM answered an unexpected route: missing '{field}'"
        ))
    })?;
    json_float(value).ok_or_else(|| {
        RoutingError::Backend(format!(
            "OSRM answered an unexpected route: invalid '{field}'"
        ))
    })
}

#[cfg(feature = "http")]
fn decode_route_geometry(
    route: &Map<String, Value>,
    with_geometry: bool,
) -> Result<Vec<Coordinate>, RoutingError> {
    if !with_geometry {
        return Ok(Vec::new());
    }
    let Some(raw) = route.get("geometry").filter(|value| is_truthy(value)) else {
        return Ok(Vec::new());
    };
    let encoded: &str = raw.as_str().ok_or_else(|| {
        RoutingError::Backend(
            "OSRM answered an unexpected route: geometry is not a string".to_owned(),
        )
    })?;
    decode_polyline(encoded, DEFAULT_POLYLINE_PRECISION).map_err(|error| {
        RoutingError::Backend(format!("OSRM answered an unexpected route: {error}"))
    })
}

#[cfg(feature = "http")]
fn parse_matrix_grid(
    raw: Option<&Value>,
    convert: impl Fn(f64) -> f64,
) -> Result<Vec<Vec<f64>>, RoutingError> {
    let Some(value) = raw else {
        return Ok(Vec::new());
    };
    let rows: &Vec<Value> = value.as_array().ok_or_else(|| {
        RoutingError::Backend("OSRM answered an unexpected table: matrix is not a list".to_owned())
    })?;
    let mut grid: Vec<Vec<f64>> = Vec::with_capacity(rows.len());
    for row in rows {
        let cells: &Vec<Value> = row.as_array().ok_or_else(|| {
            RoutingError::Backend("OSRM answered an unexpected table: row is not a list".to_owned())
        })?;
        let mut parsed_row: Vec<f64> = Vec::with_capacity(cells.len());
        for cell in cells {
            let number: f64 = json_float(cell).ok_or_else(|| {
                RoutingError::Backend(
                    "OSRM answered an unexpected table: cell is not numeric".to_owned(),
                )
            })?;
            parsed_row.push(convert(number));
        }
        grid.push(parsed_row);
    }
    Ok(grid)
}
