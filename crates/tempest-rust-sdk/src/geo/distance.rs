//! Great-circle distance: the port of `tempest_fastapi_sdk.geo.distance`.

use super::schemas::Coordinate;

/// Mean Earth radius in kilometres (IUGG mean radius R1).
pub const EARTH_RADIUS_KM: f64 = 6371.0088;

/// The great-circle ("as the crow flies") distance between two
/// coordinates, in kilometres, by the Haversine formula: `haversine_km`.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, haversine_km};
///
/// let sao_paulo = Coordinate::new(-23.5505, -46.6333);
/// let rio = Coordinate::new(-22.9068, -43.1729);
/// assert_eq!(haversine_km(&sao_paulo, &rio).round(), 361.0);
/// ```
#[must_use]
pub fn haversine_km(origin: &Coordinate, destination: &Coordinate) -> f64 {
    let lat1: f64 = origin.latitude.to_radians();
    let lat2: f64 = destination.latitude.to_radians();
    let d_lat: f64 = (destination.latitude - origin.latitude).to_radians();
    let d_lon: f64 = (destination.longitude - origin.longitude).to_radians();
    let a: f64 =
        (d_lat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (d_lon / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_KM * a.sqrt().asin()
}
