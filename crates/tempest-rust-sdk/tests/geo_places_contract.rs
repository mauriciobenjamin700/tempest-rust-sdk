//! Contract tests: the Overpass places backend matches Python v1.0.0.
//!
//! `tests/fixtures/geo_places.json` is recorded by
//! `scripts/python_geo_places_fixtures.py` against a scripted transport. Here
//! the same replies come from a local server, and the requests it receives
//! must be the ones Python sent, byte for byte.

#![cfg(all(feature = "geo", feature = "http", feature = "api"))]

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Response;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::geo::{
    BoundingBox, BoundingBoxPlacesBackend, Coordinate, DEFAULT_OVERPASS_AMENITY_TYPES,
    DEFAULT_OVERPASS_RETRY_STATUSES, DEFAULT_OVERPASS_URL, OverpassNearbyOptions,
    OverpassPlacesBackend, OverpassPlacesBackendOptions, PlaceSchema, PlacesBackend, PlacesError,
    parse_overpass_places,
};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::schemas::ValidateError;

const FIXTURES: &str = include_str!("fixtures/geo_places.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn object(value: &Value) -> &Map<String, Value> {
    value.as_object().expect("object")
}

fn float(value: &Value) -> f64 {
    value.as_f64().expect("number")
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
                let headers: Vec<&str> = ["user-agent", "accept", "content-type"]
                    .iter()
                    .map(|name| parts.headers[*name].to_str().expect("ASCII"))
                    .collect();
                let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                let reply: &Value = &replies[kept.len()];
                kept.push(json!([
                    parts.method.as_str(),
                    parts.uri.path(),
                    headers,
                    String::from_utf8_lossy(&body),
                ]));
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
            url: format!("http://{address}/api/interpreter"),
            sent,
        }
    }

    fn sent(&self) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn policy(options: &Value) -> RetryPolicy {
    let defaults: RetryPolicy = OverpassPlacesBackendOptions::default().retry_policy;
    RetryPolicy {
        max_attempts: options
            .get("max_attempts")
            .map_or(defaults.max_attempts, |n| {
                NonZeroU32::new(whole(n)).expect("positive")
            }),
        backoff_initial_seconds: 0.0,
        retry_statuses: options
            .get("retry_statuses")
            .map_or(defaults.retry_statuses, |statuses| {
                list(statuses)
                    .iter()
                    .map(|status| u16::try_from(whole(status)).expect("status"))
                    .collect()
            }),
        ..defaults
    }
}

async fn answer(backend: &OverpassPlacesBackend, case: &Value) -> Result<Value, PlacesError> {
    let given = |name: &str| case["kwargs"].get(name).map(whole);
    match text(&case["call"]) {
        "search_nearby" => {
            let defaults: OverpassNearbyOptions = OverpassNearbyOptions::default();
            let options: OverpassNearbyOptions = OverpassNearbyOptions {
                radius_m: given("radius_m").unwrap_or(defaults.radius_m),
                timeout_s: given("timeout_s").unwrap_or(defaults.timeout_s),
            };
            let at: Coordinate = Coordinate::new(float(&case["at"][0]), float(&case["at"][1]));
            if case.get("kwargs").is_none() {
                let seam: &dyn PlacesBackend = backend;
                return seam
                    .search_nearby(&at, options.radius_m)
                    .await
                    .map(|found| json!(found));
            }
            backend
                .search_nearby_with_options(&at, options)
                .await
                .map(|found| json!(found))
        }
        "search_bbox" => {
            let bbox: BoundingBox = BoundingBox {
                min_latitude: float(&case["bbox"]["min_latitude"]),
                max_latitude: float(&case["bbox"]["max_latitude"]),
                min_longitude: float(&case["bbox"]["min_longitude"]),
                max_longitude: float(&case["bbox"]["max_longitude"]),
            };
            match given("timeout_s") {
                Some(timeout_s) => backend.search_bbox_with_timeout(&bbox, timeout_s).await,
                None => backend.search_bbox(&bbox).await,
            }
            .map(|found| json!(found))
        }
        "fetch_tags" => {
            let osm_id: &str = text(&case["osm_id"]);
            match given("timeout_s") {
                Some(timeout_s) => backend.fetch_tags_with_timeout(osm_id, timeout_s).await,
                None => backend.fetch_tags(osm_id).await,
            }
            .map(|tags| json!(tags))
        }
        other => panic!("unknown call {other}"),
    }
}

#[test]
fn defaults_match_python() {
    let defaults: Value = fixtures()["defaults"].clone();
    assert_eq!(defaults["url"], DEFAULT_OVERPASS_URL);
    assert_eq!(
        defaults["amenity_types"],
        json!(DEFAULT_OVERPASS_AMENITY_TYPES)
    );
    assert_eq!(
        defaults["retry_statuses"],
        json!(DEFAULT_OVERPASS_RETRY_STATUSES)
    );
    let policy: RetryPolicy = OverpassPlacesBackendOptions::default().retry_policy;
    assert_eq!(
        defaults["policy"],
        json!({
            "max_attempts": policy.max_attempts,
            "backoff_initial_seconds": policy.backoff_initial_seconds,
            "backoff_max_seconds": policy.backoff_max_seconds,
            "retry_statuses": policy.retry_statuses,
            "retry_on_read_timeout": policy.retry_on_read_timeout,
        })
    );
    let nearby: OverpassNearbyOptions = OverpassNearbyOptions::default();
    assert_eq!(
        defaults["nearby"],
        json!({"radius_m": nearby.radius_m, "timeout_s": nearby.timeout_s})
    );
}

