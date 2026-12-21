//! Contract tests: the live position store and router match Python v1.0.0.
//!
//! `tests/fixtures/geo_live.json` is recorded by
//! `scripts/python_geo_live_fixtures.py` against the disposable frozen-clock
//! Redis: every scenario is a list of operations this file replays, and the
//! answers, the Redis contents, the SSE bus frames and the `matrix` requests
//! must be the same.

#![cfg(all(feature = "geo", feature = "cache", feature = "sse"))]

mod redis_support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::http::request::Parts;
use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::exceptions::{AppError, ForbiddenException};
use tempest_rust_sdk::geo::{
    AudienceResolver, Coordinate, DEFAULT_LIVE_POSITION_CLEARED_EVENT, DEFAULT_LIVE_POSITION_EVENT,
    DEFAULT_LIVE_POSITION_INTERVAL_SECONDS, DEFAULT_LIVE_POSITION_KEY_PREFIX,
    DEFAULT_LIVE_POSITION_MIN_DISTANCE_M, DEFAULT_LIVE_POSITION_TTL_SECONDS, DistanceMatrix,
    EtaTargetsResolver, LIVE_POSITION_INACTIVE_ERROR, LIVE_POSITION_MAX_CLOCK_SKEW,
    LivePositionAuthorize, LivePositionChannelActive, LivePositionDelivery, LivePositionEta,
    LivePositionRouterOptions, LivePositionSchema, LivePositionStore, LivePositionStoreOptions,
    RouteOptions, RouteThroughOptions, RouteThroughResult, RoutingBackend, RoutingError,
    RoutingFuture, TravelEstimate, TravelModeEnum, make_live_position_router,
};
use tempest_rust_sdk::sse::{PubSubMessage, SseBroker, SseBrokerOptions, SsePubSub};
use tempest_rust_sdk::{BoxError, BoxFuture, Clock, Schema};
use tower::ServiceExt;

use redis_support::{dump, flush, raw, raw_set, redis_url};

const FIXTURES: &str = include_str!("fixtures/geo_live.json");
const STORE_DB: u8 = 1;
const ROUTER_DB: u8 = 2;
const FAILURE_DB: u8 = 3;
const NOW: f64 = 1_767_225_600.0;

fn fixtures() -> Value {
    serde_json::from_str(&FIXTURES.replace(
        "2025-12-31T20:00:00.120000-03:00",
        "2025-12-31T23:00:00.120000Z",
    ))
    .expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn float(value: &Value) -> f64 {
    value.as_f64().expect("number")
}

fn pair(value: &Value) -> Coordinate {
    Coordinate::new(float(&value[0]), float(&value[1]))
}

async fn manager(db: u8) -> AsyncRedisManager {
    flush(db).await;
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_url(db));
    manager.connect().await.expect("connect");
    manager
}

#[derive(Default)]
struct RecordingBus {
    frames: Mutex<Vec<Value>>,
}

impl SsePubSub for RecordingBus {
    fn publish(
        &self,
        channel: String,
        message: String,
    ) -> BoxFuture<'static, Result<(), BoxError>> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!([channel, message]));
        Box::pin(async { Ok(()) })
    }

    fn psubscribe(
        &self,
        _pattern: String,
    ) -> BoxFuture<'static, Result<tokio::sync::mpsc::UnboundedReceiver<PubSubMessage>, BoxError>>
    {
        Box::pin(async { Err("not subscribed in this test".into()) })
    }
}

struct FakeRouting {
    answer: String,
    requests: Mutex<Vec<Value>>,
}

impl RoutingBackend for FakeRouting {
    fn route<'a>(
        &'a self,
        _origin: &'a Coordinate,
        _destination: &'a Coordinate,
        _options: RouteOptions,
    ) -> RoutingFuture<'a, TravelEstimate> {
        Box::pin(async { Err(RoutingError::Backend("unused".to_owned())) })
    }

    fn route_through<'a>(
        &'a self,
        _points: &'a [Coordinate],
        _options: RouteThroughOptions,
    ) -> RoutingFuture<'a, RouteThroughResult> {
        Box::pin(async { Err(RoutingError::Backend("unused".to_owned())) })
    }

    fn matrix<'a>(
        &'a self,
        sources: &'a [Coordinate],
        destinations: Option<&'a [Coordinate]>,
        mode: TravelModeEnum,
    ) -> RoutingFuture<'a, DistanceMatrix> {
        let targets: &[Coordinate] = destinations.expect("destinations");
        let pairs = |points: &[Coordinate]| -> Vec<Value> {
            points
                .iter()
                .map(|point| json!([point.latitude, point.longitude]))
                .collect()
        };
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(json!([pairs(sources), pairs(targets), mode.as_ref()]));
        let count: usize = targets.len() - usize::from(self.answer == "short");
        let sign: f64 = if self.answer == "negative" { -1.0 } else { 1.0 };
        let row = |step: f64| -> Vec<Vec<f64>> {
            if self.answer == "empty" {
                return Vec::new();
            }
            let mut total: f64 = 0.0;
            vec![
                (0..count)
                    .map(|_| {
                        total += step;
                        total
                    })
                    .collect(),
            ]
        };
        let answer: Result<DistanceMatrix, RoutingError> = if self.answer == "error" {
            Err(RoutingError::Backend("down".to_owned()))
        } else {
            Ok(DistanceMatrix {
                sources: Vec::new(),
                destinations: Vec::new(),
                distances_km: row(sign * 2.0),
                durations_minutes: row(1.5),
                mode,
                source_label: "fake".to_owned(),
            })
        };
        Box::pin(async move { answer })
    }
}

