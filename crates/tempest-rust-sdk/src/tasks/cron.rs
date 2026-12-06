//! Cron schedules: Python's `tempest_fastapi_sdk.tasks.cron` plus the
//! matcher `TaskIQ`'s scheduler runs, `pycron.is_now`, ported (D44).
//!
//! The builders return the cron string Python returns. [`is_now`] decides
//! whether an instant matches an expression with `pycron` 3.2.0's rules,
//! quirks included: day-of-month and day-of-week are OR-ed when neither is
//! `*`, `a-b/n` steps from `a`, `*/n` keeps the values divisible by `n`, and
//! a field that does not parse matches nothing. A schedule therefore fires
//! on the same minutes in both SDKs.

use chrono::{DateTime, Datelike, TimeDelta, Timelike, Utc};

use super::error::TaskQueueError;
use crate::python::repr_str;

/// Day-of-week tokens for the cron day-of-week field: Python's
/// `WeekdayEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::IntoStaticStr, strum::EnumIter)]
pub enum WeekdayEnum {
    /// `MON`.
    #[strum(serialize = "MON")]
    Mon,
    /// `TUE`.
    #[strum(serialize = "TUE")]
    Tue,
    /// `WED`.
    #[strum(serialize = "WED")]
    Wed,
    /// `THU`.
    #[strum(serialize = "THU")]
    Thu,
    /// `FRI`.
    #[strum(serialize = "FRI")]
    Fri,
    /// `SAT`.
    #[strum(serialize = "SAT")]
    Sat,
    /// `SUN`.
    #[strum(serialize = "SUN")]
    Sun,
}

impl WeekdayEnum {
    /// The cron token.
    #[must_use]
    pub fn value(self) -> &'static str {
        self.into()
    }
}

/// Fixed offsets for a cron schedule, by place: Python's `CronOffsetEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::IntoStaticStr, strum::EnumIter)]
pub enum CronOffsetEnum {
    /// `+00:00`.
    #[strum(serialize = "+00:00")]
    Utc,
    /// `-03:00`: most of Brazil.
    #[strum(serialize = "-03:00")]
    Brasilia,
    /// `-02:00`.
    #[strum(serialize = "-02:00")]
    FernandoDeNoronha,
    /// `-04:00`: Amazonas, Mato Grosso.
    #[strum(serialize = "-04:00")]
    Manaus,
    /// `-05:00`: Acre.
    #[strum(serialize = "-05:00")]
    Acre,
}

impl CronOffsetEnum {
    /// The `±HH:MM` text.
    #[must_use]
    pub fn value(self) -> &'static str {
        self.into()
    }

    /// The offset the scheduler adds to UTC.
    #[must_use]
    pub fn offset(self) -> TimeDelta {
        normalize_cron_offset(self.value()).unwrap_or_default()
    }
}

/// Ready-made cron expressions: Python's `CronEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::IntoStaticStr, strum::EnumIter)]
pub enum CronEnum {
    /// `* * * * *`.
    #[strum(serialize = "* * * * *")]
    EveryMinute,
    /// `*/5 * * * *`.
    #[strum(serialize = "*/5 * * * *")]
    Every5Minutes,
    /// `*/10 * * * *`.
    #[strum(serialize = "*/10 * * * *")]
    Every10Minutes,
    /// `*/15 * * * *`.
    #[strum(serialize = "*/15 * * * *")]
    Every15Minutes,
    /// `*/30 * * * *`.
    #[strum(serialize = "*/30 * * * *")]
    Every30Minutes,
    /// `0 * * * *`.
    #[strum(serialize = "0 * * * *")]
    Hourly,
    /// `0 0 * * *`.
    #[strum(serialize = "0 0 * * *")]
    DailyMidnight,
    /// `0 12 * * *`.
    #[strum(serialize = "0 12 * * *")]
    DailyNoon,
    /// `0 9 * * *`.
    #[strum(serialize = "0 9 * * *")]
    Daily9am,
    /// `0 9 * * MON-FRI`.
    #[strum(serialize = "0 9 * * MON-FRI")]
    EveryWeekday9am,
    /// `0 0 * * MON`.
    #[strum(serialize = "0 0 * * MON")]
    EveryMonday,
    /// `0 0 1 * *`.
    #[strum(serialize = "0 0 1 * *")]
    FirstOfMonth,
}

impl CronEnum {
    /// The cron expression.
    #[must_use]
    pub fn value(self) -> &'static str {
        self.into()
    }
}

