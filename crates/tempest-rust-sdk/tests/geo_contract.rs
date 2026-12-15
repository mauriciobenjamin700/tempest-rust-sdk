//! Contract tests: the offline geo helpers answer what the Python SDK
//! answers.
//!
//! `tests/fixtures/geo.json` is recorded by `scripts/python_geo_fixtures.py`:
//! distances, bearings, projected points, boxes, radius and nearest
//! filters, polygons, path lengths and the polyline codec, compared bit for
//! bit; the state centroids, CEP extraction and `utils.locations`; the
//! municipality dataset (a SHA-256 over every row, floats by their bits),
//! code, name, search and free-text lookups and `resolve_br_municipality`;
//! the state outlines, the projection, `uf_at`, the legend and the SVG of
//! the map, byte for byte.

#![cfg(feature = "geo")]

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tempest_rust_sdk::geo::{
    BR_CITY_NICKNAMES, BrLocationDistributionSchema, BrMapPoint, BrStateCountSchema, Coordinate,
    FindMunicipalitiesInTextOptions, MunicipalityMatch, RenderBrMapSvgOptions,
    ResolveMunicipalityError, SearchMunicipalitiesOptions, bounding_box, br_map_height,
    br_map_legend, br_municipalities, br_state_outlines, decode_polyline, destination_point,
    encode_polyline, extract_cep, find_municipalities_in_text, haversine_km, initial_bearing,
    municipality_by_ibge_code, municipality_by_name, nearest, path_length_km, point_in_polygon,
    polygon_area_km2, project_br, render_br_map_svg, resolve_br_municipality,
    search_municipalities, uf_at, uf_centroid, within_radius,
};
use tempest_rust_sdk::locations::{UfEnum, is_valid_uf, list_states, normalize_uf};

const FIXTURES: &str = include_str!("fixtures/geo.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn float(value: &Value) -> f64 {
    value.as_f64().expect("number")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn int(value: &Value) -> i64 {
    value.as_i64().expect("integer")
}

fn code(value: &Value) -> u32 {
    u32::try_from(value.as_u64().expect("unsigned")).expect("fits")
}

fn usize_of(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("unsigned")).expect("fits")
}

fn coordinate(value: &Value) -> Coordinate {
    Coordinate::new(float(&value[0]), float(&value[1]))
}

fn coordinates(value: &Value) -> Vec<Coordinate> {
    value
        .as_array()
        .expect("list")
        .iter()
        .map(coordinate)
        .collect()
}

fn same(left: f64, right: f64, context: &str) {
    assert_eq!(
        left.to_bits(),
        right.to_bits(),
        "{context}: {left} != {right}"
    );
}

fn same_point(left: &Coordinate, right: &Coordinate, context: &str) {
    same(left.latitude, right.latitude, context);
    same(left.longitude, right.longitude, context);
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("write to string");
            hex
        })
}

fn uf_option(value: &Value) -> Option<UfEnum> {
    value
        .as_str()
        .map(|acronym| UfEnum::from_value(acronym).expect("a state"))
}

#[test]
fn distances_and_bearings_match_python() {
    let math: Value = fixtures()["math"].clone();
    for case in math["haversine"].as_array().expect("cases") {
        let (origin, destination) = (
            coordinate(&case["origin"]),
            coordinate(&case["destination"]),
        );
        same(
            haversine_km(&origin, &destination),
            float(&case["km"]),
            "haversine",
        );
    }
    for case in math["bearing"].as_array().expect("cases") {
        let (origin, destination) = (
            coordinate(&case["origin"]),
            coordinate(&case["destination"]),
        );
        same(
            initial_bearing(&origin, &destination),
            float(&case["degrees"]),
            "bearing",
        );
    }
    for case in math["destination"].as_array().expect("cases") {
        let point: Coordinate = destination_point(
            &coordinate(&case["origin"]),
            float(&case["bearing"]),
            float(&case["km"]),
        );
        same_point(&point, &coordinate(&case["point"]), "destination_point");
    }
}