fn audience(names: Vec<String>) -> AudienceResolver {
    Arc::new(move |_channel| {
        let names: Vec<String> = names.clone();
        Box::pin(async move { Ok(names) })
    })
}

fn eta(scenario: &Value, routing: Option<&Arc<FakeRouting>>) -> Option<LivePositionEta> {
    let targets: BTreeMap<String, Coordinate> = scenario
        .get("targets")?
        .as_object()
        .expect("targets")
        .iter()
        .map(|(name, point)| (name.clone(), pair(point)))
        .collect();
    let targets: EtaTargetsResolver = Arc::new(move |_channel| {
        let targets: BTreeMap<String, Coordinate> = targets.clone();
        Box::pin(async move { Ok(targets) })
    });
    Some(LivePositionEta {
        targets,
        routing: routing.map(|routing| Arc::clone(routing) as Arc<dyn RoutingBackend>),
    })
}

fn options(
    scenario: &Value,
    bus: &Arc<RecordingBus>,
    routing: Option<&Arc<FakeRouting>>,
    clock: Clock,
) -> LivePositionStoreOptions {
    let mut options: LivePositionStoreOptions = LivePositionStoreOptions {
        clock,
        ..LivePositionStoreOptions::default()
    };
    for (name, value) in scenario["options"].as_object().into_iter().flatten() {
        match name.as_str() {
            "ttl_seconds" => options.ttl_seconds = value.as_u64().expect("ttl"),
            "min_interval_seconds" => options.min_interval_seconds = float(value),
            "min_distance_m" => options.min_distance_m = float(value),
            "key_prefix" => text(value).clone_into(&mut options.key_prefix),
            "event_name" => text(value).clone_into(&mut options.event_name),
            "cleared_event_name" => text(value).clone_into(&mut options.cleared_event_name),
            "mode" => {
                assert_eq!(value, "bicycle");
                options.mode = TravelModeEnum::Bicycle;
            }
            other => panic!("unknown option {other}"),
        }
    }
    if let Some(names) = scenario.get("audience") {
        options.delivery = Some(LivePositionDelivery {
            broker: SseBroker::new(SseBrokerOptions {
                pubsub: Some(Arc::clone(bus) as Arc<dyn SsePubSub>),
                channel_prefix: "live-test".to_owned(),
                ..SseBrokerOptions::default()
            }),
            audience: audience(
                list(names)
                    .iter()
                    .map(|name| text(name).to_owned())
                    .collect(),
            ),
            eta: eta(scenario, routing),
        });
    }
    options
}

async fn apply(store: &LivePositionStore, operation: &Value, now: &AtomicU64) -> Value {
    let channel = || text(&operation["channel"]);
    match text(&operation["op"]) {
        "publish" => {
            now.store(float(&operation["clock"]).to_bits(), Ordering::SeqCst);
            let position: LivePositionSchema =
                LivePositionSchema::model_validate(&operation["position"]).expect("position");
            json!(store.publish(channel(), &position).await.expect("publish"))
        }
        "latest" => json!(store.latest(channel()).await.expect("latest")),
        "clear" => {
            store.clear(channel()).await.expect("clear");
            Value::Null
        }
        "expire" => {
            redis::cmd("EXPIRE")
                .arg(text(&operation["key"]))
                .arg(operation["seconds"].as_u64().expect("seconds"))
                .query_async::<()>(&mut raw(STORE_DB).await)
                .await
                .expect("EXPIRE");
            Value::Null
        }
        "raw_set" => {
            raw_set(STORE_DB, text(&operation["key"]), text(&operation["value"])).await;
            Value::Null
        }
        other => panic!("unknown operation {other}"),
    }
}

