//! Contract tests: the decimal grid and the offline travel estimate answer
//! what the Python SDK answers.
//!
//! `tests/fixtures/geo_grid.json` is recorded by
//! `scripts/python_geo_grid_fixtures.py`: `round_to_grid` over floats,
//! specials and decimals at resolutions past the 28 digits of the default
//! `decimal` context, `cell_for`, `generate_grid` (in full or by SHA-256),
//! `neighbor_cells`, `to_coordinate` by bits, equality and hashing of
//! cells, `GridCellSchema` validation error for error; `duration_factor`,
//! `estimate_travel` and `estimate_route_through` with their options and
//! errors, floats by bits, and the JSON dump of the travel schemas.

#![cfg(feature = "geo")]

use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempest_rust_sdk::geo::{
    BoundingBox, Coordinate, DistanceMatrix, EstimateRouteThroughOptions, EstimateTravelOptions,
    GridCellSchema, GridDecimal, GridError, RouteThroughResult, TravelEstimate, TravelModeEnum,
    cell_for, duration_factor, estimate_route_through, estimate_travel, generate_grid,
    neighbor_cells, round_to_grid,
};
use tempest_rust_sdk::{Schema, ValidateError};

const FIXTURES: &str = include_str!("fixtures/geo_grid.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn float(value: &Value) -> f64 {
    value.as_f64().expect("number")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn places(case: &Value) -> u32 {
    u32::try_from(case["decimal_places"].as_u64().expect("unsigned")).expect("fits")
}

fn decimal(value: &Value) -> GridDecimal {
    text(value).parse().expect("decimal")
}

fn cell(pair: &Value) -> GridCellSchema {
    GridCellSchema {
        latitude: decimal(&pair[0]),
        longitude: decimal(&pair[1]),
    }
}

fn coordinate(pair: &Value) -> Coordinate {
    Coordinate::new(float(&pair[0]), float(&pair[1]))
}

fn mode(value: &Value) -> TravelModeEnum {
    serde_json::from_value::<String>(value.clone())
        .ok()
        .and_then(|name| {
            [
                TravelModeEnum::Car,
                TravelModeEnum::Motorcycle,
                TravelModeEnum::Bus,
                TravelModeEnum::Bicycle,
                TravelModeEnum::Pedestrian,
            ]
            .into_iter()
            .find(|mode| mode.as_ref() == name)
        })
        .expect("travel mode")
}

fn outcome<T, E: std::fmt::Display>(result: Result<T, E>, write: impl Fn(T) -> Value) -> Value {
    match result {
        Ok(value) => json!({"result": write(value)}),
        Err(error) => {
            let message: String = error.to_string();
            if message == GridError::InvalidOperation.to_string() {
                json!({"error": "InvalidOperation"})
            } else {
                json!({"error": message})
            }
        }
    }
}

fn expected(case: &Value) -> Value {
    case.get("result").map_or_else(
        || json!({"error": case["error"]}),
        |result| json!({"result": result}),
    )
}

fn cell_text(cell: &GridCellSchema) -> Value {
    json!([cell.latitude.to_string(), cell.longitude.to_string()])
}

fn cells_summary(cells: &[GridCellSchema]) -> Value {
    let written: Vec<Value> = cells.iter().map(cell_text).collect();
    if written.len() <= 50 {
        return json!({"count": written.len(), "cells": written});
    }
    let lines: Vec<String> = written
        .iter()
        .map(|pair| format!("{},{}", text(&pair[0]), text(&pair[1])))
        .collect();
    let mut digest: String = String::new();
    for byte in Sha256::digest(lines.join("\n").as_bytes()) {
        write!(digest, "{byte:02x}").expect("writes to a string");
    }
    json!({
        "count": written.len(),
        "sha256": digest,
        "first": written[0],
        "last": written[written.len() - 1],
    })
}

fn same_bits(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Number(left), Value::Number(right)) if left.is_f64() || right.is_f64() => {
            left.as_f64().map(f64::to_bits) == right.as_f64().map(f64::to_bits)
        }
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len() && left.iter().zip(right).all(|(a, b)| same_bits(a, b))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, value)| right.get(key).is_some_and(|other| same_bits(value, other)))
        }
        _ => actual == expected,
    }
}

