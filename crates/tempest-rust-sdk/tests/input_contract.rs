//! Contract tests: `#[derive(Schema)]` coerces and rejects as Pydantic.
//!
//! `tests/fixtures/input.json` is recorded by
//! `scripts/python_input_fixtures.py`: every input validated against a
//! `BaseSchema`, with the dumped value or the full error list. The structs
//! below mirror those schemas field for field.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value};
use tempest_rust_sdk::{Schema, ValidateError, ValidationErrorItem};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/input.json");

#[derive(Debug, Serialize, Schema)]
struct InnerSchema {
    n: i64,
}

#[derive(Debug, Serialize, Schema)]
struct ScalarsSchema {
    s: Option<String>,
    i: Option<i64>,
    f: Option<f64>,
    b: Option<bool>,
    u: Option<Uuid>,
    #[serde(with = "tempest_rust_sdk::schemas::utc_datetime::option")]
    d: Option<DateTime<Utc>>,
    l: Option<Vec<i64>>,
    m: Option<InnerSchema>,
    o: Option<Map<String, Value>>,
}

#[derive(Debug, Serialize, Schema)]
struct ConstrainedSchema {
    #[schema(min_length = 1, max_length = 5)]
    name: String,
    #[schema(ge = 0, le = 100)]
    price: i64,
    #[schema(default = 0.5, gt = 0, lt = 1)]
    ratio: f64,
    #[schema(min_length = 1, max_length = 2)]
    tags: Vec<String>,
    #[schema(min_length = 2)]
    code: Option<String>,
    #[schema(default = 3)]
    count: i64,
}

#[derive(Debug, Serialize, Schema)]
struct NestedSchema {
    inner: InnerSchema,
    #[schema(default)]
    items: Vec<InnerSchema>,
}

fn validate<T: Schema + Serialize>(input: &Value) -> Result<Value, Vec<ValidationErrorItem>> {
    match T::model_validate(input) {
        Ok(value) => Ok(serde_json::to_value(&value).expect("serializes")),
        Err(ValidateError::Fields(items)) => Err(items),
        Err(ValidateError::App(error)) => panic!("unexpected app error {error:?}"),
    }
}

#[test]
fn every_case_matches_pydantic() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["cases"].as_array().expect("cases") {
        let input: &Value = &case["input"];
        let outcome = match case["schema"].as_str().expect("schema") {
            "scalars" => validate::<ScalarsSchema>(input),
            "constrained" => validate::<ConstrainedSchema>(input),
            "nested" => validate::<NestedSchema>(input),
            other => panic!("no Rust schema for {other}"),
        };
        let actual: Value = match outcome {
            Ok(dump) => serde_json::json!({"ok": dump}),
            Err(items) => serde_json::json!({"errors": items}),
        };
        let expected: Value = case.get("ok").map_or_else(
            || serde_json::json!({"errors": case["errors"]}),
            |ok| serde_json::json!({"ok": ok}),
        );
        if actual != expected {
            failures.push(format!("{input}\n  rust:   {actual}\n  python: {expected}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[derive(Debug, Serialize, Schema)]
struct NarrowSchema {
    small: i8,
}

#[test]
fn an_integer_past_the_rust_type_is_int_parsing_size() {
    let Err(ValidateError::Fields(items)) =
        NarrowSchema::model_validate(&serde_json::json!({"small": 300}))
    else {
        panic!("300 does not fit an i8");
    };
    assert_eq!(
        items[0].error_type, "int_parsing_size",
        "D11: Python ints are unbounded"
    );
}

#[derive(Debug, Schema)]
#[schema(validate)]
struct RangeSchema {
    start: i64,
    end: i64,
}

impl tempest_rust_sdk::Validate for RangeSchema {
    fn validate(&self) -> Result<(), ValidateError> {
        if self.end < 0 {
            return Err(tempest_rust_sdk::AppError::from(
                tempest_rust_sdk::ValidationException::default(),
            )
            .into());
        }
        let errors: Vec<ValidationErrorItem> =
            tempest_rust_sdk::schemas::constraints::ge("end", self.end, self.start)
                .into_iter()
                .collect();
        tempest_rust_sdk::schemas::constraints::validation_result(errors)
    }
}

#[derive(Debug, Schema)]
struct WrapperSchema {
    range: RangeSchema,
    #[schema(default = "draft")]
    status: String,
}

#[test]
fn the_validator_runs_after_the_fields_and_keeps_the_location() {
    let Err(ValidateError::Fields(items)) =
        WrapperSchema::model_validate(&serde_json::json!({"range": {"start": 5, "end": 1}}))
    else {
        panic!("end < start");
    };
    assert_eq!(
        serde_json::to_value(&items[0].loc).expect("loc"),
        serde_json::json!(["range", "end"])
    );
    let Err(ValidateError::App(error)) =
        WrapperSchema::model_validate(&serde_json::json!({"range": {"start": 5, "end": -1}}))
    else {
        panic!("a raising validator stops the parse");
    };
    assert_eq!(error.code, "VALIDATION_ERROR");
    let Err(ValidateError::Fields(items)) =
        WrapperSchema::model_validate(&serde_json::json!({"range": {"start": "x", "end": -1}}))
    else {
        panic!("the validator does not run when a field failed");
    };
    assert_eq!(items.len(), 1);
    let parsed: WrapperSchema =
        WrapperSchema::model_validate(&serde_json::json!({"range": {"start": 1, "end": 2}}))
            .expect("valid");
    assert_eq!((parsed.range.start, parsed.status.as_str()), (1, "draft"));
}
