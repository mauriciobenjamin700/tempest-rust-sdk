//! Geocoding — address <-> coordinate — via Nominatim (OSM): the port of
//! `tempest_fastapi_sdk.geo.geocoding`.
//!
//! [`GeocodingBackend`] and [`DEFAULT_NOMINATIM_BASE_URL`] compile with `geo`
//! alone; [`NominatimBackend`] lives behind `http`, reusing the crate's
//! [`HttpClient`](crate::http_client::HttpClient).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use super::schemas::{Coordinate, GeocodeResult};

#[cfg(feature = "http")]
use serde_json::{Map, Value};

#[cfg(feature = "http")]
use super::schemas::{BoundingBox, GeocodeAddress};
#[cfg(feature = "http")]
use crate::http_client::{HttpClient, RequestOptions};
#[cfg(feature = "http")]
use crate::python::{is_truthy, parse_float, repr_float, str_value, strip};

/// Public OSM Nominatim server: `DEFAULT_NOMINATIM_BASE_URL`. Rate-limited
/// (~1 req/s), best-effort.
pub const DEFAULT_NOMINATIM_BASE_URL: &str = "https://nominatim.openstreetmap.org";

#[cfg(feature = "http")]
const ADDRESS_CITY_KEYS: [&str; 4] = ["city", "town", "village", "municipality"];

/// Boxed future returned by [`GeocodingBackend`] methods.
pub type GeocodingFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, GeocodingError>> + Send + 'a>>;

/// Why a geocoding call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GeocodingError {
    /// Transport, HTTP status, or malformed backend payload: Python's
    /// `RuntimeError`.
    Backend(String),
}

impl fmt::Display for GeocodingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for GeocodingError {}

/// A source of forward and reverse geocoding: Python's `GeocodingBackend`.
pub trait GeocodingBackend: Send + Sync {
    /// Resolve a free-text address or place to a coordinate, or `None` when
    /// nothing matched.
    fn geocode<'a>(&'a self, query: &'a str) -> GeocodingFuture<'a, Option<GeocodeResult>>;

    /// Resolve a coordinate to a place, or `None` when nothing matched.
    fn reverse<'a>(
        &'a self,
        coordinate: &'a Coordinate,
    ) -> GeocodingFuture<'a, Option<GeocodeResult>>;
}

/// Keyword arguments of [`NominatimBackend::new`]: Python's `NominatimBackend`.
#[cfg(feature = "http")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NominatimBackendOptions {
    /// Root URL of the Nominatim server (trailing slashes are stripped).
    pub base_url: String,
    /// `User-Agent` header sent on every request (required by the public
    /// instance's usage policy). Defaults to `"tempest-rust-sdk"`.
    pub user_agent: String,
    /// Optional `Accept-Language` header preference (e.g. `"pt-BR"`).
    pub language: Option<String>,
    /// Optional ISO 3166-1 alpha-2 country code filter (items may also be
    /// comma-separated), sent lowercased and comma-separated as `countrycodes`
    /// on forward searches.
    pub country_codes: Option<Vec<String>>,
    /// Optional Nominatim `featureType` filter (e.g. `"settlement"`) sent on
    /// forward searches.
    pub feature_type: Option<String>,
}

#[cfg(feature = "http")]
impl Default for NominatimBackendOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_NOMINATIM_BASE_URL.to_owned(),
            user_agent: "tempest-rust-sdk".to_owned(),
            language: None,
            country_codes: None,
            feature_type: None,
        }
    }
}

/// Per-call overrides for [`NominatimBackend::geocode_with_options`].
///
/// Leaving a field `None` uses the backend's default. Passing `Some(vec![])`
/// or `Some("")` disables that default filter for this call, matching Python's
/// `country_codes=""` / `feature_type=""`.
#[cfg(feature = "http")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NominatimGeocodeOptions {
    /// Per-call override for Nominatim's `countrycodes` query parameter.
    pub country_codes: Option<Vec<String>>,
    /// Per-call override for Nominatim's `featureType` query parameter.
    pub feature_type: Option<String>,
}

/// Geocode through a Nominatim (OpenStreetMap) HTTP server: Python's
/// `NominatimBackend`.
///
/// Both directions ask for `format=jsonv2` with `addressdetails=1`, so results
/// carry structured [`GeocodeAddress`] and [`BoundingBox`] data alongside the
/// free-text `display_name`.
#[cfg(feature = "http")]
#[derive(Debug, Clone)]
pub struct NominatimBackend {
    http: HttpClient,
    base_url: String,
    user_agent: String,
    language: Option<String>,
    country_codes: Option<String>,
    feature_type: Option<String>,
}

#[cfg(feature = "http")]
impl NominatimBackend {
    /// Build a backend targeting a Nominatim server over `http_client`.
    #[must_use]
    pub fn new(http_client: HttpClient, options: NominatimBackendOptions) -> Self {
        Self {
            http: http_client,
            base_url: options.base_url.trim_end_matches('/').to_owned(),
            user_agent: options.user_agent,
            language: options.language,
            country_codes: options
                .country_codes
                .as_deref()
                .and_then(normalize_country_codes),
            feature_type: options
                .feature_type
                .as_deref()
                .and_then(normalize_feature_type),
        }
    }

