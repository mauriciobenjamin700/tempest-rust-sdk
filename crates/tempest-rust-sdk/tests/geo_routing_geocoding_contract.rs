//! Contract tests: OSRM routing, Nominatim geocoding, geocoding cache (memory
//! and Redis), and Brazilian CEP/address resolution match Python v1.0.0.
//!
//! `tests/fixtures/geo_routing_geocoding.json` is recorded by
//! `scripts/python_geo_routing_geocoding_fixtures.py` against mock HTTP
//! transports and the disposable frozen-clock Redis.

#![cfg(all(feature = "geo", feature = "http", feature = "cache"))]

mod geo_support;
mod redis_support;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::geo::{
    CachedGeocodingBackend, CachedGeocodingBackendOptions, CepToCoordinateOptions, Coordinate,
    DEFAULT_GEOCODE_CACHE_KEY_PREFIX, DEFAULT_GEOCODE_CACHE_PRECISION,
    DEFAULT_GEOCODE_CACHE_TTL_SECONDS, DEFAULT_MODE_PROFILES, DEFAULT_NOMINATIM_BASE_URL,
    DEFAULT_OSRM_BASE_URL, DEFAULT_OSRM_MAX_POINTS, GeocodeCacheStore, GeocodeResult,
    GeocodingBackend, GeocodingError, InMemoryGeocodeCacheStore, NominatimBackend,
    NominatimBackendOptions, NominatimGeocodeOptions, OsrmBackend, OsrmBackendOptions,
    RedisGeocodeCacheStore, RedisGeocodeCacheStoreOptions, ResolveBrCoordinateOptions,
    RouteOptions, RouteThroughOptions, RoutingBackend, RoutingError, TravelModeEnum,
    cep_to_coordinate, resolve_br_coordinate,
};
use tempest_rust_sdk::http_client::HttpClient;

use geo_support::{
    BrokenStore, MockServer, RecordingGeocoder, SpyStore, coord, float, mode, same_bits,
    single_attempt_http, text,
};
use redis_support::{dump, flush, redis_url};

const FIXTURES: &str = include_str!("fixtures/geo_routing_geocoding.json");
const GEO_CACHE_DB: u8 = 15;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

#[test]
fn defaults_match_python() {
    let fixture: Value = fixtures();
    let defaults: &Value = &fixture["defaults"];
    assert_eq!(defaults["osrm_base_url"], DEFAULT_OSRM_BASE_URL);
    assert_eq!(defaults["osrm_max_points"], DEFAULT_OSRM_MAX_POINTS);
    let profiles: BTreeMap<String, String> = DEFAULT_MODE_PROFILES
        .iter()
        .map(|(m, p)| (m.as_ref().to_owned(), (*p).to_owned()))
        .collect();
    assert_eq!(json!(profiles), defaults["mode_profiles"]);
    assert_eq!(defaults["nominatim_base_url"], DEFAULT_NOMINATIM_BASE_URL);
    assert_eq!(
        defaults["geocode_cache_precision"],
        DEFAULT_GEOCODE_CACHE_PRECISION
    );
    assert_eq!(
        defaults["geocode_cache_ttl_seconds"],
        DEFAULT_GEOCODE_CACHE_TTL_SECONDS
    );
    assert_eq!(
        defaults["geocode_cache_key_prefix"],
        DEFAULT_GEOCODE_CACHE_KEY_PREFIX
    );
}

fn osrm_backend_for(case: &Value, base_url: &str, http: &HttpClient) -> OsrmBackend {
    let opts: &Value = &case["options"];
    let mode_profiles: Option<Vec<(TravelModeEnum, String)>> = opts
        .get("mode_profiles")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(k, v)| (mode(k), text(v).to_owned()))
                .collect()
        });
    let mode_duration_factors: Option<Vec<(TravelModeEnum, f64)>> = opts
        .get("mode_duration_factors")
        .and_then(Value::as_object)
        .map(|map| map.iter().map(|(k, v)| (mode(k), float(v))).collect());
    let max_points: usize = opts
        .get("max_points")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_OSRM_MAX_POINTS, |n| {
            usize::try_from(n).expect("usize")
        });
    OsrmBackend::new(
        http.clone(),
        OsrmBackendOptions {
            base_url: base_url.to_owned(),
            mode_duration_factors,
            mode_profiles,
            max_points,
        },
    )
    .expect("backend")
}