#[test]
fn round_to_grid_matches_python() {
    let fixture: Value = fixtures();
    let grid: &Value = &fixture["grid"];
    for case in grid["round"].as_array().expect("cases") {
        let actual: Value = outcome(
            round_to_grid(float(&case["value"]), places(case)),
            |value| json!(value.to_string()),
        );
        assert_eq!(actual, expected(case), "{case}");
    }
    for case in grid["round_special"].as_array().expect("cases") {
        let value: f64 = text(&case["value"]).parse().expect("float text");
        let actual: Value = outcome(round_to_grid(value, places(case)), |value| {
            json!(value.to_string())
        });
        assert_eq!(actual, expected(case), "{case}");
    }
    for case in grid["round_decimal"].as_array().expect("cases") {
        let actual: Value = outcome(
            round_to_grid(decimal(&case["decimal"]), places(case)),
            |value| json!(value.to_string()),
        );
        assert_eq!(actual, expected(case), "{case}");
    }
}

#[test]
fn cells_and_neighbors_match_python() {
    let fixture: Value = fixtures();
    let grid: &Value = &fixture["grid"];
    for case in grid["cell_for"].as_array().expect("cases") {
        let snapped: GridCellSchema =
            cell_for(&coordinate(&case["point"]), places(case)).expect("cell");
        assert_eq!(
            serde_json::to_value(snapped).expect("serializes"),
            case["cell"],
            "{case}"
        );
    }
    for case in grid["generate_grid"].as_array().expect("cases") {
        let bounds: &Value = &case["box"];
        let bbox: BoundingBox = BoundingBox {
            min_latitude: float(&bounds[0]),
            max_latitude: float(&bounds[1]),
            min_longitude: float(&bounds[2]),
            max_longitude: float(&bounds[3]),
        };
        let actual: Value = outcome(generate_grid(&bbox, places(case)), |cells| {
            cells_summary(&cells)
        });
        assert_eq!(actual, expected(case), "{bounds}");
    }
    for case in grid["neighbor_cells"].as_array().expect("cases") {
        let cells: Vec<GridCellSchema> =
            neighbor_cells(&cell(&case["cell"]), places(case)).expect("neighbors");
        let actual: Vec<Value> = cells.iter().map(cell_text).collect();
        assert_eq!(Value::from(actual), case["cells"], "{case}");
    }
}

fn hash_of(value: &GridCellSchema) -> u64 {
    let mut hasher: DefaultHasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn cell_values_match_python() {
    let fixture: Value = fixtures();
    let grid: &Value = &fixture["grid"];
    for case in grid["to_coordinate"].as_array().expect("cases") {
        let point: Coordinate = cell(&case["cell"]).to_coordinate();
        let expected_point: Coordinate = coordinate(&case["coordinate"]);
        assert_eq!(
            point.latitude.to_bits(),
            expected_point.latitude.to_bits(),
            "{case}"
        );
        assert_eq!(
            point.longitude.to_bits(),
            expected_point.longitude.to_bits(),
            "{case}"
        );
    }
    for case in grid["equality"].as_array().expect("cases") {
        let left: GridCellSchema = cell(&case["a"]);
        let right: GridCellSchema = cell(&case["b"]);
        assert_eq!(left == right, case["equal"] == true, "{case}");
        assert_eq!(
            hash_of(&left) == hash_of(&right),
            case["same_hash"] == true,
            "{case}"
        );
    }
    for case in grid["input"].as_array().expect("cases") {
        let actual: Value = match GridCellSchema::model_validate(&case["input"]) {
            Ok(parsed) => json!({"ok": parsed}),
            Err(ValidateError::Fields(items)) => json!({"errors": items}),
            Err(ValidateError::App(error)) => panic!("unexpected app error {error:?}"),
        };
        let wanted: Value = case
            .get("ok")
            .map_or_else(|| json!({"errors": case["errors"]}), |ok| json!({"ok": ok}));
        assert_eq!(actual, wanted, "{}", case["input"]);
    }
}

fn overrides() -> [(TravelModeEnum, f64); 2] {
    [(TravelModeEnum::Car, 2.0), (TravelModeEnum::Bus, 0.5)]
}

#[test]
fn duration_factor_and_estimate_travel_match_python() {
    let fixture: Value = fixtures();
    let estimate: &Value = &fixture["estimate"];
    let table: [(TravelModeEnum, f64); 2] = overrides();
    for case in estimate["duration_factor"].as_array().expect("cases") {
        let travel_mode: TravelModeEnum = mode(&case["mode"]);
        for (key, factors) in [
            ("default", None),
            ("override", Some(&table[..])),
            ("empty", Some(&[][..])),
        ] {
            assert_eq!(
                duration_factor(travel_mode, factors).to_bits(),
                float(&case[key]).to_bits(),
                "{case}"
            );
        }
    }
    for case in estimate["estimate_travel"].as_array().expect("cases") {
        let result: TravelEstimate = estimate_travel(
            &coordinate(&case["origin"]),
            &coordinate(&case["destination"]),
            mode(&case["mode"]),
            &EstimateTravelOptions::default(),
        )
        .expect("estimate");
        let actual: Value = serde_json::to_value(result).expect("serializes");
        assert!(same_bits(&actual, &case["estimate"]), "{case}\n{actual}");
    }
    for group in estimate["estimate_travel_options"]
        .as_array()
        .expect("groups")
    {
        let options: EstimateTravelOptions<'_> = EstimateTravelOptions {
            circuity_factor: text(&group["circuity_factor"]).parse().expect("float"),
            car_speed_kmh: text(&group["car_speed_kmh"]).parse().expect("float"),
            mode_duration_factors: (group["overrides"] == true).then_some(&table[..]),
        };
        for case in group["by_mode"].as_array().expect("cases") {
            let actual: Value = outcome(
                estimate_travel(
                    &Coordinate::new(-23.5505, -46.6333),
                    &Coordinate::new(-22.9068, -43.1729),
                    mode(&case["mode"]),
                    &options,
                ),
                |result| serde_json::to_value(result).expect("serializes"),
            );
            assert!(same_bits(&actual, &expected(case)), "{group}\n{actual}");
        }
    }
}

