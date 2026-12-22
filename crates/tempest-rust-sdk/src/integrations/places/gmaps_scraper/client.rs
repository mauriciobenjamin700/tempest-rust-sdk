//! The client of the scraper sidecar: create a job, poll it, read its CSV,
//! delete it.

use std::fmt;

use serde_json::{Map, Value, json};

use super::parser::parse_gmaps_csv;
use crate::core::{Clock, monotonic_clock};
use crate::exceptions::GmapsScraperJobError;
use crate::geo::{Coordinate, PlaceSchema, PlacesBackend, PlacesError, PlacesFuture, clean};
use crate::http_client::{
    HttpClient, HttpClientConfigError, HttpClientError, HttpClientOptions, HttpResponse,
    RequestBody, RequestOptions,
};
use crate::integrations::places::{header_names, merged_headers};
use crate::python::{is_python_whitespace, is_truthy, quote, repr_float, repr_str, strip};
use crate::retry::{RetryPolicy, Sleep, seconds, tokio_sleep};

/// The shortest job budget the sidecar is expected to take, in seconds.
pub const MIN_GMAPS_MAX_TIME_SECONDS: i64 = 180;

const NANOSECONDS_PER_SECOND: i64 = 1_000_000_000;
const JOBS_PATH: &str = "/api/v1/jobs";

fn invalid(message: impl Into<String>) -> PlacesError {
    PlacesError::Invalid(message.into())
}

/// The message Python refuses a duration with, `None` when it is finite and
/// above zero.
fn duration_refusal(value: f64, name: &str) -> Option<String> {
    (!value.is_finite() || value <= 0.0).then(|| format!("{name} must be a finite number > 0"))
}

fn checked_duration(value: f64, name: &str) -> Result<f64, PlacesError> {
    duration_refusal(value, name).map_or(Ok(value), |message| Err(PlacesError::Invalid(message)))
}

/// The keyword arguments of Python's `gmaps_scraper_http_client(...)`.
///
/// `Debug` prints the names of the extra headers, never their values.
#[derive(Clone)]
pub struct GmapsScraperHttpClientOptions {
    /// Seconds per request, finite and above zero.
    pub timeout: f64,
    /// Retry behaviour; `None` keeps the default of [`HttpClient`].
    pub retry_policy: Option<RetryPolicy>,
    /// Headers merged over the `Accept`.
    pub extra_headers: Vec<(String, String)>,
}

impl Default for GmapsScraperHttpClientOptions {
    fn default() -> Self {
        Self {
            timeout: 30.0,
            retry_policy: None,
            extra_headers: Vec::new(),
        }
    }
}

impl fmt::Debug for GmapsScraperHttpClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GmapsScraperHttpClientOptions")
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("extra_headers", &header_names(&self.extra_headers))
            .finish()
    }
}

#[cfg(feature = "settings")]
impl From<&crate::settings::GmapsScraperHttpKwargs> for GmapsScraperHttpClientOptions {
    /// The timeout; the URL is the first argument of
    /// [`gmaps_scraper_http_client`].
    fn from(kwargs: &crate::settings::GmapsScraperHttpKwargs) -> Self {
        Self {
            timeout: kwargs.timeout,
            ..Self::default()
        }
    }
}

/// Build the [`HttpClient`] for the sidecar at `base_url` (for example
/// `"http://gmaps-scraper:8080"`): `gmaps_scraper_http_client`.
///
/// # Errors
///
/// [`HttpClientConfigError`] with Python's message when the URL is blank or
/// the timeout is not a finite number above zero; also when the URL or a
/// header is not valid, or the TLS backend fails to start.
pub fn gmaps_scraper_http_client(
    base_url: &str,
    options: GmapsScraperHttpClientOptions,
) -> Result<HttpClient, HttpClientConfigError> {
    let base_url: &str = strip(base_url);
    if base_url.is_empty() {
        return Err(HttpClientConfigError(
            "base_url must be a non-empty URL".to_owned(),
        ));
    }
    if let Some(message) = duration_refusal(options.timeout, "timeout") {
        return Err(HttpClientConfigError(message));
    }
    HttpClient::new(HttpClientOptions {
        base_url: base_url.to_owned(),
        timeout: options.timeout,
        retry_policy: options.retry_policy.unwrap_or_default(),
        default_headers: merged_headers(
            vec![("Accept".to_owned(), "application/json".to_owned())],
            options.extra_headers,
        ),
        ..HttpClientOptions::default()
    })
}

