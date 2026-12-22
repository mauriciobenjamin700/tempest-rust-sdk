//! Contract tests: the road graph, the OpenStreetMap readers and the
//! map-matcher match Python v1.0.0, float for float.
//!
//! `tests/fixtures/geo_roads.json` is recorded by
//! `scripts/python_geo_roads_fixtures.py`: a seeded town with the answer of
//! every query, documents in both OSM shapes, and noisy traces under several
//! tunings.

#![cfg(feature = "geo")]

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::geo::{
    BoundingBox, Coordinate, OSM_DRIVABLE_HIGHWAYS, OSM_GEOJSON_COORDINATE_DIGITS,
    OSM_GRAPH_CACHE_SIZE, OsmError, OsmHighways, ROAD_GRID_CELL_M, ROAD_MATCH_DEFAULTS, RoadEdge,
    RoadGraph, RoadGraphError, RoadMatchOptions, RoadMatchResult, load_road_graph, match_to_roads,
    road_graph_from_osm_json,
};

const FIXTURES: &str = include_str!("fixtures/geo_roads.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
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

fn index(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("index")).expect("usize")
}

fn point(value: &Value) -> Coordinate {
    Coordinate::new(float(&value[0]), float(&value[1]))
}

fn pair(point: Coordinate) -> Value {
    json!([point.latitude, point.longitude])
}

/// The JSON text a fixture keeps compact.
fn unpack(value: &Value) -> Value {
    serde_json::from_str(value.as_str().expect("text")).expect("compact JSON")
}

fn town(fixture: &Value) -> RoadGraph {
    RoadGraph::from_dict(object(&unpack(&fixture["graph"]["town"]))).expect("town")
}

#[test]
fn defaults_match_python() {
    let defaults: Value = fixtures()["defaults"].clone();
    assert_eq!(json!(ROAD_GRID_CELL_M), defaults["cell_m"]);
    let mut highways: Vec<&str> = OSM_DRIVABLE_HIGHWAYS.to_vec();
    highways.sort_unstable();
    assert_eq!(json!(highways), defaults["highways"]);
    assert_eq!(json!(OSM_GEOJSON_COORDINATE_DIGITS), defaults["digits"]);
    assert_eq!(json!(OSM_GRAPH_CACHE_SIZE), defaults["cache"]);
    assert_eq!(options(&defaults["match"]), ROAD_MATCH_DEFAULTS);
    assert_eq!(object(&defaults["match"]).len(), 8);
    assert_eq!(
        json!(ROAD_MATCH_DEFAULTS.spacing_m()),
        defaults["spacing_m"]
    );
}

#[test]
fn graph_queries_match_python() {
    let fixture: Value = fixtures();
    let expected: &Value = &fixture["graph"];
    let graph: RoadGraph = town(&fixture);
    assert_eq!(Value::Object(graph.to_dict()), unpack(&expected["town"]));

    let directed = 0..graph.directed_edge_count();
    let keys: Vec<String> = directed.clone().map(|d| graph.edge_key(d)).collect();
    assert_eq!(json!(keys), unpack(&expected["keys"]));
    let reverse: Vec<Value> = directed
        .clone()
        .map(|d| graph.reverse_of(d).map_or(json!(-1), |back| json!(back)))
        .collect();
    assert_eq!(json!(reverse), unpack(&expected["reverse"]));
    let ends: Vec<Value> = directed
        .map(|d| {
            let (start, end) = graph.edge_coordinates(d);
            json!([pair(start), pair(end)])
        })
        .collect();
    assert_eq!(json!(ends), unpack(&expected["coordinates"]));
    let plane: Vec<(f64, f64)> = (0..graph.nodes().len()).map(|n| graph.node_xy(n)).collect();
    assert_eq!(json!(plane), unpack(&expected["node_xy"]));

    for case in list(&unpack(&expected["near"])) {
        let at: Coordinate = point(&case[0]);
        let (radius, limit): (f64, usize) = (float(&case[1]), index(&case[2]));
        let (x, y): (f64, f64) = graph.to_plane(&at);
        assert_eq!(json!([x, y]), case[3]);
        assert_eq!(pair(graph.from_plane(x, y)), case[4]);
        let found: Vec<Value> = graph
            .candidates_near(x, y, radius, limit)
            .iter()
            .map(|c| json!([c.directed, c.px, c.py, c.offset, c.distance]))
            .collect();
        assert_eq!(json!(found), case[5], "candidates near {at:?}");
        assert_eq!(json!(graph.distance_to_road_m(&at, radius)), case[6]);
    }
}