#[test]
fn defaults_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(
        fixture["defaults"],
        json!({
            "max_clock_skew_seconds": LIVE_POSITION_MAX_CLOCK_SKEW.as_seconds_f64(),
            "key_prefix": DEFAULT_LIVE_POSITION_KEY_PREFIX,
            "ttl_seconds": DEFAULT_LIVE_POSITION_TTL_SECONDS,
            "interval_seconds": DEFAULT_LIVE_POSITION_INTERVAL_SECONDS,
            "min_distance_m": DEFAULT_LIVE_POSITION_MIN_DISTANCE_M,
            "event": DEFAULT_LIVE_POSITION_EVENT,
            "cleared_event": DEFAULT_LIVE_POSITION_CLEARED_EVENT,
            "inactive_error": LIVE_POSITION_INACTIVE_ERROR,
        })
    );
}

#[tokio::test]
async fn store_matches_python() {
    for scenario in list(&fixtures()["store"]) {
        let name: &str = text(&scenario["name"]);
        let manager: AsyncRedisManager = manager(STORE_DB).await;
        let bus: Arc<RecordingBus> = Arc::new(RecordingBus::default());
        let routing: Option<Arc<FakeRouting>> = scenario.get("routing").map(|answer| {
            Arc::new(FakeRouting {
                answer: text(answer).to_owned(),
                requests: Mutex::new(Vec::new()),
            })
        });
        let now: Arc<AtomicU64> = Arc::new(AtomicU64::new(NOW.to_bits()));
        let reading: Arc<AtomicU64> = Arc::clone(&now);
        let clock: Clock = Arc::new(move || f64::from_bits(reading.load(Ordering::SeqCst)));
        let store: LivePositionStore = LivePositionStore::new(
            manager.client_proxy(),
            options(scenario, &bus, routing.as_ref(), clock),
        )
        .expect("options");
        for (index, (operation, step)) in list(&scenario["ops"])
            .iter()
            .zip(list(&scenario["steps"]))
            .enumerate()
        {
            let answer: Value = apply(&store, operation, &now).await;
            assert_eq!(answer, step["answer"], "{name}: answer of step {index}");
            assert_eq!(
                dump(STORE_DB).await,
                step["redis"],
                "{name}: Redis after step {index}"
            );
        }
        let frames: Vec<Value> = bus
            .frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(json!(frames), scenario["frames"], "{name}: frames");
        let requests: Vec<Value> = routing.map_or_else(Vec::new, |routing| {
            routing
                .requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        });
        assert_eq!(json!(requests), scenario["matrix"], "{name}: matrix");
        manager.disconnect();
    }
}

#[test]
fn constructor_errors_match_python() {
    let expected: Value = fixtures()["errors"].clone();
    let refused = |options: LivePositionStoreOptions| -> String {
        LivePositionStore::new(
            AsyncRedisManager::new("redis://127.0.0.1:1/0").client_proxy(),
            options,
        )
        .expect_err("refused")
        .to_string()
    };
    assert_eq!(
        refused(LivePositionStoreOptions {
            ttl_seconds: 0,
            ..Default::default()
        }),
        expected["ttl_seconds"]
    );
    assert_eq!(
        refused(LivePositionStoreOptions {
            min_interval_seconds: -0.1,
            ..Default::default()
        }),
        expected["min_interval_seconds"]
    );
    assert_eq!(
        refused(LivePositionStoreOptions {
            min_distance_m: -1.0,
            ..Default::default()
        }),
        expected["min_distance_m"]
    );
}

#[test]
fn recorded_at_tolerates_only_the_clock_skew() {
    let at = |seconds: i64| -> Value {
        json!({"lat": 0, "lng": 0, "recorded_at": (Utc::now() + TimeDelta::seconds(seconds)).to_rfc3339()})
    };
    assert!(LivePositionSchema::model_validate(&at(20)).is_ok());
    assert!(LivePositionSchema::model_validate(&at(40)).is_err());
}

type Calls = Arc<Mutex<Vec<Value>>>;

fn record(calls: &Calls, name: &str, channel: &str) {
    calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(json!([name, channel]));
}