fn coords(value: &Value) -> Vec<Coordinate> {
    value
        .as_array()
        .expect("points")
        .iter()
        .map(coord)
        .collect()
}

async fn run_osrm_call(backend: &OsrmBackend, case: &Value) -> Result<Value, RoutingError> {
    let travel_mode: TravelModeEnum = case
        .get("mode")
        .and_then(Value::as_str)
        .map_or(TravelModeEnum::Car, mode);
    let with_geometry: bool = case
        .get("with_geometry")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    match text(&case["call"]) {
        "route" => backend
            .route(
                &coord(&case["origin"]),
                &coord(&case["destination"]),
                RouteOptions {
                    mode: travel_mode,
                    with_geometry,
                },
            )
            .await
            .map(|r| serde_json::to_value(r).expect("json")),
        "route_through" => backend
            .route_through(
                &coords(&case["points"]),
                RouteThroughOptions {
                    mode: travel_mode,
                    with_geometry,
                },
            )
            .await
            .map(|r| serde_json::to_value(r).expect("json")),
        "matrix" => {
            let destinations: Option<Vec<Coordinate>> = case
                .get("destinations")
                .filter(|v| v.is_array())
                .map(coords);
            backend
                .matrix(
                    &coords(&case["sources"]),
                    destinations.as_deref(),
                    travel_mode,
                )
                .await
                .map(|r| serde_json::to_value(r).expect("json"))
        }
        other => panic!("unknown call {other}"),
    }
}

fn assert_osrm_outcome(name: &str, case: &Value, actual: Result<Value, RoutingError>) {
    if let Some(expected_ok) = case.get("ok") {
        let value: Value = actual.unwrap_or_else(|e| panic!("{name}: unexpected error {e}"));
        assert!(
            same_bits(&value, expected_ok),
            "{name}\nactual={value}\nexpected={expected_ok}"
        );
        return;
    }
    let err: RoutingError = actual.expect_err(&format!("{name}: expected error"));
    let py_msg: &str = text(&case["error"]);
    match text(&case["error_kind"]) {
        "ValueError" => {
            assert_eq!(err, RoutingError::InvalidInput(py_msg.to_owned()), "{name}");
        }
        "RuntimeError" => {
            let RoutingError::Backend(msg) = err else {
                panic!("{name}: expected Backend error, got {err:?}");
            };
            if py_msg.starts_with("OSRM returned ") {
                assert_eq!(msg, py_msg, "{name}");
            } else {
                let prefix: &str = py_msg.split_once(": ").map_or(py_msg, |(p, _)| p);
                assert!(
                    msg.starts_with(prefix),
                    "{name}: expected prefix {prefix:?}, got {msg:?}"
                );
            }
        }
        other => panic!("unknown error_kind {other}"),
    }
}

