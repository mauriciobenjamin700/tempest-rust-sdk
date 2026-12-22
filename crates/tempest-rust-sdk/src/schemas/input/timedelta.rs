//! Lax parsing of durations with `speedate`, the parser pydantic-core uses:
//! Python's `timedelta`.
//!
//! A string is an ISO 8601 duration (`PT30M`) or `[days] HH:MM:SS`; a number
//! is a count of seconds. The JSON form is ISO 8601.

use chrono::TimeDelta;
use serde::Serializer;
use serde_json::{Map, Value};
use speedate::{Duration, ParseError};
use strum::EnumMessage;

use super::{FromInput, InputErrors};
use crate::schemas::validation::Loc;

fn from_parts(seconds: i64, microseconds: i64) -> Option<TimeDelta> {
    TimeDelta::try_seconds(seconds)?.checked_add(&TimeDelta::microseconds(microseconds))
}

fn to_duration(value: TimeDelta) -> Option<Duration> {
    let positive: bool = value >= TimeDelta::zero();
    let magnitude: TimeDelta = value.abs();
    let seconds: i64 = magnitude.num_seconds();
    Duration::new(
        positive,
        u32::try_from(seconds / 86_400).ok()?,
        u32::try_from(seconds % 86_400).ok()?,
        u32::try_from(magnitude.subsec_nanos() / 1000).ok()?,
    )
    .ok()
}

/// Write an optional duration as Pydantic does in JSON: ISO 8601 (`PT30M`).
#[expect(
    clippy::ref_option,
    reason = "serde hands `serialize_with` a reference to the field"
)]
pub(crate) fn serialize_time_delta<S: Serializer>(
    value: &Option<TimeDelta>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        None => serializer.serialize_none(),
        Some(value) => {
            let duration: Duration = to_duration(*value)
                .ok_or_else(|| serde::ser::Error::custom("duration out of range"))?;
            serializer.collect_str(&duration)
        }
    }
}

impl FromInput for TimeDelta {
    fn json_schema(_generator: &mut super::JsonSchemaGenerator) -> Map<String, Value> {
        super::json_schema::formatted("duration")
    }

    fn input_text(&self) -> Option<String> {
        to_duration(*self).map(|duration| duration.to_string())
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let parsed: Result<Option<Self>, ParseError> = match input {
            Value::String(text) => Duration::parse_str(text).map(|duration| {
                from_parts(
                    duration.signed_total_seconds(),
                    i64::from(duration.signed_microseconds()),
                )
            }),
            Value::Bool(flag) => Ok(from_parts(i64::from(*flag), 0)),
            Value::Number(number) => Ok(number.as_i64().map_or_else(
                || number.as_f64().and_then(from_seconds),
                |seconds| from_parts(seconds, 0),
            )),
            _ => Ok(None),
        };
        match parsed {
            Ok(Some(value)) => Some(value),
            Ok(None) => {
                errors.push(
                    loc,
                    "time_delta_type",
                    "Input should be a valid timedelta",
                    input,
                    None,
                );
                None
            }
            Err(error) => {
                let reason: &str = error.get_documentation().unwrap_or_default();
                errors.push(
                    loc,
                    "time_delta_parsing",
                    format!("Input should be a valid timedelta, {reason}"),
                    input,
                    Some(Map::from_iter([("error".to_owned(), Value::from(reason))])),
                );
                None
            }
        }
    }
}

/// A float count of seconds, to the nearest microsecond.
fn from_seconds(value: f64) -> Option<TimeDelta> {
    let micros: f64 = (value * 1e6).round();
    if !micros.is_finite() || micros.abs() >= 9e18 {
        return None;
    }
    #[expect(clippy::cast_possible_truncation, reason = "bounded just above")]
    let micros: i64 = micros as i64;
    Some(TimeDelta::microseconds(micros))
}
