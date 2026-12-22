//! Google Places API (New) v1: the port of
//! `tempest_fastapi_sdk.integrations.places.google_places`.
//!
//! [`GooglePlacesClient`] is the [`PlacesBackend`](crate::geo::PlacesBackend),
//! [`google_places_http_client`] builds the HTTP client it sends through, and
//! [`parse_google_places`] / [`parse_google_place`] read a decoded payload
//! with no I/O.

mod client;
mod parser;

pub use client::{
    DEFAULT_DETAILS_FIELD_MASK, DEFAULT_GOOGLE_PLACES_BASE_URL, DEFAULT_NEARBY_FIELD_MASK,
    GOOGLE_PLACES_API_KEY_HEADER, GOOGLE_PLACES_FIELD_MASK_HEADER, GooglePlacesClient,
    GooglePlacesHttpClientOptions, GooglePlacesNearbyOptions, MAX_NEARBY_RESULTS,
    WEBSITE_FIELD_MASK, google_places_http_client,
};
pub use parser::{GOOGLE_PLACES_SOURCE, parse_google_place, parse_google_places};