fn replies_of(case: &Value) -> Vec<Value> {
    case.get("replies")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[test]
fn osrm_config_matches_python() {
    let fixture: Value = fixtures();
    let osrm: &Value = &fixture["osrm"];
    let http: HttpClient = single_attempt_http();
    for case in osrm["config_errors"].as_array().expect("config_errors") {
        let max_points: usize =
            usize::try_from(case["max_points"].as_u64().expect("u64")).expect("usize");
        let err: RoutingError = OsrmBackend::new(
            http.clone(),
            OsrmBackendOptions {
                max_points,
                ..OsrmBackendOptions::default()
            },
        )
        .expect_err("must reject max_points < 2");
        assert_eq!(
            err,
            RoutingError::InvalidInput(text(&case["error"]).to_owned())
        );
    }
    let trimmed: OsrmBackend = OsrmBackend::new(
        http,
        OsrmBackendOptions {
            base_url: "https://osrm.example.test///".to_owned(),
            ..OsrmBackendOptions::default()
        },
    )
    .expect("valid");
    assert_eq!(trimmed.base_url(), text(&osrm["trimmed_base_url"]));
}

#[tokio::test]
async fn osrm_matches_python() {
    let fixture: Value = fixtures();
    let http: HttpClient = single_attempt_http();
    for case in fixture["osrm"]["cases"].as_array().expect("cases") {
        let name: &str = text(&case["name"]);
        let server: MockServer = MockServer::start(replies_of(case)).await;
        let backend: OsrmBackend = osrm_backend_for(case, &server.base_url, &http);
        let actual: Result<Value, RoutingError> = run_osrm_call(&backend, case).await;
        let sent: Vec<Value> = server.requests();
        let expected_reqs: &Vec<Value> = case["requests"].as_array().expect("requests");
        assert_eq!(sent.len(), expected_reqs.len(), "{name}: request count");
        for (got, want) in sent.iter().zip(expected_reqs.iter()) {
            assert_eq!(got["method"], want["method"], "{name}: method");
            assert_eq!(got["target"], want["target"], "{name}: target");
        }
        assert_osrm_outcome(name, case, actual);
    }
}

fn nominatim_backend_for(opts: &Value, server_url: &str, http: &HttpClient) -> NominatimBackend {
    let base_url: String = opts.get("base_url").and_then(Value::as_str).map_or_else(
        || server_url.to_owned(),
        |raw| {
            let trailing: usize = raw.len() - raw.trim_end_matches('/').len();
            format!("{server_url}{}", "/".repeat(trailing))
        },
    );
    let mut backend_opts: NominatimBackendOptions = NominatimBackendOptions {
        base_url,
        language: opts
            .get("language")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        country_codes: opts
            .get("country_codes")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(|v| text(v).to_owned()).collect()),
        feature_type: opts
            .get("feature_type")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        ..NominatimBackendOptions::default()
    };
    if let Some(ua) = opts.get("user_agent").and_then(Value::as_str) {
        ua.clone_into(&mut backend_opts.user_agent);
    }
    NominatimBackend::new(http.clone(), backend_opts)
}

async fn run_nominatim_call(
    backend: &NominatimBackend,
    case: &Value,
) -> Result<Option<GeocodeResult>, GeocodingError> {
    match text(&case["call"]) {
        "geocode" => {
            let has_override: bool =
                case.get("country_codes").is_some() || case.get("feature_type").is_some();
            if !has_override {
                return backend.geocode(text(&case["query"])).await;
            }
            let call_opts: NominatimGeocodeOptions = NominatimGeocodeOptions {
                country_codes: case
                    .get("country_codes")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().map(|v| text(v).to_owned()).collect()),
                feature_type: case
                    .get("feature_type")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            };
            backend
                .geocode_with_options(text(&case["query"]), call_opts)
                .await
        }
        "reverse" => backend.reverse(&coord(&case["coordinate"])).await,
        other => panic!("unknown call {other}"),
    }
}

fn assert_nominatim_requests(name: &str, case: &Value, sent: &[Value]) {
    let explicit_ua: bool = case["options"].get("user_agent").is_some();
    let expected_reqs: &Vec<Value> = case["requests"].as_array().expect("requests");
    assert_eq!(sent.len(), expected_reqs.len(), "{name}: request count");
    for (got, want) in sent.iter().zip(expected_reqs.iter()) {
        assert_eq!(got["method"], want["method"], "{name}: method");
        assert_eq!(got["target"], want["target"], "{name}: target");
        assert_eq!(
            got["headers"].get("accept-language"),
            want["headers"].get("accept-language"),
            "{name}: accept-language"
        );
        if explicit_ua {
            assert_eq!(
                got["headers"].get("user-agent"),
                want["headers"].get("user-agent"),
                "{name}: user-agent"
            );
        } else {
            assert_eq!(want["headers"]["user-agent"], "tempest-fastapi-sdk");
            assert_eq!(got["headers"]["user-agent"], "tempest-rust-sdk");
        }
    }
}

