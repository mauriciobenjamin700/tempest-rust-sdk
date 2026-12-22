//! Points of interest from OpenStreetMap: the `OverpassPlacesBackend` of
//! `tempest_fastapi_sdk.geo.places`.

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use super::places::{
    BoundingBoxPlacesBackend, PlaceSchema, PlacesBackend, PlacesError, PlacesFuture,
    parse_overpass_places,
};
use super::schemas::{BoundingBox, Coordinate};
use crate::http_client::{
    HttpClient, HttpClientOptions, HttpResponse, RequestBody, RequestOptions,
};
use crate::python::{repr_float, repr_str, str_value, strip};
use crate::retry::RetryPolicy;

/// Public OpenStreetMap Overpass endpoint: `DEFAULT_OVERPASS_URL`. Shared and
/// best-effort.
pub const DEFAULT_OVERPASS_URL: &str = "https://overpass-api.de/api/interpreter";

/// The `amenity` values searched next to every `shop`:
/// `DEFAULT_OVERPASS_AMENITY_TYPES`.
pub const DEFAULT_OVERPASS_AMENITY_TYPES: [&str; 20] = [
    "restaurant",
    "cafe",
    "bar",
    "pub",
    "fast_food",
    "ice_cream",
    "pharmacy",
    "clinic",
    "hospital",
    "dentist",
    "doctors",
    "veterinary",
    "bank",
    "fuel",
    "school",
    "library",
    "cinema",
    "theatre",
    "post_office",
    "marketplace",
];

/// The statuses retried by default: `DEFAULT_OVERPASS_RETRY_STATUSES`.
pub const DEFAULT_OVERPASS_RETRY_STATUSES: [u16; 4] = [429, 502, 503, 504];

/// First words of a `User-Agent` that public Overpass refuses.
const GENERIC_USER_AGENTS: [&str; 8] = [
    "aiohttp",
    "curl",
    "httpx",
    "python-httpx",
    "python-requests",
    "python-urllib",
    "urllib",
    "wget",
];

/// What a call waits past the server-side timeout, in seconds.
const HTTP_TIMEOUT_MARGIN_SECONDS: f64 = 15.0;

const NEARBY_TIMEOUT_S: u32 = 45;
const BBOX_TIMEOUT_S: u32 = 180;
const TAGS_TIMEOUT_S: u32 = 30;

/// Three attempts, 1 s then 2 s apart, on
/// [`DEFAULT_OVERPASS_RETRY_STATUSES`].
fn default_retry_policy() -> RetryPolicy {
    RetryPolicy {
        max_attempts: NonZeroU32::MIN.saturating_add(2),
        backoff_initial_seconds: 1.0,
        backoff_max_seconds: 8.0,
        retry_statuses: BTreeSet::from(DEFAULT_OVERPASS_RETRY_STATUSES),
        ..RetryPolicy::default()
    }
}

/// The keyword arguments of Python's `OverpassPlacesBackend(...)`, other than
/// the `user_agent`.
#[derive(Debug, Clone)]
pub struct OverpassPlacesBackendOptions {
    /// URL of the Overpass interpreter.
    pub base_url: String,
    /// The client to send through, with its own retries and circuit breaker.
    /// `None` builds one that follows `retry_policy`.
    pub client: Option<HttpClient>,
    /// OSM `amenity` values searched next to `shop`. Each must match
    /// `^[a-z0-9_]+$`; empty searches only shops.
    pub amenity_types: Vec<String>,
    /// Retries when `client` is `None`.
    pub retry_policy: RetryPolicy,
}

impl Default for OverpassPlacesBackendOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_OVERPASS_URL.to_owned(),
            client: None,
            amenity_types: DEFAULT_OVERPASS_AMENITY_TYPES.map(str::to_owned).to_vec(),
            retry_policy: default_retry_policy(),
        }
    }
}

/// The keyword arguments of Python's
/// `OverpassPlacesBackend.search_nearby(...)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverpassNearbyOptions {
    /// Search radius, in meters.
    pub radius_m: u32,
    /// How long the server may work on the query, in seconds.
    pub timeout_s: u32,
}

impl Default for OverpassNearbyOptions {
    fn default() -> Self {
        Self {
            radius_m: 800,
            timeout_s: NEARBY_TIMEOUT_S,
        }
    }
}

fn invalid(message: impl Into<String>) -> PlacesError {
    PlacesError::Invalid(message.into())
}

fn checked_user_agent(user_agent: &str) -> Result<String, PlacesError> {
    let cleaned: &str = strip(user_agent);
    if cleaned.is_empty() {
        return Err(invalid("user_agent must be a non-empty identifying string"));
    }
    let lowered: String = cleaned.to_lowercase();
    let first: &str = lowered.split(['/', ' ']).next().unwrap_or_default();
    if GENERIC_USER_AGENTS.contains(&first) {
        return Err(invalid(format!(
            "user_agent must identify your application; generic client names such as {} are \
             rejected by public Overpass with HTTP 406",
            repr_str(first)
        )));
    }
    Ok(cleaned.to_owned())
}

