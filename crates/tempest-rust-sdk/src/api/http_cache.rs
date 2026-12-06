//! HTTP validators and byte ranges of a download: Python's
//! `utils/_http_cache.py`.
//!
//! The parts of RFC 9110 a download needs: `If-None-Match` (weak
//! comparison), `If-Modified-Since`, `If-Range` and a **single** `bytes`
//! range. A multi-range request serves the whole representation, which RFC
//! 9110 section 14.2 allows.
#![cfg_attr(
    not(feature = "storage"),
    expect(dead_code, reason = "the share router reads only `If-None-Match`")
)]

use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, TimeZone, Timelike, Utc};

use crate::python::is_python_whitespace;

/// One satisfiable byte range of a representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    /// First byte offset, inclusive.
    pub start: u64,
    /// Last byte offset, inclusive.
    pub end: u64,
    /// Size of the whole representation.
    pub size: u64,
}

impl ByteRange {
    /// How many bytes the range covers.
    #[must_use]
    pub fn length(&self) -> u64 {
        self.end - self.start + 1
    }

    /// The `Content-Range` of a `206`: `bytes <start>-<end>/<size>`.
    #[must_use]
    pub fn content_range(&self) -> String {
        format!("bytes {}-{}/{}", self.start, self.end, self.size)
    }
}

/// A single range entirely outside the object: answered `416` with
/// `Content-Range: bytes */<size>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeNotSatisfiableError {
    /// Size of the whole representation.
    pub size: u64,
}

impl RangeNotSatisfiableError {
    /// The `Content-Range` of a `416`: `bytes */<size>`.
    #[must_use]
    pub fn content_range(&self) -> String {
        format!("bytes */{}", self.size)
    }
}

impl std::fmt::Display for RangeNotSatisfiableError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "range not satisfiable for a {}-byte object",
            self.size
        )
    }
}

impl std::error::Error for RangeNotSatisfiableError {}

/// Whether `If-None-Match` covers `etag` (quoted), with the weak comparison:
/// a `W/` prefix on either side is ignored, and `*` matches.
#[must_use]
pub fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let candidate: &str = if_none_match.trim();
    if candidate == "*" {
        return true;
    }
    let wanted: &str = etag.strip_prefix("W/").unwrap_or(etag);
    candidate.split(',').any(|tag| {
        let tag: &str = tag.trim();
        tag.strip_prefix("W/").unwrap_or(tag) == wanted
    })
}

/// A timestamp as an HTTP-date carries it: UTC, whole seconds.
#[must_use]
pub fn to_http_datetime(value: DateTime<Utc>) -> DateTime<Utc> {
    value.with_nanosecond(0).unwrap_or(value)
}