#[tokio::test]
async fn nominatim_matches_python() {
    let fixture: Value = fixtures();
    let http: HttpClient = single_attempt_http();
    for case in fixture["nominatim"]["cases"].as_array().expect("cases") {
        let name: &str = text(&case["name"]);
        let server: MockServer = MockServer::start(replies_of(case)).await;
        let backend: NominatimBackend =
            nominatim_backend_for(&case["options"], &server.base_url, &http);
        let actual: Result<Option<GeocodeResult>, GeocodingError> =
            run_nominatim_call(&backend, case).await;
        if let Some(attrs) = case.get("backend_attrs") {
            assert_eq!(backend.base_url(), server.base_url, "{name}: base_url");
            assert_eq!(
                backend.country_codes(),
                attrs["country_codes"].as_str(),
                "{name}: country_codes"
            );
            assert_eq!(
                backend.feature_type(),
                attrs["feature_type"].as_str(),
                "{name}: feature_type"
            );
        }
        assert_nominatim_requests(name, case, &server.requests());
        if let Some(expected_ok) = case.get("ok") {
            let value: Value = serde_json::to_value(
                actual.unwrap_or_else(|e| panic!("{name}: unexpected error {e}")),
            )
            .expect("json");
            assert!(
                same_bits(&value, expected_ok),
                "{name}\nactual={value}\nexpected={expected_ok}"
            );
        } else {
            let err: GeocodingError = actual.expect_err(&format!("{name}: expected error"));
            let py_msg: &str = text(&case["error"]);
            let prefix: &str = py_msg.split_once(": ").map_or(py_msg, |(p, _)| p);
            let msg: String = err.to_string();
            assert!(
                msg.starts_with(prefix),
                "{name}: expected prefix {prefix:?}, got {msg:?}"
            );
        }
    }
}

#[tokio::test]
async fn cache_keys_match_python() {
    let fixture: Value = fixtures();
    let cache: &Value = &fixture["cache"];

    for case in cache["search_keys"].as_array().expect("search_keys") {
        let spy_store: Arc<SpyStore> = Arc::new(SpyStore::new());
        let inner: Arc<RecordingGeocoder> = Arc::new(RecordingGeocoder::new(|_, _| Ok(None)));
        let backend: CachedGeocodingBackend = CachedGeocodingBackend::new(
            inner,
            Arc::clone(&spy_store) as Arc<dyn GeocodeCacheStore>,
            CachedGeocodingBackendOptions {
                key_prefix: text(&case["prefix"]).to_owned(),
                ..CachedGeocodingBackendOptions::default()
            },
        );
        let _ = backend.geocode(text(&case["query"])).await.expect("ok");
        assert_eq!(spy_store.last_key(), text(&case["key"]), "{case}");
    }

    for case in cache["reverse_keys"].as_array().expect("reverse_keys") {
        let precision: u32 = u32::try_from(case["precision"].as_u64().expect("u64")).expect("u32");
        let spy_store: Arc<SpyStore> = Arc::new(SpyStore::new());
        let inner: Arc<RecordingGeocoder> = Arc::new(RecordingGeocoder::new(|_, _| Ok(None)));
        let backend: CachedGeocodingBackend = CachedGeocodingBackend::new(
            Arc::clone(&inner) as Arc<dyn GeocodingBackend>,
            Arc::clone(&spy_store) as Arc<dyn GeocodeCacheStore>,
            CachedGeocodingBackendOptions {
                precision,
                ..CachedGeocodingBackendOptions::default()
            },
        );
        let _ = backend.reverse(&coord(&case["input"])).await.expect("ok");
        assert_eq!(spy_store.last_key(), text(&case["key"]), "{case}");
        let calls: Vec<Value> = inner.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            float(&calls[0]["latitude"]).to_bits(),
            float(&case["rounded"][0]).to_bits(),
            "{case}: rounded lat"
        );
        assert_eq!(
            float(&calls[0]["longitude"]).to_bits(),
            float(&case["rounded"][1]).to_bits(),
            "{case}: rounded lon"
        );
    }
}

