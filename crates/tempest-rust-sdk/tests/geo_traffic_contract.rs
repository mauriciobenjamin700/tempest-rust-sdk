//! Contract tests: the fleet traffic, the map-matching quality and their
//! routers match Python v1.0.0.
//!
//! `tests/fixtures/geo_traffic.json` is recorded by
//! `scripts/python_geo_traffic_fixtures.py`: seeded GPS traces, scenarios
//! replayed position by position, and every snapshot compared float for
//! float.

#![cfg(all(feature = "geo", feature = "cache", feature = "sse"))]

mod redis_support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::http::request::Parts;
use chrono::DateTime;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::exceptions::ForbiddenException;
use tempest_rust_sdk::geo::{
    Coordinate, DEFAULT_TRAFFIC_EVENT, DEFAULT_TRAFFIC_PRIVACY, DEFAULT_TRAFFIC_SNAPSHOT_KEY,
    InMemoryTrafficSnapshotStore, LivePositionRouterOptions, LivePositionSchema, LivePositionStore,
    LivePositionStoreOptions, LivePositionTraffic, MATCH_QUALITY_MAX_DIMENSIONS,
    MatchQualityOptions, MatchQualityRouterOptions, MatchQualitySnapshotSchema,
    MatchQualityTracker, MatchedFix, PARALLEL_MAX_DEG, PARALLEL_MIN_OFFSET_M, QualityHistogram,
    QualityTrackPoint, RedisTrafficSnapshotStore, RoadEdge, RoadGraph, RoadMatchResult,
    SAMPLING_INTERVAL_BUCKETS_S, SNAP_DISTANCE_BUCKETS_M, STRAIGHT_HALF_M, STRAIGHT_MAX_TURN_DEG,
    TRAFFIC_INVALID_BBOX_ERROR, TRAFFIC_MIN_DEVICES_FLOOR, TrafficAggregator,
    TrafficAggregatorOptions, TrafficAuthorize, TrafficDelivery, TrafficPrivacy,
    TrafficRouterOptions, TrafficSnapshotSchema, TrafficSnapshotStore, UNKNOWN_DIMENSION_VALUE,
    make_live_position_router, make_match_quality_router, make_traffic_router,
    match_quality_references,
};
use tempest_rust_sdk::sse::{PubSubMessage, SseBroker, SseBrokerOptions, SsePubSub};
use tempest_rust_sdk::{BoxError, BoxFuture, Clock, Schema};
use tower::ServiceExt;

use redis_support::{dump, flush, raw_set, redis_url};