fn app(store: LivePositionStore, active: String, calls: &Calls) -> Router {
    let seen: Calls = Arc::clone(calls);
    let authorize: LivePositionAuthorize = Arc::new(move |parts: &Parts, channel: String| {
        record(&seen, "authorize", &channel);
        let driver: bool = parts
            .headers
            .get("x-user")
            .is_some_and(|user| user == "driver");
        Box::pin(async move {
            if driver {
                Ok(())
            } else {
                Err(ForbiddenException::default().into())
            }
        })
    });
    let seen: Calls = Arc::clone(calls);
    let channel_active: LivePositionChannelActive =
        Arc::new(move |_parts: &Parts, channel: String| {
            record(&seen, "channel_active", &channel);
            let answer: Result<bool, AppError> = match active.as_str() {
                "raise" => Err(AppError {
                    message: "no such channel".to_owned(),
                    status_code: 404,
                    code: "CHANNEL_NOT_FOUND".into(),
                    ..AppError::default()
                }),
                other => Ok(other == "yes"),
            };
            Box::pin(async move { answer })
        });
    register_exception_handlers(
        make_live_position_router(
            store,
            authorize,
            channel_active,
            &LivePositionRouterOptions::default(),
        ),
        ExceptionHandlerOptions::default(),
    )
}

/// The body with the parser's own words and position for a JSON syntax error
/// removed: they differ between `serde_json` and Python's `json`.
fn comparable(body: &str) -> Value {
    let mut body: Value = serde_json::from_str(body).expect("JSON body");
    if body["detail"][0]["type"] == "json_invalid" {
        body["detail"][0]["ctx"] = Value::Null;
        body["detail"][0]["loc"][1] = Value::Null;
    }
    body
}

#[tokio::test]
async fn router_matches_python() {
    for case in list(&fixtures()["router"]) {
        let name: &str = text(&case["name"]);
        let manager: AsyncRedisManager = manager(ROUTER_DB).await;
        let store: LivePositionStore = LivePositionStore::new(
            manager.client_proxy(),
            LivePositionStoreOptions {
                clock: Arc::new(|| NOW),
                ..Default::default()
            },
        )
        .expect("options");
        let calls: Calls = Calls::default();
        let active: &str = case.get("active").map_or("yes", text);
        let app: Router = app(store, active.to_owned(), &calls);
        let mut answer: (u16, String) = (0, String::new());
        for _ in 0..if case.get("repeat").is_some() { 2 } else { 1 } {
            calls.lock().unwrap_or_else(PoisonError::into_inner).clear();
            let mut request = Request::builder()
                .method(case.get("method").map_or("POST", text))
                .uri(case.get("path").map_or("/live/trip-1/position", text))
                .header(
                    "content-type",
                    case.get("content_type").map_or("application/json", text),
                );
            match case.get("user") {
                None => request = request.header("x-user", "driver"),
                Some(Value::String(user)) => request = request.header("x-user", user),
                Some(_) => {}
            }
            let response = app
                .clone()
                .oneshot(
                    request
                        .body(Body::from(text(&case["body"]).to_owned()))
                        .expect("request"),
                )
                .await
                .expect("infallible");
            let status: u16 = response.status().as_u16();
            let bytes = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            answer = (status, String::from_utf8(bytes.to_vec()).expect("UTF-8"));
        }
        assert_eq!(json!(answer.0), case["status"], "{name}: {}", answer.1);
        assert_eq!(
            comparable(&answer.1),
            comparable(text(&case["response"])),
            "{name}"
        );
        let calls: Vec<Value> = calls.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(json!(calls), case["calls"], "{name}: calls");
        assert_eq!(dump(ROUTER_DB).await, case["redis"], "{name}: Redis");
        manager.disconnect();
    }
}

#[tokio::test]
async fn a_resolver_error_reaches_the_caller_after_the_write() {
    let manager: AsyncRedisManager = manager(FAILURE_DB).await;
    let store: LivePositionStore = LivePositionStore::new(
        manager.client_proxy(),
        LivePositionStoreOptions {
            delivery: Some(LivePositionDelivery {
                broker: SseBroker::new(SseBrokerOptions::default()),
                audience: Arc::new(|_channel| {
                    Box::pin(async { Err(ForbiddenException::default().into()) })
                }),
                eta: None,
            }),
            ..Default::default()
        },
    )
    .expect("options");
    let position: LivePositionSchema = LivePositionSchema::model_validate(
        &json!({"lat": 1, "lng": 2, "recorded_at": "2026-01-01T00:00:00Z"}),
    )
    .expect("position");
    let error: AppError = store
        .publish("trip-1", &position)
        .await
        .expect_err("resolver");
    assert_eq!(error.code, "FORBIDDEN");
    assert_eq!(
        store.latest("trip-1").await.expect("latest"),
        Some(position)
    );
    manager.disconnect();

    let offline: LivePositionStore =
        LivePositionStore::new(manager.client_proxy(), LivePositionStoreOptions::default())
            .expect("options");
    assert_eq!(
        offline
            .latest("trip-1")
            .await
            .expect_err("offline")
            .status_code,
        500
    );
}