fn points() -> Vec<Coordinate> {
    [
        (-23.5505, -46.6333),
        (-22.9068, -43.1729),
        (0.0, 0.0),
        (-0.004, 0.005),
        (89.996, 179.996),
        (-89.996, -179.996),
        (-5.0892, -42.8019),
    ]
    .into_iter()
    .map(|(latitude, longitude)| Coordinate::new(latitude, longitude))
    .collect()
}

#[test]
fn estimate_route_through_matches_python() {
    let fixture: Value = fixtures();
    let estimate: &Value = &fixture["estimate"];
    let all: Vec<Coordinate> = points();
    for case in estimate["estimate_route_through"]
        .as_array()
        .expect("cases")
    {
        let count: usize = usize::try_from(case["count"].as_u64().expect("count")).expect("fits");
        let options: EstimateRouteThroughOptions<'_> = EstimateRouteThroughOptions {
            with_geometry: case["with_geometry"] == true,
            ..EstimateRouteThroughOptions::default()
        };
        let actual: Value = outcome(
            estimate_route_through(&all[..count], mode(&case["mode"]), &options),
            |result| serde_json::to_value(result).expect("serializes"),
        );
        assert!(same_bits(&actual, &expected(case)), "{case}\n{actual}");
    }
    let table: [(TravelModeEnum, f64); 2] = overrides();
    for case in estimate["estimate_route_through_options"]
        .as_array()
        .expect("cases")
    {
        let options: EstimateRouteThroughOptions<'_> = EstimateRouteThroughOptions {
            with_geometry: false,
            circuity_factor: float(&case["circuity_factor"]),
            car_speed_kmh: float(&case["car_speed_kmh"]),
            mode_duration_factors: Some(&table),
        };
        let actual: Value = outcome(
            estimate_route_through(&all, TravelModeEnum::Bus, &options),
            |result| serde_json::to_value(result).expect("serializes"),
        );
        assert!(same_bits(&actual, &expected(case)), "{case}\n{actual}");
    }
}

#[test]
fn travel_schemas_dump_as_python() {
    let fixture: Value = fixtures();
    let schemas: &Value = &fixture["estimate"]["schemas"];
    let travel: TravelEstimate = TravelEstimate::model_validate(
        &json!({"mode": "bus", "distance_km": 1, "duration_minutes": 2.5}),
    )
    .expect("valid");
    assert!(same_bits(
        &serde_json::to_value(travel).expect("serializes"),
        &schemas["travel_estimate"]
    ));
    assert_eq!(
        serde_json::to_value(DistanceMatrix::default()).expect("serializes"),
        schemas["distance_matrix"]
    );
    let parsed: DistanceMatrix = DistanceMatrix::model_validate(&json!({})).expect("valid");
    assert_eq!(parsed, DistanceMatrix::default());
    let route: RouteThroughResult = RouteThroughResult::model_validate(
        &json!({"mode": "car", "distance_km": 0, "duration_minutes": 0}),
    )
    .expect("valid");
    assert!(same_bits(
        &serde_json::to_value(route).expect("serializes"),
        &schemas["route_through_result"]
    ));
}
