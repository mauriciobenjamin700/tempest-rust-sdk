//! Points of interest behind one seam: the provider-agnostic half of
//! `tempest_fastapi_sdk.geo.places`.
//!
//! [`PlaceSchema`] is what every source answers, [`PlacesBackend`] the trait
//! a service depends on, and [`parse_overpass_places`] reads a decoded
//! Overpass payload with no I/O. The client itself, `OverpassPlacesBackend`,
//! lives behind `http`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use serde::Serialize;
use serde_json::{Map, Value};

use super::schemas::{BoundingBox, Coordinate};
use crate::exceptions::{AppError, GmapsScraperJobError, GooglePlacesException};
use crate::python::strip;

/// Boxed future returned by [`PlacesBackend`] methods.
pub type PlacesFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<PlaceSchema>, PlacesError>> + Send + 'a>>;

/// Why a places call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlacesError {
    /// An option or argument out of its domain: Python's `ValueError`, with
    /// the same message.
    Invalid(String),
    /// The server answered a status that is not `2xx`: Python's
    /// `httpx.HTTPStatusError`.
    Status {
        /// The HTTP status.
        status: u16,
        /// The URL that was requested.
        url: String,
    },
    /// Transport failure, or a payload that cannot be read.
    Backend(String),
    /// The Google Places API refused the call or could not be reached.
    GooglePlaces(GooglePlacesException),
    /// A job of the Google Maps scraper failed or timed out.
    GmapsScraperJob(GmapsScraperJobError),
}

impl fmt::Display for PlacesError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) | Self::Backend(message) => formatter.write_str(message),
            Self::Status { status, url } => write!(formatter, "HTTP {status} from {url}"),
            Self::GooglePlaces(error) => error.fmt(formatter),
            Self::GmapsScraperJob(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for PlacesError {}

impl From<GooglePlacesException> for PlacesError {
    fn from(error: GooglePlacesException) -> Self {
        Self::GooglePlaces(error)
    }
}

impl From<GmapsScraperJobError> for PlacesError {
    fn from(error: GmapsScraperJobError) -> Self {
        Self::GmapsScraperJob(error)
    }
}

impl From<PlacesError> for AppError {
    /// The `502` of the two provider exceptions; any other failure is a
    /// `500`, as the unhandled exception is in Python, with the cause in the
    /// log only.
    fn from(error: PlacesError) -> Self {
        match error {
            PlacesError::GooglePlaces(error) => error.into(),
            PlacesError::GmapsScraperJob(error) => error.into(),
            other => {
                tracing::error!(error = %other, "places call failed");
                Self::default()
            }
        }
    }
}

/// A point of interest, the same shape whatever the source: `PlaceSchema`.
///
/// Each source fills only what it knows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, crate::Schema)]
pub struct PlaceSchema {
    /// Which places backend returned this record (`"overpass"`).
    #[schema(title = "Source")]
    pub source: String,
    /// Identifier at the provider; for Overpass, `"<type>/<id>"` such as
    /// `"node/12345"`.
    #[schema(title = "External ID")]
    pub external_id: String,
    /// Human-readable name of the place.
    #[schema(title = "Name")]
    pub name: String,
    /// Where it is, when the provider says so.
    #[schema(title = "Coordinate")]
    pub coordinate: Option<Coordinate>,
    /// Address assembled from the parts available.
    #[schema(title = "Address")]
    pub address: Option<String>,
    /// Category labels of the provider; for Overpass, the `shop` and
    /// `amenity` values.
    #[schema(title = "Categories", default)]
    pub categories: Vec<String>,
    /// Contact phone number.
    #[schema(title = "Phone")]
    pub phone: Option<String>,
    /// Public website URL.
    #[schema(title = "Website URI")]
    pub website_uri: Option<String>,
    /// Aggregate rating of the provider.
    #[schema(title = "Rating")]
    pub rating: Option<f64>,
    /// Suburb or neighborhood.
    #[schema(title = "Neighborhood")]
    pub neighborhood: Option<String>,
    /// City or municipality.
    #[schema(title = "City")]
    pub city: Option<String>,
    /// State or province.
    #[schema(title = "State")]
    pub state: Option<String>,
    /// Postal code.
    #[schema(title = "Postal code")]
    pub postal_code: Option<String>,
    /// The provider's own payload, for inspection or enrichment. Keys and
    /// strings come trimmed, as every string of a schema.
    #[schema(title = "Raw data", default, before = trimmed)]
    pub raw_data: Map<String, Value>,
}

/// A source of points of interest around a coordinate: Python's
/// `PlacesBackend`.
pub trait PlacesBackend: Send + Sync {
    /// The places within `radius_m` meters of `coordinate`, empty when
    /// nothing matches. Python's default radius is `800`.
    fn search_nearby<'a>(&'a self, coordinate: &'a Coordinate, radius_m: u32) -> PlacesFuture<'a>;
}

/// A [`PlacesBackend`] that also searches a rectangle: Python's
/// `BoundingBoxPlacesBackend`.
pub trait BoundingBoxPlacesBackend: PlacesBackend {
    /// The places inside `bbox`, empty when nothing matches.
    fn search_bbox<'a>(&'a self, bbox: &'a BoundingBox) -> PlacesFuture<'a>;
}

/// `value` with every key and string trimmed, at any depth: what
/// `str_strip_whitespace` does to a JSON field.
fn trimmed(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::from(text.trim()),
        Value::Array(items) => items.iter().map(trimmed).collect(),
        Value::Object(object) => Value::Object(trimmed_object(object)),
        other => other.clone(),
    }
}

