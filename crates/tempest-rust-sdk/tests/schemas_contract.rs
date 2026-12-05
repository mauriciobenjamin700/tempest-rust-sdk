//! Contract tests: the Rust schemas behave as the Python ones.
//!
//! `tests/fixtures/schemas.json` is recorded from the Python SDK by
//! `scripts/python_fixtures.py`. Where the port deviates on purpose
//! (`docs/internal/decisions.md`, D11), the test asserts the deviation.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::{
    AppError, BasePaginationFilterSchema, BaseResponseSchema, BaseSchema, BaseSearchSchema,
    CompactPaginationFilterSchema, CursorPaginationFilterConfig, CursorPaginationFilterSchema,
    LinkHeaderOptions, PaginationFilterConfig, SearchConfig, SyncFilterSchema, ToDictOptions,
    Validate, ValidateError, build_pagination_link_header, decode_cursor, encode_cursor,
};

const FIXTURES: &str = include_str!("fixtures/schemas.json");

struct OrderedFilter;

impl PaginationFilterConfig for OrderedFilter {
    const ORDERABLE_COLUMNS: Option<&'static [&'static str]> = Some(&["name", "created_at"]);
    const MAX_PAGE_SIZE: Option<i64> = Some(50);
}

struct UnboundedFilter;

impl PaginationFilterConfig for UnboundedFilter {
    const MAX_PAGE_SIZE: Option<i64> = None;
}

struct OrderedCursorFilter;

impl CursorPaginationFilterConfig for OrderedCursorFilter {
    const ORDERABLE_COLUMNS: Option<&'static [&'static str]> = Some(&["created_at", "id"]);
    const MAX_LIMIT: Option<i64> = Some(100);
}

struct ProductSearch;

impl SearchConfig for ProductSearch {
    const SEARCHABLE_COLUMNS: Option<&'static [&'static str]> = Some(&["sku", "name"]);
}

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

struct Outcome {
    result: Result<(), ValidateError>,
    dump: Value,
    to_dict: Map<String, Value>,
}

fn run<T: DeserializeOwned + serde::Serialize>(
    input: &Value,
    validate: impl Fn(&T) -> Result<(), ValidateError>,
) -> Outcome {
    let parsed: T = serde_json::from_value(input.clone()).expect("input deserializes");
    Outcome {
        result: validate(&parsed),
        dump: serde_json::to_value(&parsed).expect("serializes"),
        to_dict: parsed.to_dict(&ToDictOptions::default()),
    }
}

fn validate_case(schema: &str, input: &Value) -> Outcome {
    match schema {
        "pagination" => run::<BasePaginationFilterSchema>(input, Validate::validate),
        "pagination_ordered" => run::<BasePaginationFilterSchema>(input, |filter| {
            filter.validate_with::<OrderedFilter>()
        }),
        "pagination_unbounded" => run::<BasePaginationFilterSchema>(input, |filter| {
            filter.validate_with::<UnboundedFilter>()
        }),
        "compact" => run::<CompactPaginationFilterSchema>(input, Validate::validate),
        "cursor" => run::<CursorPaginationFilterSchema>(input, Validate::validate),
        "cursor_ordered" => run::<CursorPaginationFilterSchema>(input, |filter| {
            filter.validate_with::<OrderedCursorFilter>()
        }),
        "sync" => run::<SyncFilterSchema>(input, Validate::validate),
        "search" => run::<BaseSearchSchema>(input, Validate::validate),
        "search_columns" => {
            run::<BaseSearchSchema>(input, BaseSearchSchema::validate_with::<ProductSearch>)
        }
        other => panic!("no Rust schema for fixture {other}"),
    }
}

fn strip(value: &Value) -> Value {
    value
        .as_str()
        .map_or_else(|| value.clone(), |text| Value::from(text.trim()))
}