fn memory_fixture() -> (Value, GeocodeResult) {
    let fixture: Value = fixtures();
    let cache: &Value = &fixture["cache"];
    let sample: GeocodeResult =
        GeocodeResult::model_validate(&cache["sample_result"]).expect("sample result");
    (cache["memory_scenarios"].clone(), sample)
}

fn fake_clock(start: f64) -> (Arc<Mutex<f64>>, tempest_rust_sdk::Clock) {
    let now: Arc<Mutex<f64>> = Arc::new(Mutex::new(start));
    let clock_now: Arc<Mutex<f64>> = Arc::clone(&now);
    let clock: tempest_rust_sdk::Clock =
        Arc::new(move || *clock_now.lock().unwrap_or_else(PoisonError::into_inner));
    (now, clock)
}

#[tokio::test]
async fn cache_memory_ttl_matches_python() {
    let (scenarios, sample): (Value, GeocodeResult) = memory_fixture();
    let (now, clock): (Arc<Mutex<f64>>, tempest_rust_sdk::Clock) = fake_clock(100.0);
    let store: Arc<InMemoryGeocodeCacheStore> =
        Arc::new(InMemoryGeocodeCacheStore::with_clock(Arc::clone(&clock)));
    let s: GeocodeResult = sample.clone();
    let inner: Arc<RecordingGeocoder> = Arc::new(RecordingGeocoder::new(move |_, arg| {
        if arg.as_str() == Some("nowhere") {
            Ok(None)
        } else {
            Ok(Some(s.clone()))
        }
    }));
    let cached: CachedGeocodingBackend = CachedGeocodingBackend::new(
        Arc::clone(&inner) as Arc<dyn GeocodingBackend>,
        store,
        CachedGeocodingBackendOptions {
            ttl_seconds: 60,
            ..CachedGeocodingBackendOptions::default()
        },
    );
    let r1 = cached.geocode("  São Paulo  ").await.expect("r1");
    let r2 = cached.geocode("SÃO PAULO").await.expect("r2");
    *now.lock().unwrap_or_else(PoisonError::into_inner) = 159.0;
    let r3 = cached.geocode("são paulo").await.expect("r3");
    *now.lock().unwrap_or_else(PoisonError::into_inner) = 160.0;
    let r4 = cached.geocode("são paulo").await.expect("r4");
    let r5 = cached
        .reverse(&Coordinate::new(-23.55051, -46.63332))
        .await
        .expect("r5");
    let r6 = cached
        .reverse(&Coordinate::new(-23.55049, -46.63329))
        .await
        .expect("r6");
    let r7 = cached.geocode("nowhere").await.expect("r7");
    let r8 = cached.geocode("nowhere").await.expect("r8");
    let results: Value = json!([r1, r2, r3, r4, r5, r6, r7, r8]);
    assert!(same_bits(&results, &scenarios[0]["results"]));
    assert!(same_bits(
        &json!(inner.calls()),
        &scenarios[0]["backend_calls"]
    ));
}

