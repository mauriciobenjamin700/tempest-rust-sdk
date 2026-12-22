//! The client of the Google Places API (New) v1.

use std::fmt;
use std::sync::LazyLock;

use reqwest::Method;
use serde_json::{Map, Value, json};

use super::parser::{details_place, parse_google_places};
use crate::core::RedactionPolicy;
use crate::exceptions::GooglePlacesException;
use crate::geo::{Coordinate, PlaceSchema, PlacesBackend, PlacesError, PlacesFuture, clean};
use crate::http_client::{
    HttpClient, HttpClientConfigError, HttpClientError, HttpClientOptions, HttpResponse,
    RequestBody, RequestOptions,
};
use crate::integrations::places::{header_names, merged_headers};
use crate::python::{quote, repr_str, strip};
use crate::retry::RetryPolicy;

/// Root URL of the Google Places API (New) v1.
pub const DEFAULT_GOOGLE_PLACES_BASE_URL: &str = "https://places.googleapis.com";

/// Header carrying the API key on every request.
pub const GOOGLE_PLACES_API_KEY_HEADER: &str = "X-Goog-Api-Key";

/// Header naming the response fields asked for, which are the ones billed.
pub const GOOGLE_PLACES_FIELD_MASK_HEADER: &str = "X-Goog-FieldMask";

/// The most results one nearby search may ask for.
pub const MAX_NEARBY_RESULTS: u32 = 20;

/// Fields a nearby search asks for by default: the ones [`PlaceSchema`] reads.
pub const DEFAULT_NEARBY_FIELD_MASK: [&str; 8] = [
    "places.id",
    "places.displayName",
    "places.formattedAddress",
    "places.location",
    "places.types",
    "places.rating",
    "places.internationalPhoneNumber",
    "places.websiteUri",
];

/// Fields [`GooglePlacesClient::get_place_details`] asks for.
pub const DEFAULT_DETAILS_FIELD_MASK: [&str; 3] = ["id", "displayName", "websiteUri"];

/// The one field [`GooglePlacesClient::get_place_website`] asks for.
pub const WEBSITE_FIELD_MASK: [&str; 1] = ["websiteUri"];

static REDACTION: LazyLock<RedactionPolicy> = LazyLock::new(RedactionPolicy::default);

fn invalid(message: impl Into<String>) -> PlacesError {
    PlacesError::Invalid(message.into())
}

/// The keyword arguments of Python's `google_places_http_client(...)`.
///
/// `Debug` prints the names of the extra headers, never their values.
#[derive(Clone)]
pub struct GooglePlacesHttpClientOptions {
    /// Root URL of the API; override only for a proxy or a local server.
    /// Trailing slashes are dropped.
    pub base_url: String,
    /// Seconds per request, finite and above zero.
    pub timeout: f64,
    /// Retry behaviour; `None` keeps the default of [`HttpClient`].
    pub retry_policy: Option<RetryPolicy>,
    /// Headers merged over the key and the `Accept`.
    pub extra_headers: Vec<(String, String)>,
}

impl Default for GooglePlacesHttpClientOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_GOOGLE_PLACES_BASE_URL.to_owned(),
            timeout: 10.0,
            retry_policy: None,
            extra_headers: Vec::new(),
        }
    }
}

impl fmt::Debug for GooglePlacesHttpClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GooglePlacesHttpClientOptions")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("extra_headers", &header_names(&self.extra_headers))
            .finish()
    }
}

#[cfg(feature = "settings")]
impl From<&crate::settings::GooglePlacesHttpKwargs> for GooglePlacesHttpClientOptions {
    /// The URL and the timeout; the key is the first argument of
    /// [`google_places_http_client`].
    fn from(kwargs: &crate::settings::GooglePlacesHttpKwargs) -> Self {
        Self {
            base_url: kwargs.base_url.clone(),
            timeout: kwargs.timeout,
            ..Self::default()
        }
    }
}

