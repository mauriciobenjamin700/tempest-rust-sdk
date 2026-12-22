//! Contract tests: the off-road density and the roads inferred from it match
//! Python v1.0.0.
//!
//! `tests/fixtures/geo_inference.json` is recorded by
//! `scripts/python_geo_inference_fixtures.py`: hand-made densities, seeded
//! shapes and a fleet, with every coordinate compared float for float.

#![cfg(feature = "geo")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::DateTime;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::geo::{
    Coordinate, DEFAULT_DENSITY_BLOCK_CELLS, DEFAULT_DENSITY_CELL_M, DEFAULT_DENSITY_EPOCH_SECONDS,
    DEFAULT_OFF_ROAD_M, InferRoadCandidatesOptions, LivePositionSchema, OffRoadDensity,
    OffRoadDensityOptions, RoadCandidateSchema, RoadGraph, TrafficAggregator,
    TrafficAggregatorOptions, TrafficPrivacy, infer_road_candidates, road_candidates_geojson,
};
use tempest_rust_sdk::schemas::ValidateError;

const FIXTURES: &str = include_str!("fixtures/geo_inference.json");
const T0: i64 = 1_793_534_400;
const EPOCH: f64 = 1_793_534_400.0;
const BASE: Coordinate = Coordinate {
    latitude: -5.09,
    longitude: -42.8,
};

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

fn whole(value: &Value) -> u32 {
    u32::try_from(value.as_u64().expect("integer")).expect("u32")
}

fn density_options(raw: &Value) -> OffRoadDensityOptions {
    let mut options: OffRoadDensityOptions = OffRoadDensityOptions::default();
    for (name, value) in object(raw) {
        match name.as_str() {
            "cell_m" => options.cell_m = float(value),
            "off_road_m" => options.off_road_m = float(value),
            "min_devices" => options.min_devices = whole(value) as usize,
            "block_cells" => options.block_cells = whole(value),
            "epoch_seconds" => options.epoch_seconds = whole(value),
            other => panic!("unknown option {other}"),
        }
    }
    options
}

fn infer_options(raw: &Value) -> InferRoadCandidatesOptions {
    let mut options: InferRoadCandidatesOptions = InferRoadCandidatesOptions::default();
    for (name, value) in object(raw) {
        match name.as_str() {
            "min_points" => options.min_points = u64::from(whole(value)),
            "min_length_m" => options.min_length_m = float(value),
            "min_novel_fraction" => options.min_novel_fraction = float(value),
            "connect_m" => options.connect_m = value.as_f64(),
            other => panic!("unknown option {other}"),
        }
    }
    options
}

fn graph(fixture: &Value) -> RoadGraph {
    RoadGraph::from_dict(object(&unpack(&fixture["graph"]))).expect("graph")
}

#[test]
fn defaults_match_python() {
    let defaults: Value = fixtures()["defaults"].clone();
    assert_eq!(
        defaults["constants"],
        json!([
            DEFAULT_DENSITY_CELL_M,
            DEFAULT_OFF_ROAD_M,
            DEFAULT_DENSITY_BLOCK_CELLS,
            DEFAULT_DENSITY_EPOCH_SECONDS
        ])
    );
    let density: OffRoadDensity =
        OffRoadDensity::new(BASE, OffRoadDensityOptions::default()).expect("options");
    assert_eq!(json!(density.to_dict()), defaults["density"]);
    assert_eq!(object(&defaults["infer"]).len(), 4);
    assert_eq!(
        infer_options(&defaults["infer"]),
        InferRoadCandidatesOptions::default()
    );
}

#[test]
fn refusals_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(list(&fixture["errors"]).len(), 8);
    for case in list(&fixture["errors"]) {
        let refused: String = OffRoadDensity::new(BASE, density_options(&case[0]))
            .expect_err("refused")
            .to_string();
        assert_eq!(refused, text(&case[1]), "{}", case[0]);
    }
}

#[test]
fn cells_match_python() {
    for case in list(&unpack(&fixtures()["cells"])) {
        let options: OffRoadDensityOptions = OffRoadDensityOptions {
            cell_m: float(&case[0]),
            ..Default::default()
        };
        let density: OffRoadDensity = OffRoadDensity::new(BASE, options).expect("options");
        let cell: (i64, i64) = density.cell_of(&Coordinate::new(float(&case[1]), float(&case[2])));
        assert_eq!(json!(cell), case[3]);
        let centre: Coordinate = density.centre_of(cell);
        assert_eq!(json!([centre.latitude, centre.longitude]), case[4]);
    }
}

#[test]
fn densities_match_python() {
    for case in list(&fixtures()["densities"]) {
        let density: OffRoadDensity =
            OffRoadDensity::new(BASE, density_options(&case["options"])).expect("options");
        let mut answers: Vec<Value> = Vec::new();
        for operation in list(&unpack(&case["ops"])) {
            if operation[0] == "add" {
                density.add(
                    text(&operation[1]).as_bytes(),
                    &Coordinate::new(float(&operation[2]), float(&operation[3])),
                    float(&operation[4]),
                );
            } else {
                density.roll(float(&operation[1]));
                answers.push(json!(density.to_dict()));
            }
        }
        assert_eq!(json!(answers), unpack(&case["answers"]), "{}", case["name"]);
    }
}