/// The keyword arguments of Python's `GmapsScraperClient(...)`, plus the
/// clock and the sleep a test fixes.
#[derive(Clone)]
pub struct GmapsScraperClientOptions {
    /// What `search_nearby` searches for when the call names nothing.
    pub default_keywords: Vec<String>,
    /// Map zoom, from `1` to `21`.
    pub zoom: u32,
    /// Pagination depth, at least `1`.
    pub depth: u32,
    /// Language code sent to Google Maps.
    pub lang: String,
    /// Budget of a job on the sidecar, at least
    /// [`MIN_GMAPS_MAX_TIME_SECONDS`].
    pub max_time_seconds: i64,
    /// Seconds between two polls.
    pub poll_seconds: f64,
    /// Seconds to wait for a job before giving up.
    pub wait_seconds: f64,
    /// The clock of `wait_seconds` (seconds, monotonic).
    pub clock: Clock,
    /// What the polling loop awaits between polls.
    pub sleep: Sleep,
}

impl Default for GmapsScraperClientOptions {
    fn default() -> Self {
        Self {
            default_keywords: Vec::new(),
            zoom: 15,
            depth: 1,
            lang: "pt".to_owned(),
            max_time_seconds: MIN_GMAPS_MAX_TIME_SECONDS,
            poll_seconds: 2.0,
            wait_seconds: 600.0,
            clock: monotonic_clock(),
            sleep: tokio_sleep(),
        }
    }
}

impl fmt::Debug for GmapsScraperClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GmapsScraperClientOptions")
            .field("default_keywords", &self.default_keywords)
            .field("zoom", &self.zoom)
            .field("depth", &self.depth)
            .field("lang", &self.lang)
            .field("max_time_seconds", &self.max_time_seconds)
            .field("poll_seconds", &self.poll_seconds)
            .field("wait_seconds", &self.wait_seconds)
            .finish_non_exhaustive()
    }
}

/// The keyword arguments of Python's `GmapsScraperClient.build_job(...)`,
/// other than the `keywords`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmapsBuildJobOptions {
    /// Search radius, in meters.
    pub radius_m: u32,
    /// Map zoom, from `1` to `21`.
    pub zoom: u32,
    /// Pagination depth, at least `1`.
    pub depth: u32,
    /// Language code sent to Google Maps.
    pub lang: String,
    /// Budget of the job on the sidecar, at least
    /// [`MIN_GMAPS_MAX_TIME_SECONDS`].
    pub max_time_seconds: i64,
}

impl Default for GmapsBuildJobOptions {
    fn default() -> Self {
        Self {
            radius_m: 800,
            zoom: 15,
            depth: 1,
            lang: "pt".to_owned(),
            max_time_seconds: MIN_GMAPS_MAX_TIME_SECONDS,
        }
    }
}

/// The keyword arguments of Python's `GmapsScraperClient.scrape(...)`, other
/// than the `keywords`. `None` keeps the default of the client.
#[derive(Debug, Clone, PartialEq)]
pub struct GmapsScrapeOptions {
    /// Search radius, in meters.
    pub radius_m: u32,
    /// Map zoom, from `1` to `21`.
    pub zoom: Option<u32>,
    /// Pagination depth, at least `1`.
    pub depth: Option<u32>,
    /// Language code sent to Google Maps.
    pub lang: Option<String>,
    /// Budget of the job on the sidecar, at least
    /// [`MIN_GMAPS_MAX_TIME_SECONDS`].
    pub max_time_seconds: Option<i64>,
    /// Seconds between two polls.
    pub poll_seconds: Option<f64>,
    /// Seconds to wait for the job before giving up.
    pub wait_seconds: Option<f64>,
}

impl Default for GmapsScrapeOptions {
    fn default() -> Self {
        Self {
            radius_m: 800,
            zoom: None,
            depth: None,
            lang: None,
            max_time_seconds: None,
            poll_seconds: None,
            wait_seconds: None,
        }
    }
}

/// The keyword arguments of Python's `GmapsScraperClient.search_nearby(...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GmapsScraperNearbyOptions {
    /// Search radius, in meters.
    pub radius_m: u32,
    /// What to search for. `None` uses the client's `default_keywords`.
    pub included_types: Option<Vec<String>>,
}

impl Default for GmapsScraperNearbyOptions {
    fn default() -> Self {
        Self {
            radius_m: 800,
            included_types: None,
        }
    }
}