#[test]
fn shortest_paths_match_python() {
    let fixture: Value = fixtures();
    let graph: RoadGraph = town(&fixture);
    for case in list(&unpack(&fixture["graph"]["paths"])) {
        let target: usize = index(&case[1]);
        let limit: f64 = case[2].as_f64().unwrap_or(f64::INFINITY);
        let paths = graph.shortest_paths(index(&case[0]), [target], limit);
        let mut dist: Vec<(usize, f64)> = paths.dist.iter().map(|(n, d)| (*n, *d)).collect();
        dist.sort_unstable_by_key(|(node, _)| *node);
        assert_eq!(json!(dist), case[3]);
        assert_eq!(json!(graph.path_to(&paths, target)), case[4]);
    }
}

#[test]
fn extract_matches_python() {
    let fixture: Value = fixtures();
    let graph: RoadGraph = town(&fixture);
    for case in list(&fixture["graph"]["extract"]) {
        let bbox: BoundingBox = BoundingBox::model_validate(&case["bbox"]).expect("bbox");
        let tile: RoadGraph = graph.extract(&bbox);
        assert_eq!(Value::Object(tile.to_dict()), unpack(&case["tile"]));
    }
}

#[test]
fn graph_errors_and_edge_shape_match_python() {
    let fixture: Value = fixtures();
    let errors: &Value = &fixture["graph_errors"];
    let corner: Coordinate = Coordinate::new(0.0, 0.0);
    let unknown: RoadGraphError = RoadGraph::new(
        vec![corner],
        vec![RoadEdge::new(0, 0), RoadEdge::new(0, 5)],
        false,
    )
    .expect_err("node 5");
    assert_eq!(unknown.to_string(), errors["unknown_node"]);
    for raw in [
        json!({"from": "a", "to": 1}),
        json!({"from": 0}),
        json!({"from": 0, "to": -1}),
    ] {
        let error: RoadGraphError = RoadEdge::from_dict(object(&raw)).expect_err("ends");
        assert_eq!(error.to_string(), errors["edge_ends"]);
    }
    for case in list(&fixture["edge_dicts"]) {
        let edge: RoadEdge = RoadEdge::from_dict(object(&case[0])).expect("edge");
        assert_eq!(Value::Object(edge.to_dict()), case[1]);
    }
    for raw in [
        json!({"nodes": 1}),
        json!({"edges": [1]}),
        json!({"nodes": [{"latitude": 91, "longitude": 0}]}),
    ] {
        assert!(RoadGraph::from_dict(object(&raw)).is_err());
    }
}

#[test]
fn osm_documents_match_python() {
    for case in list(&fixtures()["osm"]) {
        let document: &Value = &case["document"];
        for (name, highways) in [
            ("drivable", OsmHighways::Drivable),
            ("all", OsmHighways::All),
            ("footway", OsmHighways::Only(&["footway", "service"])),
        ] {
            let answer: Result<RoadGraph, OsmError> = road_graph_from_osm_json(document, highways);
            match (&case[name], answer) {
                (Value::Null, Err(_)) => {}
                (Value::Null, Ok(_)) => panic!("{name}: Python refuses {document}"),
                (text, answer) => {
                    let graph: RoadGraph = answer.expect("Python reads it");
                    assert_eq!(
                        Value::Object(graph.to_dict()),
                        unpack(text),
                        "{name}: {document}"
                    );
                }
            }
        }
    }
}

fn options(raw: &Value) -> RoadMatchOptions {
    let mut options: RoadMatchOptions = RoadMatchOptions::default();
    for (name, value) in object(raw) {
        match name.as_str() {
            "sigma_m" => options.sigma_m = float(value),
            "beta_m" => options.beta_m = float(value),
            "radius_m" => options.radius_m = float(value),
            "max_candidates" => options.max_candidates = index(value),
            "max_detour_m" => options.max_detour_m = float(value),
            "detour_per_second_m" => options.detour_per_second_m = float(value),
            "max_interval_s" => options.max_interval_s = float(value),
            "min_spacing_m" => options.min_spacing_m = value.as_f64(),
            other => panic!("unknown option {other}"),
        }
    }
    options
}

fn answer(result: &RoadMatchResult<'_>) -> Value {
    let matches: Vec<Value> = result
        .matches
        .iter()
        .map(|found| {
            found.map_or(Value::Null, |m| {
                json!([
                    m.edge_index,
                    m.reversed,
                    m.directed,
                    m.point.latitude,
                    m.point.longitude,
                    m.distance_m,
                    m.offset_m,
                    m.inferred
                ])
            })
        })
        .collect();
    let routes: Vec<Value> = result
        .routes
        .iter()
        .map(|route| {
            let edges: Vec<(usize, bool)> = route
                .edges
                .iter()
                .map(|t| (t.edge_index, t.reversed))
                .collect();
            json!([edges, route.first_fix, route.last_fix])
        })
        .collect();
    json!({
        "matches": matches,
        "routes": routes,
        "counters": [result.breaks, result.dropped, result.unmatched],
    })
}