#[test]
fn inferred_roads_match_python() {
    let fixture: Value = fixtures();
    let graph: RoadGraph = graph(&fixture);
    let nowhere: RoadGraph = RoadGraph::new(Vec::new(), Vec::new(), false).expect("graph");
    for shape in list(&fixture["shapes"]) {
        let raw: Value = unpack(&shape["density"]);
        let density: OffRoadDensity = OffRoadDensity::from_dict(object(&raw)).expect("density");
        assert_eq!(json!(density.to_dict()), raw);
        for (options, expected) in list(&fixture["options"])
            .iter()
            .zip(list(&unpack(&shape["candidates"])))
        {
            let found: Vec<RoadCandidateSchema> =
                infer_road_candidates(&density, &graph, &infer_options(options));
            assert_eq!(&json!(found), expected, "{}: {options}", shape["name"]);
        }
        let options: InferRoadCandidatesOptions = InferRoadCandidatesOptions::default();
        assert_eq!(
            json!(infer_road_candidates(&density, &nowhere, &options)),
            unpack(&shape["without_roads"]),
            "{}",
            shape["name"]
        );
        assert_eq!(
            json!(road_candidates_geojson(&infer_road_candidates(
                &density, &graph, &options
            ))),
            unpack(&shape["geojson"]),
            "{}",
            shape["name"]
        );
    }
}

#[test]
fn the_fleet_reveals_the_street_as_python() {
    let fixture: Value = fixtures();
    for fleet in list(&fixture["fleet"]) {
        let now: Arc<AtomicU64> = Arc::new(AtomicU64::new(EPOCH.to_bits()));
        let reading: Arc<AtomicU64> = Arc::clone(&now);
        let density: Arc<OffRoadDensity> =
            Arc::new(OffRoadDensity::new(BASE, OffRoadDensityOptions::default()).expect("options"));
        let aggregator: TrafficAggregator = TrafficAggregator::new(
            Arc::new(graph(&fixture)),
            TrafficAggregatorOptions {
                privacy: TrafficPrivacy {
                    min_devices: 2,
                    window_seconds: 600,
                    ..Default::default()
                },
                density: Some(Arc::clone(&density)),
                clock: Arc::new(move || f64::from_bits(reading.load(Ordering::SeqCst))),
                ..Default::default()
            },
        )
        .expect("options");
        for (bus, track) in (0_i32..).zip(list(&unpack(&fleet["tracks"]))) {
            let device: String = format!("bus-{bus}");
            for (index, point) in list(track).iter().enumerate() {
                let start: f64 = f64::from(60 * bus);
                now.store(
                    (EPOCH + start + float(&point[0]) / 1000.0).to_bits(),
                    Ordering::SeqCst,
                );
                let ms: i64 =
                    (T0 + i64::from(60 * bus)) * 1000 + point[0].as_i64().expect("milliseconds");
                let position: LivePositionSchema = LivePositionSchema {
                    lat: float(&point[1]),
                    lng: float(&point[2]),
                    accuracy_m: point[3].as_f64(),
                    speed_kmh: None,
                    heading: None,
                    recorded_at: DateTime::from_timestamp_millis(ms).expect("instant"),
                };
                aggregator
                    .add_position(&device, &position, None)
                    .expect("no dimensions");
                if index % 20 == 19 {
                    aggregator.process();
                }
            }
            aggregator.end_trip(&device);
        }
        aggregator.snapshot();
        assert_eq!(json!(density.to_dict()), unpack(&fleet["before"]));
        now.store((EPOCH + 172_800.0).to_bits(), Ordering::SeqCst);
        aggregator.process();
        assert_eq!(
            json!(density.to_dict()),
            unpack(&fleet["after"]),
            "{}",
            fleet["name"]
        );
        let found: Vec<RoadCandidateSchema> = infer_road_candidates(
            &density,
            aggregator.graph(),
            &InferRoadCandidatesOptions::default(),
        );
        assert_eq!(
            json!(found),
            unpack(&fleet["candidates"]),
            "{}",
            fleet["name"]
        );
    }
}

#[test]
fn candidate_bodies_match_python() {
    for case in list(&fixtures()["candidate"]) {
        let answer: Value = match RoadCandidateSchema::model_validate(&case[0]) {
            Ok(candidate) => json!(candidate),
            Err(ValidateError::Fields(items)) => json!({"errors": items}),
            Err(other) => panic!("unexpected {other:?}"),
        };
        assert_eq!(answer, case[1], "{}", case[0]);
    }
}

#[test]
fn a_malformed_persisted_density_is_refused() {
    let whole: Map<String, Value> = OffRoadDensity::new(BASE, OffRoadDensityOptions::default())
        .expect("options")
        .to_dict();
    let refusal = |key: &str, value: Option<Value>| -> Option<String> {
        let mut raw: Map<String, Value> = whole.clone();
        match value {
            Some(value) => raw.insert(key.to_owned(), value),
            None => raw.remove(key),
        };
        OffRoadDensity::from_dict(&raw)
            .err()
            .map(|error| error.to_string())
    };
    assert_eq!(refusal("block_cells", None), None);
    assert_eq!(refusal("cells", None), None);
    assert_eq!(
        refusal("cell_m", None).as_deref(),
        Some("a persisted density needs a valid 'cell_m'")
    );
    assert_eq!(
        refusal("cells", Some(json!([[1, 2, 3]]))).as_deref(),
        Some("a persisted density needs a valid 'cells'")
    );
    assert_eq!(
        refusal("min_devices", Some(json!(1))).as_deref(),
        Some("min_devices must be at least 2")
    );
    assert!(
        refusal(
            "reference",
            Some(json!({"latitude": 91.0, "longitude": 0.0}))
        )
        .is_some()
    );
}