pub(crate) fn trimmed_object(object: &Map<String, Value>) -> Map<String, Value> {
    object
        .iter()
        .map(|(key, value)| (key.trim().to_owned(), trimmed(value)))
        .collect()
}

/// The trimmed text of a JSON string that is not blank.
pub(crate) fn clean(value: Option<&Value>) -> Option<String> {
    let cleaned: &str = strip(value?.as_str()?);
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// The coordinate of a node, or the `center` of a way or relation, when it is
/// valid WGS84.
fn coordinate_of(element: &Map<String, Value>) -> Option<Coordinate> {
    let present = |key: &str| element.get(key).filter(|value| !value.is_null());
    let (lat, lon): (Option<&Value>, Option<&Value>) = match (present("lat"), present("lon")) {
        (Some(lat), Some(lon)) => (Some(lat), Some(lon)),
        (lat, lon) => match element.get("center").and_then(Value::as_object) {
            Some(center) => (center.get("lat"), center.get("lon")),
            None => (lat, lon),
        },
    };
    let (lat, lon): (f64, f64) = (lat?.as_f64()?, lon?.as_f64()?);
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon))
        .then(|| Coordinate::new(lat, lon))
}

/// `left` and `right` joined, or whichever exists.
pub(crate) fn joined(
    left: Option<&String>,
    separator: &str,
    right: Option<&String>,
) -> Option<String> {
    match (left, right) {
        (Some(left), Some(right)) => Some(format!("{left}{separator}{right}")),
        (left, right) => left.or(right).cloned(),
    }
}

/// The distinct `shop` and `amenity` values, split at `;`.
fn categories_of(tags: &Map<String, Value>) -> Vec<String> {
    let mut categories: Vec<String> = Vec::new();
    for raw in ["shop", "amenity"]
        .into_iter()
        .filter_map(|key| clean(tags.get(key)))
    {
        for label in raw.split(';').map(strip) {
            if !label.is_empty() && !categories.iter().any(|known| known == label) {
                categories.push(label.to_owned());
            }
        }
    }
    categories
}

/// One Overpass element as a place, `None` without a type, an id, a name or a
/// valid coordinate.
fn place_of(element: &Map<String, Value>) -> Option<PlaceSchema> {
    let kind: String = clean(element.get("type"))?;
    let id: String = match element.get("id")? {
        Value::Number(number) if !number.is_f64() => number.to_string(),
        text => clean(Some(text))?,
    };
    let tags: &Map<String, Value> = element.get("tags")?.as_object()?;
    let tag = |key: &str| clean(tags.get(key));
    let name: String = tag("name")?;
    let coordinate: Coordinate = coordinate_of(element)?;
    let street: Option<String> = tag("addr:street");
    let house: Option<String> = street.as_ref().and_then(|_| tag("addr:housenumber"));
    let neighborhood: Option<String> = tag("addr:suburb").or_else(|| tag("addr:neighbourhood"));
    let city: Option<String> = tag("addr:city");
    let state: Option<String> = tag("addr:state");
    let postal_code: Option<String> = tag("addr:postcode");
    let parts: Vec<String> = [
        joined(street.as_ref(), ", ", house.as_ref()),
        neighborhood.clone(),
        joined(city.as_ref(), " - ", state.as_ref()),
        postal_code.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    Some(PlaceSchema {
        source: "overpass".to_owned(),
        external_id: format!("{kind}/{id}"),
        name,
        coordinate: Some(coordinate),
        address: if parts.is_empty() {
            tag("addr:full")
        } else {
            Some(parts.join(", "))
        },
        categories: categories_of(tags),
        phone: tag("phone").or_else(|| tag("contact:phone")),
        website_uri: tag("website").or_else(|| tag("contact:website")),
        rating: None,
        neighborhood,
        city,
        state,
        postal_code,
        raw_data: trimmed_object(element),
    })
}

/// Read a decoded Overpass `[out:json]` payload (`{"elements": [...]}`):
/// `parse_overpass_places`.
///
/// Elements without a name, or without a valid coordinate (`lat`/`lon`, or
/// `center` for ways and relations), are left out.
#[must_use]
pub fn parse_overpass_places(payload: &Map<String, Value>) -> Vec<PlaceSchema> {
    payload
        .get("elements")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(place_of)
        .collect()
}