#[test]
fn boxes_and_filters_match_python() {
    let math: Value = fixtures()["math"].clone();
    for case in math["bounding_box"].as_array().expect("cases") {
        let found = bounding_box(&coordinate(&case["center"]), float(&case["radius_km"]));
        match found {
            Ok(found) => {
                let expected: &Value = &case["result"];
                same(
                    found.min_latitude,
                    float(&expected["min_latitude"]),
                    "min_latitude",
                );
                same(
                    found.max_latitude,
                    float(&expected["max_latitude"]),
                    "max_latitude",
                );
                same(
                    found.min_longitude,
                    float(&expected["min_longitude"]),
                    "min_longitude",
                );
                same(
                    found.max_longitude,
                    float(&expected["max_longitude"]),
                    "max_longitude",
                );
                assert!(found.contains(&coordinate(&case["center"])));
            }
            Err(error) => assert_eq!(error.to_string(), text(&case["error"])),
        }
    }
    let path: Vec<Coordinate> = coordinates(
        &math["path_length"]
            .as_array()
            .expect("cases")
            .last()
            .expect("one")["points"],
    );
    for case in math["within_radius"].as_array().expect("cases") {
        let found: Vec<Coordinate> = within_radius(
            &coordinate(&case["center"]),
            path.iter().copied(),
            float(&case["radius_km"]),
            |point| *point,
        );
        assert_eq!(found, coordinates(&case["points"]), "{case}");
    }
    for case in math["nearest"].as_array().expect("cases") {
        let found = nearest(
            &coordinate(&case["center"]),
            path.iter().copied(),
            usize_of(&case["k"]),
            |point| *point,
        );
        match found {
            Ok(found) => assert_eq!(found, coordinates(&case["result"]), "{case}"),
            Err(error) => assert_eq!(error.to_string(), text(&case["error"])),
        }
    }
}

#[test]
fn polygons_and_paths_match_python() {
    let math: Value = fixtures()["math"].clone();
    let polygon_case: &Value = &math["polygon"];
    let polygon: Vec<Coordinate> = coordinates(&polygon_case["vertices"]);
    for case in polygon_case["contains"].as_array().expect("cases") {
        let inside: bool =
            point_in_polygon(&coordinate(&case["point"]), &polygon).expect("a polygon");
        assert_eq!(inside, case["result"].as_bool().expect("bool"), "{case}");
    }
    let small_error: String = point_in_polygon(&Coordinate::new(0.0, 0.0), &polygon[..2])
        .unwrap_err()
        .to_string();
    assert_eq!(small_error, text(&polygon_case["too_small"]["error"]));
    same(
        polygon_area_km2(&polygon).expect("area"),
        float(&polygon_case["area_km2"]),
        "area",
    );
    let reversed: Vec<Coordinate> = polygon.iter().rev().copied().collect();
    same(
        polygon_area_km2(&reversed).expect("area"),
        float(&polygon_case["area_reversed_km2"]),
        "area",
    );
    let area_error: String = polygon_area_km2(&polygon[..2]).unwrap_err().to_string();
    assert_eq!(area_error, text(&polygon_case["area_too_small"]["error"]));
    for case in math["path_length"].as_array().expect("cases") {
        same(
            path_length_km(&coordinates(&case["points"])),
            float(&case["km"]),
            "path_length_km",
        );
    }
}

#[test]
fn polyline_codec_matches_python() {
    let polyline: Value = fixtures()["math"]["polyline"].clone();
    for case in polyline["encode"].as_array().expect("cases") {
        let precision: u32 = u32::try_from(int(&case["precision"])).expect("fits");
        assert_eq!(
            encode_polyline(&coordinates(&case["points"]), precision),
            text(&case["encoded"]),
            "{case}"
        );
    }
    for case in polyline["decode"].as_array().expect("cases") {
        let precision: u32 = u32::try_from(int(&case["precision"])).expect("fits");
        let decoded = decode_polyline(text(&case["encoded"]), precision);
        if case.get("error").is_some() {
            assert!(decoded.is_err(), "{case}");
            continue;
        }
        let decoded: Vec<Coordinate> = decoded.expect("decodes");
        let expected: Vec<Coordinate> = coordinates(&case["points"]);
        assert_eq!(decoded.len(), expected.len(), "{case}");
        for (left, right) in decoded.iter().zip(&expected) {
            same_point(left, right, "decode_polyline");
        }
    }
}