    /// Root URL of the Nominatim server, without trailing slashes.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Value sent in the `User-Agent` request header.
    #[must_use]
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Normalized default `countrycodes` filter, or `None` when unrestricted.
    #[must_use]
    pub fn country_codes(&self) -> Option<&str> {
        self.country_codes.as_deref()
    }

    /// Normalized default `featureType` filter, or `None` when unrestricted.
    #[must_use]
    pub fn feature_type(&self) -> Option<&str> {
        self.feature_type.as_deref()
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> =
            vec![("User-Agent".to_owned(), self.user_agent.clone())];
        if let Some(language) = &self.language {
            headers.push(("Accept-Language".to_owned(), language.clone()));
        }
        headers
    }

    /// Forward-geocode `query` with optional per-call filter overrides.
    ///
    /// # Errors
    ///
    /// [`GeocodingError::Backend`] when the HTTP request fails, answers a
    /// non-2xx status, or returns an unreadable payload.
    pub async fn geocode_with_options(
        &self,
        query: &str,
        options: NominatimGeocodeOptions,
    ) -> Result<Option<GeocodeResult>, GeocodingError> {
        let mut params: Vec<(String, String)> = vec![
            ("q".to_owned(), query.to_owned()),
            ("format".to_owned(), "jsonv2".to_owned()),
            ("limit".to_owned(), "1".to_owned()),
            ("addressdetails".to_owned(), "1".to_owned()),
        ];
        let effective_country_codes: Option<String> = match options.country_codes.as_deref() {
            None => self.country_codes.clone(),
            Some(override_codes) => normalize_country_codes(override_codes),
        };
        if let Some(codes) = effective_country_codes {
            params.push(("countrycodes".to_owned(), codes));
        }
        let effective_feature_type: Option<String> = match options.feature_type.as_deref() {
            None => self.feature_type.clone(),
            Some(override_type) => normalize_feature_type(override_type),
        };
        if let Some(feature_type) = effective_feature_type {
            params.push(("featureType".to_owned(), feature_type));
        }

        let url: String = format!("{}/search", self.base_url);
        let response = self
            .http
            .get(
                &url,
                RequestOptions {
                    params: Some(params),
                    headers: self.headers(),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| {
                GeocodingError::Backend(format!("Nominatim geocode failed: {error}"))
            })?;
        if !response.is_success() {
            return Err(GeocodingError::Backend(format!(
                "Nominatim geocode failed: HTTP {} from {}",
                response.status, response.url
            )));
        }
        let payload: Value = response.json().map_err(|error| {
            GeocodingError::Backend(format!("Nominatim geocode failed: {error}"))
        })?;
        let entries: &Vec<Value> = payload.as_array().ok_or_else(|| {
            GeocodingError::Backend("Nominatim geocode failed: expected JSON list".to_owned())
        })?;
        let Some(first) = entries.first() else {
            return Ok(None);
        };
        let entry: &Map<String, Value> = first.as_object().ok_or_else(|| {
            GeocodingError::Backend("Nominatim geocode failed: entry is not an object".to_owned())
        })?;
        parse_result(entry).map(Some)
    }

    async fn reverse_impl(
        &self,
        coordinate: &Coordinate,
    ) -> Result<Option<GeocodeResult>, GeocodingError> {
        let params: Vec<(String, String)> = vec![
            ("lat".to_owned(), repr_float(coordinate.latitude)),
            ("lon".to_owned(), repr_float(coordinate.longitude)),
            ("format".to_owned(), "jsonv2".to_owned()),
            ("addressdetails".to_owned(), "1".to_owned()),
        ];
        let url: String = format!("{}/reverse", self.base_url);
        let response = self
            .http
            .get(
                &url,
                RequestOptions {
                    params: Some(params),
                    headers: self.headers(),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| {
                GeocodingError::Backend(format!("Nominatim reverse failed: {error}"))
            })?;
        if !response.is_success() {
            return Err(GeocodingError::Backend(format!(
                "Nominatim reverse failed: HTTP {} from {}",
                response.status, response.url
            )));
        }
        let payload: Value = response.json().map_err(|error| {
            GeocodingError::Backend(format!("Nominatim reverse failed: {error}"))
        })?;
        let entry: &Map<String, Value> = payload.as_object().ok_or_else(|| {
            GeocodingError::Backend("Nominatim reverse failed: expected JSON object".to_owned())
        })?;
        if !entry.contains_key("lat") || !entry.contains_key("lon") {
            return Ok(None);
        }
        parse_result(entry).map(Some)
    }
}

#[cfg(feature = "http")]
impl GeocodingBackend for NominatimBackend {
    fn geocode<'a>(&'a self, query: &'a str) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        Box::pin(self.geocode_with_options(query, NominatimGeocodeOptions::default()))
    }

    fn reverse<'a>(
        &'a self,
        coordinate: &'a Coordinate,
    ) -> GeocodingFuture<'a, Option<GeocodeResult>> {
        Box::pin(self.reverse_impl(coordinate))
    }
}

