//! Contract tests: the Google Places and Google Maps scraper integrations
//! match Python v1.0.0.
//!
//! `tests/fixtures/places_integrations.json` is recorded by
//! `scripts/python_places_integrations_fixtures.py` against a scripted
//! transport. Here the same replies come from a local server, and the
//! requests it receives must be the ones Python sent, byte for byte. What
//! Python cannot show (a dropped scrape, `Debug`, the settings) is tested at
//! the end.

#![cfg(all(feature = "geo", feature = "http", feature = "api"))]

use std::io::Write;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Response;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::exceptions::{GmapsScraperJobError, GooglePlacesException};
use tempest_rust_sdk::geo::{Coordinate, PlaceSchema, PlacesBackend, PlacesError};
use tempest_rust_sdk::http_client::HttpClient;
use tempest_rust_sdk::integrations::places::gmaps_scraper::{
    BR_STATE_NAME_TO_UF, GMAPS_SCRAPER_SOURCE, GmapsBuildJobOptions, GmapsScrapeOptions,
    GmapsScraperClient, GmapsScraperClientOptions, GmapsScraperHttpClientOptions,
    GmapsScraperNearbyOptions, MIN_GMAPS_MAX_TIME_SECONDS, gmaps_scraper_http_client,
    parse_gmaps_csv,
};
use tempest_rust_sdk::integrations::places::google_places::{
    DEFAULT_DETAILS_FIELD_MASK, DEFAULT_GOOGLE_PLACES_BASE_URL, DEFAULT_NEARBY_FIELD_MASK,
    GOOGLE_PLACES_API_KEY_HEADER, GOOGLE_PLACES_FIELD_MASK_HEADER, GOOGLE_PLACES_SOURCE,
    GooglePlacesClient, GooglePlacesHttpClientOptions, GooglePlacesNearbyOptions,
    MAX_NEARBY_RESULTS, WEBSITE_FIELD_MASK, google_places_http_client, parse_google_places,
};
use tempest_rust_sdk::retry::RetryPolicy;

const FIXTURES: &str = include_str!("fixtures/places_integrations.json");

const HEADERS: [&str; 5] = [
    "accept",
    "content-type",
    "x-extra",
    "x-goog-api-key",
    "x-goog-fieldmask",
];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn whole(value: &Value) -> u32 {
    u32::try_from(value.as_u64().expect("integer")).expect("u32")
}

fn strings(value: &Value) -> Vec<String> {
    list(value)
        .iter()
        .map(|item| text(item).to_owned())
        .collect()
}

fn at(case: &Value) -> Coordinate {
    let part = |index: usize| case["at"][index].as_f64().expect("number");
    Coordinate::new(part(0), part(1))
}