/// An IMF-fixdate, the `Last-Modified` form: `Fri, 02 Jan 2026 03:04:05 GMT`.
#[must_use]
pub fn format_http_date(value: DateTime<Utc>) -> String {
    to_http_datetime(value)
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

const MONTH_NAMES: [&str; 24] = [
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "oct",
    "nov",
    "dec",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const DAY_NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

const TIMEZONES: [(&str, i64); 14] = [
    ("UT", 0),
    ("UTC", 0),
    ("GMT", 0),
    ("Z", 0),
    ("AST", -400),
    ("ADT", -300),
    ("EST", -500),
    ("EDT", -400),
    ("CST", -600),
    ("CDT", -500),
    ("MST", -700),
    ("MDT", -600),
    ("PST", -800),
    ("PDT", -700),
];

/// Python's `int()` on ASCII text: optional sign, digits, single
/// underscores between digits, surrounding whitespace.
fn python_int(text: &str) -> Option<i64> {
    let trimmed: &str = text.trim_matches(is_python_whitespace);
    let (negative, digits): (bool, &str) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let value: i64 = digits.replace('_', "").parse().ok()?;
    Some(if negative { -value } else { value })
}

/// A parsed date: the day, the time and the offset in seconds (`None` for
/// a naive date).
type DateParts = (NaiveDate, (u32, u32, u32), Option<i32>);

/// `email._parseaddr._parsedate_tz` followed by `parsedate_to_datetime`:
/// the date and the offset in seconds (`None` for a naive date).
#[expect(
    clippy::too_many_lines,
    reason = "a line-by-line port of CPython's _parsedate_tz"
)]
fn parse_date_parts(value: &str) -> Option<DateParts> {
    let mut data: Vec<String> = value
        .split(is_python_whitespace)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let first: String = data.first()?.clone();
    if first.ends_with(',') || DAY_NAMES.contains(&first.to_lowercase().as_str()) {
        data.remove(0);
    } else if let Some(index) = first.rfind(',') {
        first[index + 1..].clone_into(&mut data[0]);
    }
    if data.len() == 3 {
        let stuff: Vec<String> = data[0].split('-').map(ToOwned::to_owned).collect();
        if stuff.len() == 3 {
            data = stuff.into_iter().chain(data[1..].iter().cloned()).collect();
        }
    }
    if data.len() == 4 {
        let zone: String = data[3].clone();
        let split: Option<usize> = zone.find('+').or_else(|| zone.find('-'));
        match split {
            Some(index) if index > 0 => {
                data.truncate(3);
                data.push(zone[..index].to_owned());
                data.push(zone[index..].to_owned());
            }
            _ => data.push(String::new()),
        }
    }
    if data.len() < 5 {
        return None;
    }
    let [mut dd, mut mm, mut yy, mut tm, mut tz]: [String; 5] =
        data[..5].to_vec().try_into().ok()?;
    if dd.is_empty() || mm.is_empty() || yy.is_empty() {
        return None;
    }
    mm = mm.to_lowercase();
    if !MONTH_NAMES.contains(&mm.as_str()) {
        (dd, mm) = (mm, dd.to_lowercase());
        if !MONTH_NAMES.contains(&mm.as_str()) {
            return None;
        }
    }
    let mut month: u32 =
        u32::try_from(MONTH_NAMES.iter().position(|name| *name == mm)? + 1).ok()?;
    if month > 12 {
        month -= 12;
    }
    if dd.ends_with(',') {
        dd.pop();
    }
    if yy.find(':').is_some_and(|index| index > 0) {
        std::mem::swap(&mut yy, &mut tm);
    }
    if yy.ends_with(',') {
        yy.pop();
        if yy.is_empty() {
            return None;
        }
    }
    if !yy.chars().next()?.is_numeric() {
        std::mem::swap(&mut yy, &mut tz);
    }
    if tm.ends_with(',') {
        tm.pop();
    }
    if tm.is_empty() {
        return None;
    }
    let mut pieces: Vec<&str> = tm.split(':').collect();
    if pieces.len() == 1 && tm.contains('.') {
        pieces = tm.split('.').collect();
        if pieces.len() == 1 {
            return None;
        }
    }
    let (thh, tmm, tss): (&str, &str, &str) = match pieces.as_slice() {
        [hours, minutes] => (hours, minutes, "0"),
        [hours, minutes, seconds] => (hours, minutes, seconds),
        _ => return None,
    };
    let (mut year, day, hour, minute, second): (i64, i64, i64, i64, i64) = (
        python_int(&yy)?,
        python_int(&dd)?,
        python_int(thh)?,
        python_int(tmm)?,
        python_int(tss)?,
    );
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let upper: String = tz.to_uppercase();
    let mut offset: Option<i64> = TIMEZONES
        .iter()
        .find(|(name, _)| *name == upper)
        .map(|(_, offset)| *offset)
        .or_else(|| python_int(&upper));
    if offset == Some(0) && upper.starts_with('-') {
        offset = None;
    }
    let seconds: Option<i32> = match offset {
        None => None,
        Some(0) => Some(0),
        Some(raw) => {
            let sign: i64 = raw.signum();
            let magnitude: i64 = raw.abs();
            i32::try_from(sign * ((magnitude / 100) * 3600 + (magnitude % 100) * 60)).ok()
        }
    };
    let day_of_year: NaiveDate =
        NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, u32::try_from(day).ok()?)?;
    let time: (u32, u32, u32) = (
        u32::try_from(hour).ok().filter(|hour| *hour < 24)?,
        u32::try_from(minute).ok().filter(|minute| *minute < 60)?,
        u32::try_from(second).ok().filter(|second| *second < 60)?,
    );
    if !(1..=9999).contains(&day_of_year.year()) {
        return None;
    }
    Some((day_of_year, time, seconds))
}