/// The keywords trimmed, in order, none of them blank.
fn checked_keywords(keywords: &[impl AsRef<str>]) -> Result<Vec<String>, PlacesError> {
    let cleaned: Vec<String> = keywords
        .iter()
        .map(|keyword| strip(keyword.as_ref()).to_owned())
        .collect();
    if cleaned.iter().any(String::is_empty) {
        return Err(invalid("every keyword must be a non-empty string"));
    }
    if cleaned.is_empty() {
        return Err(invalid("keywords must contain at least one search term"));
    }
    Ok(cleaned)
}

/// The language trimmed, once every limit of a job holds.
fn checked_job_limits(
    zoom: u32,
    depth: u32,
    lang: &str,
    max_time_seconds: i64,
) -> Result<&str, PlacesError> {
    if !(1..=21).contains(&zoom) {
        return Err(invalid("zoom must be between 1 and 21"));
    }
    if depth == 0 {
        return Err(invalid("depth must be >= 1"));
    }
    let lang: &str = strip(lang);
    if lang.is_empty() {
        return Err(invalid("lang must be a non-empty string"));
    }
    if max_time_seconds < MIN_GMAPS_MAX_TIME_SECONDS {
        return Err(invalid(format!(
            "max_time_seconds must be >= {MIN_GMAPS_MAX_TIME_SECONDS}"
        )));
    }
    Ok(lang)
}

/// A `job_id` the sidecar answered, once it is safe as one URL segment.
fn checked_job_id(job_id: &str) -> Result<&str, PlacesError> {
    let unsafe_character = |character: char| {
        matches!(character, '/' | '\\' | '?' | '#' | '%')
            || is_python_whitespace(character)
            || character.is_ascii_control()
    };
    if job_id.is_empty()
        || job_id == "."
        || job_id.contains("..")
        || job_id.contains(unsafe_character)
    {
        return Err(invalid(format!(
            "invalid gmaps-scraper job_id: {}",
            repr_str(job_id)
        )));
    }
    Ok(job_id)
}

/// The response when it is `2xx`: `raise_for_status`.
fn succeeded(outcome: Result<HttpResponse, HttpClientError>) -> Result<HttpResponse, PlacesError> {
    let response: HttpResponse =
        outcome.map_err(|error| PlacesError::Backend(error.to_string()))?;
    if response.is_success() {
        Ok(response)
    } else {
        Err(PlacesError::Status {
            status: response.status,
            url: response.url.to_string(),
        })
    }
}

fn json_body(response: &HttpResponse) -> Result<Value, PlacesError> {
    response
        .json()
        .map_err(|error| PlacesError::Backend(error.to_string()))
}

async fn delete_job(http: &HttpClient, path: &str, job_id: &str) {
    if let Err(error) = succeeded(http.delete(path, RequestOptions::default()).await) {
        tracing::warn!(
            error = %error,
            "Failed to delete gmaps-scraper job {job_id} during cleanup"
        );
    }
}

/// Deletes a job once, whatever ends the scrape: Python's `finally`.
///
/// [`run`](Self::run) awaits the `DELETE`. A scrape dropped before that (a
/// client that went away, a `tokio::time::timeout`) sends it from a task of
/// its own.
struct JobCleanup {
    http: HttpClient,
    path: String,
    job_id: String,
    finished: bool,
}

impl JobCleanup {
    async fn run(mut self) {
        delete_job(&self.http, &self.path, &self.job_id).await;
        self.finished = true;
    }
}

impl Drop for JobCleanup {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let http: HttpClient = self.http.clone();
            let path: String = std::mem::take(&mut self.path);
            let job_id: String = std::mem::take(&mut self.job_id);
            runtime.spawn(async move { delete_job(&http, &path, &job_id).await });
        }
    }
}

/// Places scraped from Google Maps by a `gosom/google-maps-scraper` sidecar:
/// Python's `GmapsScraperClient`.
///
/// A job takes from seconds to minutes: run it from a task, not from a
/// request a user waits for.
#[derive(Debug, Clone)]
pub struct GmapsScraperClient {
    http: HttpClient,
    options: GmapsScraperClientOptions,
}

impl GmapsScraperClient {
    /// A client that sends through `http`, already pointed at the sidecar
    /// (from [`gmaps_scraper_http_client`]).
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when a default is out of range or a keyword is
    /// blank.
    pub fn new(
        http: HttpClient,
        mut options: GmapsScraperClientOptions,
    ) -> Result<Self, PlacesError> {
        if !options.default_keywords.is_empty() {
            options.default_keywords = checked_keywords(&options.default_keywords)?;
        }
        options.lang = checked_job_limits(
            options.zoom,
            options.depth,
            &options.lang,
            options.max_time_seconds,
        )?
        .to_owned();
        checked_duration(options.poll_seconds, "poll_seconds")?;
        checked_duration(options.wait_seconds, "wait_seconds")?;
        Ok(Self { http, options })
    }

