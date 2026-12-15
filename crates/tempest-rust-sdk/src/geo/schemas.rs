//! The coordinate and the box every geo helper shares: the part of
//! `tempest_fastapi_sdk.geo.schemas` the offline math needs.

use serde::Serialize;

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