fn replay(case: &Value, graph: &RoadGraph) {
    let fixes: Vec<Coordinate> = list(&unpack(&case["fixes"])).iter().map(point).collect();
    let times: Option<Vec<Option<f64>>> = case["timestamps"].is_string().then(|| {
        list(&unpack(&case["timestamps"]))
            .iter()
            .map(Value::as_f64)
            .collect()
    });
    let result = match_to_roads(&fixes, graph, &options(&case["options"]), times.as_deref())
        .expect("valid options");
    assert_eq!(answer(&result), unpack(&case["answer"]), "{}", case["name"]);
    for found in result.matches.iter().flatten() {
        assert!(std::ptr::eq(
            found.edge,
            &raw const graph.edges()[found.edge_index]
        ));
    }
}

#[test]
fn matching_matches_python() {
    let fixture: Value = fixtures();
    let graph: RoadGraph = town(&fixture);
    for case in list(&fixture["matching"]) {
        replay(case, &graph);
    }
    for case in list(&fixture["parity"]) {
        let block: RoadGraph =
            RoadGraph::from_dict(object(&unpack(&case["graph"]))).expect("block");
        replay(case, &block);
    }
}

#[test]
fn matching_errors_match_python() {
    let fixture: Value = fixtures();
    let graph: RoadGraph = town(&fixture);
    for case in list(&fixture["option_errors"]) {
        let error = match_to_roads(&[], &graph, &options(&case[0]), None).expect_err("refused");
        assert_eq!(error.to_string(), case[1]);
    }
    for value in [f64::NAN, f64::INFINITY] {
        let options: RoadMatchOptions = RoadMatchOptions {
            sigma_m: value,
            ..Default::default()
        };
        assert!(options.validate().is_err());
    }
    let error = match_to_roads(
        &[Coordinate::new(0.0, 0.0)],
        &graph,
        &ROAD_MATCH_DEFAULTS,
        Some(&[]),
    )
    .expect_err("one timestamp per fix");
    assert_eq!(error.to_string(), fixture["timestamps_error"]);
}

fn extract_file(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "tempest-geo-roads-{}-{name}.json",
        std::process::id()
    ))
}

fn overpass(ways: usize) -> String {
    let ways = (0..ways)
        .map(|id| json!({"type": "way", "id": id, "nodes": [1, 2], "tags": {"highway": "road"}}));
    let nodes = [
        json!({"type": "node", "id": 1, "lat": 0, "lon": 0}),
        json!({"type": "node", "id": 2, "lat": 0, "lon": 0.001}),
    ];
    json!({"elements": nodes.into_iter().chain(ways).collect::<Vec<Value>>()}).to_string()
}

#[test]
fn load_caches_by_path_size_and_modification() {
    let path: PathBuf = extract_file("city");
    std::fs::write(&path, overpass(1)).expect("write");
    let first: Arc<RoadGraph> = load_road_graph(&path, OsmHighways::Drivable).expect("load");
    let again: Arc<RoadGraph> = load_road_graph(&path, OsmHighways::Drivable).expect("load");
    assert!(Arc::ptr_eq(&first, &again));
    let unfiltered: Arc<RoadGraph> = load_road_graph(&path, OsmHighways::All).expect("load");
    assert!(!Arc::ptr_eq(&first, &unfiltered));

    std::fs::write(&path, overpass(2)).expect("rewrite");
    let rebuilt: Arc<RoadGraph> = load_road_graph(&path, OsmHighways::Drivable).expect("load");
    assert_eq!((first.edges().len(), rebuilt.edges().len()), (1, 2));

    let others: Vec<PathBuf> = (0..OSM_GRAPH_CACHE_SIZE)
        .map(|n| extract_file(&format!("other-{n}")))
        .collect();
    for other in &others {
        std::fs::write(other, overpass(1)).expect("write");
        load_road_graph(other, OsmHighways::Drivable).expect("load");
    }
    let evicted: Arc<RoadGraph> = load_road_graph(&path, OsmHighways::Drivable).expect("load");
    assert!(!Arc::ptr_eq(&rebuilt, &evicted));

    std::fs::write(&path, "{").expect("write");
    assert!(matches!(
        load_road_graph(&path, OsmHighways::Drivable),
        Err(OsmError::Json(_))
    ));
    for file in others.iter().chain([&path]) {
        std::fs::remove_file(file).expect("remove");
    }
    assert!(matches!(
        load_road_graph(&path, OsmHighways::Drivable),
        Err(OsmError::Io(_))
    ));
}