/// Build the [`HttpClient`] the Google Places API expects:
/// `google_places_http_client`.
///
/// The key goes out in [`GOOGLE_PLACES_API_KEY_HEADER`], never in the URL.
///
/// # Errors
///
/// [`HttpClientConfigError`] with Python's message when the key or the URL is
/// blank or the timeout is not a positive finite number; also when the URL or
/// a header is not valid, or the TLS backend fails to start.
pub fn google_places_http_client(
    api_key: &str,
    options: GooglePlacesHttpClientOptions,
) -> Result<HttpClient, HttpClientConfigError> {
    let refused = |message: &str| Err(HttpClientConfigError(message.to_owned()));
    let api_key: &str = strip(api_key);
    if api_key.is_empty() {
        return refused("api_key must be a non-empty string");
    }
    let base_url: &str = strip(&options.base_url).trim_end_matches('/');
    if base_url.is_empty() {
        return refused("base_url must be a non-empty URL");
    }
    if !options.timeout.is_finite() || options.timeout <= 0.0 {
        return refused("timeout must be a positive finite number");
    }
    HttpClient::new(HttpClientOptions {
        base_url: base_url.to_owned(),
        timeout: options.timeout,
        retry_policy: options.retry_policy.unwrap_or_default(),
        default_headers: merged_headers(
            vec![
                (GOOGLE_PLACES_API_KEY_HEADER.to_owned(), api_key.to_owned()),
                ("Accept".to_owned(), "application/json".to_owned()),
            ],
            options.extra_headers,
        ),
        ..HttpClientOptions::default()
    })
}

/// The keyword arguments of Python's `GooglePlacesClient.search_nearby(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GooglePlacesNearbyOptions {
    /// Search radius, in meters.
    pub radius_m: u32,
    /// Google's Table A types to keep (`"restaurant"`, `"cafe"`). Empty
    /// searches every type.
    pub included_types: Vec<String>,
    /// How many results to ask for, from `1` to [`MAX_NEARBY_RESULTS`].
    pub max_results: u32,
    /// Fields to ask for. Google bills by them.
    pub field_mask: Vec<String>,
}

impl Default for GooglePlacesNearbyOptions {
    fn default() -> Self {
        Self {
            radius_m: 800,
            included_types: Vec::new(),
            max_results: MAX_NEARBY_RESULTS,
            field_mask: DEFAULT_NEARBY_FIELD_MASK.map(str::to_owned).to_vec(),
        }
    }
}

/// The id trimmed, once it is safe as a single path segment.
fn checked_place_id(place_id: &str) -> Result<&str, PlacesError> {
    let cleaned: &str = strip(place_id);
    if cleaned.is_empty()
        || cleaned == "."
        || cleaned.contains(['/', '\\'])
        || cleaned.contains("..")
        || cleaned
            .chars()
            .any(|character| character.is_ascii_control())
    {
        return Err(invalid(format!(
            "place_id must be a non-empty single path segment without '/', '\\\\', '..' or \
             control characters; got {}",
            repr_str(place_id)
        )));
    }
    Ok(cleaned)
}

/// The value of [`GOOGLE_PLACES_FIELD_MASK_HEADER`]: the distinct fields.
fn field_mask_header<S: AsRef<str>>(field_mask: &[S]) -> Result<String, PlacesError> {
    let mut fields: Vec<&str> = Vec::new();
    for raw in field_mask {
        let field: &str = strip(raw.as_ref());
        if field.is_empty() || field.contains([',', '\r', '\n']) {
            return Err(invalid(format!(
                "invalid field_mask entry: {}",
                repr_str(raw.as_ref())
            )));
        }
        if !fields.contains(&field) {
            fields.push(field);
        }
    }
    if fields.is_empty() {
        return Err(invalid("field_mask must contain at least one field name"));
    }
    Ok(fields.join(","))
}

/// The distinct place types, trimmed.
fn checked_included_types(included_types: &[String]) -> Result<Vec<&str>, PlacesError> {
    let mut types: Vec<&str> = Vec::new();
    for raw in included_types {
        let kind: &str = strip(raw);
        if kind.is_empty() {
            return Err(invalid(format!(
                "included_types entries must be non-empty strings, got {}",
                repr_str(raw)
            )));
        }
        if !types.contains(&kind) {
            types.push(kind);
        }
    }
    Ok(types)
}

