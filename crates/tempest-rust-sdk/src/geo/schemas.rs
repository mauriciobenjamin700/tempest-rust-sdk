//! The schemas of `tempest_fastapi_sdk.geo.schemas` the offline helpers
//! use: the coordinate and the box every helper shares, and the travel
//! estimates. `GridCellSchema` lives with the grid.

use serde::Serialize;

use super::enums::TravelModeEnum;

/// A geographic point in decimal degrees (WGS84): `Coordinate`.
///
/// Parsed from input ([`Schema`](crate::Schema)), the latitude must be in
/// `[-90, 90]` and the longitude in `[-180, 180]`, as Python's
/// `LatitudeField` / `LongitudeField`. Built in code, the fields are taken
/// as given.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, crate::Schema)]
pub struct Coordinate {
    /// Latitude in decimal degrees.
    #[schema(title = "Latitude", ge = -90, le = 90)]
    pub latitude: f64,
    /// Longitude in decimal degrees.
    #[schema(title = "Longitude", ge = -180, le = 180)]
    pub longitude: f64,
}

impl Coordinate {
    /// A coordinate from its latitude and longitude, in that order.
    #[must_use]
    pub const fn new(latitude: f64, longitude: f64) -> Self {
        Self {
            latitude,
            longitude,
        }
    }
}

/// An axis-aligned latitude/longitude box, the coarse first pass of a
/// radius search: `BoundingBox`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, crate::Schema)]
pub struct BoundingBox {
    /// Southern edge, decimal degrees.
    #[schema(title = "Min latitude", ge = -90, le = 90)]
    pub min_latitude: f64,
    /// Northern edge, decimal degrees.
    #[schema(title = "Max latitude", ge = -90, le = 90)]
    pub max_latitude: f64,
    /// Western edge, decimal degrees.
    #[schema(title = "Min longitude", ge = -180, le = 180)]
    pub min_longitude: f64,
    /// Eastern edge, decimal degrees.
    #[schema(title = "Max longitude", ge = -180, le = 180)]
    pub max_longitude: f64,
}

impl BoundingBox {
    /// Whether `point` falls inside the box, edges included.
    #[must_use]
    pub fn contains(&self, point: &Coordinate) -> bool {
        self.min_latitude <= point.latitude
            && point.latitude <= self.max_latitude
            && self.min_longitude <= point.longitude
            && point.longitude <= self.max_longitude
    }
}

/// An estimated road trip between two coordinates for a single mode:
/// `TravelEstimate`.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct TravelEstimate {
    /// The travel mode the estimate was computed for.
    #[schema(title = "Travel mode")]
    pub mode: TravelModeEnum,
    /// Road distance in kilometres, never negative.
    #[schema(title = "Distance (km)", ge = 0)]
    pub distance_km: f64,
    /// Estimated travel time in minutes, never negative.
    #[schema(title = "Duration (min)", ge = 0)]
    pub duration_minutes: f64,
    /// How the estimate was produced: `"heuristic"` (offline) or `"osrm"`.
    #[schema(title = "Estimate source", default = "heuristic")]
    pub source: String,
    /// The route as ordered coordinates; empty unless a routing backend
    /// was asked for it.
    #[schema(title = "Route geometry", default)]
    pub geometry: Vec<Coordinate>,
}

/// A road route through two or more points, one leg per stretch:
/// `RouteThroughResult`.
///
/// `legs[i]` goes from `points[i]` to `points[i + 1]`, so a route through
/// `N` points has `N - 1` legs whose distances and durations add up to the
/// totals.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct RouteThroughResult {
    /// The travel mode the route was computed for.
    #[schema(title = "Travel mode")]
    pub mode: TravelModeEnum,
    /// Total road distance in kilometres.
    #[schema(title = "Distance (km)", ge = 0)]
    pub distance_km: f64,
    /// Total travel time in minutes.
    #[schema(title = "Duration (min)", ge = 0)]
    pub duration_minutes: f64,
    /// How the route was produced: `"osrm"` or `"heuristic"`.
    #[schema(title = "Route source", default = "heuristic")]
    pub source: String,
    /// The whole route as ordered coordinates; empty unless asked for. The
    /// offline estimate draws straight lines between the points.
    #[schema(title = "Route geometry", default)]
    pub geometry: Vec<Coordinate>,
    /// One [`TravelEstimate`] per consecutive pair of points.
    #[schema(title = "Legs", default)]
    pub legs: Vec<TravelEstimate>,
}

/// A many-to-many distance and duration matrix: `DistanceMatrix`.
///
/// `distances_km[i][j]` and `durations_minutes[i][j]` describe the trip
/// from `sources[i]` to `destinations[j]`. Nothing offline fills it yet;
/// it is the shape a routing backend answers.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct DistanceMatrix {
    /// The origin coordinates, in row order.
    #[schema(title = "Sources", default)]
    pub sources: Vec<Coordinate>,
    /// The destination coordinates, in column order.
    #[schema(title = "Destinations", default)]
    pub destinations: Vec<Coordinate>,
    /// Road distance per `(source, destination)` pair.
    #[schema(title = "Distances (km)", default)]
    pub distances_km: Vec<Vec<f64>>,
    /// Travel time per `(source, destination)` pair.
    #[schema(title = "Durations (min)", default)]
    pub durations_minutes: Vec<Vec<f64>>,
    /// The travel mode the matrix was computed for.
    #[schema(title = "Travel mode", default = TravelModeEnum::Car)]
    pub mode: TravelModeEnum,
    /// How the matrix was produced.
    #[schema(title = "Matrix source", default = "osrm")]
    pub source_label: String,
}

impl Default for DistanceMatrix {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            destinations: Vec::new(),
            distances_km: Vec::new(),
            durations_minutes: Vec::new(),
            mode: TravelModeEnum::Car,
            source_label: "osrm".to_owned(),
        }
    }
}

/// Structured address parts of a [`GeocodeResult`]: `GeocodeAddress`.
///
/// Every field is optional because a coordinate in open country may have a
/// state and country without a postcode or city, and a backend that does not
/// return structured details leaves [`GeocodeResult::address`] as `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct GeocodeAddress {
    /// Municipality-level name, when the backend returned one.
    #[schema(title = "City")]
    pub city: Option<String>,
    /// First-level subdivision name, when available.
    #[schema(title = "State")]
    pub state: Option<String>,
    /// Short subdivision code (e.g. state abbreviation).
    #[schema(title = "State code")]
    pub state_code: Option<String>,
    /// Country name, when available.
    #[schema(title = "Country")]
    pub country: Option<String>,
    /// ISO 3166-1 alpha-2 country code, uppercase.
    #[schema(title = "Country code")]
    pub country_code: Option<String>,
    /// Postal code of the place, when it has one.
    #[schema(title = "Postcode")]
    pub postcode: Option<String>,
}

/// A resolved place from a geocoding backend: `GeocodeResult`.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct GeocodeResult {
    /// The resolved geographic point.
    #[schema(title = "Coordinate")]
    pub coordinate: Coordinate,
    /// Human-readable label for the resolved place.
    #[schema(title = "Display name")]
    pub display_name: String,
    /// Backend-specific place category (e.g. `"city"`, `"house"`), when
    /// available.
    #[schema(title = "Place type")]
    pub place_type: Option<String>,
    /// Structured address parts, when the backend returned them.
    #[schema(title = "Address")]
    pub address: Option<GeocodeAddress>,
    /// Axis-aligned geographic extent of the place, when available.
    #[schema(title = "Bounding box")]
    pub bounding_box: Option<BoundingBox>,
}
