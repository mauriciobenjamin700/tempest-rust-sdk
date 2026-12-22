//! The pure half of the integration: a decoded `Place` as a [`PlaceSchema`].

use serde_json::{Map, Value};

use crate::geo::{Coordinate, PlaceSchema, clean, trimmed_object};
use crate::python::strip;

/// [`PlaceSchema::source`] of every Google Places record.
pub const GOOGLE_PLACES_SOURCE: &str = "google_places";

/// The `location` of a place, when it is valid WGS84.
fn coordinate_of(item: &Map<String, Value>) -> Option<Coordinate> {
    let location: &Map<String, Value> = item.get("location")?.as_object()?;
    let latitude: f64 = location.get("latitude")?.as_f64()?;
    let longitude: f64 = location.get("longitude")?.as_f64()?;
    ((-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude))
        .then(|| Coordinate::new(latitude, longitude))
}

/// The distinct labels of `types`.
fn categories_of(item: &Map<String, Value>) -> Vec<String> {
    let mut categories: Vec<String> = Vec::new();
    for label in item
        .get("types")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| clean(Some(entry)))
    {
        if !categories.contains(&label) {
            categories.push(label);
        }
    }
    categories
}

/// The `id`, or what follows `places/` in the resource `name`.
fn place_id_of(item: &Map<String, Value>) -> Option<String> {
    clean(item.get("id")).or_else(|| {
        let resource: String = clean(item.get("name"))?;
        let id: &str = strip(resource.strip_prefix("places/")?);
        (!id.is_empty()).then(|| id.to_owned())
    })
}

/// The `displayName`, an object with a `text` or a plain string.
fn display_name_of(item: &Map<String, Value>) -> Option<String> {
    match item.get("displayName") {
        Some(Value::Object(display_name)) => clean(display_name.get("text")),
        plain => clean(plain),
    }
}

fn place(item: &Map<String, Value>, external_id: String, name: String) -> PlaceSchema {
    PlaceSchema {
        source: GOOGLE_PLACES_SOURCE.to_owned(),
        external_id,
        name,
        coordinate: coordinate_of(item),
        address: clean(item.get("formattedAddress")),
        categories: categories_of(item),
        phone: clean(item.get("internationalPhoneNumber"))
            .or_else(|| clean(item.get("nationalPhoneNumber"))),
        website_uri: clean(item.get("websiteUri")),
        rating: item.get("rating").and_then(Value::as_f64),
        raw_data: trimmed_object(item),
        ..PlaceSchema::default()
    }
}

/// The place of a lookup by id: the id asked for stands in for a missing one,
/// and a missing name is `""`, since a lean field mask leaves both out.
pub(super) fn details_place(item: &Map<String, Value>, asked: String) -> PlaceSchema {
    place(
        item,
        place_id_of(item).unwrap_or(asked),
        display_name_of(item).unwrap_or_default(),
    )
}

/// Read one Google Places `Place`: `parse_google_place`.
///
/// `None` without an identifier (`id`, or a `name` that starts with
/// `places/`) or without a `displayName`. What the field mask left out is
/// `None` or empty.
#[must_use]
pub fn parse_google_place(item: &Map<String, Value>) -> Option<PlaceSchema> {
    Some(place(item, place_id_of(item)?, display_name_of(item)?))
}

/// Read a decoded `searchNearby` payload (`{"places": [...]}`):
/// `parse_google_places`.
///
/// Places [`parse_google_place`] cannot read are left out.
#[must_use]
pub fn parse_google_places(payload: &Map<String, Value>) -> Vec<PlaceSchema> {
    payload
        .get("places")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter_map(parse_google_place)
        .collect()
}
