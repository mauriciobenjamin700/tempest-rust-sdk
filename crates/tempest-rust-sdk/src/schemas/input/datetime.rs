//! Lax parsing of datetimes and dates with `speedate`, the parser
//! pydantic-core uses.
//!
//! A datetime string is tried as a datetime, then as a date (midnight).
//! When both fail, the error is the date parser's, as
//! `datetime_from_date_parsing`. Numbers are Unix timestamps, in
//! milliseconds past `2e10`. A naive value is taken as UTC, an aware one is
//! converted to UTC.
//!
//! A date string is tried as a date, then as a datetime that must fall
//! exactly on midnight (any offset): pydantic-core's `date_from_datetime`.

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
    fn json_schema(_generator: &mut super::JsonSchemaGenerator) -> Map<String, Value> {
        super::json_schema::formatted("date-time")
    }

    fn input_kind() -> super::InputKind {
        super::InputKind::DateTime
    }

    fn input_text(&self) -> Option<String> {
        Some(crate::python::isoformat(self).replacen('T', " ", 1))
    }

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

/// A datetime that must carry a timezone: Pydantic's `AwareDatetime`. A
/// bare date and a datetime with no offset are `timezone_aware` errors; a
/// Unix timestamp is UTC.
#[cfg(feature = "geo")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwareDatetime(pub DateTime<Utc>);

#[cfg(feature = "geo")]
impl FromInput for AwareDatetime {
    fn input_kind() -> super::InputKind {
        super::InputKind::DateTime
    }

    fn input_text(&self) -> Option<String> {
        self.0.input_text()
    }

    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let parsed: DateTime<Utc> = DateTime::<Utc>::from_input(input, loc, errors)?;
        let aware: bool = match input {
            Value::String(text) => speedate::DateTime::parse_str_with_config(text, &config())
                .is_ok_and(|parsed| parsed.time.tz_offset.is_some()),
            _ => true,
        };
        if !aware {
            errors.push(
                loc,
                "timezone_aware",
                "Input should have timezone info",
                input,
                None,
            );
            return None;
        }
        Some(Self(parsed))
    }
}

/// The calendar date of a `speedate` date.
fn naive_date(date: Date) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(
        i32::from(date.year),
        u32::from(date.month),
        u32::from(date.day),
    )
}

/// Whether a parsed datetime is exactly midnight, at any offset: the only
/// datetime pydantic-core's `date_from_datetime` accepts as a date.
const fn is_midnight(parsed: &speedate::DateTime) -> bool {
    let time: &speedate::Time = &parsed.time;
    time.hour == 0 && time.minute == 0 && time.second == 0 && time.microsecond == 0
}

impl FromInput for NaiveDate {
    fn json_schema(_generator: &mut super::JsonSchemaGenerator) -> Map<String, Value> {
        super::json_schema::formatted("date")
    }

    fn input_kind() -> super::InputKind {
        super::InputKind::Date
    }

    fn input_text(&self) -> Option<String> {
        Some(self.to_string())
    }

    /// Pydantic's lax `date`: the date parser first; when it fails, a
    /// datetime exactly at midnight. A string the datetime parser refuses
    /// is `date_from_datetime_parsing` with that parser's reason; a
    /// datetime with a time is `date_from_datetime_inexact`; anything that
    /// is neither text nor a number is `date_type`.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        if let Value::String(text) = input
            && let Ok(date) = Date::parse_str(text)
        {
            return naive_date(date).or_else(|| {
                date_type_error(loc, input, errors);
                None
            });
        }
        let parsed: Result<speedate::DateTime, Option<ParseError>> = match input {
            Value::String(text) => {
                speedate::DateTime::parse_str_with_config(text, &config()).map_err(Some)
            }
            Value::Number(number) => from_number(number).map_err(Some),
            _ => Err(None),
        };
        match parsed {
            Ok(datetime) => match is_midnight(&datetime).then(|| naive_date(datetime.date)) {
                Some(Some(date)) => Some(date),
                Some(None) => {
                    date_type_error(loc, input, errors);
                    None
                }
                None => {
                    errors.push(
                        loc,
                        "date_from_datetime_inexact",
                        "Datetimes provided to dates should have zero time - e.g. be exact dates",
                        input,
                        None,
                    );
                    None
                }
            },
            Err(Some(error)) => {
                let reason: &str = error.get_documentation().unwrap_or_default();
                errors.push(
                    loc,
                    "date_from_datetime_parsing",
                    format!("Input should be a valid date or datetime, {reason}"),
                    input,
                    Some(Map::from_iter([("error".to_owned(), Value::from(reason))])),
                );
                None
            }
            Err(None) => {
                date_type_error(loc, input, errors);
                None
            }
        }
    }
}

/// Pydantic's `date_type`.
fn date_type_error(loc: &[Loc], input: &Value, errors: &mut InputErrors) {
    errors.push(
        loc,
        "date_type",
        "Input should be a valid date",
        input,
        None,
    );
}