/// Parse an HTTP-date header value, `None` when it is not a date (RFC 9110
/// says to ignore it then). Accepts what Python's
/// `email.utils.parsedate_to_datetime` accepts: IMF-fixdate, RFC 850,
/// asctime, numeric and named zones. A date without zone is read as UTC.
#[must_use]
pub fn parse_http_date(value: &str) -> Option<DateTime<Utc>> {
    let (day, (hour, minute, second), offset): DateParts = parse_date_parts(value)?;
    let naive = day.and_hms_opt(hour, minute, second)?;
    let instant: DateTime<Utc> = match offset {
        None => Utc.from_utc_datetime(&naive),
        Some(seconds) => {
            if seconds.abs() >= 86_400 {
                return None;
            }
            FixedOffset::east_opt(seconds)?
                .from_local_datetime(&naive)
                .single()?
                .with_timezone(&Utc)
        }
    };
    Some(to_http_datetime(instant))
}

/// Whether a `GET` can be answered `304`, with the precedence of RFC 9110
/// section 13.2.2: `If-None-Match`, when present, alone decides.
#[must_use]
pub fn is_not_modified(
    if_none_match: Option<&str>,
    if_modified_since: Option<&str>,
    etag: Option<&str>,
    last_modified: Option<DateTime<Utc>>,
) -> bool {
    if let Some(if_none_match) = if_none_match {
        return etag.is_some_and(|etag| etag_matches(if_none_match, etag));
    }
    let (Some(since), Some(last_modified)) = (if_modified_since, last_modified) else {
        return false;
    };
    parse_http_date(since).is_some_and(|since| to_http_datetime(last_modified) <= since)
}

/// Whether the `Range` header may be honoured under `If-Range`: the `ETag`
/// form uses strong comparison, the date form an exact match.
#[must_use]
pub fn if_range_allows(
    if_range: Option<&str>,
    etag: Option<&str>,
    last_modified: Option<DateTime<Utc>>,
) -> bool {
    let Some(if_range) = if_range else {
        return true;
    };
    let candidate: &str = if_range.trim();
    if candidate.starts_with('"') || candidate.starts_with("W/") {
        return etag.is_some_and(|etag| candidate == etag && !etag.starts_with("W/"));
    }
    let Some(last_modified) = last_modified else {
        return false;
    };
    parse_http_date(candidate).is_some_and(|since| since == to_http_datetime(last_modified))
}

fn ascii_digits(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Resolve a `Range` header against `size` bytes.
///
/// `Ok(None)` serves the whole object: no header, a unit other than
/// `bytes`, a malformed value, or more than one range.
///
/// # Errors
///
/// [`RangeNotSatisfiableError`] when the single range starts at or past the
/// end, or is an empty suffix (`bytes=-0`).
pub fn resolve_byte_range(
    header: Option<&str>,
    size: u64,
) -> Result<Option<ByteRange>, RangeNotSatisfiableError> {
    let Some(header) = header else {
        return Ok(None);
    };
    let Some((unit, spec)) = header.trim_matches(is_python_whitespace).split_once('=') else {
        return Ok(None);
    };
    if !unit
        .trim_matches(is_python_whitespace)
        .eq_ignore_ascii_case("bytes")
        || spec.is_empty()
        || spec.contains(',')
    {
        return Ok(None);
    }
    let Some((first, last)) = spec.trim_matches(is_python_whitespace).split_once('-') else {
        return Ok(None);
    };
    let (first, last): (&str, &str) = (
        first.trim_matches(is_python_whitespace),
        last.trim_matches(is_python_whitespace),
    );
    if !ascii_digits(first) || !ascii_digits(last) {
        return Ok(None);
    }
    let parse = |digits: &str| -> u64 { digits.parse().unwrap_or(u64::MAX) };
    if first.is_empty() {
        if last.is_empty() {
            return Ok(None);
        }
        let suffix: u64 = parse(last);
        if suffix == 0 || size == 0 {
            return Err(RangeNotSatisfiableError { size });
        }
        return Ok(Some(ByteRange {
            start: size.saturating_sub(suffix),
            end: size - 1,
            size,
        }));
    }
    let start: u64 = parse(first);
    let end: u64 = if last.is_empty() {
        size.saturating_sub(1)
    } else {
        parse(last)
    };
    if !last.is_empty() && end < start {
        return Ok(None);
    }
    if start >= size {
        return Err(RangeNotSatisfiableError { size });
    }
    Ok(Some(ByteRange {
        start,
        end: end.min(size - 1),
        size,
    }))
}
