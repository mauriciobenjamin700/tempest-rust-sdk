//! Offline spatial geometry: the port of `tempest_fastapi_sdk.geo.geometry`.
//!
//! A bounding box for a radius, in-memory radius filtering and nearest
//! ranking, point projection along a bearing, point-in-polygon, polygon
//! area and path length. Angles are decimal degrees (WGS84), distances
//! kilometres.

use std::fmt;

use super::distance::{EARTH_RADIUS_KM, haversine_km};
use super::schemas::{BoundingBox, Coordinate};
use super::support::{python_mod, python_sum};

/// An argument out of its domain: Python's `ValueError`, with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeometryError(pub String);

impl fmt::Display for GeometryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for GeometryError {}

/// The smallest lat/long box enclosing a radius around a point:
/// `bounding_box`.
///
/// The box over-covers the circle, so use it as a coarse pre-filter and
/// refine with [`haversine_km`]. Near the poles the longitude span is
/// clamped to the full `[-180, 180]`.
///
/// # Errors
///
/// [`GeometryError`] when `radius_km` is negative.
pub fn bounding_box(center: &Coordinate, radius_km: f64) -> Result<BoundingBox, GeometryError> {
    if radius_km < 0.0 {
        return Err(GeometryError("radius_km must be non-negative".to_owned()));
    }
    let lat_delta: f64 = (radius_km / EARTH_RADIUS_KM).to_degrees();
    let cos_lat: f64 = center.latitude.to_radians().cos();
    let lon_delta: f64 = if cos_lat <= 1e-12 {
        180.0
    } else {
        (radius_km / (EARTH_RADIUS_KM * cos_lat)).to_degrees()
    };
    Ok(BoundingBox {
        min_latitude: (-90.0_f64).max(center.latitude - lat_delta),
        max_latitude: 90.0_f64.min(center.latitude + lat_delta),
        min_longitude: (-180.0_f64).max(center.longitude - lon_delta),
        max_longitude: 180.0_f64.min(center.longitude + lon_delta),
    })
}

/// The items within `radius_km` (inclusive) of `center`, in input order:
/// `within_radius`. `key` reads an item's coordinate (Python's `key=`;
/// pass `|point| *point` for a list of coordinates).
pub fn within_radius<T>(
    center: &Coordinate,
    points: impl IntoIterator<Item = T>,
    radius_km: f64,
    key: impl Fn(&T) -> Coordinate,
) -> Vec<T> {
    points
        .into_iter()
        .filter(|item| haversine_km(center, &key(item)) <= radius_km)
        .collect()
}

/// The `k` items closest to `center`, nearest first (a stable sort, so
/// ties keep their input order): `nearest`.
///
/// # Errors
///
/// [`GeometryError`] when `k` is zero.
pub fn nearest<T>(
    center: &Coordinate,
    points: impl IntoIterator<Item = T>,
    k: usize,
    key: impl Fn(&T) -> Coordinate,
) -> Result<Vec<T>, GeometryError> {
    if k == 0 {
        return Err(GeometryError("k must be positive".to_owned()));
    }
    let mut ranked: Vec<(f64, T)> = points
        .into_iter()
        .map(|item| (haversine_km(center, &key(&item)), item))
        .collect();
    ranked.sort_by(|left, right| left.0.total_cmp(&right.0));
    Ok(ranked.into_iter().take(k).map(|(_, item)| item).collect())
}

/// The initial compass bearing from `origin` to `destination`, in
/// `[0, 360)` (0 = north, 90 = east): `initial_bearing`.
#[must_use]
pub fn initial_bearing(origin: &Coordinate, destination: &Coordinate) -> f64 {
    let lat1: f64 = origin.latitude.to_radians();
    let lat2: f64 = destination.latitude.to_radians();
    let d_lon: f64 = (destination.longitude - origin.longitude).to_radians();
    let x: f64 = d_lon.sin() * lat2.cos();
    let y: f64 = lat1.cos() * lat2.sin() - lat1.sin() * lat2.cos() * d_lon.cos();
    python_mod(x.atan2(y).to_degrees() + 360.0, 360.0)
}

