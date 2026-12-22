//! Points-of-interest integrations: the port of
//! `tempest_fastapi_sdk.integrations.places`, behind `geo` + `http`.
//!
//! Two providers, both a [`PlacesBackend`](crate::geo::PlacesBackend) beside
//! the free [`OverpassPlacesBackend`](crate::geo::OverpassPlacesBackend):
//!
//! - [`google_places`]: the Google Places API (New) v1 (nearby search, place
//!   details and website lookup);
//! - [`gmaps_scraper`]: a hardened client and CSV parser for a self-hosted
//!   `gosom/google-maps-scraper` sidecar.
//!
//! Both answer [`PlacesError`](crate::geo::PlacesError), whose conversion to
//! [`AppError`](crate::AppError) is the `502` Python raises.

pub mod gmaps_scraper;
pub mod google_places;

/// `defaults` with `extra` merged on top: a name present in both, in any
/// case, keeps the extra value.
fn merged_headers(
    defaults: Vec<(String, String)>,
    extra: Vec<(String, String)>,
) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = defaults
        .into_iter()
        .filter(|(name, _)| !extra.iter().any(|(own, _)| own.eq_ignore_ascii_case(name)))
        .collect();
    headers.extend(extra);
    headers
}

/// The names of `headers`, for a `Debug` that shows no value.
fn header_names(headers: &[(String, String)]) -> Vec<&str> {
    headers.iter().map(|(name, _)| name.as_str()).collect()
}