#[test]
fn brazil_helpers_and_locations_match_python() {
    let br: Value = fixtures()["br"].clone();
    for case in br["centroids"].as_array().expect("cases") {
        let uf: UfEnum = UfEnum::from_value(text(&case["uf"])).expect("a state");
        same_point(&uf_centroid(uf), &coordinate(&case["point"]), "uf_centroid");
    }
    for case in br["extract_cep"].as_array().expect("cases") {
        let texts: Vec<Option<&str>> = case["texts"]
            .as_array()
            .expect("texts")
            .iter()
            .map(Value::as_str)
            .collect();
        assert_eq!(
            extract_cep(&texts).as_deref(),
            case["cep"].as_str(),
            "{case}"
        );
    }
    for case in br["normalize_uf"].as_array().expect("cases") {
        let value: &str = text(&case["value"]);
        assert_eq!(
            is_valid_uf(value),
            case["valid"].as_bool().expect("bool"),
            "{case}"
        );
        match normalize_uf(value) {
            Ok(uf) => assert_eq!(uf.value(), text(&case["result"])),
            Err(error) => assert_eq!(error.to_string(), text(&case["error"])),
        }
    }
    let mut digest: String = String::new();
    for state in list_states() {
        writeln!(
            digest,
            "{}\t{}\t{}\t{}",
            state.uf,
            state.name,
            state.region,
            state.cities.join("|")
        )
        .expect("write");
    }
    assert_eq!(sha256(digest.as_bytes()), text(&br["states"]["sha256"]));
    let summary: Vec<(String, String, String, usize)> = list_states()
        .iter()
        .map(|state| {
            (
                state.uf.to_string(),
                state.name.clone(),
                state.region.to_string(),
                state.cities.len(),
            )
        })
        .collect();
    let expected: Vec<(String, String, String, usize)> = br["states"]["summary"]
        .as_array()
        .expect("summary")
        .iter()
        .map(|state| {
            (
                text(&state["uf"]).to_owned(),
                text(&state["name"]).to_owned(),
                text(&state["region"]).to_owned(),
                usize_of(&state["cities"]),
            )
        })
        .collect();
    assert_eq!(summary, expected);
}

fn same_matches(found: &[MunicipalityMatch], expected: &Value, context: &str) {
    let expected: &Vec<Value> = expected.as_array().expect("matches");
    assert_eq!(found.len(), expected.len(), "{context}: {found:?}");
    for (left, right) in found.iter().zip(expected) {
        assert_eq!(
            left.municipality.ibge_code,
            code(&right["ibge_code"]),
            "{context}"
        );
        same(left.score, float(&right["score"]), context);
        assert_eq!(left.matched_text, text(&right["matched_text"]), "{context}");
        assert_eq!(left.start, usize_of(&right["start"]), "{context}");
        assert_eq!(left.end, usize_of(&right["end"]), "{context}");
        assert_eq!(
            left.uf_confirmed,
            right["uf_confirmed"].as_bool().expect("bool"),
            "{context}"
        );
    }
}

#[test]
fn municipality_dataset_matches_python() {
    let cases: Value = fixtures()["municipalities"].clone();
    assert_eq!(br_municipalities().len(), usize_of(&cases["count"]));
    let mut digest: String = String::new();
    for item in br_municipalities() {
        writeln!(
            digest,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            item.ibge_code,
            item.name,
            item.uf,
            item.coordinate.latitude.to_bits(),
            item.coordinate.longitude.to_bits(),
            u8::from(item.capital),
            item.aliases.join("|"),
            item.point.value()
        )
        .expect("write");
    }
    assert_eq!(sha256(digest.as_bytes()), text(&cases["sha256"]));
    let nicknames: Vec<(String, u32)> = cases["nicknames"]
        .as_array()
        .expect("nicknames")
        .iter()
        .map(|pair| (text(&pair[0]).to_owned(), code(&pair[1])))
        .collect();
    let ours: Vec<(String, u32)> = BR_CITY_NICKNAMES
        .iter()
        .map(|(name, code)| ((*name).to_owned(), *code))
        .collect();
    assert_eq!(ours, nicknames);
    for case in cases["by_code"].as_array().expect("cases") {
        let found: Option<&str> =
            municipality_by_ibge_code(code(&case["code"])).map(|item| item.name.as_str());
        assert_eq!(found, case["name"].as_str(), "{case}");
    }
}