/// The distinct amenity values, each one safe inside a query.
fn checked_amenity_types(amenity_types: &[String]) -> Result<Vec<String>, PlacesError> {
    let mut checked: Vec<String> = Vec::new();
    for amenity in amenity_types {
        let safe: bool = !amenity.is_empty()
            && amenity
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'));
        if !safe {
            return Err(invalid(format!(
                "invalid Overpass amenity type {}; expected lowercase alphanumeric/underscore \
                 identifier matching ^[a-z0-9_]+$",
                repr_str(amenity)
            )));
        }
        if !checked.contains(amenity) {
            checked.push(amenity.clone());
        }
    }
    Ok(checked)
}

/// Split `"<type>/<id>"`, both safe inside a query.
fn parse_osm_id(osm_id: &str) -> Result<(&str, &str), PlacesError> {
    let Some((kind, number)) = osm_id
        .split_once('/')
        .filter(|(_, number)| !number.contains('/'))
    else {
        return Err(invalid(format!(
            "osm_id must be '<type>/<id>' (node, way or relation), got {}",
            repr_str(osm_id)
        )));
    };
    if !["node", "way", "relation"].contains(&kind)
        || !number.bytes().all(|byte| byte.is_ascii_digit())
        || !number.bytes().any(|byte| byte != b'0')
    {
        return Err(invalid(format!(
            "osm_id must be '<type>/<positive-int>' (node, way or relation), got {}",
            repr_str(osm_id)
        )));
    }
    Ok((kind, number))
}

fn checked_timeout(timeout_s: u32) -> Result<(), PlacesError> {
    if timeout_s == 0 {
        return Err(invalid("timeout_s must be > 0"));
    }
    Ok(())
}

/// Named shops and amenities of OpenStreetMap, through an Overpass server:
/// Python's `OverpassPlacesBackend`.
///
/// The public server refuses anonymous clients, so the `user_agent` is
/// mandatory and must name your application.
#[derive(Debug, Clone)]
pub struct OverpassPlacesBackend {
    http: HttpClient,
    base_url: String,
    user_agent: String,
    amenity_types: Vec<String>,
}

impl OverpassPlacesBackend {
    /// A backend that identifies itself as `user_agent` (for example
    /// `"myapp/1.0 (https://myapp.example.com)"`).
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when the `user_agent` is blank or a generic
    /// client name, the `base_url` is blank, or an amenity is not a plain
    /// identifier; [`PlacesError::Backend`] when the HTTP client cannot be
    /// built.
    pub fn new(
        user_agent: &str,
        options: OverpassPlacesBackendOptions,
    ) -> Result<Self, PlacesError> {
        let user_agent: String = checked_user_agent(user_agent)?;
        let base_url: String = strip(&options.base_url).to_owned();
        if base_url.is_empty() {
            return Err(invalid("base_url must be a non-empty URL"));
        }
        let amenity_types: Vec<String> = checked_amenity_types(&options.amenity_types)?;
        let http: HttpClient = match options.client {
            Some(client) => client,
            None => HttpClient::new(HttpClientOptions {
                timeout: f64::from(NEARBY_TIMEOUT_S) + HTTP_TIMEOUT_MARGIN_SECONDS,
                retry_policy: options.retry_policy,
                failure_threshold: 0,
                propagate_request_id: false,
                ..HttpClientOptions::default()
            })
            .map_err(|error| PlacesError::Backend(error.to_string()))?,
        };
        Ok(Self {
            http,
            base_url,
            user_agent,
            amenity_types,
        })
    }

    /// URL of the Overpass interpreter.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Value of the `User-Agent` header of every call.
    #[must_use]
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// The distinct `amenity` values searched next to `shop`.
    #[must_use]
    pub fn amenity_types(&self) -> &[String] {
        &self.amenity_types
    }

    /// The query for named shops and amenities inside an area filter.
    fn selector(&self, area: &str, timeout_s: u32) -> String {
        let mut statements: Vec<String> = Vec::new();
        for kind in ["node", "way"] {
            statements.push(format!("  {kind}[\"name\"][\"shop\"]{area};"));
            if !self.amenity_types.is_empty() {
                let amenities: String = self.amenity_types.join("|");
                statements.push(format!(
                    "  {kind}[\"name\"][\"amenity\"~\"^({amenities})$\"]{area};"
                ));
            }
        }
        format!(
            "[out:json][timeout:{timeout_s}];\n(\n{}\n);\nout center;",
            statements.join("\n")
        )
    }

