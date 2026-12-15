//! Encoded polyline codec, the Google/OSRM algorithm: the port of
//! `tempest_fastapi_sdk.geo.polyline`.
//!
//! `precision = 5` matches Google and OSRM's default; OSRM's
//! `geometries=polyline6` uses `6`.

use std::fmt;

use super::schemas::Coordinate;

/// The precision Google and OSRM use by default.
pub const DEFAULT_POLYLINE_PRECISION: u32 = 5;

/// A string that is not an encoded polyline: it ends in the middle of a
/// number (Python's `IndexError`), or decodes to a latitude or longitude
/// out of range (Python's `ValidationError` from `Coordinate`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolylineDecodeError {
    /// Why the string was refused.
    pub reason: String,
}

impl fmt::Display for PolylineDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for PolylineDecodeError {}

/// Append one signed integer in the polyline chunk format.
fn encode_signed(value: i64, output: &mut String) {
    let mut value: i64 = value << 1;
    if value < 0 {
        value = !value;
    }
    while value >= 0x20 {
        output.push(char::from(
            u8::try_from((0x20 | (value & 0x1F)) + 63).unwrap_or(b'?'),
        ));
        value >>= 5;
    }
    output.push(char::from(u8::try_from(value + 63).unwrap_or(b'?')));
}

/// Encode coordinates into an encoded-polyline string (`""` for none):
/// `encode_polyline`.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, encode_polyline};
///
/// let points = [Coordinate::new(38.5, -120.2), Coordinate::new(40.7, -120.95)];
/// assert_eq!(encode_polyline(&points, 5), "_p~iF~ps|U_ulLnnqC");
/// ```
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "Python's round() of a coordinate scaled by 10**precision, far below 2^63"
)]
pub fn encode_polyline(points: &[Coordinate], precision: u32) -> String {
    let factor: f64 = 10_f64.powi(i32::try_from(precision).unwrap_or(i32::MAX));
    let mut result: String = String::new();
    let mut prev_lat: i64 = 0;
    let mut prev_lon: i64 = 0;
    for point in points {
        let lat: i64 = (point.latitude * factor).round_ties_even() as i64;
        let lon: i64 = (point.longitude * factor).round_ties_even() as i64;
        encode_signed(lat - prev_lat, &mut result);
        encode_signed(lon - prev_lon, &mut result);
        prev_lat = lat;
        prev_lon = lon;
    }
    result
}

/// Read one signed integer starting at `index`, moving `index` past it.
fn decode_signed(chars: &[char], index: &mut usize) -> Result<i64, PolylineDecodeError> {
    let mut shift: u32 = 0;
    let mut result: i64 = 0;
    loop {
        let Some(&character) = chars.get(*index) else {
            return Err(PolylineDecodeError {
                reason: "string index out of range".to_owned(),
            });
        };
        let byte: i64 = i64::from(u32::from(character)) - 63;
        *index += 1;
        if shift > 58 {
            return Err(PolylineDecodeError {
                reason: "number too large".to_owned(),
            });
        }
        result |= (byte & 0x1F) << shift;
        shift += 5;
        if byte < 0x20 {
            break;
        }
    }
    Ok(if result & 1 == 1 {
        !(result >> 1)
    } else {
        result >> 1
    })
}

/// Decode an encoded-polyline string into coordinates (`[]` for `""`):
/// `decode_polyline`.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, decode_polyline};
///
/// let points = decode_polyline("_p~iF~ps|U_ulLnnqC", 5).unwrap();
/// assert_eq!(points, [Coordinate::new(38.5, -120.2), Coordinate::new(40.7, -120.95)]);
/// ```
///
/// # Errors
///
/// [`PolylineDecodeError`] for a string cut in the middle of a number or a
/// point out of the latitude/longitude range.
#[expect(
    clippy::cast_precision_loss,
    reason = "Python's int / int true division; the scaled values are far below 2^53"
)]
pub fn decode_polyline(
    encoded: &str,
    precision: u32,
) -> Result<Vec<Coordinate>, PolylineDecodeError> {
    let factor: f64 = 10_f64.powi(i32::try_from(precision).unwrap_or(i32::MAX));
    let chars: Vec<char> = encoded.chars().collect();
    let mut coordinates: Vec<Coordinate> = Vec::new();
    let mut index: usize = 0;
    let mut lat: i64 = 0;
    let mut lon: i64 = 0;
    while index < chars.len() {
        lat = lat.saturating_add(decode_signed(&chars, &mut index)?);
        lon = lon.saturating_add(decode_signed(&chars, &mut index)?);
        let point: Coordinate = Coordinate::new(lat as f64 / factor, lon as f64 / factor);
        if !(-90.0..=90.0).contains(&point.latitude) || !(-180.0..=180.0).contains(&point.longitude)
        {
            return Err(PolylineDecodeError {
                reason: "coordinate out of range".to_owned(),
            });
        }
        coordinates.push(point);
    }
    Ok(coordinates)
}