/// The point `distance_km` from `origin` along a bearing, longitude
/// normalised into `[-180, 180]`: `destination_point`.
#[must_use]
pub fn destination_point(
    origin: &Coordinate,
    bearing_degrees: f64,
    distance_km: f64,
) -> Coordinate {
    let angular: f64 = distance_km / EARTH_RADIUS_KM;
    let bearing: f64 = bearing_degrees.to_radians();
    let lat1: f64 = origin.latitude.to_radians();
    let lon1: f64 = origin.longitude.to_radians();
    let lat2: f64 =
        (lat1.sin() * angular.cos() + lat1.cos() * angular.sin() * bearing.cos()).asin();
    let lon2: f64 = lon1
        + (bearing.sin() * angular.sin() * lat1.cos())
            .atan2(angular.cos() - lat1.sin() * lat2.sin());
    let lon2_deg: f64 = python_mod(lon2.to_degrees() + 540.0, 360.0) - 180.0;
    Coordinate::new(lat2.to_degrees(), lon2_deg)
}

/// Whether `point` lies inside `polygon`, by ray casting on planar
/// coordinates: `point_in_polygon`. The ring is not closed (the last vertex
/// is not a repeat of the first).
///
/// # Errors
///
/// [`GeometryError`] when the polygon has fewer than 3 vertices.
pub fn point_in_polygon(point: &Coordinate, polygon: &[Coordinate]) -> Result<bool, GeometryError> {
    if polygon.len() < 3 {
        return Err(GeometryError(
            "polygon needs at least 3 vertices".to_owned(),
        ));
    }
    Ok(ring_contains(point, polygon))
}

/// The ray casting of [`point_in_polygon`], for a ring known to have
/// three vertices or more.
pub(crate) fn ring_contains(point: &Coordinate, polygon: &[Coordinate]) -> bool {
    let mut inside: bool = false;
    let x: f64 = point.longitude;
    let y: f64 = point.latitude;
    let count: usize = polygon.len();
    for i in 0..count {
        let j: usize = (i + count - 1) % count;
        let (xi, yi): (f64, f64) = (polygon[i].longitude, polygon[i].latitude);
        let (xj, yj): (f64, f64) = (polygon[j].longitude, polygon[j].latitude);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
    }
    inside
}

/// The area of a polygon on the sphere, in square kilometres, by the
/// spherical-excess shoelace formula; winding does not matter:
/// `polygon_area_km2`.
///
/// # Errors
///
/// [`GeometryError`] when the polygon has fewer than 3 vertices.
pub fn polygon_area_km2(polygon: &[Coordinate]) -> Result<f64, GeometryError> {
    if polygon.len() < 3 {
        return Err(GeometryError(
            "polygon needs at least 3 vertices".to_owned(),
        ));
    }
    let mut total: f64 = 0.0;
    let count: usize = polygon.len();
    for i in 0..count {
        let j: usize = (i + 1) % count;
        let lon1: f64 = polygon[i].longitude.to_radians();
        let lon2: f64 = polygon[j].longitude.to_radians();
        let lat1: f64 = polygon[i].latitude.to_radians();
        let lat2: f64 = polygon[j].latitude.to_radians();
        total += (lon2 - lon1) * (2.0 + lat1.sin() + lat2.sin());
    }
    Ok((total * EARTH_RADIUS_KM * EARTH_RADIUS_KM / 2.0).abs())
}

/// The great-circle length of a path, the sum of [`haversine_km`] between
/// consecutive points (`0.0` for fewer than two): `path_length_km`.
#[must_use]
pub fn path_length_km(points: &[Coordinate]) -> f64 {
    python_sum(
        points
            .windows(2)
            .map(|pair| haversine_km(&pair[0], &pair[1])),
    )
}