#[test]
fn validation_matches_python() {
    for case in fixtures()["validate"].as_array().expect("cases") {
        let schema: &str = case["schema"].as_str().expect("schema");
        let input: &Value = &case["input"];
        let expected: &Value = &case["result"];
        let outcome: Outcome = validate_case(schema, input);
        let label: String = format!("{schema} {input}");
        if let Some(dump) = expected.get("ok") {
            assert_eq!(outcome.result, Ok(()), "{label}");
            assert_eq!(&outcome.dump, dump, "dump of {label}");
            let python_to_dict = expected["to_dict"].as_object().expect("to_dict");
            for (key, value) in python_to_dict {
                assert_eq!(
                    outcome.to_dict.get(key),
                    Some(value),
                    "to_dict[{key}] of {label}"
                );
            }
            let sent: Vec<&str> = input
                .as_object()
                .expect("input object")
                .keys()
                .map(|key| {
                    if key == "size" {
                        "page_size"
                    } else {
                        key.as_str()
                    }
                })
                .collect();
            for key in outcome.to_dict.keys() {
                assert!(
                    python_to_dict.contains_key(key) || !sent.contains(&key.as_str()),
                    "to_dict[{key}] of {label}: only an unsent default may differ (D11)",
                );
            }
        } else if let Some(errors) = expected.get("errors") {
            let Err(ValidateError::Fields(items)) = outcome.result else {
                panic!("{label}: expected field errors, got {:?}", outcome.result);
            };
            let actual: Vec<Value> = items
                .iter()
                .map(|item| serde_json::to_value(item).expect("item serializes"))
                .collect();
            let expected_items: &Vec<Value> = errors.as_array().expect("errors");
            assert_eq!(actual.len(), expected_items.len(), "{label}");
            for (got, want) in actual.iter().zip(expected_items) {
                for key in ["type", "loc", "msg", "ctx"] {
                    assert_eq!(got[key], want[key], "{key} of {label}");
                }
                let string_error: bool = want["type"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("string_"));
                let want_input: Value = if string_error {
                    strip(&want["input"])
                } else {
                    want["input"].clone()
                };
                assert_eq!(
                    got["input"], want_input,
                    "input of {label} (D11 for strings)"
                );
            }
        } else {
            let app: &Value = &expected["app"];
            let Err(ValidateError::App(error)) = outcome.result else {
                panic!("{label}: expected an app error, got {:?}", outcome.result);
            };
            let error: AppError = *error;
            assert_eq!(
                u64::from(error.status_code),
                app["status"].as_u64().expect("status"),
                "{label}"
            );
            assert_eq!(error.code, app["code"].as_str().expect("code"), "{label}");
            assert_eq!(
                error.message,
                app["detail"].as_str().expect("detail"),
                "{label}"
            );
            assert_eq!(Value::Object(error.details), app["details"], "{label}");
        }
    }
}

#[test]
fn datetimes_serialize_like_pydantic() {
    for case in fixtures()["datetimes"].as_array().expect("cases") {
        let input: &Value = &case["input"];
        let schema: BaseResponseSchema = serde_json::from_value(json!({
            "id": "00000000-0000-0000-0000-000000000001",
            "is_active": true,
            "created_at": input,
            "updated_at": input,
        }))
        .expect("datetime parses");
        assert_eq!(
            serde_json::to_string(&schema).expect("serializes"),
            case["json"].as_str().expect("json"),
            "datetime {input}",
        );
    }
}

#[test]
fn cursors_encode_like_python() {
    for case in fixtures()["cursor_encode"].as_array().expect("cases") {
        let payload = case["payload"].as_object().expect("payload");
        assert_eq!(
            encode_cursor(payload),
            case["cursor"].as_str().expect("cursor"),
            "encode {payload:?}"
        );
    }
}

#[test]
fn cursors_decode_like_python() {
    for case in fixtures()["cursor_decode"].as_array().expect("cases") {
        let cursor: &str = case["cursor"].as_str().expect("cursor");
        match decode_cursor(cursor) {
            Ok(payload) => assert_eq!(Value::Object(payload), case["payload"], "decode {cursor:?}"),
            Err(error) => assert_eq!(
                error.to_string(),
                case["error"].as_str().unwrap_or("<python decoded it>"),
                "decode {cursor:?}",
            ),
        }
    }
}

#[test]
fn link_headers_match_python() {
    for case in fixtures()["links"].as_array().expect("cases") {
        let options = LinkHeaderOptions {
            extra_params: case
                .get("extra_params")
                .and_then(Value::as_object)
                .map(|params| {
                    params
                        .iter()
                        .map(|(key, value)| (key.clone(), value.as_str().expect("str").to_owned()))
                        .collect()
                })
                .unwrap_or_default(),
            page_param: case
                .get("page_param")
                .and_then(Value::as_str)
                .unwrap_or("page")
                .to_owned(),
            size_param: case
                .get("size_param")
                .and_then(Value::as_str)
                .unwrap_or("page_size")
                .to_owned(),
        };
        let header: String = build_pagination_link_header(
            case["base_url"].as_str().expect("base_url"),
            case["page"].as_i64().expect("page"),
            case["page_size"].as_i64().expect("page_size"),
            case["pages"].as_i64().expect("pages"),
            &options,
        );
        let python: &str = case["expected"].as_str().expect("expected");
        if case.get("python_bug").is_some() {
            assert_ne!(
                header, python,
                "D11: Python double-encodes the existing query"
            );
            assert_eq!(header, python.replace("q=a%2520b", "q=a+b"), "D11 fix");
        } else {
            assert_eq!(header, python, "link {case}");
        }
    }
}
