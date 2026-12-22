//! `gosom/google-maps-scraper` sidecar: the port of
//! `tempest_fastapi_sdk.integrations.places.gmaps_scraper`.
//!
//! [`GmapsScraperClient`] runs a job on the sidecar and is a
//! [`PlacesBackend`](crate::geo::PlacesBackend);
//! [`gmaps_scraper_http_client`] builds the HTTP client it sends through, and
//! [`parse_gmaps_csv`] reads an export with no I/O.
//!
//! [`GmapsScraperClient::build_job`] always asks for the fast mode, without
//! e-mail discovery and without proxies: no option turns them on, so no
//! caller starts a headless browser by accident.

mod client;
mod parser;

pub use client::{
    GmapsBuildJobOptions, GmapsScrapeOptions, GmapsScraperClient, GmapsScraperClientOptions,
    GmapsScraperHttpClientOptions, GmapsScraperNearbyOptions, MIN_GMAPS_MAX_TIME_SECONDS,
    gmaps_scraper_http_client,
};
pub use parser::{BR_STATE_NAME_TO_UF, GMAPS_SCRAPER_SOURCE, parse_gmaps_csv};
