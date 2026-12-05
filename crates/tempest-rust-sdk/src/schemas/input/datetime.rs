//! Lax parsing of datetimes with `speedate`, the parser pydantic-core uses.
//!
//! A string is tried as a datetime, then as a date (midnight). When both
//! fail, the error is the date parser's, as `datetime_from_date_parsing`.
//! Numbers are Unix timestamps, in milliseconds past `2e10`. A naive value
//! is taken as UTC, an aware one is converted to UTC.

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde_json::{Map, Value};
use speedate::{
    Date, DateTimeConfig, MicrosecondsPrecisionOverflowBehavior, ParseError, TimeConfig,
};
use strum::EnumMessage;

use super::{FromInput, InputErrors};
use crate::schemas::validation::Loc;

fn config() -> DateTimeConfig {
    DateTimeConfig::builder()
        .time_config(
            TimeConfig::builder()
                .microseconds_precision_overflow_behavior(
                    MicrosecondsPrecisionOverflowBehavior::Truncate,
                )
                .unix_timestamp_offset(Some(0))
                .build(),
        )
        .build()
}

fn to_utc(parsed: &speedate::DateTime) -> Option<DateTime<Utc>> {
    let naive = NaiveDate::from_ymd_opt(
        i32::from(parsed.date.year),
        u32::from(parsed.date.month),
        u32::from(parsed.date.day),
    )?
    .and_hms_micro_opt(
        u32::from(parsed.time.hour),
        u32::from(parsed.time.minute),
        u32::from(parsed.time.second),
        parsed.time.microsecond,
    )?;
    let offset: TimeDelta = TimeDelta::seconds(i64::from(parsed.time.tz_offset.unwrap_or(0)));
    Some(naive.checked_sub_signed(offset)?.and_utc())
}

fn from_date(date: Date) -> Option<DateTime<Utc>> {
    Some(
        NaiveDate::from_ymd_opt(
            i32::from(date.year),
            u32::from(date.month),
            u32::from(date.day),
        )?
        .and_hms_opt(0, 0, 0)?
        .and_utc(),
    )
}

fn parsing_error(loc: &[Loc], input: &Value, error: &ParseError, errors: &mut InputErrors) {
    let reason: &str = error.get_documentation().unwrap_or_default();
    errors.push(
        loc,
        "datetime_from_date_parsing",
        format!("Input should be a valid datetime or date, {reason}"),
        input,
        Some(Map::from_iter([("error".to_owned(), Value::from(reason))])),
    );
}

fn type_error(loc: &[Loc], input: &Value, errors: &mut InputErrors) {
    errors.push(
        loc,
        "datetime_type",
        "Input should be a valid datetime",
        input,
        None,
    );
}

fn from_number(number: &serde_json::Number) -> Result<speedate::DateTime, ParseError> {
    match number.as_i64() {
        Some(seconds) => speedate::DateTime::from_timestamp_with_config(seconds, 0, &config()),
        None => speedate::DateTime::from_float_with_config(
            number.as_f64().unwrap_or(f64::NAN),
            &config(),
        ),
    }
}

impl FromInput for DateTime<Utc> {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let parsed: Option<Self> = match input {
            Value::String(text) => {
                match speedate::DateTime::parse_str_with_config(text, &config()) {
                    Ok(parsed) => to_utc(&parsed),
                    Err(_) => match Date::parse_str(text) {
                        Ok(date) => from_date(date),
                        Err(error) => {
                            parsing_error(loc, input, &error, errors);
                            return None;
                        }
                    },
                }
            }
            Value::Number(number) => match from_number(number) {
                Ok(parsed) => to_utc(&parsed),
                Err(error) => {
                    parsing_error(loc, input, &error, errors);
                    return None;
                }
            },
            _ => None,
        };
        if parsed.is_none() {
            type_error(loc, input, errors);
        }
        parsed
    }
}