/// A local server that answers `replies` in order and keeps what it got.
struct Server {
    url: String,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl Server {
    async fn start(replies: Vec<Value>) -> Self {
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let kept: Arc<Mutex<Vec<Value>>> = Arc::clone(&sent);
        let replies: Arc<Vec<Value>> = Arc::new(replies);
        let app: Router = Router::new().fallback(move |request: Request| {
            let (kept, replies) = (Arc::clone(&kept), Arc::clone(&replies));
            async move {
                let (parts, body) = request.into_parts();
                let body = to_bytes(body, usize::MAX).await.expect("body");
                let headers: Map<String, Value> = HEADERS
                    .iter()
                    .filter_map(|name| {
                        let value = parts.headers.get(*name)?.to_str().expect("ASCII");
                        Some(((*name).to_owned(), json!(value)))
                    })
                    .collect();
                let reply: Value = {
                    let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                    let reply: Value = replies[kept.len()].clone();
                    kept.push(json!([
                        parts.method.as_str(),
                        parts.uri.path(),
                        headers,
                        String::from_utf8_lossy(&body),
                    ]));
                    reply
                };
                if reply["hang"] == true {
                    std::future::pending::<()>().await;
                }
                Response::builder()
                    .status(u16::try_from(whole(&reply["status"])).expect("status"))
                    .body(Body::from(
                        reply["body"].as_str().unwrap_or_default().to_owned(),
                    ))
                    .expect("response")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url: format!("http://{address}"),
            sent,
        }
    }

    /// The server of a case: nothing listens when its transport `raises`.
    async fn of(case: &Value) -> Self {
        if case.get("raises").is_none() {
            return Self::start(case["replies"].as_array().cloned().unwrap_or_default()).await;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("address");
        drop(listener);
        Self {
            url: format!("http://{address}"),
            sent: Arc::default(),
        }
    }

    fn sent(&self) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn attempts(count: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts: NonZeroU32::new(count).expect("positive"),
        backoff_initial_seconds: 0.0,
        ..RetryPolicy::default()
    }
}

/// How a call ended, as the recorder writes it.
fn outcome(answered: Result<Value, PlacesError>) -> Value {
    match answered {
        Ok(answer) => json!({"ok": answer}),
        Err(PlacesError::Invalid(message)) => json!({"error": message}),
        Err(PlacesError::Status { status, .. }) => json!({"status": status}),
        Err(PlacesError::Backend(message)) => json!({"backend": message}),
        Err(refused) => {
            let error: AppError = refused.into();
            json!({"exception": {
                "status": error.status_code,
                "code": error.code,
                "detail": error.message,
                "details": error.details,
            }})
        }
    }
}

/// Compare an outcome with Python's; the wording of a transport or JSON
/// failure is the only part each stack writes on its own.
fn assert_outcome(answered: Result<Value, PlacesError>, case: &Value, name: &str) {
    if case["outcome"].get("unreadable").is_some() {
        assert!(
            matches!(answered, Err(PlacesError::Backend(_))),
            "{name}: {answered:?}"
        );
    } else {
        assert_eq!(outcome(answered), case["outcome"], "{name}");
    }
}

#[test]
fn google_defaults_match_python() {
    let defaults: Value = fixtures()["google"]["defaults"].clone();
    assert_eq!(
        defaults["constants"],
        json!({
            "DEFAULT_DETAILS_FIELD_MASK": DEFAULT_DETAILS_FIELD_MASK,
            "DEFAULT_GOOGLE_PLACES_BASE_URL": DEFAULT_GOOGLE_PLACES_BASE_URL,
            "DEFAULT_NEARBY_FIELD_MASK": DEFAULT_NEARBY_FIELD_MASK,
            "GOOGLE_PLACES_API_KEY_HEADER": GOOGLE_PLACES_API_KEY_HEADER,
            "GOOGLE_PLACES_FIELD_MASK_HEADER": GOOGLE_PLACES_FIELD_MASK_HEADER,
            "GOOGLE_PLACES_SOURCE": GOOGLE_PLACES_SOURCE,
            "MAX_NEARBY_RESULTS": MAX_NEARBY_RESULTS,
            "WEBSITE_FIELD_MASK": WEBSITE_FIELD_MASK,
        })
    );
    let factory: GooglePlacesHttpClientOptions = GooglePlacesHttpClientOptions::default();
    assert_eq!(defaults["factory"]["base_url"], factory.base_url);
    assert_eq!(defaults["factory"]["timeout"], factory.timeout);
    assert!(factory.retry_policy.is_none() && factory.extra_headers.is_empty());
    let nearby: GooglePlacesNearbyOptions = GooglePlacesNearbyOptions::default();
    assert_eq!(
        defaults["search_nearby"],
        json!({
            "radius_m": nearby.radius_m,
            "included_types": nearby.included_types,
            "max_results": nearby.max_results,
            "field_mask": nearby.field_mask,
        })
    );
}

#[test]
fn gmaps_defaults_match_python() {
    let defaults: Value = fixtures()["gmaps"]["defaults"].clone();
    let states: Map<String, Value> = BR_STATE_NAME_TO_UF
        .iter()
        .map(|(name, uf)| ((*name).to_owned(), json!(uf)))
        .collect();
    assert_eq!(
        defaults["constants"],
        json!({
            "BR_STATE_NAME_TO_UF": states,
            "GMAPS_SCRAPER_SOURCE": GMAPS_SCRAPER_SOURCE,
            "MIN_GMAPS_MAX_TIME_SECONDS": MIN_GMAPS_MAX_TIME_SECONDS,
        })
    );
    let factory: GmapsScraperHttpClientOptions = GmapsScraperHttpClientOptions::default();
    assert_eq!(defaults["factory"]["timeout"], factory.timeout);
    assert!(factory.retry_policy.is_none() && factory.extra_headers.is_empty());
    let client: GmapsScraperClientOptions = GmapsScraperClientOptions::default();
    assert_eq!(
        defaults["client"],
        json!({
            "default_keywords": client.default_keywords,
            "zoom": client.zoom,
            "depth": client.depth,
            "lang": client.lang,
            "max_time_seconds": client.max_time_seconds,
            "poll_seconds": client.poll_seconds,
            "wait_seconds": client.wait_seconds,
        })
    );
    let job: GmapsBuildJobOptions = GmapsBuildJobOptions::default();
    assert_eq!(
        defaults["build_job"],
        json!({
            "radius_m": job.radius_m,
            "zoom": job.zoom,
            "depth": job.depth,
            "lang": job.lang,
            "max_time_seconds": job.max_time_seconds,
        })
    );
    let scrape: GmapsScrapeOptions = GmapsScrapeOptions::default();
    assert_eq!(
        defaults["scrape"],
        json!({
            "radius_m": scrape.radius_m,
            "zoom": scrape.zoom,
            "depth": scrape.depth,
            "lang": scrape.lang,
            "max_time_seconds": scrape.max_time_seconds,
            "poll_seconds": scrape.poll_seconds,
            "wait_seconds": scrape.wait_seconds,
        })
    );
    let nearby: GmapsScraperNearbyOptions = GmapsScraperNearbyOptions::default();
    assert_eq!(
        defaults["search_nearby"],
        json!({"radius_m": nearby.radius_m, "included_types": nearby.included_types})
    );
}

#[test]
fn http_factories_refuse_what_python_refuses() {
    let fixture: Value = fixtures();
    let refusal = |built: Result<HttpClient, _>| {
        built
            .err()
            .map(|error: tempest_rust_sdk::http_client::HttpClientConfigError| error.to_string())
    };
    for case in list(&fixture["google"]["factory"]) {
        let mut options: GooglePlacesHttpClientOptions = GooglePlacesHttpClientOptions::default();
        if let Some(base_url) = case[0]["base_url"].as_str() {
            base_url.clone_into(&mut options.base_url);
        }
        options.timeout = case[0]["timeout"].as_f64().unwrap_or(options.timeout);
        let refused = refusal(google_places_http_client(
            text(&case[0]["api_key"]),
            options,
        ));
        assert_eq!(json!(refused), case[1], "{}", case[0]);
    }
    for case in list(&fixture["gmaps"]["factory"]) {
        let mut options: GmapsScraperHttpClientOptions = GmapsScraperHttpClientOptions::default();
        options.timeout = case[0]["timeout"].as_f64().unwrap_or(options.timeout);
        let refused = refusal(gmaps_scraper_http_client(
            text(&case[0]["base_url"]),
            options,
        ));
        assert_eq!(json!(refused), case[1], "{}", case[0]);
    }
    for timeout in [f64::NAN, f64::INFINITY] {
        let google = GooglePlacesHttpClientOptions {
            timeout,
            ..Default::default()
        };
        assert_eq!(
            refusal(google_places_http_client("k", google)).as_deref(),
            Some("timeout must be a positive finite number")
        );
        let gmaps = GmapsScraperHttpClientOptions {
            timeout,
            ..Default::default()
        };
        assert_eq!(
            refusal(gmaps_scraper_http_client("http://x", gmaps)).as_deref(),
            Some("timeout must be a finite number > 0")
        );
    }
}

#[test]
fn google_payloads_match_python() {
    for case in list(&fixtures()["google"]["parse"]) {
        let payload: &Map<String, Value> = case[0].as_object().expect("object");
        assert_eq!(json!(parse_google_places(payload)), case[1], "{}", case[0]);
    }
}

#[test]
fn gmaps_exports_match_python() {
    for case in list(&fixtures()["gmaps"]["parse"]) {
        let export: String = match case[0]["title_length"].as_u64() {
            Some(length) => format!(
                "place_id,title,latitude,longitude\na,{},1,2",
                "x".repeat(usize::try_from(length).expect("usize"))
            ),
            None => text(&case[0]).to_owned(),
        };
        let answer: Value = match parse_gmaps_csv(&export) {
            Ok(places) => json!(places),
            Err(refused) => outcome(Err(refused)),
        };
        assert_eq!(answer, case[1], "{}", case[0]);
    }
}

async fn google_answer(client: &GooglePlacesClient, case: &Value) -> Result<Value, PlacesError> {
    let kwargs: &Value = &case["kwargs"];
    let place_id = || text(&case["place_id"]);
    match text(&case["call"]) {
        "backend" => {
            let seam: &dyn PlacesBackend = client;
            seam.search_nearby(&at(case), whole(&case["radius_m"]))
                .await
                .map(|places| json!(places))
        }
        "search_nearby" => {
            let mut options: GooglePlacesNearbyOptions = GooglePlacesNearbyOptions::default();
            if let Some(radius_m) = kwargs.get("radius_m") {
                options.radius_m = whole(radius_m);
            }
            if let Some(included_types) = kwargs.get("included_types") {
                options.included_types = strings(included_types);
            }
            if let Some(max_results) = kwargs.get("max_results") {
                options.max_results = whole(max_results);
            }
            if let Some(field_mask) = kwargs.get("field_mask") {
                options.field_mask = strings(field_mask);
            }
            client
                .search_nearby_with_options(&at(case), options)
                .await
                .map(|places| json!(places))
        }
        "get_place_details" => match kwargs.get("field_mask") {
            Some(mask) => {
                client
                    .get_place_details_with_field_mask(place_id(), &strings(mask))
                    .await
            }
            None => client.get_place_details(place_id()).await,
        }
        .map(|place| json!(place)),
        "get_place_website" => client
            .get_place_website(place_id())
            .await
            .map(|website| json!(website)),
        other => panic!("unknown call {other}"),
    }
}

#[tokio::test]
async fn google_calls_match_python() {
    let fixture: Value = fixtures();
    let key: &str = text(&fixture["key"]);
    for case in list(&fixture["google"]["calls"]) {
        let name: &str = text(&case["name"]);
        let server: Server = Server::of(case).await;
        let http: HttpClient = google_places_http_client(
            &format!(" {key} "),
            GooglePlacesHttpClientOptions {
                base_url: format!(" {}// ", server.url),
                retry_policy: Some(attempts(case.get("attempts").map_or(1, whole))),
                extra_headers: case["headers"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(name, value)| (name.clone(), text(value).to_owned()))
                    .collect(),
                ..Default::default()
            },
        )
        .expect("client");
        let client: GooglePlacesClient = GooglePlacesClient::new(http);
        for _ in 0..case.get("warm").map_or(0, whole) {
            let _ = google_answer(&client, case).await;
        }
        let answered: Result<Value, PlacesError> = google_answer(&client, case).await;
        assert!(
            !format!("{client:?} {answered:?}").contains(key),
            "{name}: the key leaks"
        );
        assert_eq!(json!(server.sent()), case["sent"], "{name}");
        assert_outcome(answered, case, name);
    }
}

/// Client options from a case, with a clock that only the sleep moves.
fn scraper_options(given: &Value, sleeps: &Arc<Mutex<Vec<f64>>>) -> GmapsScraperClientOptions {
    let (read, written) = (Arc::clone(sleeps), Arc::clone(sleeps));
    let defaults: GmapsScraperClientOptions = GmapsScraperClientOptions::default();
    GmapsScraperClientOptions {
        default_keywords: given
            .get("default_keywords")
            .map(strings)
            .unwrap_or_default(),
        zoom: given.get("zoom").map_or(defaults.zoom, whole),
        depth: given.get("depth").map_or(defaults.depth, whole),
        lang: given
            .get("lang")
            .map_or(defaults.lang, |lang| text(lang).to_owned()),
        max_time_seconds: given["max_time_seconds"]
            .as_i64()
            .unwrap_or(defaults.max_time_seconds),
        poll_seconds: given["poll_seconds"]
            .as_f64()
            .unwrap_or(defaults.poll_seconds),
        wait_seconds: given["wait_seconds"]
            .as_f64()
            .unwrap_or(defaults.wait_seconds),
        clock: Arc::new(move || {
            read.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .sum()
        }),
        sleep: Arc::new(move |delay: Duration| {
            written
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(delay.as_secs_f64());
            Box::pin(std::future::ready(()))
        }),
    }
}

fn scraper_http(url: &str) -> HttpClient {
    gmaps_scraper_http_client(
        url,
        GmapsScraperHttpClientOptions {
            retry_policy: Some(attempts(1)),
            ..Default::default()
        },
    )
    .expect("client")
}

#[tokio::test]
async fn gmaps_calls_match_python() {
    for case in list(&fixtures()["gmaps"]["calls"]) {
        let name: &str = text(&case["name"]);
        let server: Server = Server::of(case).await;
        let sleeps: Arc<Mutex<Vec<f64>>> = Arc::default();
        let client: GmapsScraperClient = GmapsScraperClient::new(
            scraper_http(&format!(" {} ", server.url)),
            scraper_options(&case["options"], &sleeps),
        )
        .expect("options");
        let kwargs: &Value = &case["kwargs"];
        let radius_m: u32 = kwargs.get("radius_m").map_or(800, whole);
        let answered: Result<Vec<PlaceSchema>, PlacesError> =
            if let Some(keywords) = case.get("keywords") {
                let options: GmapsScrapeOptions = GmapsScrapeOptions {
                    radius_m,
                    zoom: kwargs.get("zoom").map(whole),
                    depth: kwargs.get("depth").map(whole),
                    lang: kwargs["lang"].as_str().map(str::to_owned),
                    max_time_seconds: kwargs["max_time_seconds"].as_i64(),
                    poll_seconds: kwargs["poll_seconds"].as_f64(),
                    wait_seconds: kwargs["wait_seconds"].as_f64(),
                };
                client.scrape(&at(case), &strings(keywords), options).await
            } else if let Some(included_types) = kwargs.get("included_types") {
                let options: GmapsScraperNearbyOptions = GmapsScraperNearbyOptions {
                    radius_m,
                    included_types: Some(strings(included_types)),
                };
                client.search_nearby_with_options(&at(case), options).await
            } else {
                let seam: &dyn PlacesBackend = &client;
                seam.search_nearby(&at(case), radius_m).await
            };
        assert_eq!(json!(server.sent()), case["sent"], "{name}");
        let slept: Vec<f64> = sleeps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let expected: Vec<f64> = list(&case["sleeps"])
            .iter()
            .map(|seconds| seconds.as_f64().expect("number"))
            .collect();
        assert_eq!(slept.len(), expected.len(), "{name}");
        for (slept, expected) in slept.iter().zip(&expected) {
            assert!((slept - expected).abs() < 1e-9, "{name}: {slept}");
        }
        assert_outcome(answered.map(|places| json!(places)), case, name);
    }
}

#[test]
fn gmaps_client_refuses_what_python_refuses() {
    for case in list(&fixtures()["gmaps"]["client"]) {
        let built = GmapsScraperClient::new(
            scraper_http("http://x"),
            scraper_options(&case[0], &Arc::default()),
        );
        let refused: Option<String> = built.err().map(|error| match error {
            PlacesError::Invalid(message) => message,
            other => panic!("unexpected {other:?}"),
        });
        assert_eq!(json!(refused), case[1], "{}", case[0]);
    }
    for poll_seconds in [f64::NAN, f64::INFINITY] {
        let options: GmapsScraperClientOptions = GmapsScraperClientOptions {
            poll_seconds,
            ..Default::default()
        };
        assert!(GmapsScraperClient::new(scraper_http("http://x"), options).is_err());
    }
}

#[test]
fn gmaps_jobs_match_python() {
    for case in list(&fixtures()["gmaps"]["jobs"]) {
        let (kwargs, defaults) = (&case["kwargs"], GmapsBuildJobOptions::default());
        let options: GmapsBuildJobOptions = GmapsBuildJobOptions {
            radius_m: kwargs.get("radius_m").map_or(defaults.radius_m, whole),
            zoom: kwargs.get("zoom").map_or(defaults.zoom, whole),
            depth: kwargs.get("depth").map_or(defaults.depth, whole),
            lang: kwargs
                .get("lang")
                .map_or(defaults.lang, |lang| text(lang).to_owned()),
            max_time_seconds: kwargs["max_time_seconds"]
                .as_i64()
                .unwrap_or(defaults.max_time_seconds),
        };
        match GmapsScraperClient::build_job(&at(case), &strings(&case["keywords"]), &options) {
            Ok(job) => assert_eq!(
                serde_json::to_string(&job).expect("JSON"),
                text(&case["body"])
            ),
            Err(refused) => assert_eq!(refused, PlacesError::Invalid(text(&case["error"]).into())),
        }
    }
}

/// The job deleted once the scrape that owns it is dropped mid-poll.
#[tokio::test]
async fn a_dropped_scrape_still_deletes_its_job() {
    let server: Server = Server::start(vec![
        json!({"status": 201, "body": r#"{"id": "job-1"}"#}),
        json!({"hang": true}),
        json!({"status": 200}),
    ])
    .await;
    let client: GmapsScraperClient = GmapsScraperClient::new(
        scraper_http(&server.url),
        GmapsScraperClientOptions::default(),
    )
    .expect("options");
    let scrape = tokio::spawn(async move {
        client
            .scrape(
                &Coordinate::new(1.0, 2.0),
                &["bar"],
                GmapsScrapeOptions::default(),
            )
            .await
    });
    received(&server, 2).await;
    scrape.abort();
    received(&server, 3).await;
    let last: Value = server.sent()[2].clone();
    assert_eq!(
        (&last[0], &last[1]),
        (&json!("DELETE"), &json!("/api/v1/jobs/job-1"))
    );
}

/// Python writes the no-break space as `\xa0` in the message; the refusal,
/// before any other request, is what matters here.
#[tokio::test]
async fn a_job_id_with_a_unicode_blank_is_refused() {
    let server: Server = Server::start(vec![
        json!({"status": 201, "body": json!({"id": "a\u{a0}b"}).to_string()}),
    ])
    .await;
    let client: GmapsScraperClient = GmapsScraperClient::new(
        scraper_http(&server.url),
        GmapsScraperClientOptions::default(),
    )
    .expect("options");
    let refused: PlacesError = client
        .scrape(
            &Coordinate::new(1.0, 2.0),
            &["bar"],
            GmapsScrapeOptions::default(),
        )
        .await
        .expect_err("unsafe id");
    assert!(matches!(refused, PlacesError::Invalid(_)));
    assert_eq!(server.sent().len(), 1);
}

/// Wait until the server got `count` requests.
async fn received(server: &Server, count: usize) {
    for _ in 0..1000 {
        if server.sent().len() >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("only {:?}", server.sent());
}

/// A log writer the test reads back.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_failed_delete_is_a_warning() {
    let server: Server = Server::start(vec![
        json!({"status": 201, "body": r#"{"id": "job-1"}"#}),
        json!({"status": 200, "body": r#"{"status": "ok"}"#}),
        json!({"status": 200}),
        json!({"status": 500}),
    ])
    .await;
    let log: Log = Log::default();
    let writer: Log = log.clone();
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .finish(),
    );
    let client: GmapsScraperClient = GmapsScraperClient::new(
        scraper_http(&server.url),
        GmapsScraperClientOptions::default(),
    )
    .expect("options");
    let found: Vec<PlaceSchema> = client
        .scrape(
            &Coordinate::new(1.0, 2.0),
            &["bar"],
            GmapsScrapeOptions::default(),
        )
        .await
        .expect("the scrape itself worked");
    drop(guard);
    assert!(found.is_empty());
    let bytes: Vec<u8> = log.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let written: String = String::from_utf8(bytes).expect("UTF-8");
    assert!(written.contains("WARN"), "{written}");
    assert!(
        written.contains("Failed to delete gmaps-scraper job job-1 during cleanup"),
        "{written}"
    );
}

#[test]
fn debug_hides_header_values() {
    let extra_headers = vec![("X-Extra".to_owned(), "hidden-value".to_owned())];
    let google: String = format!(
        "{:?}",
        GooglePlacesHttpClientOptions {
            extra_headers: extra_headers.clone(),
            ..Default::default()
        }
    );
    let gmaps: String = format!(
        "{:?}",
        GmapsScraperHttpClientOptions {
            extra_headers,
            ..Default::default()
        }
    );
    for shown in [google, gmaps] {
        assert!(shown.contains("X-Extra") && !shown.contains("hidden-value"));
    }
}

#[test]
fn only_the_provider_failures_answer_502() {
    let status = |error: PlacesError| AppError::from(error).status_code;
    assert_eq!(status(GooglePlacesException::default().into()), 502);
    assert_eq!(status(GmapsScraperJobError::default().into()), 502);
    let internal: AppError = PlacesError::Backend("http://internal refused".to_owned()).into();
    assert_eq!(internal, AppError::default());
}

#[cfg(feature = "settings")]
#[test]
fn settings_build_both_clients() {
    use tempest_rust_sdk::settings::{
        BaseAppSettings, GmapsScraperSettings, GooglePlacesSettings, SettingsSources,
    };

    let places: GooglePlacesSettings = GooglePlacesSettings::load_from(
        SettingsSources::new()
            .with_env("GOOGLE_PLACES_API_KEY", "contract-key")
            .with_env("GOOGLE_PLACES_TIMEOUT", "3"),
    )
    .expect("settings");
    let kwargs = places.google_places_http_kwargs();
    assert!(!format!("{kwargs:?}").contains("contract-key"));
    let options: GooglePlacesHttpClientOptions = (&kwargs).into();
    assert_eq!(options.base_url, DEFAULT_GOOGLE_PLACES_BASE_URL);
    assert!((options.timeout - 3.0).abs() < f64::EPSILON);
    assert!(google_places_http_client(&kwargs.api_key, options).is_ok());

    let scraper: GmapsScraperSettings = GmapsScraperSettings::load_from(
        SettingsSources::new().with_env("GMAPS_SCRAPER_URL", "http://gmaps-scraper:8080"),
    )
    .expect("settings");
    let kwargs = scraper.gmaps_scraper_http_kwargs();
    assert!(gmaps_scraper_http_client(&kwargs.base_url, (&kwargs).into()).is_ok());
}