#[test]
fn refusals_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(list(&fixture["errors"]).len(), 15);
    for case in list(&fixture["errors"]) {
        let mut options: OverpassPlacesBackendOptions = OverpassPlacesBackendOptions::default();
        if let Some(base_url) = case[0].get("base_url") {
            text(base_url).clone_into(&mut options.base_url);
        }
        if let Some(amenity_types) = case[0].get("amenity_types") {
            options.amenity_types = strings(amenity_types);
        }
        let refused: PlacesError =
            OverpassPlacesBackend::new(text(&case[0]["user_agent"]), options).expect_err("refused");
        assert_eq!(refused, PlacesError::Invalid(text(&case[1]).to_owned()));
    }
    for case in list(&fixture["agents"]) {
        let backend: OverpassPlacesBackend =
            OverpassPlacesBackend::new(text(&case[0]), OverpassPlacesBackendOptions::default())
                .expect("accepted");
        assert_eq!(backend.user_agent(), text(&case[1]));
    }
}

#[test]
fn payloads_match_python() {
    for case in list(&fixtures()["parse"]) {
        assert_eq!(
            json!(parse_overpass_places(object(&case[0]))),
            case[1],
            "{}",
            case[0]
        );
    }
}

#[tokio::test]
async fn calls_match_python() {
    let fixture: Value = fixtures();
    for case in list(&fixture["calls"]) {
        let name: &str = text(&case["name"]);
        let server: Server =
            Server::start(case["replies"].as_array().cloned().unwrap_or_default()).await;
        let options: OverpassPlacesBackendOptions = OverpassPlacesBackendOptions {
            base_url: format!(" {} ", server.url),
            retry_policy: policy(&case["options"]),
            amenity_types: case["options"].get("amenity_types").map_or_else(
                || OverpassPlacesBackendOptions::default().amenity_types,
                strings,
            ),
            client: None,
        };
        let backend: OverpassPlacesBackend =
            OverpassPlacesBackend::new(text(&fixture["agent"]), options).expect("options");
        let answered: Result<Value, PlacesError> = answer(&backend, case).await;
        assert_eq!(json!(server.sent()), case["sent"], "{name}");
        match answered {
            Ok(found) => assert_eq!(Some(&found), case.get("ok"), "{name}"),
            Err(PlacesError::Status { status, url }) => {
                assert_eq!(Some(&json!(status)), case.get("status"), "{name}");
                assert_eq!(url, server.url);
            }
            Err(PlacesError::Invalid(message)) => {
                assert_eq!(message, text(&case["error"]), "{name}");
                assert!(server.sent().is_empty(), "{name}");
            }
            Err(PlacesError::Backend(message)) => {
                if case.get("undecodable").is_none() {
                    assert_eq!(message, text(&case["error"]), "{name}");
                }
            }
            Err(other) => panic!("{name}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_given_client_keeps_its_own_retries() {
    let server: Server = Server::start(vec![
        json!({"status": 429}),
        json!({"status": 200, "body": "{}"}),
    ])
    .await;
    let client: HttpClient = HttpClient::new(HttpClientOptions {
        retry_policy: RetryPolicy {
            max_attempts: NonZeroU32::MIN,
            ..RetryPolicy::default()
        },
        ..HttpClientOptions::default()
    })
    .expect("client");
    let backend: OverpassPlacesBackend = OverpassPlacesBackend::new(
        "app/1.0",
        OverpassPlacesBackendOptions {
            base_url: server.url.clone(),
            client: Some(client),
            ..Default::default()
        },
    )
    .expect("options");
    let refused: PlacesError = backend.fetch_tags("node/1").await.expect_err("429");
    assert_eq!(
        refused,
        PlacesError::Status {
            status: 429,
            url: server.url.clone()
        }
    );
    assert_eq!(server.sent().len(), 1);
}

#[tokio::test]
async fn a_server_that_is_down_is_a_backend_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    let backend: OverpassPlacesBackend = OverpassPlacesBackend::new(
        "app/1.0",
        OverpassPlacesBackendOptions {
            base_url: format!("http://{address}"),
            retry_policy: policy(&json!({})),
            ..Default::default()
        },
    )
    .expect("options");
    let refused: PlacesError = backend.fetch_tags("node/1").await.expect_err("refused");
    assert!(matches!(refused, PlacesError::Backend(_)));
}

#[test]
fn place_bodies_match_python() {
    for case in list(&fixtures()["bodies"]) {
        let answer: Value = match PlaceSchema::model_validate(&case[0]) {
            Ok(place) => json!(place),
            Err(ValidateError::Fields(items)) => json!({"errors": items}),
            Err(other) => panic!("unexpected {other:?}"),
        };
        assert_eq!(answer, case[1], "{}", case[0]);
    }
}
