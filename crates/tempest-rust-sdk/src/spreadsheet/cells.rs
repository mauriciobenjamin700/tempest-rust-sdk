//! What a cell of a read `.xlsx` holds, converted as `openpyxl`
//! (`read_only=True, data_only=True`) converts it.
//!
//! The rules ported from `openpyxl.worksheet._reader.WorkSheetParser` and
//! `openpyxl.utils.datetime`: a number is an integer unless its text has
//! `.`, `E` or `e`; a number under a date format becomes a date and time,
//! a time (a serial in `[0, 1)`) or a duration (a `[h]:mm` format); a
//! serial outside the dates becomes the text `#VALUE!`.

use std::fmt;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike};
use serde_json::{Value, json};

/// The text `openpyxl` gives a date serial outside the representable
/// dates.
pub const DATE_OVERFLOW_TEXT: &str = "#VALUE!";

const SECONDS_PER_DAY: f64 = 86_400.0;

/// What a cell of a read `.xlsx` holds: `XlsxCellValue`.
///
/// - a number is [`Int`](Self::Int) or [`Float`](Self::Float), whichever
///   the file wrote: a Google export writes `30.0` and `50` in one column,
///   so parse the column as a float. Currency is a plain number; a
///   percentage is the **ratio** (`0.4` for `40%`);
/// - a date is a [`DateTime`](Self::DateTime), also for a date-only cell
///   (at midnight); a time-only cell is a [`Time`](Self::Time), a duration
///   format a [`Duration`](Self::Duration);
/// - a formula is its **cached result**; a formula whose result is the
///   empty string reads as [`Empty`](Self::Empty);
/// - an error cell (`#DIV/0!`) is its text.
#[derive(Debug, Clone, PartialEq)]
pub enum XlsxCellValue {
    /// No value.
    Empty,
    /// Text.
    Text(String),
    /// A number written without a decimal point or exponent.
    Int(i64),
    /// Any other number.
    Float(f64),
    /// A boolean.
    Bool(bool),
    /// A date, or a date and time.
    DateTime(NaiveDateTime),
    /// A time of day.
    Time(NaiveTime),
    /// A duration.
    Duration(TimeDelta),
}

impl XlsxCellValue {
    /// Whether the cell counts as blank: empty, or the empty string.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        match self {
            Self::Empty => true,
            Self::Text(text) => text.is_empty(),
            _ => false,
        }
    }

    /// The value as the JSON a schema parses: dates and times as ISO 8601
    /// text, a duration as seconds.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Empty => Value::Null,
            Self::Text(text) => json!(text),
            Self::Int(number) => json!(number),
            Self::Float(number) => json!(number),
            Self::Bool(flag) => json!(flag),
            Self::DateTime(moment) => json!(iso_datetime(moment)),
            Self::Time(time) => json!(iso_time(*time)),
            Self::Duration(duration) => json!(seconds(duration)),
        }
    }
}

impl fmt::Display for XlsxCellValue {
    /// Python's `str()` of the value, which `read_xlsx` uses to name a
    /// header cell that is not text.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => Ok(()),
            Self::Text(text) => formatter.write_str(text),
            Self::Int(number) => write!(formatter, "{number}"),
            Self::Float(number) => formatter.write_str(&python_float(*number)),
            Self::Bool(flag) => formatter.write_str(if *flag { "True" } else { "False" }),
            Self::DateTime(moment) => formatter.write_str(&iso_datetime(moment).replace('T', " ")),
            Self::Time(time) => formatter.write_str(&iso_time(*time)),
            Self::Duration(duration) => formatter.write_str(&python_timedelta(duration)),
        }
    }
}

/// `datetime.isoformat()`: microseconds only when not zero.
pub(super) fn iso_datetime(moment: &NaiveDateTime) -> String {
    format!(
        "{}T{}",
        moment.date().format("%Y-%m-%d"),
        iso_time(moment.time())
    )
}

/// `time.isoformat()`: microseconds only when not zero.
pub(super) fn iso_time(time: NaiveTime) -> String {
    let micros: u32 = time.nanosecond() / 1_000;
    if micros == 0 {
        time.format("%H:%M:%S").to_string()
    } else {
        format!("{}.{micros:06}", time.format("%H:%M:%S"))
    }
}

/// `timedelta.total_seconds()`.
pub(super) fn seconds(duration: &TimeDelta) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let micros: f64 = duration.num_microseconds().unwrap_or(i64::MAX) as f64;
    micros / 1_000_000.0
}