    /// The defaults of the client, trimmed.
    #[must_use]
    pub const fn options(&self) -> &GmapsScraperClientOptions {
        &self.options
    }

    /// The body of `POST /api/v1/jobs`: `build_job`.
    ///
    /// Always `fast_mode: true` and `email: false`, never a `proxies` field,
    /// and `max_time` in the nanoseconds of a Go duration.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when there is no keyword or a blank one, the
    /// radius is `0`, or a limit of [`GmapsBuildJobOptions`] does not hold.
    pub fn build_job(
        coordinate: &Coordinate,
        keywords: &[impl AsRef<str>],
        options: &GmapsBuildJobOptions,
    ) -> Result<Map<String, Value>, PlacesError> {
        let keywords: Vec<String> = checked_keywords(keywords)?;
        if options.radius_m == 0 {
            return Err(invalid("radius_m must be > 0"));
        }
        let lang: &str = checked_job_limits(
            options.zoom,
            options.depth,
            &options.lang,
            options.max_time_seconds,
        )?;
        let (latitude, longitude): (f64, f64) = (coordinate.latitude, coordinate.longitude);
        let max_time: i64 = options
            .max_time_seconds
            .saturating_mul(NANOSECONDS_PER_SECOND);
        Ok([
            (
                "name",
                json!(format!("tempest-{latitude:.5}-{longitude:.5}")),
            ),
            ("keywords", json!(keywords)),
            ("lang", json!(lang)),
            ("zoom", json!(options.zoom)),
            ("lat", json!(repr_float(latitude))),
            ("lon", json!(repr_float(longitude))),
            ("fast_mode", json!(true)),
            ("radius", json!(options.radius_m)),
            ("depth", json!(options.depth)),
            ("email", json!(false)),
            ("max_time", json!(max_time)),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect())
    }

    /// Run a job for `keywords` around `coordinate` and read its places:
    /// `scrape`.
    ///
    /// Creates the job, polls it until it is `ok`, downloads the CSV and
    /// always deletes the job, also when it fails, times out or the future is
    /// dropped. A `DELETE` that fails is a `WARN` in the log and does not hide
    /// the outcome.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when an option does not hold or the sidecar
    /// answers a `job_id` that is not a safe URL segment;
    /// [`PlacesError::GmapsScraperJob`] when the job has no `id`, fails, or
    /// does not finish within `wait_seconds`; [`PlacesError::Status`] when a
    /// call is not `2xx`; [`PlacesError::Backend`] on a transport failure or
    /// an answer that cannot be read.
    pub async fn scrape(
        &self,
        coordinate: &Coordinate,
        keywords: &[impl AsRef<str> + Sync],
        options: GmapsScrapeOptions,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        let defaults: &GmapsScraperClientOptions = &self.options;
        let poll: f64 = checked_duration(
            options.poll_seconds.unwrap_or(defaults.poll_seconds),
            "poll_seconds",
        )?;
        let wait: f64 = checked_duration(
            options.wait_seconds.unwrap_or(defaults.wait_seconds),
            "wait_seconds",
        )?;
        let payload: Map<String, Value> = Self::build_job(
            coordinate,
            keywords,
            &GmapsBuildJobOptions {
                radius_m: options.radius_m,
                zoom: options.zoom.unwrap_or(defaults.zoom),
                depth: options.depth.unwrap_or(defaults.depth),
                lang: options.lang.unwrap_or_else(|| defaults.lang.clone()),
                max_time_seconds: options
                    .max_time_seconds
                    .unwrap_or(defaults.max_time_seconds),
            },
        )?;
        let job_id: String = self.create_job(payload).await?;
        let path: String = format!("{JOBS_PATH}/{}", quote(&job_id, b""));
        let cleanup: JobCleanup = JobCleanup {
            http: self.http.clone(),
            path: path.clone(),
            job_id: job_id.clone(),
            finished: false,
        };
        let outcome: Result<Vec<PlaceSchema>, PlacesError> =
            self.collect(&path, &job_id, poll, wait).await;
        cleanup.run().await;
        outcome
    }

    async fn create_job(&self, payload: Map<String, Value>) -> Result<String, PlacesError> {
        let refused = |message: &str| {
            PlacesError::GmapsScraperJob(GmapsScraperJobError {
                message: Some(message.to_owned()),
                ..GmapsScraperJobError::default()
            })
        };
        let created: HttpResponse = succeeded(
            self.http
                .post(
                    JOBS_PATH,
                    RequestOptions {
                        body: Some(RequestBody::Json(Value::Object(payload))),
                        ..RequestOptions::default()
                    },
                )
                .await,
        )?;
        let Value::Object(body) = json_body(&created)? else {
            return Err(refused(
                "gmaps-scraper returned a non-object response on job creation",
            ));
        };
        let Some(job_id) = body.get("id").and_then(Value::as_str) else {
            return Err(refused(
                "gmaps-scraper job creation response is missing string 'id'",
            ));
        };
        checked_job_id(job_id).map(str::to_owned)
    }

    /// Poll the job until it is `ok`, then read its CSV.
    async fn collect(
        &self,
        path: &str,
        job_id: &str,
        poll: f64,
        wait: f64,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        let failure = |status: Option<String>, reason: Option<String>, message: String| {
            PlacesError::GmapsScraperJob(GmapsScraperJobError {
                job_id: Some(job_id.to_owned()),
                status,
                reason,
                message: Some(message),
            })
        };
        let deadline: f64 = (self.options.clock)() + wait;
        loop {
            let polled: HttpResponse =
                succeeded(self.http.get(path, RequestOptions::default()).await)?;
            let Value::Object(body) = json_body(&polled)? else {
                return Err(failure(
                    None,
                    None,
                    "gmaps-scraper returned a non-object job status".to_owned(),
                ));
            };
            let status: String = clean(
                body.get("status")
                    .filter(|status| !status.is_null())
                    .or_else(|| body.get("Status")),
            )
            .unwrap_or_default()
            .to_lowercase();
            if status == "ok" {
                break;
            }
            if status == "failed" {
                let reason: Option<String> = clean(
                    body.get("error")
                        .filter(|error| is_truthy(error))
                        .or_else(|| body.get("message")),
                );
                let mut message: String = format!("gmaps-scraper job {} failed", repr_str(job_id));
                if let Some(reason) = &reason {
                    message.push_str(": ");
                    message.push_str(reason);
                }
                return Err(failure(Some(status), reason, message));
            }
            let remaining: f64 = deadline - (self.options.clock)();
            if remaining <= 0.0 {
                return Err(failure(
                    Some(if status.is_empty() {
                        "timeout".to_owned()
                    } else {
                        status
                    }),
                    Some("timeout".to_owned()),
                    format!(
                        "gmaps-scraper job {} timed out after {}s",
                        repr_str(job_id),
                        repr_float(wait)
                    ),
                ));
            }
            (self.options.sleep)(seconds(poll.min(remaining))).await;
        }
        let download: HttpResponse = succeeded(
            self.http
                .get(&format!("{path}/download"), RequestOptions::default())
                .await,
        )?;
        parse_gmaps_csv(&download.text())
    }

    /// [`scrape`](Self::scrape) as a nearby search: `search_nearby`, whose
    /// `included_types` are the keywords.
    ///
    /// # Errors
    ///
    /// [`PlacesError::Invalid`] when neither the call nor the client names a
    /// keyword; the rest as [`scrape`](Self::scrape).
    pub async fn search_nearby_with_options(
        &self,
        coordinate: &Coordinate,
        options: GmapsScraperNearbyOptions,
    ) -> Result<Vec<PlaceSchema>, PlacesError> {
        let keywords: &[String] = options
            .included_types
            .as_deref()
            .unwrap_or(&self.options.default_keywords);
        if keywords.is_empty() {
            return Err(invalid(
                "keywords must be non-empty; pass included_types or configure default_keywords \
                 on GmapsScraperClient",
            ));
        }
        self.scrape(
            coordinate,
            keywords,
            GmapsScrapeOptions {
                radius_m: options.radius_m,
                ..GmapsScrapeOptions::default()
            },
        )
        .await
    }
}

impl PlacesBackend for GmapsScraperClient {
    fn search_nearby<'a>(&'a self, coordinate: &'a Coordinate, radius_m: u32) -> PlacesFuture<'a> {
        Box::pin(self.search_nearby_with_options(
            coordinate,
            GmapsScraperNearbyOptions {
                radius_m,
                ..GmapsScraperNearbyOptions::default()
            },
        ))
    }
}