#[test]
fn municipality_lookups_match_python() {
    let cases: Value = fixtures()["municipalities"].clone();
    for case in cases["by_name"].as_array().expect("cases") {
        let found = municipality_by_name(
            text(&case["name"]),
            text(&case["uf"]),
            case["typo_cutoff"].as_f64(),
        );
        match found {
            Ok(found) => assert_eq!(
                found.map(|item| item.ibge_code),
                case["result"]
                    .as_u64()
                    .map(|value| u32::try_from(value).expect("fits")),
                "{case}"
            ),
            Err(error) => assert_eq!(error.to_string(), text(&case["error"]), "{case}"),
        }
    }
    for case in cases["search"].as_array().expect("cases") {
        let options: &Value = &case["options"];
        let defaults: SearchMunicipalitiesOptions = SearchMunicipalitiesOptions::default();
        let found = search_municipalities(
            text(&case["name"]),
            SearchMunicipalitiesOptions {
                uf: uf_option(&options["uf"]),
                limit: if options.get("limit").is_some() {
                    options["limit"]
                        .as_u64()
                        .map(|value| usize::try_from(value).expect("fits"))
                } else {
                    defaults.limit
                },
                cutoff: options["cutoff"].as_f64().unwrap_or(defaults.cutoff),
            },
        );
        match found {
            Ok(found) => same_matches(&found, &case["result"], &case.to_string()),
            Err(error) => assert_eq!(error.to_string(), text(&case["error"]), "{case}"),
        }
    }
    for case in cases["resolve"].as_array().expect("cases") {
        let found = resolve_br_municipality(
            text(&case["city"]),
            text(&case["state"]),
            case["typo_cutoff"].as_f64(),
        );
        match found {
            Ok(found) => assert_eq!(found.ibge_code, code(&case["result"]), "{case}"),
            Err(ResolveMunicipalityError::Unknown(error)) => {
                assert_eq!(error.to_string(), text(&case["unknown"]), "{case}");
            }
            Err(ResolveMunicipalityError::Cutoff(error)) => {
                assert_eq!(error.to_string(), text(&case["error"]), "{case}");
            }
        }
    }
}

#[test]
fn municipalities_in_text_match_python() {
    let cases: Value = fixtures()["municipalities"].clone();
    for case in cases["text"].as_array().expect("cases") {
        let options: &Value = &case["options"];
        let defaults: FindMunicipalitiesInTextOptions = FindMunicipalitiesInTextOptions::default();
        let found = find_municipalities_in_text(
            text(&case["text"]),
            FindMunicipalitiesInTextOptions {
                limit: if options.get("limit").is_some() {
                    options["limit"]
                        .as_u64()
                        .map(|value| usize::try_from(value).expect("fits"))
                } else {
                    defaults.limit
                },
                cutoff: options["cutoff"].as_f64().unwrap_or(defaults.cutoff),
                min_score: options["min_score"].as_f64().unwrap_or(defaults.min_score),
            },
        );
        match found {
            Ok(found) => same_matches(&found, &case["result"], &case.to_string()),
            Err(error) => assert_eq!(error.to_string(), text(&case["error"]), "{case}"),
        }
    }
}

#[test]
fn state_outlines_and_projection_match_python() {
    let map: Value = fixtures()["map"].clone();
    let states: Vec<&str> = br_state_outlines().keys().map(|uf| uf.value()).collect();
    let expected: Vec<&str> = map["outlines"]["states"]
        .as_array()
        .expect("states")
        .iter()
        .map(text)
        .collect();
    assert_eq!(states, expected);
    let rings: usize = br_state_outlines().values().map(Vec::len).sum();
    assert_eq!(rings, usize_of(&map["outlines"]["rings"]));
    let mut digest: String = String::new();
    for (uf, rings) in br_state_outlines() {
        for ring in rings {
            let line: Vec<String> = ring
                .iter()
                .map(|vertex| {
                    format!(
                        "{},{}",
                        vertex.latitude.to_bits(),
                        vertex.longitude.to_bits()
                    )
                })
                .collect();
            writeln!(digest, "{uf}\t{}", line.join(" ")).expect("write");
        }
    }
    assert_eq!(sha256(digest.as_bytes()), text(&map["outlines"]["sha256"]));
    same(br_map_height(), float(&map["height"]), "br_map_height");
    for case in map["project"].as_array().expect("cases") {
        let (x, y) = project_br(&coordinate(&case["point"]));
        same(x, float(&case["xy"][0]), "project_br x");
        same(y, float(&case["xy"][1]), "project_br y");
    }
    for case in map["uf_at"].as_array().expect("cases") {
        assert_eq!(
            uf_at(&coordinate(&case["point"])),
            uf_option(&case["uf"]),
            "{case}"
        );
    }
}