fn check(value: i64, low: i64, high: i64, name: &str) -> Result<i64, TaskQueueError> {
    if (low..=high).contains(&value) {
        Ok(value)
    } else {
        Err(TaskQueueError::value(format!(
            "{name} must be between {low} and {high}, got {value}"
        )))
    }
}

/// `* * * * *`.
#[must_use]
pub fn every_minute() -> String {
    "* * * * *".to_owned()
}

/// Every `n` minutes, `1`–`59`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] outside that range, with Python's message.
pub fn every_n_minutes(n: i64) -> Result<String, TaskQueueError> {
    Ok(format!("*/{} * * * *", check(n, 1, 59, "n")?))
}

/// Once an hour at `minute`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] when `minute` is outside `0`–`59`.
pub fn hourly(minute: i64) -> Result<String, TaskQueueError> {
    Ok(format!("{} * * * *", check(minute, 0, 59, "minute")?))
}

/// Once a day at `hour:minute`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] when a field is out of range; `minute` is
/// checked first, as in Python.
pub fn daily(hour: i64, minute: i64) -> Result<String, TaskQueueError> {
    let minute: i64 = check(minute, 0, 59, "minute")?;
    Ok(format!("{minute} {} * * *", check(hour, 0, 23, "hour")?))
}

/// Once a week on `day` (a [`WeekdayEnum`] token or any raw token such as
/// `MON-FRI`) at `hour:minute`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] when `hour` or `minute` is out of range.
pub fn weekly(day: &str, hour: i64, minute: i64) -> Result<String, TaskQueueError> {
    let minute: i64 = check(minute, 0, 59, "minute")?;
    let hour: i64 = check(hour, 0, 23, "hour")?;
    Ok(format!("{minute} {hour} * * {day}"))
}

/// Monday to Friday at `hour:minute`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] when `hour` or `minute` is out of range.
pub fn weekdays(hour: i64, minute: i64) -> Result<String, TaskQueueError> {
    weekly("MON-FRI", hour, minute)
}

/// Saturday and Sunday at `hour:minute`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] when `hour` or `minute` is out of range.
pub fn weekends(hour: i64, minute: i64) -> Result<String, TaskQueueError> {
    weekly("SAT,SUN", hour, minute)
}

/// Once a month on `day` at `hour:minute`.
///
/// # Errors
///
/// [`TaskQueueError::Value`] when a field is out of range.
pub fn monthly(day: i64, hour: i64, minute: i64) -> Result<String, TaskQueueError> {
    let minute: i64 = check(minute, 0, 59, "minute")?;
    let hour: i64 = check(hour, 0, 23, "hour")?;
    Ok(format!("{minute} {hour} {} * *", check(day, 1, 31, "day")?))
}

/// A `cron_offset` as the offset `TaskIQ` adds to UTC: Python's
/// `normalize_cron_offset` for its `±HH:MM` form.
///
/// An IANA key (`America/Sao_Paulo`) is refused with Python's message: the
/// crate carries no time zone database, so it answers as Python does on an
/// image without `tzdata` (D11).
///
/// # Errors
///
/// [`TaskQueueError::Value`] for anything but `±HH:MM`.
pub fn normalize_cron_offset(value: &str) -> Result<TimeDelta, TaskQueueError> {
    let bytes: &[u8] = value.as_bytes();
    let numeric: bool = bytes.len() == 6
        && matches!(bytes[0], b'+' | b'-')
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
        && bytes[3] == b':'
        && bytes[4].is_ascii_digit()
        && bytes[5].is_ascii_digit();
    if numeric {
        let hours: i64 = i64::from(bytes[1] - b'0') * 10 + i64::from(bytes[2] - b'0');
        let minutes: i64 = i64::from(bytes[4] - b'0') * 10 + i64::from(bytes[5] - b'0');
        let delta: TimeDelta = TimeDelta::hours(hours) + TimeDelta::minutes(minutes);
        return Ok(if bytes[0] == b'-' { -delta } else { delta });
    }
    Err(TaskQueueError::value(format!(
        "cron_offset {} is neither a '±HH:MM' offset nor a time zone key this interpreter can \
         resolve. Pass a CronOffsetEnum member or a '±HH:MM' string for a fixed offset, or an \
         IANA key such as 'America/Sao_Paulo' to follow daylight saving — the latter needs a \
         time zone database on the image, so a slim one has to install the 'tzdata' package.",
        repr_str(value)
    )))
}