const FIXTURES: &str = include_str!("fixtures/geo_traffic.json");
const FLUSH_DB: u8 = 1;
const LIVE_DB: u8 = 2;
const T0: i64 = 1_793_534_400;
const EPOCH: f64 = 1_793_534_400.0;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// The JSON text a fixture keeps compact.
fn unpack(value: &Value) -> Value {
    serde_json::from_str(text(value)).expect("compact JSON")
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

fn integer(value: &Value) -> i64 {
    value.as_i64().expect("integer")
}

fn index(value: &Value) -> usize {
    usize::try_from(integer(value)).expect("usize")
}

fn narrow(value: &Value) -> u32 {
    u32::try_from(integer(value)).expect("u32")
}

fn strings(value: &Value) -> Vec<String> {
    list(value)
        .iter()
        .map(|item| text(item).to_owned())
        .collect()
}

fn dimensions(value: &Value) -> Option<BTreeMap<String, String>> {
    value.as_object().map(|values| {
        values
            .iter()
            .map(|(name, value)| (name.clone(), text(value).to_owned()))
            .collect()
    })
}

/// A settable server clock.
#[derive(Clone)]
struct Now(Arc<AtomicU64>);

impl Now {
    fn new() -> Self {
        Self(Arc::new(AtomicU64::new(EPOCH.to_bits())))
    }

    fn set(&self, now: f64) {
        self.0.store(now.to_bits(), Ordering::SeqCst);
    }

    fn clock(&self) -> Clock {
        let reading: Arc<AtomicU64> = Arc::clone(&self.0);
        Arc::new(move || f64::from_bits(reading.load(Ordering::SeqCst)))
    }
}

fn graph(fixture: &Value, name: &str) -> Arc<RoadGraph> {
    Arc::new(RoadGraph::from_dict(object(&unpack(&fixture["graphs"][name]))).expect("graph"))
}

fn tracks(fixture: &Value) -> Vec<Value> {
    list(&fixture["tracks"]).iter().map(unpack).collect()
}

fn privacy(rules: Option<&Value>) -> TrafficPrivacy {
    let mut privacy: TrafficPrivacy = TrafficPrivacy::default();
    for (name, value) in rules.into_iter().flat_map(object) {
        match name.as_str() {
            "min_devices" => privacy.min_devices = index(value),
            "window_seconds" => privacy.window_seconds = narrow(value),
            "trim_radius_m" => privacy.trim_radius_m = float(value),
            "trip_gap_seconds" => privacy.trip_gap_seconds = float(value),
            "max_accuracy_m" => privacy.max_accuracy_m = float(value),
            "max_speed_kmh" => privacy.max_speed_kmh = float(value),
            "min_edge_coverage_m" => privacy.min_edge_coverage_m = float(value),
            other => panic!("unknown rule {other}"),
        }
    }
    privacy
}

fn quality(options: &Value) -> MatchQualityOptions {
    let mut quality: MatchQualityOptions = MatchQualityOptions::default();
    for (name, value) in object(options) {
        match name.as_str() {
            "window_seconds" => quality.window_seconds = narrow(value),
            "dimensions" => quality.dimensions = strings(value),
            "max_cells" => quality.max_cells = index(value),
            "max_value_length" => quality.max_value_length = index(value),
            other => panic!("unknown option {other}"),
        }
    }
    quality
}

fn position(point: &Value, start: i64) -> LivePositionSchema {
    LivePositionSchema {
        lat: float(&point[1]),
        lng: float(&point[2]),
        accuracy_m: point[3].as_f64(),
        speed_kmh: None,
        heading: None,
        recorded_at: DateTime::from_timestamp_millis((T0 + start) * 1000 + integer(&point[0]))
            .expect("instant"),
    }
}

fn seconds(ms: i64) -> f64 {
    EPOCH + f64::from(i32::try_from(ms).expect("an offset in ms")) / 1000.0
}

fn run_fleet(
    aggregator: &TrafficAggregator,
    now: &Now,
    operation: &Value,
    tracks: &[Value],
) -> Value {
    let trips: &Vec<Value> = list(&operation["trips"]);
    let mut events: Vec<(i64, usize, usize)> = Vec::new();
    for (trip, entry) in trips.iter().enumerate() {
        for (point, sent) in list(&tracks[index(&entry[1])]).iter().enumerate() {
            events.push((1000 * integer(&entry[2]) + integer(&sent[0]), trip, point));
        }
    }
    events.sort_unstable();
    let mut kept: Vec<String> = vec![String::new(); trips.len()];
    let mut released: Vec<usize> = Vec::new();
    let mut due: i64 = events[0].0 + 20_000;
    for (ms, trip, point) in events {
        while ms >= due {
            released.push(aggregator.process());
            due += 20_000;
        }
        now.set(seconds(ms));
        let entry: &Value = &trips[trip];
        let given: Option<BTreeMap<String, String>> = dimensions(&operation["dimensions"][trip]);
        let accepted: bool = aggregator
            .add_position(
                text(&entry[0]),
                &position(&tracks[index(&entry[1])][point], integer(&entry[2])),
                given.as_ref(),
            )
            .expect("dimensions");
        kept[trip].push(if accepted { '1' } else { '0' });
    }
    released.push(aggregator.process());
    let active: usize = aggregator.active_trips();
    if operation["end"] == true {
        for entry in trips {
            aggregator.end_trip(text(&entry[0]));
        }
    }
    json!([kept, released, active])
}

#[test]
fn defaults_match_python() {
    let defaults: Value = fixtures()["defaults"].clone();
    assert_eq!(defaults["event"], DEFAULT_TRAFFIC_EVENT);
    assert_eq!(defaults["key"], DEFAULT_TRAFFIC_SNAPSHOT_KEY);
    assert_eq!(defaults["floor"], json!(TRAFFIC_MIN_DEVICES_FLOOR));
    assert_eq!(defaults["bbox_error"], TRAFFIC_INVALID_BBOX_ERROR);
    assert_eq!(object(&defaults["privacy"]).len(), 7);
    assert_eq!(privacy(Some(&defaults["privacy"])), DEFAULT_TRAFFIC_PRIVACY);
    assert_eq!(object(&defaults["quality"]).len(), 4);
    assert_eq!(
        quality(&defaults["quality"]),
        MatchQualityOptions::default()
    );
    assert_eq!(
        defaults["thresholds"],
        json!([
            STRAIGHT_HALF_M,
            STRAIGHT_MAX_TURN_DEG,
            PARALLEL_MAX_DEG,
            PARALLEL_MIN_OFFSET_M
        ])
    );
    assert_eq!(
        defaults["max_dimensions"],
        json!(MATCH_QUALITY_MAX_DIMENSIONS)
    );
    assert_eq!(defaults["unknown"], UNKNOWN_DIMENSION_VALUE);
    assert_eq!(
        unpack(&defaults["snap_buckets"]),
        json!(SNAP_DISTANCE_BUCKETS_M.to_vec())
    );
    assert_eq!(
        unpack(&defaults["interval_buckets"]),
        json!(SAMPLING_INTERVAL_BUCKETS_S.to_vec())
    );
    assert_eq!(defaults["references"], json!(match_quality_references()));
}

#[test]
fn refusals_match_python() {
    let fixture: Value = fixtures();
    let errors: &Value = &fixture["errors"];
    for case in list(&errors["privacy"]) {
        let refused: Option<String> = privacy(Some(&case[0]))
            .validate()
            .err()
            .map(|error| error.to_string());
        assert_eq!(json!(refused), case[1], "{}", case[0]);
    }
    for case in list(&errors["quality"]) {
        let refused: Option<String> = quality(&case[0])
            .validate()
            .err()
            .map(|error| error.to_string());
        assert_eq!(json!(refused), case[1], "{}", case[0]);
    }
    let tracker = |names: &[&str], max_value_length: usize| -> MatchQualityTracker {
        MatchQualityTracker::new(
            MatchQualityOptions {
                dimensions: names.iter().map(|&name| name.to_owned()).collect(),
                max_value_length,
                ..Default::default()
            },
            2,
        )
        .expect("options")
    };
    for case in list(&errors["cells"]) {
        let answer: Value =
            match tracker(&["os", "app"], 4).cell_of(&dimensions(&case[0]).expect("dimensions")) {
                Ok(cell) => json!(cell),
                Err(error) => json!(error.to_string()),
            };
        assert_eq!(answer, case[1], "{}", case[0]);
    }
    assert_eq!(
        json!(
            tracker(&["os"], 32)
                .cell_of(&BTreeMap::new())
                .expect("cell")
        ),
        errors["unknown"]
    );
    assert_eq!(
        MatchQualityTracker::new(MatchQualityOptions::default(), 1)
            .expect_err("k")
            .to_string(),
        errors["min_devices"]
    );
    let aggregator: TrafficAggregator = TrafficAggregator::new(
        graph(&fixture, "street"),
        TrafficAggregatorOptions::default(),
    )
    .expect("options");
    let sent: LivePositionSchema = position(&json!([0, -5.09, -42.8, 5.0]), 0);
    let os: BTreeMap<String, String> = BTreeMap::from([("os".to_owned(), "ios".to_owned())]);
    assert_eq!(
        aggregator
            .add_position("a", &sent, Some(&os))
            .expect_err("no quality")
            .to_string(),
        errors["without_quality"]
    );
    let mut one: QualityHistogram = QualityHistogram::new([1.0]).expect("bounds");
    let two: QualityHistogram = QualityHistogram::new([2.0]).expect("bounds");
    assert_eq!(
        one.quantile(1.5).expect_err("q").to_string(),
        errors["quantile"]
    );
    assert_eq!(
        QualityHistogram::new([2.0, 1.0])
            .expect_err("bounds")
            .to_string(),
        errors["bounds"]
    );
    assert_eq!(
        one.merge(&two).expect_err("bounds").to_string(),
        errors["merge"]
    );
}

#[test]
fn histograms_match_python() {
    for case in list(&unpack(&fixtures()["histograms"])) {
        let bounds: Arc<[f64]> = match text(&case[0]) {
            "SNAP_DISTANCE_BUCKETS_M" => Arc::clone(&SNAP_DISTANCE_BUCKETS_M),
            _ => Arc::clone(&SAMPLING_INTERVAL_BUCKETS_S),
        };
        let mut whole: QualityHistogram = QualityHistogram::new(bounds).expect("bounds");
        let mut half: QualityHistogram = whole.clone();
        let mut merged: QualityHistogram = whole.clone();
        whole.add(f64::NAN);
        for (position, value) in list(&case[1]).iter().enumerate() {
            whole.add(float(value));
            if position % 2 == 0 {
                &mut half
            } else {
                &mut merged
            }
            .add(float(value));
        }
        merged.merge(&half).expect("same bounds");
        assert_eq!(merged, whole);
        for pair in list(&case[2]) {
            assert_eq!(
                json!(whole.quantile(float(&pair[0])).expect("q")),
                pair[1],
                "{case}"
            );
        }
        assert_eq!(json!(whole.total()), case[3]);
    }
}

#[test]
fn scenarios_match_python() {
    let fixture: Value = fixtures();
    let tracks: Vec<Value> = tracks(&fixture);
    for scenario in list(&fixture["scenarios"]) {
        let name: &str = text(&scenario["name"]);
        let now: Now = Now::new();
        let aggregator: TrafficAggregator = TrafficAggregator::new(
            graph(&fixture, text(&scenario["graph"])),
            TrafficAggregatorOptions {
                privacy: privacy(scenario.get("privacy")),
                quality: scenario.get("quality").map(quality),
                clock: now.clock(),
                ..Default::default()
            },
        )
        .expect("options");
        let answers: Value = unpack(&scenario["answers"]);
        for (step, (operation, expected)) in list(&scenario["ops"])
            .iter()
            .zip(list(&answers))
            .enumerate()
        {
            let answer: Value = match text(&operation["op"]) {
                "fleet" => run_fleet(&aggregator, &now, operation, &tracks),
                "clock" => {
                    now.set(EPOCH + float(&operation["at"]));
                    Value::Null
                }
                "process" => json!([aggregator.process(), aggregator.active_trips()]),
                "snapshot" => json!(aggregator.snapshot()),
                "quality" => json!(aggregator.quality_snapshot()),
                other => panic!("unknown operation {other}"),
            };
            assert_eq!(&answer, expected, "{name}: step {step}");
        }
    }
}

fn plane(x: f64, y: f64) -> Coordinate {
    let meters_per_degree: f64 = 6_371_008.8 * std::f64::consts::PI / 180.0;
    Coordinate::new(
        -5.09 + y / meters_per_degree,
        -42.8 + x / (meters_per_degree * (-5.09_f64).to_radians().cos()),
    )
}

#[test]
fn parallel_switches_match_python() {
    for case in list(&unpack(&fixtures()["parallel"])) {
        let height = |edge: usize| float(&case[1][edge]);
        let edge = |start: usize, end: usize, id: &Value| RoadEdge {
            two_way: Some(true),
            id: id.as_str().map(str::to_owned),
            ..RoadEdge::new(start, end)
        };
        let graph: RoadGraph = RoadGraph::new(
            vec![
                plane(0.0, height(0)),
                plane(500.0, height(0)),
                plane(1000.0, height(1)),
                plane(0.0, height(2)),
                plane(1000.0, height(2)),
            ],
            vec![
                edge(0, 1, &case[0][0]),
                edge(1, 2, &case[0][1]),
                edge(3, 4, &case[0][2]),
            ],
            false,
        )
        .expect("graph");
        let points: Vec<QualityTrackPoint> = (0..21)
            .map(|step| QualityTrackPoint {
                x: 50.0 * f64::from(step),
                y: 5.0,
                t: f64::from(step),
            })
            .collect();
        let matches: Vec<Option<MatchedFix<'_>>> = list(&case[2])
            .iter()
            .zip(&points)
            .map(|(on, point)| {
                let edge_index: usize = index(&json!(on.as_i64()?));
                let found = graph.project_onto(2 * edge_index, point.x, point.y);
                Some(MatchedFix {
                    edge: &graph.edges()[edge_index],
                    edge_index,
                    reversed: false,
                    directed: 2 * edge_index,
                    point: graph.from_plane(found.px, found.py),
                    distance_m: found.distance,
                    offset_m: found.offset,
                    inferred: false,
                })
            })
            .collect();
        let result: RoadMatchResult<'_> = RoadMatchResult {
            matches,
            breaks: 1,
            ..RoadMatchResult::default()
        };
        let mut tracker: MatchQualityTracker =
            MatchQualityTracker::new(MatchQualityOptions::default(), 2).expect("options");
        for device in [b"a", b"b"] {
            tracker.record(
                EPOCH,
                device,
                &[],
                &graph,
                &points,
                &result,
                index(&case[3]),
            );
        }
        assert_eq!(tracker.open_cells(), 1);
        let snapshot: MatchQualitySnapshotSchema = tracker.snapshot(EPOCH + 7200.0);
        assert_eq!(json!(snapshot.overall), case[4], "{} {}", case[0], case[2]);
        assert_eq!(tracker.open_cells(), 0);
    }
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

async fn manager(db: u8) -> AsyncRedisManager {
    flush(db).await;
    let manager: AsyncRedisManager = AsyncRedisManager::new(redis_url(db));
    manager.connect().await.expect("connect");
    manager
}

#[tokio::test]
async fn flush_matches_python() {
    let fixture: Value = fixtures();
    let expected: &Value = &fixture["flush"];
    let manager: AsyncRedisManager = manager(FLUSH_DB).await;
    let store: RedisTrafficSnapshotStore = RedisTrafficSnapshotStore::new(manager.client_proxy());
    assert_eq!(store.key(), DEFAULT_TRAFFIC_SNAPSHOT_KEY);
    let bus: Arc<RecordingBus> = Arc::new(RecordingBus::default());
    let now: Now = Now::new();
    let aggregator: TrafficAggregator = TrafficAggregator::new(
        graph(&fixture, "street"),
        TrafficAggregatorOptions {
            privacy: TrafficPrivacy {
                min_devices: 2,
                ..Default::default()
            },
            quality: Some(MatchQualityOptions {
                window_seconds: 60,
                ..Default::default()
            }),
            store: Some(Arc::new(store.clone())),
            delivery: Some(TrafficDelivery {
                broker: SseBroker::new(SseBrokerOptions {
                    pubsub: Some(Arc::clone(&bus) as Arc<dyn SsePubSub>),
                    channel_prefix: "traffic-test".to_owned(),
                    ..SseBrokerOptions::default()
                }),
                audience: Arc::new(|| {
                    Box::pin(async { Ok(["ops", "ops", "dispatch"].map(str::to_owned).to_vec()) })
                }),
            }),
            clock: now.clock(),
            ..Default::default()
        },
    )
    .expect("options");
    let fleet: Value = json!({
        "trips": [["bus-0", 0, 0], ["bus-1", 5, 5], ["bus-2", 0, 10]],
        "end": true,
    });
    run_fleet(&aggregator, &now, &fleet, &tracks(&fixture));
    now.set((now.clock())() + 60.25);
    let published: TrafficSnapshotSchema = aggregator.flush().await.expect("flush");
    assert_eq!(dump(FLUSH_DB).await, expected["redis"]);
    let frames: Vec<Value> = bus
        .frames
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(json!(frames), expected["frames"]);
    assert_eq!(store.load().await.expect("load"), Some(published));
    for case in list(&expected["stored"]) {
        raw_set(FLUSH_DB, DEFAULT_TRAFFIC_SNAPSHOT_KEY, text(&case[0])).await;
        assert_eq!(
            json!(store.load().await.expect("load")),
            case[1],
            "{}",
            case[0]
        );
    }
    manager.disconnect();
}

fn ops_only() -> TrafficAuthorize {
    Arc::new(|parts: &Parts| {
        let ops: bool = parts
            .headers
            .get("x-user")
            .is_some_and(|user| user == "ops");
        Box::pin(async move {
            if ops {
                Ok(())
            } else {
                Err(ForbiddenException::default().into())
            }
        })
    })
}

async fn send(app: &Router, request: Request<Body>) -> (u16, Value) {
    let response = app.clone().oneshot(request).await.expect("infallible");
    let status: u16 = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, serde_json::from_slice(&bytes).expect("JSON body"))
}