fn state_values(value: &Value) -> Vec<(String, i64)> {
    value
        .as_array()
        .expect("values")
        .iter()
        .map(|pair| (text(&pair[0]).to_owned(), int(&pair[1])))
        .collect()
}

fn map_points() -> Vec<BrMapPoint> {
    let point = |label: &str, latitude: f64, longitude: f64, value: i64| BrMapPoint {
        label: label.to_owned(),
        coordinate: Coordinate::new(latitude, longitude),
        value,
    };
    vec![
        point("São Paulo (SP)", -23.5505, -46.6333, 840),
        point("Rio <de> \"Janeiro\" & 'RJ'", -22.9068, -43.1729, 310),
        point("Zero", -3.7319, -38.5267, 0),
        point("Noronha", -3.854, -32.4244, 1),
        point("Tie", -30.0346, -51.2177, 310),
    ]
}

#[test]
fn map_legend_and_svg_match_python() {
    let map: Value = fixtures()["map"].clone();
    for case in map["legend"].as_array().expect("cases") {
        let levels: u32 = u32::try_from(int(&case["levels"])).expect("fits");
        match br_map_legend(state_values(&case["values"]), levels) {
            Ok(entries) => {
                let found: Vec<(u32, i64, i64)> = entries
                    .iter()
                    .map(|entry| (entry.level, entry.low, entry.high))
                    .collect();
                let expected: Vec<(u32, i64, i64)> = case["result"]
                    .as_array()
                    .expect("entries")
                    .iter()
                    .map(|entry| {
                        (
                            u32::try_from(int(&entry[0])).expect("fits"),
                            int(&entry[1]),
                            int(&entry[2]),
                        )
                    })
                    .collect();
                assert_eq!(found, expected, "{case}");
            }
            Err(error) => assert_eq!(error.to_string(), text(&case["error"]), "{case}"),
        }
    }
    let points: Vec<BrMapPoint> = map_points();
    for case in map["maps"].as_array().expect("cases") {
        let options: &Value = &case["options"];
        let defaults: RenderBrMapSvgOptions = RenderBrMapSvgOptions::default();
        let options: RenderBrMapSvgOptions = RenderBrMapSvgOptions {
            levels: options["levels"]
                .as_u64()
                .map_or(defaults.levels, |value| u32::try_from(value).expect("fits")),
            title: options["title"]
                .as_str()
                .map_or(defaults.title, str::to_owned),
            value_label: options["value_label"]
                .as_str()
                .map_or(defaults.value_label, str::to_owned),
        };
        let drawn: &[BrMapPoint] = if case["with_points"].as_bool().expect("bool") {
            &points
        } else {
            &[]
        };
        match render_br_map_svg(state_values(&case["values"]), drawn, &options) {
            Ok(svg) => {
                if let Some(expected) = case["svg"].as_str() {
                    assert_eq!(svg, expected);
                }
                assert_eq!(
                    svg.chars().count(),
                    usize_of(&case["length"]),
                    "{}",
                    case["values"]
                );
                assert_eq!(
                    sha256(svg.as_bytes()),
                    text(&case["sha256"]),
                    "{}",
                    case["values"]
                );
            }
            Err(error) => assert_eq!(
                error.to_string(),
                text(&case["error"]),
                "{}",
                case["values"]
            ),
        }
    }
    let distribution: BrLocationDistributionSchema = BrLocationDistributionSchema {
        total: 10,
        located: 8,
        unlocated: 2,
        states: vec![
            BrStateCountSchema {
                state: "SP".to_owned(),
                count: 5,
            },
            BrStateCountSchema {
                state: "RJ".to_owned(),
                count: 3,
            },
        ],
        cities: Vec::new(),
    };
    assert_eq!(
        serde_json::to_value(distribution.state_counts()).expect("serializes"),
        map["state_counts"]
    );
}