/// Python's `str()` of a `timedelta`: `1 day, 2:00:00`, `-1 day, 23:59:59`.
fn python_timedelta(duration: &TimeDelta) -> String {
    let micros: i64 = duration.num_microseconds().unwrap_or(i64::MAX);
    let days: i64 = micros.div_euclid(86_400_000_000);
    let rest: i64 = micros.rem_euclid(86_400_000_000);
    let (seconds, micros): (i64, i64) = (rest / 1_000_000, rest % 1_000_000);
    let clock: String = format!(
        "{}:{:02}:{:02}",
        seconds / 3_600,
        seconds % 3_600 / 60,
        seconds % 60
    );
    let clock: String = if micros == 0 {
        clock
    } else {
        format!("{clock}.{micros:06}")
    };
    match days {
        0 => clock,
        1 | -1 => format!("{days} day, {clock}"),
        _ => format!("{days} days, {clock}"),
    }
}

/// Python's `repr()` of a float: the shortest digits, positional for a
/// decimal exponent in `[-4, 16)`, scientific (`1e+16`) otherwise.
#[must_use]
pub fn python_float(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_owned();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .to_owned();
    }
    let scientific: String = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let negative: bool = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let sign: &str = if negative { "-" } else { "" };
    if (-4..16).contains(&exponent) {
        let point: i32 = exponent + 1;
        let text: String = if point <= 0 {
            format!(
                "0.{}{digits}",
                "0".repeat(usize::try_from(-point).unwrap_or(0))
            )
        } else {
            let point: usize = usize::try_from(point).unwrap_or(0);
            if digits.len() <= point {
                format!("{digits}{}.0", "0".repeat(point - digits.len()))
            } else {
                format!("{}.{}", &digits[..point], &digits[point..])
            }
        };
        return format!("{sign}{text}");
    }
    let head: &str = &digits[..1];
    let tail: &str = &digits[1..];
    let mantissa: String = if tail.is_empty() {
        head.to_owned()
    } else {
        format!("{head}.{tail}")
    };
    let exponent_sign: char = if exponent < 0 { '-' } else { '+' };
    format!("{sign}{mantissa}e{exponent_sign}{:02}", exponent.abs())
}

/// `_cast_number`: an integer unless the text has `.`, `E` or `e`.
pub(super) fn cast_number(text: &str) -> Option<XlsxCellValue> {
    if text.contains(['.', 'E', 'e']) {
        return text.trim().parse::<f64>().ok().map(XlsxCellValue::Float);
    }
    match text.trim().parse::<i64>() {
        Ok(number) => Some(XlsxCellValue::Int(number)),
        Err(_) => text.trim().parse::<f64>().ok().map(XlsxCellValue::Float),
    }
}

/// The serial of `value` as a float.
fn serial(value: &XlsxCellValue) -> f64 {
    match value {
        #[allow(clippy::cast_precision_loss)]
        XlsxCellValue::Int(number) => *number as f64,
        XlsxCellValue::Float(number) => *number,
        _ => 0.0,
    }
}

/// `round()` of Python: half to even.
fn round_half_even(value: f64) -> f64 {
    value.round_ties_even()
}

/// `from_excel`: a date serial as a date and time, a time or a duration;
/// `#VALUE!` outside the dates.
pub(super) fn from_excel(value: &XlsxCellValue, date1904: bool, duration: bool) -> XlsxCellValue {
    let number: f64 = serial(value);
    let overflow = || XlsxCellValue::Text(DATE_OVERFLOW_TEXT.to_owned());
    if duration {
        let micros: f64 = round_half_even(number * SECONDS_PER_DAY * 1_000_000.0);
        if !micros.is_finite() || micros.abs() >= 9.2e18 {
            return overflow();
        }
        #[allow(clippy::cast_possible_truncation)]
        let micros: i64 = micros as i64;
        let rest: i64 = micros.rem_euclid(1_000_000);
        if rest == 0 {
            return XlsxCellValue::Duration(TimeDelta::microseconds(micros));
        }
        #[allow(clippy::cast_precision_loss)]
        let millis: f64 = round_half_even(rest as f64 / 1_000.0) * 1_000.0;
        #[allow(clippy::cast_possible_truncation)]
        let millis: i64 = millis as i64;
        return XlsxCellValue::Duration(TimeDelta::microseconds(micros - rest + millis));
    }
    let day: f64 = number.floor();
    let fraction: f64 = number - day;
    let millis: f64 = round_half_even(fraction * SECONDS_PER_DAY * 1_000.0);
    if !millis.is_finite() || !day.is_finite() || day.abs() > 4.0e6 {
        return overflow();
    }
    #[allow(clippy::cast_possible_truncation)]
    let millis: i64 = millis as i64;
    let diff: TimeDelta = TimeDelta::milliseconds(millis);
    if (0.0..1.0).contains(&number) && diff.num_days() == 0 {
        let seconds: u32 = u32::try_from(diff.num_seconds()).unwrap_or(0);
        let nanos: u32 = u32::try_from(diff.subsec_nanos()).unwrap_or(0);
        return NaiveTime::from_num_seconds_from_midnight_opt(seconds, nanos)
            .map_or_else(overflow, XlsxCellValue::Time);
    }
    #[allow(clippy::cast_possible_truncation)]
    let mut day: i64 = day as i64;
    if !date1904 && 0.0 < number && number < 60.0 {
        day += 1;
    }
    let epoch: NaiveDateTime = if date1904 {
        NaiveDate::from_ymd_opt(1904, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(1899, 12, 30)
    }
    .and_then(|date| date.and_hms_opt(0, 0, 0))
    .unwrap_or_default();
    epoch
        .checked_add_signed(TimeDelta::days(day))
        .and_then(|moment| moment.checked_add_signed(diff))
        .filter(|moment| (1..=9999).contains(&chrono::Datelike::year(moment)))
        .map_or_else(overflow, XlsxCellValue::DateTime)
}

/// `from_ISO8601`, for a cell of type `d`: a date, a date and time, or a
/// time.
pub(super) fn from_iso8601(text: &str) -> XlsxCellValue {
    let text: &str = text.trim_end_matches('Z');
    if let Ok(moment) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f") {
        return XlsxCellValue::DateTime(moment);
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return XlsxCellValue::DateTime(date.and_hms_opt(0, 0, 0).unwrap_or_default());
    }
    NaiveTime::parse_from_str(text, "%H:%M:%S%.f").map_or_else(
        |_| XlsxCellValue::Text(text.to_owned()),
        XlsxCellValue::Time,
    )
}