#[tokio::test]
async fn cache_memory_misses_match_python() {
    let (scenarios, _): (Value, GeocodeResult) = memory_fixture();
    let (_, clock): (Arc<Mutex<f64>>, tempest_rust_sdk::Clock) = fake_clock(100.0);
    let store: Arc<InMemoryGeocodeCacheStore> =
        Arc::new(InMemoryGeocodeCacheStore::with_clock(Arc::clone(&clock)));
    let inner: Arc<RecordingGeocoder> = Arc::new(RecordingGeocoder::new(|_, _| Ok(None)));
    let cached: CachedGeocodingBackend = CachedGeocodingBackend::new(
        Arc::clone(&inner) as Arc<dyn GeocodingBackend>,
        store,
        CachedGeocodingBackendOptions {
            ttl_seconds: 60,
            cache_misses: true,
            ..CachedGeocodingBackendOptions::default()
        },
    );
    let m1 = cached.geocode("missing").await.expect("m1");
    let m2 = cached.geocode("  MISSING  ").await.expect("m2");
    assert_eq!(json!([m1, m2]), scenarios[1]["results"]);
    assert_eq!(json!(inner.calls()), scenarios[1]["backend_calls"]);
}

#[tokio::test]
async fn cache_memory_heals_corrupt_payload() {
    let (scenarios, sample): (Value, GeocodeResult) = memory_fixture();
    let spy_store: Arc<SpyStore> = Arc::new(SpyStore::new());
    let s: GeocodeResult = sample.clone();
    let inner: Arc<RecordingGeocoder> =
        Arc::new(RecordingGeocoder::new(move |_, _| Ok(Some(s.clone()))));
    let cached: CachedGeocodingBackend = CachedGeocodingBackend::new(
        Arc::clone(&inner) as Arc<dyn GeocodingBackend>,
        Arc::clone(&spy_store) as Arc<dyn GeocodeCacheStore>,
        CachedGeocodingBackendOptions {
            ttl_seconds: 60,
            ..CachedGeocodingBackendOptions::default()
        },
    );
    let _ = cached.geocode("corrupt").await.expect("prime key");
    let corrupt_key: String = spy_store.last_key();
    spy_store
        .set(&corrupt_key, "{not valid json", 60)
        .await
        .expect("write corrupt");
    inner.clear();
    let c1 = cached.geocode("corrupt").await.expect("c1");
    let c2 = cached.geocode("corrupt").await.expect("c2");
    assert!(same_bits(&json!([c1, c2]), &scenarios[2]["results"]));
    assert_eq!(json!(inner.calls()), scenarios[2]["backend_calls"]);
}

#[tokio::test]
async fn cache_store_failures_degrade_and_backend_errors_propagate() {
    let fixture: Value = fixtures();
    let sample: GeocodeResult =
        GeocodeResult::model_validate(&fixture["cache"]["sample_result"]).expect("sample");
    let s: GeocodeResult = sample.clone();
    let inner: Arc<RecordingGeocoder> =
        Arc::new(RecordingGeocoder::new(move |_, _| Ok(Some(s.clone()))));
    let cached: CachedGeocodingBackend = CachedGeocodingBackend::new(
        Arc::clone(&inner) as Arc<dyn GeocodingBackend>,
        Arc::new(BrokenStore),
        CachedGeocodingBackendOptions::default(),
    );
    let result: Option<GeocodeResult> = cached.geocode("SP").await.expect("degrades to miss");
    assert_eq!(result, Some(sample));
    assert_eq!(inner.calls().len(), 1);

    let failing: Arc<RecordingGeocoder> = Arc::new(RecordingGeocoder::new(|_, _| {
        Err(GeocodingError::Backend("upstream 503".to_owned()))
    }));
    let store: Arc<InMemoryGeocodeCacheStore> = Arc::new(InMemoryGeocodeCacheStore::new());
    let cached_fail: CachedGeocodingBackend =
        CachedGeocodingBackend::new(failing, store, CachedGeocodingBackendOptions::default());
    let err: GeocodingError = cached_fail.geocode("SP").await.expect_err("propagates");
    assert_eq!(err, GeocodingError::Backend("upstream 503".to_owned()));

    let clock: tempest_rust_sdk::Clock = Arc::new(|| 50.0);
    let zero_store: InMemoryGeocodeCacheStore = InMemoryGeocodeCacheStore::with_clock(clock);
    zero_store.set("k", "v", 0).await.expect("set");
    assert_eq!(zero_store.get("k").await.expect("get"), None);
}