/// Why an expression cannot be matched: `TaskIQ`'s `CronValueError`.
///
/// `pycron` raises on the wrong number of fields and divides by zero on
/// `*/0`; the scheduler skips the schedule (D11 for `*/0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronValueError {
    expression: String,
}

impl CronValueError {
    /// The expression that failed.
    #[must_use]
    pub fn expression(&self) -> &str {
        &self.expression
    }
}

impl std::fmt::Display for CronValueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "cannot parse cron expression {}",
            repr_str(&self.expression)
        )
    }
}

impl std::error::Error for CronValueError {}

const DAY_NAMES: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];

const DAY_ABBRS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn is_python_numeric(text: &str) -> bool {
    !text.is_empty() && text.chars().all(char::is_numeric)
}

fn to_int(value: &str, allow_daynames: bool) -> Result<i64, ()> {
    if is_python_numeric(value) {
        return value.parse::<i64>().map_err(|_| ());
    }
    if allow_daynames {
        let lowered: String = value.to_lowercase();
        for names in [&DAY_NAMES, &DAY_ABBRS] {
            if let Some(index) = names.iter().position(|name| *name == lowered) {
                return i64::try_from(index).map_err(|_| ());
            }
        }
    }
    Err(())
}

fn python_range_contains(start: i64, end: i64, step: i64, target: i64) -> bool {
    match step.cmp(&0) {
        std::cmp::Ordering::Greater => {
            target >= start && target < end && (target - start) % step == 0
        }
        std::cmp::Ordering::Less => {
            target <= start && target > end && (start - target) % (-step) == 0
        }
        std::cmp::Ordering::Equal => false,
    }
}

fn python_mod(value: i64, divisor: i64) -> i64 {
    let remainder: i64 = value % divisor;
    if remainder != 0 && (remainder < 0) != (divisor < 0) {
        remainder + divisor
    } else {
        remainder
    }
}

enum Arg {
    Matches(bool),
    ZeroDivision,
}

fn parse_arg(value: &str, target: i64, allow_daynames: bool) -> Arg {
    let value: &str = value.trim();
    if value == "*" {
        return Arg::Matches(true);
    }
    for part in value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        if to_int(part, allow_daynames) == Ok(target) {
            return Arg::Matches(true);
        }
        if part.contains('-') {
            let bounds: Option<(i64, i64, i64)> = if part.contains('/') {
                let pieces: Vec<&str> = part.split('-').map(str::trim).collect();
                if let [start, tail] = pieces.as_slice() {
                    let tail_pieces: Vec<&str> = tail.split('/').map(str::trim).collect();
                    match (to_int(start, false), tail_pieces.as_slice()) {
                        (Ok(start), [end, step]) => {
                            match (to_int(end, allow_daynames), to_int(step, allow_daynames)) {
                                (Ok(end), Ok(step)) => Some((start, end, step)),
                                _ => None,
                            }
                        }
                        _ => None,
                    }
                } else {
                    None
                }
            } else {
                let pieces: Vec<&str> = part.split('-').map(str::trim).collect();
                match pieces.as_slice() {
                    [start, end] => {
                        match (to_int(start, allow_daynames), to_int(end, allow_daynames)) {
                            (Ok(start), Ok(end)) => Some((start, end, 1)),
                            _ => None,
                        }
                    }
                    _ => None,
                }
            };
            let Some((start, end, step)) = bounds else {
                continue;
            };
            if step == 0 {
                return Arg::ZeroDivision;
            }
            if python_range_contains(start, end + 1, step, target) {
                return Arg::Matches(true);
            }
            if allow_daynames && start > end {
                return Arg::Matches(python_range_contains(start, end + 7, 1, target));
            }
        }
        if part.contains('/') {
            let pieces: Vec<&str> = part.split('/').map(str::trim).collect();
            let [head, interval] = pieces.as_slice() else {
                continue;
            };
            if *head != "*" {
                continue;
            }
            let Ok(interval) = to_int(interval, allow_daynames) else {
                continue;
            };
            if interval == 0 {
                return Arg::ZeroDivision;
            }
            if python_mod(target, interval) == 0 {
                return Arg::Matches(true);
            }
        }
    }
    Arg::Matches(false)
}

