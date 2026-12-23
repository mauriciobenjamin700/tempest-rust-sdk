//! What the simulated Orders API reads and answers: the port of
//! `testing/fakes/mercado_pago/_orders_api_values.py`.

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::python::{repr_str, repr_value};
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, literal};

/// How long a Pix order lives without `expiration_time`: 24 hours, as the
/// sandbox answered.
pub const DEFAULT_PIX_EXPIRATION: TimeDelta = TimeDelta::hours(24);

/// A move only the provider can make on an order: Python's
/// `MercadoPagoTransition` literal and `TRANSITIONS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MercadoPagoTransition {
    /// A pending Pix is paid.
    Pay,
    /// A pending Pix runs out.
    Expire,
    /// A pending order fails.
    Fail,
    /// A pending order is cancelled.
    Cancel,
    /// A card authorization is captured.
    Capture,
    /// A processed order is refunded, in full or in part.
    Refund,
}

impl MercadoPagoTransition {
    /// Every transition with its name, in Python's order.
    const CHOICES: [(&'static str, Self); 6] = [
        ("pay", Self::Pay),
        ("expire", Self::Expire),
        ("fail", Self::Fail),
        ("cancel", Self::Cancel),
        ("capture", Self::Capture),
        ("refund", Self::Refund),
    ];

    /// Every transition.
    pub const MEMBERS: [Self; 6] = [
        Self::Pay,
        Self::Expire,
        Self::Fail,
        Self::Cancel,
        Self::Capture,
        Self::Refund,
    ];

    /// The transition's name, as the routes spell it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Pay => "pay",
            Self::Expire => "expire",
            Self::Fail => "fail",
            Self::Cancel => "cancel",
            Self::Capture => "capture",
            Self::Refund => "refund",
        }
    }

    /// The transition named exactly `value`.
    ///
    /// # Errors
    ///
    /// [`FakeOrdersError::Refused`] listing the names, for any other text.
    pub fn parse(value: &str) -> Result<Self, FakeOrdersError> {
        Self::CHOICES
            .iter()
            .find(|(name, _)| *name == value)
            .map(|(_, transition)| *transition)
            .ok_or_else(|| {
                FakeOrdersError::Refused(format!(
                    "Unknown transition {}; expected one of ['cancel', 'capture', 'expire', \
                     'fail', 'pay', 'refund'].",
                    repr_str(value)
                ))
            })
    }
}

impl fmt::Display for MercadoPagoTransition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.value())
    }
}

impl FromInput for MercadoPagoTransition {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

/// Why a simulated order was not moved or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeOrdersError {
    /// No order has this id or `external_reference`: Python's `KeyError`.
    NotFound(String),
    /// The move does not apply to the order's state: Python's `ValueError`,
    /// with its message.
    Refused(String),
}

impl fmt::Display for FakeOrdersError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(reference) => write!(formatter, "order {reference} not found"),
            Self::Refused(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for FakeOrdersError {}

/// The answer replayed for a retry under the same `X-Idempotency-Key`.
#[derive(Clone, PartialEq, Eq)]
pub struct FakeOrderReply {
    /// The method and path of the request.
    pub route: String,
    /// The request's body.
    pub content: Vec<u8>,
    /// The status answered.
    pub status: u16,
    /// The JSON answered.
    pub answer: Value,
}

impl fmt::Debug for FakeOrderReply {
    /// The route and the status: a body holds a card token.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FakeOrderReply")
            .field("route", &self.route)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// The part of a simulator's state that outlives a restart. The one-shot
/// switches and `calls` are left out: they steer one test.
#[derive(Clone, PartialEq, Eq)]
pub struct FakeOrdersSnapshot {
    /// Every order by id, oldest first.
    pub orders: IndexMap<String, Map<String, Value>>,
    /// The answer kept for each `X-Idempotency-Key`.
    pub replies: IndexMap<String, FakeOrderReply>,
    /// The part of the minted ids that is the simulator's own.
    pub instance: String,
    /// How many ids were minted; the next one continues the sequence.
    pub minted: u64,
}

impl fmt::Debug for FakeOrdersSnapshot {
    /// How much there is, not the orders: they describe payers.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FakeOrdersSnapshot")
            .field("orders", &self.orders.len())
            .field("replies", &self.replies.len())
            .field("instance", &self.instance)
            .field("minted", &self.minted)
            .finish()
    }
}

/// An error answer of the simulated API.
pub(super) struct ApiError {
    status: u16,
    code: &'static str,
    message: String,
}

impl ApiError {
    pub(super) fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    /// The answer, as Mercado Pago shapes errors.
    pub(super) fn answer(self) -> (u16, Value) {
        (
            self.status,
            json!({"errors": [{"code": self.code, "message": self.message}]}),
        )
    }
}

impl From<ApiError> for FakeOrdersError {
    fn from(error: ApiError) -> Self {
        Self::Refused(format!(
            "{} {}: {}",
            error.status, error.code, error.message
        ))
    }
}

/// A timestamp as the API writes one: milliseconds and `Z`.
pub(super) fn iso(moment: DateTime<Utc>) -> String {
    moment.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Read an ISO 8601 duration of hours, minutes and seconds (`PT60S`).
fn parse_duration(text: &str) -> Option<TimeDelta> {
    let mut rest: &str = text.strip_prefix("PT").filter(|rest| !rest.is_empty())?;
    let mut total: i64 = 0;
    for (unit, seconds) in [('H', 3600_i64), ('M', 60), ('S', 1)] {
        let digits: usize = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && rest[digits..].starts_with(unit) {
            let amount: i64 = rest[..digits].parse().ok()?;
            total = total.checked_add(amount.checked_mul(seconds)?)?;
            rest = &rest[digits + 1..];
        }
    }
    if !rest.is_empty() {
        return None;
    }
    TimeDelta::try_seconds(total)
}

/// When a Pix order created `now` with this `expiration_time` runs out.
pub(super) fn deadline(
    now: DateTime<Utc>,
    expiration: Option<&Value>,
) -> Result<DateTime<Utc>, ApiError> {
    let duration: Option<TimeDelta> = match expiration {
        None | Some(Value::Null) => Some(DEFAULT_PIX_EXPIRATION),
        Some(value) => value.as_str().and_then(parse_duration),
    };
    duration
        .and_then(|duration| now.checked_add_signed(duration))
        .ok_or_else(|| {
            ApiError::new(
                400,
                "invalid_expiration_time",
                repr_value(expiration.unwrap_or(&Value::Null)),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_read_as_python_reads_them() {
        for (text, seconds) in [
            ("PT60S", 60),
            ("PT1H", 3600),
            ("PT1H2M3S", 3723),
            ("PT0S", 0),
            ("PT2M5S", 125),
        ] {
            assert_eq!(
                parse_duration(text),
                Some(TimeDelta::seconds(seconds)),
                "{text}"
            );
        }
        for text in [
            "",
            "PT",
            "60S",
            "PT60",
            "PTS",
            "PT1S1M",
            "P1D",
            "PT-1S",
            "PT1.5S",
            "PT99999999999999999999S",
        ] {
            assert_eq!(parse_duration(text), None, "{text}");
        }
    }

    #[test]
    fn a_deadline_out_of_range_is_an_answer_not_a_panic() {
        let far: Value = Value::from("PT9000000000000S");
        assert!(deadline(Utc::now(), Some(&far)).is_err());
    }
}