#[tokio::test]
async fn routers_match_python() {
    let fixture: Value = fixtures();
    let snapshot: TrafficSnapshotSchema =
        TrafficSnapshotSchema::model_validate(&unpack(&fixture["snapshot"])).expect("snapshot");
    assert_eq!(json!(snapshot), unpack(&fixture["snapshot"]));
    for case in list(&fixture["router"]) {
        let store: Arc<InMemoryTrafficSnapshotStore> =
            Arc::new(InMemoryTrafficSnapshotStore::new());
        if case.get("empty").is_none() {
            store.save(&snapshot, 3600).await.expect("save");
        }
        let app: Router = register_exception_handlers(
            make_match_quality_router(
                store.clone(),
                ops_only(),
                &MatchQualityRouterOptions::default(),
            )
            .merge(make_traffic_router(
                store,
                ops_only(),
                &TrafficRouterOptions {
                    graph: Some(graph(&fixture, "street")),
                    ..Default::default()
                },
            )),
            ExceptionHandlerOptions::default(),
        );
        let mut request = Request::builder()
            .method(case.get("method").map_or("GET", text))
            .uri(text(&case["path"]));
        match case.get("user") {
            None => request = request.header("x-user", "ops"),
            Some(Value::String(user)) => request = request.header("x-user", user),
            Some(_) => {}
        }
        let (status, body): (u16, Value) =
            send(&app, request.body(Body::empty()).expect("request")).await;
        assert_eq!(json!(status), case["status"], "{case}");
        assert_eq!(body, unpack(&case["response"]), "{}", case["path"]);
    }
}