/// A failure before any response, with the class name `httpx` gives it.
fn error_from_transport(error: &HttpClientError) -> PlacesError {
    let class: &str = match error {
        HttpClientError::CircuitOpen(open) => {
            return PlacesError::GooglePlaces(GooglePlacesException {
                upstream_status: None,
                reason: Some("circuit_open".to_owned()),
                message: Some(format!(
                    "Google Places circuit breaker is open for host {}",
                    repr_str(&open.host)
                )),
            });
        }
        HttpClientError::Connect(cause) if cause.is_timeout() => "ConnectTimeout",
        HttpClientError::Connect(_) => "ConnectError",
        HttpClientError::ReadTimeout => "ReadTimeout",
        HttpClientError::Transport(_) => "RemoteProtocolError",
        HttpClientError::InvalidUrl(_) => "UnsupportedProtocol",
        HttpClientError::InvalidHeader(_) => "LocalProtocolError",
        other => return PlacesError::Backend(other.to_string()),
    };
    PlacesError::GooglePlaces(GooglePlacesException {
        upstream_status: None,
        reason: Some("transport_error".to_owned()),
        message: Some(format!("Could not reach Google Places ({class})")),
    })
}

/// Google's error envelope: `error.status`, else the first
/// `error.errors[].reason`, and `error.message` redacted.
fn error_from_response(response: &HttpResponse) -> PlacesError {
    let body: Value = response.json().unwrap_or_default();
    let error: &Value = &body["error"];
    let reason: Option<String> =
        clean(error.get("status")).or_else(|| clean(error["errors"][0].get("reason")));
    let mut message: String = format!(
        "Google Places answered {} {}",
        response.status,
        reason.as_deref().unwrap_or("error")
    );
    if let Some(upstream) = clean(error.get("message")) {
        message.push_str(": ");
        message.push_str(&upstream);
    }
    PlacesError::GooglePlaces(GooglePlacesException {
        upstream_status: Some(response.status),
        reason,
        message: Some(REDACTION.redact_text(&message)),
    })
}

/// The body of a `2xx` as a JSON object; any other status is an error.
fn decoded(response: &HttpResponse) -> Result<Map<String, Value>, PlacesError> {
    if !response.is_success() {
        return Err(error_from_response(response));
    }
    let message: &str = match response.json::<Value>() {
        Ok(Value::Object(payload)) => return Ok(payload),
        Ok(_) => "Google Places response must be a JSON object",
        Err(_) => "Google Places returned invalid JSON",
    };
    Err(PlacesError::GooglePlaces(GooglePlacesException {
        upstream_status: Some(response.status),
        reason: Some("malformed_response".to_owned()),
        message: Some(message.to_owned()),
    }))
}

/// Places from the Google Places API (New) v1: Python's `GooglePlacesClient`.
///
/// Wraps an [`HttpClient`], typically from [`google_places_http_client`], so
/// the connection pool, the retries and the circuit breaker are the caller's.
#[derive(Debug, Clone)]
pub struct GooglePlacesClient {
    http: HttpClient,
}