fn field(
    value: &str,
    target: i64,
    allow_daynames: bool,
    expression: &str,
) -> Result<bool, CronValueError> {
    match parse_arg(value, target, allow_daynames) {
        Arg::Matches(matches) => Ok(matches),
        Arg::ZeroDivision => Err(CronValueError {
            expression: expression.to_owned(),
        }),
    }
}

/// Whether `moment` matches `expression`: `pycron.is_now`, read on the
/// wall-clock fields of `moment`.
///
/// # Errors
///
/// [`CronValueError`] when the expression does not split into five fields
/// on single spaces, or a step is zero.
pub fn is_now(expression: &str, moment: &DateTime<Utc>) -> Result<bool, CronValueError> {
    is_now_naive(expression, &moment.naive_utc())
}

fn is_now_naive(expression: &str, moment: &chrono::NaiveDateTime) -> Result<bool, CronValueError> {
    let fields: Vec<&str> = expression.split(' ').map(str::trim).collect();
    let [minute, hour, dom, month, dow] = fields.as_slice() else {
        return Err(CronValueError {
            expression: expression.to_owned(),
        });
    };
    let weekday: i64 = i64::from(moment.weekday().num_days_from_sunday());
    let day_rule: bool = if !dom.contains('*') && !dow.contains('*') {
        field(dom, i64::from(moment.day()), false, expression)?
            || field(dow, weekday, true, expression)?
    } else {
        field(dom, i64::from(moment.day()), false, expression)?
            && field(dow, weekday, true, expression)?
    };
    Ok(
        field(minute, i64::from(moment.minute()), false, expression)?
            && field(hour, i64::from(moment.hour()), false, expression)?
            && field(month, i64::from(moment.month()), false, expression)?
            && day_rule,
    )
}

/// Whether a cron schedule is due at `now`: `TaskIQ`'s `is_cron_task_now`.
///
/// Not within a minute of `last_run` (seconds rounded half to even, as
/// Python's `round`), then `now + offset` matched with [`is_now`].
///
/// # Errors
///
/// [`CronValueError`] for an expression [`is_now`] refuses.
pub fn is_cron_task_now(
    expression: &str,
    now: &DateTime<Utc>,
    offset: Option<TimeDelta>,
    last_run: Option<&DateTime<Utc>>,
) -> Result<bool, CronValueError> {
    if let Some(last_run) = last_run {
        let spent: f64 = seconds_between(last_run, now);
        if round_half_even(spent) < 60.0 {
            return Ok(false);
        }
    }
    let shifted: DateTime<Utc> = match offset {
        Some(delta) if !delta.is_zero() => *now + delta,
        _ => *now,
    };
    is_now(expression, &shifted)
}

/// `(now - since).total_seconds()`.
pub(crate) fn seconds_between(since: &DateTime<Utc>, now: &DateTime<Utc>) -> f64 {
    let delta: TimeDelta = *now - *since;
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python's total_seconds() is a float too"
    )]
    let seconds: f64 = delta.num_microseconds().map_or_else(
        || delta.num_seconds() as f64,
        |micros| micros as f64 / 1_000_000.0,
    );
    seconds
}

/// Python's `round(x)`: to the nearest integer, ties to even.
pub(crate) fn round_half_even(value: f64) -> f64 {
    let floor: f64 = value.floor();
    let difference: f64 = value - floor;
    if (difference - 0.5).abs() < f64::EPSILON {
        if floor % 2.0 == 0.0 {
            floor
        } else {
            floor + 1.0
        }
    } else {
        value.round()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_mod_follows_the_divisor_sign() {
        assert_eq!(python_mod(7, 3), 1);
        assert_eq!(python_mod(-7, 3), 2);
        assert_eq!(python_mod(7, -3), -2);
        assert_eq!(python_mod(6, -3), 0);
    }

    #[test]
    fn round_ties_to_even() {
        assert_eq!(round_half_even(0.5).to_bits(), 0.0_f64.to_bits());
        assert_eq!(round_half_even(1.5).to_bits(), 2.0_f64.to_bits());
        assert_eq!(round_half_even(59.6).to_bits(), 60.0_f64.to_bits());
        assert_eq!(round_half_even(59.4).to_bits(), 59.0_f64.to_bits());
    }

    #[test]
    fn offsets_have_their_text() {
        assert_eq!(CronOffsetEnum::Brasilia.offset(), TimeDelta::hours(-3));
        assert_eq!(CronEnum::EveryWeekday9am.value(), "0 9 * * MON-FRI");
        assert_eq!(WeekdayEnum::Sun.value(), "SUN");
    }
}