/// `is_date_format`: a `d`, `m`, `h`, `y` or `s` in the first section,
/// outside quotes and brackets (except `[h]`, `[mm]`, `[ss]`) and not
/// right after `_` or `\`.
pub(super) fn is_date_format(format: &str) -> bool {
    let section: &str = format.split(';').next().unwrap_or_default();
    let stripped: String = strip_literals(section);
    let characters: Vec<char> = stripped.chars().collect();
    characters.iter().enumerate().any(|(index, character)| {
        "dmhysDMHYS".contains(*character)
            && (index == 0 || !matches!(characters[index - 1], '_' | '\\'))
    })
}

/// `is_timedelta_format`: `[h]`, `[m]` or `[s]` with their tails.
pub(super) fn is_timedelta_format(format: &str) -> bool {
    let section: String = format.split(';').next().unwrap_or_default().to_lowercase();
    ["[h]", "[hh]", "[m]", "[mm]", "[s]", "[ss]"]
        .iter()
        .any(|token| section.contains(token))
}

/// `STRIP_RE`: drop `"..."` and `[...]` except `[h]`, `[hh]`, `[m]`,
/// `[mm]`, `[s]`, `[ss]`.
fn strip_literals(section: &str) -> String {
    let mut out: String = String::new();
    let mut rest: &str = section;
    while let Some(character) = rest.chars().next() {
        if character == '"'
            && let Some(end) = rest[1..].find('"')
        {
            rest = &rest[end + 2..];
            continue;
        }
        if character == '['
            && let Some(end) = rest.find(']')
            && !matches!(&rest[1..end], "h" | "hh" | "m" | "mm" | "s" | "ss")
        {
            rest = &rest[end + 1..];
            continue;
        }
        out.push(character);
        rest = &rest[character.len_utf8()..];
    }
    out
}

/// `BUILTIN_FORMATS` of `openpyxl.styles.numbers`.
pub(super) fn builtin_format(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "General",
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        5 => "\"$\"#,##0_);(\"$\"#,##0)",
        6 => "\"$\"#,##0_);[Red](\"$\"#,##0)",
        7 => "\"$\"#,##0.00_);(\"$\"#,##0.00)",
        8 => "\"$\"#,##0.00_);[Red](\"$\"#,##0.00)",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        12 => "# ?/?",
        13 => "# ??/??",
        14 => "mm-dd-yy",
        15 => "d-mmm-yy",
        16 => "d-mmm",
        17 => "mmm-yy",
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 => "h:mm",
        21 => "h:mm:ss",
        22 => "m/d/yy h:mm",
        37 => "#,##0_);(#,##0)",
        38 => "#,##0_);[Red](#,##0)",
        39 => "#,##0.00_);(#,##0.00)",
        40 => "#,##0.00_);[Red](#,##0.00)",
        41 => r#"_(* #,##0_);_(* \(#,##0\);_(* "-"_);_(@_)"#,
        42 => r#"_("$"* #,##0_);_("$"* \(#,##0\);_("$"* "-"_);_(@_)"#,
        43 => r#"_(* #,##0.00_);_(* \(#,##0.00\);_(* "-"??_);_(@_)"#,
        44 => r#"_("$"* #,##0.00_)_("$"* \(#,##0.00\)_("$"* "-"??_)_(@_)"#,
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mmss.0",
        48 => "##0.0E+0",
        49 => "@",
        _ => return None,
    })
}