    async fn post(&self, query: String, timeout_s: u32) -> Result<Map<String, Value>, PlacesError> {
        let response: HttpResponse = self
            .http
            .post(
                &self.base_url,
                RequestOptions {
                    body: Some(RequestBody::Form(vec![("data".to_owned(), query)])),
                    headers: vec![
                        ("User-Agent".to_owned(), self.user_agent.clone()),
                        ("Accept".to_owned(), "application/json".to_owned()),
                    ],
                    timeout: Some(f64::from(timeout_s) + HTTP_TIMEOUT_MARGIN_SECONDS),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| PlacesError::Backend(error.to_string()))?;
        if !response.is_success() {
            return Err(PlacesError::Status {
                status: response.status,
                url: response.url.to_string(),
            });
        }
        match response.json::<Value>() {
            Ok(Value::Object(payload)) => Ok(payload),
            Ok(_) => Err(PlacesError::Backend(
                "Overpass API response must be a JSON object".to_owned(),
            )),
            Err(error) => Err(PlacesError::Backend(error.to_string())),
        }
    }

    /// Named shops and amenities around `coordinate`: `search_nearby`.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when the radius or the timeout is `0`;
    /// [`PlacesError::Status`] and [`PlacesError::Backend`] when the call
    /// still fails after the retries.
    pub async fn search_nearby_with_options(
        &self,
        coordinate: &Coordinate,
        options: OverpassNearbyOptions,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        if options.radius_m == 0 {
            return Err(invalid("radius_m must be > 0"));
        }
        checked_timeout(options.timeout_s)?;
        let area: String = format!(
            "(around:{},{},{})",
            options.radius_m,
            repr_float(coordinate.latitude),
            repr_float(coordinate.longitude)
        );
        let query: String = self.selector(&area, options.timeout_s);
        Ok(parse_overpass_places(
            &self.post(query, options.timeout_s).await?,
        ))
    }

    /// Named shops and amenities inside `bbox`: `search_bbox` with its
    /// `timeout_s=`, how long the server may work on the query.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when the timeout is `0` or the box is
    /// inverted; [`PlacesError::Status`] and [`PlacesError::Backend`] when
    /// the call still fails after the retries.
    pub async fn search_bbox_with_timeout(
        &self,
        bbox: &BoundingBox,
        timeout_s: u32,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        checked_timeout(timeout_s)?;
        if bbox.min_latitude > bbox.max_latitude || bbox.min_longitude > bbox.max_longitude {
            return Err(invalid("bbox min coordinates must be <= max coordinates"));
        }
        let corners: Vec<String> = [
            bbox.min_latitude,
            bbox.min_longitude,
            bbox.max_latitude,
            bbox.max_longitude,
        ]
        .map(repr_float)
        .to_vec();
        let query: String = self.selector(&format!("({})", corners.join(",")), timeout_s);
        Ok(parse_overpass_places(&self.post(query, timeout_s).await?))
    }

    /// Every OSM tag of one element (`"node/123"`, `"way/456"` or
    /// `"relation/789"`), empty when it does not exist: `fetch_tags`.
    ///
    /// # Errors
    ///
    /// As [`fetch_tags_with_timeout`](Self::fetch_tags_with_timeout).
    pub async fn fetch_tags(&self, osm_id: &str) -> Result<IndexMap<String, String>, PlacesError> {
        self.fetch_tags_with_timeout(osm_id, TAGS_TIMEOUT_S).await
    }

    /// [`fetch_tags`](Self::fetch_tags) with its `timeout_s=`.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when the timeout is `0` or the `osm_id` is
    /// malformed; [`PlacesError::Status`] and [`PlacesError::Backend`] when
    /// the call still fails after the retries.
    pub async fn fetch_tags_with_timeout(
        &self,
        osm_id: &str,
        timeout_s: u32,
    ) -> Result<IndexMap<String, String>, PlacesError> {
        checked_timeout(timeout_s)?;
        let (kind, number): (&str, &str) = parse_osm_id(osm_id)?;
        let query: String =
            format!("[out:json][timeout:{timeout_s}];\n{kind}({number});\nout tags;");
        let payload: Map<String, Value> = self.post(query, timeout_s).await?;
        Ok(payload
            .get("elements")
            .and_then(|elements| elements.get(0))
            .and_then(|element| element.get("tags"))
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), str_value(value)))
            .collect())
    }
}

impl PlacesBackend for OverpassPlacesBackend {
    fn search_nearby<'a>(&'a self, coordinate: &'a Coordinate, radius_m: u32) -> PlacesFuture<'a> {
        Box::pin(self.search_nearby_with_options(
            coordinate,
            OverpassNearbyOptions {
                radius_m,
                ..OverpassNearbyOptions::default()
            },
        ))
    }
}

impl BoundingBoxPlacesBackend for OverpassPlacesBackend {
    fn search_bbox<'a>(&'a self, bbox: &'a BoundingBox) -> PlacesFuture<'a> {
        Box::pin(self.search_bbox_with_timeout(bbox, BBOX_TIMEOUT_S))
    }
}