impl GooglePlacesClient {
    /// A client that sends through `http`, already pointed at the API and
    /// carrying the key.
    #[must_use]
    pub const fn new(http: HttpClient) -> Self {
        Self { http }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        field_mask: String,
        body: Option<Value>,
    ) -> Result<HttpResponse, PlacesError> {
        self.http
            .request(
                method,
                path,
                RequestOptions {
                    headers: vec![(GOOGLE_PLACES_FIELD_MASK_HEADER.to_owned(), field_mask)],
                    body: body.map(RequestBody::Json),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|error| error_from_transport(&error))
    }

    /// `GET /v1/places/{place_id}`, `None` on a `404`.
    async fn lookup<S: AsRef<str>>(
        &self,
        place_id: &str,
        field_mask: &[S],
    ) -> Result<Option<Map<String, Value>>, PlacesError> {
        let path: String = format!("/v1/places/{}", quote(checked_place_id(place_id)?, b""));
        let mask: String = field_mask_header(field_mask)?;
        let response: HttpResponse = self.send(Method::GET, &path, mask, None).await?;
        if response.status == 404 {
            return Ok(None);
        }
        decoded(&response).map(Some)
    }

    /// Places around `coordinate` (`POST /v1/places:searchNearby`), empty
    /// when nothing matches: `search_nearby`.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when the radius is `0`, `max_results` is out
    /// of `1..=20`, the field mask is empty or malformed, or a type is blank;
    /// [`PlacesError::GooglePlaces`] when Google refuses the call, cannot be
    /// reached or answers something that is not a JSON object.
    pub async fn search_nearby_with_options(
        &self,
        coordinate: &Coordinate,
        options: GooglePlacesNearbyOptions,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        if options.radius_m == 0 {
            return Err(invalid("radius_m must be > 0, got 0"));
        }
        if !(1..=MAX_NEARBY_RESULTS).contains(&options.max_results) {
            return Err(invalid(format!(
                "max_results must be between 1 and {MAX_NEARBY_RESULTS}, got {}",
                options.max_results
            )));
        }
        let mask: String = field_mask_header(&options.field_mask)?;
        let types: Vec<&str> = checked_included_types(&options.included_types)?;
        let mut payload: Value = json!({
            "locationRestriction": {
                "circle": {
                    "center": {
                        "latitude": coordinate.latitude,
                        "longitude": coordinate.longitude,
                    },
                    "radius": f64::from(options.radius_m),
                }
            },
            "maxResultCount": options.max_results,
        });
        if !types.is_empty() {
            payload["includedTypes"] = json!(types);
        }
        let response: HttpResponse = self
            .send(Method::POST, "/v1/places:searchNearby", mask, Some(payload))
            .await?;
        Ok(parse_google_places(&decoded(&response)?))
    }

    /// One place by its id, `None` when Google answers `404`:
    /// `get_place_details` with [`DEFAULT_DETAILS_FIELD_MASK`].
    ///
    /// # Errors
    ///
    /// As [`get_place_details_with_field_mask`](Self::get_place_details_with_field_mask).
    pub async fn get_place_details(
        &self,
        place_id: &str,
    ) -> Result<Option<PlaceSchema>, PlacesError> {
        self.get_place_details_with_field_mask(place_id, &DEFAULT_DETAILS_FIELD_MASK)
            .await
    }

    /// [`get_place_details`](Self::get_place_details) with its `field_mask=`.
    ///
    /// `place_id` is the bare id, without `places/`. The answer keeps it when
    /// the mask left `id` out, and its name is `""` when the mask left
    /// `displayName` out.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`], before any request, when the id is blank or
    /// holds a `/`, a `\`, a `..` or a control character, or the field mask is
    /// empty or malformed; [`PlacesError::GooglePlaces`] when Google refuses
    /// the call, cannot be reached or answers something that is not a JSON
    /// object.
    pub async fn get_place_details_with_field_mask(
        &self,
        place_id: &str,
        field_mask: &[impl AsRef<str> + Sync],
    ) -> Result<Option<PlaceSchema>, PlacesError> {
        Ok(self
            .lookup(place_id, field_mask)
            .await?
            .map(|item| details_place(&item, strip(place_id).to_owned())))
    }

    /// Only the website of a place, `None` when it has none or Google answers
    /// `404`: `get_place_website`. Asks for a single field, so it bills one.
    ///
    /// # Errors
    ///
    /// As [`get_place_details_with_field_mask`](Self::get_place_details_with_field_mask).
    pub async fn get_place_website(&self, place_id: &str) -> Result<Option<String>, PlacesError> {
        Ok(self
            .lookup(place_id, &WEBSITE_FIELD_MASK)
            .await?
            .and_then(|item| clean(item.get("websiteUri"))))
    }
}

impl PlacesBackend for GooglePlacesClient {
    fn search_nearby<'a>(&'a self, coordinate: &'a Coordinate, radius_m: u32) -> PlacesFuture<'a> {
        Box::pin(self.search_nearby_with_options(
            coordinate,
            GooglePlacesNearbyOptions {
                radius_m,
                ..GooglePlacesNearbyOptions::default()
            },
        ))
    }
}