#[tokio::test]
async fn the_graph_route_needs_a_graph() {
    let app: Router = make_traffic_router(
        Arc::new(InMemoryTrafficSnapshotStore::new()),
        ops_only(),
        &TrafficRouterOptions::default(),
    );
    let request = Request::get("/traffic/graph")
        .header("x-user", "ops")
        .body(Body::empty())
        .expect("request");
    let response = app.oneshot(request).await.expect("infallible");
    assert_eq!(response.status().as_u16(), 404);
}

#[tokio::test]
async fn the_memory_store_expires() {
    let now: Now = Now::new();
    let store: InMemoryTrafficSnapshotStore = InMemoryTrafficSnapshotStore::with_clock(now.clock());
    let snapshot: TrafficSnapshotSchema = TrafficSnapshotSchema::default();
    store.save(&snapshot, 10).await.expect("save");
    now.set(EPOCH + 9.5);
    assert_eq!(store.load().await.expect("load"), Some(snapshot));
    now.set(EPOCH + 10.0);
    assert_eq!(store.load().await.expect("load"), None);
}

#[tokio::test]
async fn the_live_router_feeds_the_traffic_as_python() {
    let fixture: Value = fixtures();
    let track: Value = tracks(&fixture)[5].clone();
    for case in list(&fixture["live"]) {
        let header: &str = text(&case["header"]);
        let manager: AsyncRedisManager = manager(LIVE_DB).await;
        let now: Now = Now::new();
        let aggregator: Arc<TrafficAggregator> = Arc::new(
            TrafficAggregator::new(
                graph(&fixture, "street"),
                TrafficAggregatorOptions {
                    privacy: TrafficPrivacy {
                        min_devices: 2,
                        ..Default::default()
                    },
                    quality: Some(MatchQualityOptions {
                        window_seconds: 600,
                        dimensions: vec!["os".to_owned()],
                        ..Default::default()
                    }),
                    clock: now.clock(),
                    ..Default::default()
                },
            )
            .expect("options"),
        );
        let store: LivePositionStore = LivePositionStore::new(
            manager.client_proxy(),
            LivePositionStoreOptions {
                clock: now.clock(),
                ..Default::default()
            },
        )
        .expect("options");
        let app: Router = register_exception_handlers(
            make_live_position_router(
                store,
                Arc::new(|_, _| Box::pin(async { Ok(()) })),
                Arc::new(|_, channel| Box::pin(async move { Ok(channel != "ended") })),
                &LivePositionRouterOptions {
                    traffic: Some(LivePositionTraffic {
                        aggregator: Arc::clone(&aggregator),
                        dimensions: Some(Arc::new(|parts, _| {
                            let os: Option<String> = parts
                                .headers
                                .get("x-os")
                                .and_then(|value| value.to_str().ok())
                                .map(str::to_owned);
                            Box::pin(async move {
                                Ok(os.map(|os| BTreeMap::from([("os".to_owned(), os)])))
                            })
                        })),
                    }),
                    ..Default::default()
                },
            ),
            ExceptionHandlerOptions::default(),
        );
        let mut accepted: String = String::new();
        for channel in ["bus-1", "bus-2", "ended"] {
            for point in list(&track) {
                now.set(seconds(integer(&point[0])));
                let request = Request::post(format!("/live/{channel}/position"))
                    .header("content-type", "application/json")
                    .header("x-os", header)
                    .body(Body::from(json!(position(point, 0)).to_string()))
                    .expect("request");
                let (_, body): (u16, Value) = send(&app, request).await;
                accepted.push(if body["accepted"] == true { '1' } else { '0' });
            }
        }
        assert_eq!(accepted, text(&case["accepted"]), "{header}");
        assert_eq!(json!(aggregator.active_trips()), case["trips"]);
        for channel in ["bus-1", "bus-2", "ended"] {
            aggregator.end_trip(channel);
        }
        assert_eq!(json!(aggregator.snapshot().edges), case["edges"]);
        now.set(EPOCH + 601.0);
        if !case["quality"].is_null() {
            assert_eq!(json!(aggregator.quality_snapshot()), case["quality"]);
        }
        manager.disconnect();
    }
}