#[tokio::test]
async fn cache_redis_matches_python() {
    let fixture: Value = fixtures();
    let scenario: &Value = &fixture["cache"]["redis_scenario"];
    let sample: GeocodeResult =
        GeocodeResult::model_validate(&fixture["cache"]["sample_result"]).expect("sample");

    flush(GEO_CACHE_DB).await;
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_url(GEO_CACHE_DB));
    manager.connect().await.expect("connect");

    let store: Arc<RedisGeocodeCacheStore> = Arc::new(RedisGeocodeCacheStore::new(
        manager.client_proxy(),
        RedisGeocodeCacheStoreOptions {
            prefix: "svc:".to_owned(),
        },
    ));
    assert_eq!(store.prefix(), "svc:");

    let s: GeocodeResult = sample.clone();
    let inner: Arc<RecordingGeocoder> = Arc::new(RecordingGeocoder::new(move |_, arg| {
        if arg.as_str() == Some("empty-place") {
            Ok(None)
        } else {
            Ok(Some(s.clone()))
        }
    }));
    let cached: CachedGeocodingBackend = CachedGeocodingBackend::new(
        Arc::clone(&inner) as Arc<dyn GeocodingBackend>,
        store,
        CachedGeocodingBackendOptions {
            precision: 3,
            ttl_seconds: 3600,
            key_prefix: "geocoding".to_owned(),
            cache_misses: true,
        },
    );

    let g1 = cached.geocode("  São Paulo  ").await.expect("g1");
    let g2 = cached.geocode("são paulo").await.expect("g2");
    let rev1 = cached
        .reverse(&Coordinate::new(-23.55051, -46.63332))
        .await
        .expect("rev1");
    let rev2 = cached
        .reverse(&Coordinate::new(-23.55049, -46.63329))
        .await
        .expect("rev2");
    let miss1 = cached.geocode("empty-place").await.expect("miss1");
    let miss2 = cached.geocode("EMPTY-PLACE").await.expect("miss2");

    let redis_state: Value = dump(GEO_CACHE_DB).await;
    manager.disconnect();

    assert!(same_bits(
        &json!([g1, g2, rev1, rev2, miss1, miss2]),
        &scenario["results"]
    ));
    assert!(same_bits(&json!(inner.calls()), &scenario["backend_calls"]));
    assert_eq!(redis_state, scenario["redis"]);

    let unconnected: AsyncRedisManager = AsyncRedisManager::new(redis_url(GEO_CACHE_DB));
    let fail_store: Arc<RedisGeocodeCacheStore> = Arc::new(RedisGeocodeCacheStore::new(
        unconnected.client_proxy(),
        RedisGeocodeCacheStoreOptions::default(),
    ));
    let s2: GeocodeResult = sample.clone();
    let fallback_inner: Arc<RecordingGeocoder> =
        Arc::new(RecordingGeocoder::new(move |_, _| Ok(Some(s2.clone()))));
    let degraded: CachedGeocodingBackend = CachedGeocodingBackend::new(
        fallback_inner,
        fail_store,
        CachedGeocodingBackendOptions::default(),
    );
    assert_eq!(
        degraded.geocode("SP").await.expect("degrades"),
        Some(sample)
    );
}

type FakeAnswers = BTreeMap<String, Option<Result<Coordinate, String>>>;

fn fake_geocoder(answers: FakeAnswers) -> RecordingGeocoder {
    RecordingGeocoder::new(move |_, arg| {
        let query: &str = arg.as_str().expect("query");
        match answers.get(query) {
            Some(Some(Err(msg))) => Err(GeocodingError::Backend(msg.clone())),
            Some(Some(Ok(point))) => Ok(Some(GeocodeResult {
                coordinate: *point,
                display_name: query.to_owned(),
                place_type: None,
                address: None,
                bounding_box: None,
            })),
            _ => Ok(None),
        }
    })
}