#[cfg(feature = "http")]
fn normalize_country_codes(country_codes: &[String]) -> Option<String> {
    let normalized: Vec<String> = country_codes
        .iter()
        .flat_map(|item| item.split(','))
        .map(|part| strip(part).to_lowercase())
        .filter(|code| !code.is_empty())
        .collect();
    (!normalized.is_empty()).then(|| normalized.join(","))
}

#[cfg(feature = "http")]
fn normalize_feature_type(feature_type: &str) -> Option<String> {
    let cleaned: &str = strip(feature_type);
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

#[cfg(feature = "http")]
fn parse_coord_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => parse_float(text),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

#[cfg(feature = "http")]
fn parse_result(entry: &Map<String, Value>) -> Result<GeocodeResult, GeocodingError> {
    let lat: f64 = entry
        .get("lat")
        .and_then(parse_coord_float)
        .filter(|value| value.is_finite() && (-90.0..=90.0).contains(value))
        .ok_or_else(|| {
            GeocodingError::Backend("Nominatim entry has missing or invalid 'lat'".to_owned())
        })?;
    let lon: f64 = entry
        .get("lon")
        .and_then(parse_coord_float)
        .filter(|value| value.is_finite() && (-180.0..=180.0).contains(value))
        .ok_or_else(|| {
            GeocodingError::Backend("Nominatim entry has missing or invalid 'lon'".to_owned())
        })?;
    let display_name: String = entry
        .get("display_name")
        .map(|value| strip(&str_value(value)).to_owned())
        .unwrap_or_default();
    let raw_place_type: Option<&Value> = match entry.get("type") {
        Some(value) if is_truthy(value) => Some(value),
        _ => entry.get("addresstype"),
    };
    let place_type: Option<String> = match raw_place_type {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(strip(text).to_owned()),
        Some(_) => {
            return Err(GeocodingError::Backend(
                "Nominatim entry has non-string 'type'/'addresstype'".to_owned(),
            ));
        }
    };
    Ok(GeocodeResult {
        coordinate: Coordinate::new(lat, lon),
        display_name,
        place_type,
        address: parse_address(entry.get("address")),
        bounding_box: parse_bounding_box(entry.get("boundingbox")),
    })
}

#[cfg(feature = "http")]
fn text_value(value: Option<&Value>) -> Option<String> {
    let raw: &Value = value?;
    if raw.is_null() {
        return None;
    }
    let rendered: String = str_value(raw);
    (!rendered.is_empty()).then_some(rendered)
}

#[cfg(feature = "http")]
fn strip_opt(value: Option<String>) -> Option<String> {
    value.map(|text| strip(&text).to_owned())
}

#[cfg(feature = "http")]
fn parse_address(raw: Option<&Value>) -> Option<GeocodeAddress> {
    let address: &Map<String, Value> = raw.and_then(Value::as_object)?;
    if address.is_empty() {
        return None;
    }
    let city: Option<String> = ADDRESS_CITY_KEYS
        .iter()
        .find_map(|key| text_value(address.get(*key)));
    let state_code: Option<String> = text_value(address.get("ISO3166-2-lvl4")).and_then(|iso| {
        iso.split_once('-')
            .map(|(_, code)| code)
            .filter(|code| !code.is_empty())
            .map(ToOwned::to_owned)
    });
    let country_code: Option<String> =
        text_value(address.get("country_code")).map(|code| code.to_uppercase());
    Some(GeocodeAddress {
        city: strip_opt(city),
        state: strip_opt(text_value(address.get("state"))),
        state_code: strip_opt(state_code),
        country: strip_opt(text_value(address.get("country"))),
        country_code: strip_opt(country_code),
        postcode: strip_opt(text_value(address.get("postcode"))),
    })
}

#[cfg(feature = "http")]
fn parse_bounding_box(raw: Option<&Value>) -> Option<BoundingBox> {
    let items: &Vec<Value> = raw.and_then(Value::as_array)?;
    if items.len() != 4 {
        return None;
    }
    let mut parsed: [f64; 4] = [0.0; 4];
    for (slot, item) in parsed.iter_mut().zip(items.iter()) {
        let number: f64 = match item {
            Value::Number(value) => value.as_f64()?,
            Value::String(text) => parse_float(text)?,
            _ => return None,
        };
        if !number.is_finite() {
            return None;
        }
        *slot = number;
    }
    let [south, north, west, east] = parsed;
    if south > north || west > east {
        return None;
    }
    if !(-90.0..=90.0).contains(&south)
        || !(-90.0..=90.0).contains(&north)
        || !(-180.0..=180.0).contains(&west)
        || !(-180.0..=180.0).contains(&east)
    {
        return None;
    }
    Some(BoundingBox {
        min_latitude: south,
        max_latitude: north,
        min_longitude: west,
        max_longitude: east,
    })
}