fn br_points(br: &Value) -> (Coordinate, Coordinate) {
    let cep_point: Coordinate = Coordinate::model_validate(&br["cep_point"]).expect("cep_point");
    let addr_point: Coordinate = Coordinate::model_validate(&br["addr_point"]).expect("addr_point");
    (cep_point, addr_point)
}

#[tokio::test]
async fn cep_to_coordinate_matches_python() {
    let fixture: Value = fixtures();
    let br: &Value = &fixture["br"];
    let (cep_point, _): (Coordinate, Coordinate) = br_points(br);
    for case in br["cep_to_coordinate"].as_array().expect("cep cases") {
        let name: &str = text(&case["name"]);
        let mut answers: FakeAnswers = BTreeMap::new();
        match name {
            "found" => {
                answers.insert("01310-100, Brasil".to_owned(), Some(Ok(cep_point)));
            }
            "custom_country" => {
                answers.insert("01310100, Brazil".to_owned(), Some(Ok(cep_point)));
            }
            "backend_error" => {
                answers.insert(
                    "01310-100, Brasil".to_owned(),
                    Some(Err("geocoder down".to_owned())),
                );
            }
            _ => {}
        }
        let geocoder: RecordingGeocoder = fake_geocoder(answers);
        let outcome: Result<Option<Coordinate>, GeocodingError> = cep_to_coordinate(
            text(&case["cep"]),
            &geocoder,
            &CepToCoordinateOptions {
                country: text(&case["country"]).to_owned(),
            },
        )
        .await;
        let queries: Vec<Value> = geocoder
            .calls()
            .into_iter()
            .map(|c| c["query"].clone())
            .collect();
        assert_eq!(Value::Array(queries), case["queries"], "{name}: queries");
        if let Some(expected_ok) = case.get("ok") {
            let actual: Value = serde_json::to_value(outcome.expect("ok")).expect("json");
            assert!(same_bits(&actual, expected_ok), "{name}");
        } else {
            let err: GeocodingError = outcome.expect_err("error");
            assert_eq!(err.to_string(), text(&case["error"]), "{name}");
        }
    }
}

#[tokio::test]
async fn resolve_br_coordinate_matches_python() {
    let fixture: Value = fixtures();
    let br: &Value = &fixture["br"];
    let (cep_point, addr_point): (Coordinate, Coordinate) = br_points(br);
    for case in br["resolve_br_coordinate"]
        .as_array()
        .expect("resolve cases")
    {
        let name: &str = text(&case["name"]);
        let mut answers: FakeAnswers = BTreeMap::new();
        for (k, v) in case["answers"].as_object().expect("answers") {
            let mapped: Option<Result<Coordinate, String>> = match v.as_str() {
                Some("cep") => Some(Ok(cep_point)),
                Some("addr") => Some(Ok(addr_point)),
                Some("error") => Some(Err("geocoder down".to_owned())),
                _ => None,
            };
            answers.insert(k.clone(), mapped);
        }
        let geocoder: Option<RecordingGeocoder> = case["use_geocoder"]
            .as_bool()
            .expect("bool")
            .then(|| fake_geocoder(answers));
        let options: ResolveBrCoordinateOptions<'_> = ResolveBrCoordinateOptions {
            address: case["address"].as_str(),
            city: case["city"].as_str(),
            complement: case["complement"].as_str(),
            country: text(&case["country"]),
        };
        let result: Option<Coordinate> = resolve_br_coordinate(
            geocoder.as_ref().map(|g| g as &dyn GeocodingBackend),
            text(&case["uf"]),
            &options,
        )
        .await;
        let queries: Vec<Value> = geocoder.map_or_else(Vec::new, |g| {
            g.calls().into_iter().map(|c| c["query"].clone()).collect()
        });
        assert_eq!(Value::Array(queries), case["queries"], "{name}: queries");
        assert!(
            same_bits(&serde_json::to_value(result).expect("json"), &case["ok"]),
            "{name}"
        );
    }
}
