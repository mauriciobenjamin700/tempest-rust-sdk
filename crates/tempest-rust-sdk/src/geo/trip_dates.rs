//! Dates of a trip phrase: weekdays, `"dia N"` and `dd/mm[/yyyy]`.

use std::ops::Range;
use std::sync::LazyLock;

use chrono::{Datelike, Days, NaiveDate, Weekday};
use fancy_regex::Regex;

use super::trip_vocabulary::{MONTH_LOOKAHEAD, NUMERIC_DATE};

/// Last year Python's `date` accepts.
const MAX_YEAR: i32 = 9999;

/// [`NUMERIC_DATE`], compiled.
static NUMERIC_DATE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(NUMERIC_DATE).expect("a valid pattern"));

/// A `dd/mm[/yyyy]` found in a text.
pub(super) struct NumericDate {
    /// The date, `None` when it does not exist (`"30/02"`).
    pub(super) date: Option<NaiveDate>,
    /// What was written.
    pub(super) text: String,
    /// Where it sits, in characters.
    pub(super) span: Range<usize>,
}

/// Python's `date(year, month, day)`, `None` where it raises.
fn calendar_date(year: i32, month: u32, day: u32) -> Option<NaiveDate> {
    (1..=MAX_YEAR)
        .contains(&year)
        .then(|| NaiveDate::from_ymd_opt(year, month, day))
        .flatten()
}

/// The next date falling on `weekday`: `next_weekday`. With
/// `strictly_after`, today does not count even on that day.
///
/// ```
/// use chrono::{NaiveDate, Weekday};
/// use tempest_rust_sdk::geo::next_weekday;
///
/// let wednesday = NaiveDate::from_ymd_opt(2026, 10, 14).unwrap();
/// assert_eq!(next_weekday(wednesday, Weekday::Wed, false), wednesday);
/// assert_eq!(next_weekday(wednesday, Weekday::Wed, true).to_string(), "2026-10-21");
/// ```
#[must_use]
pub fn next_weekday(today: NaiveDate, weekday: Weekday, strictly_after: bool) -> NaiveDate {
    let days: u32 = weekday.days_since(today.weekday());
    let delta: u32 = if days == 0 && strictly_after { 7 } else { days };
    today
        .checked_add_days(Days::new(u64::from(delta)))
        .unwrap_or(today)
}

/// `"dia N"` (and `"dia N de <mês>"`) as the next valid date:
/// `day_of_month`.
///
/// Without a month, the first month from the current one where the day
/// exists and has not passed. With a month, this year unless it passed,
/// else next year; a day that month does not have is `None`.
///
/// ```
/// use chrono::NaiveDate;
/// use tempest_rust_sdk::geo::day_of_month;
///
/// let today = NaiveDate::from_ymd_opt(2026, 4, 14).unwrap();
/// assert_eq!(day_of_month(today, 31, None).unwrap().to_string(), "2026-05-31");
/// assert_eq!(day_of_month(today, 31, Some(4)), None);
/// ```
#[must_use]
pub fn day_of_month(today: NaiveDate, day: u32, month: Option<u32>) -> Option<NaiveDate> {
    if let Some(month) = month {
        let candidate: NaiveDate = calendar_date(today.year(), month, day)?;
        return if candidate < today {
            calendar_date(today.year() + 1, month, day)
        } else {
            Some(candidate)
        };
    }
    let (mut year, mut current): (i32, u32) = (today.year(), today.month());
    for _ in 0..=MONTH_LOOKAHEAD {
        if let Some(candidate) = calendar_date(year, current, day)
            && candidate >= today
        {
            return Some(candidate);
        }
        (year, current) = if current == 12 {
            (year + 1, 1)
        } else {
            (year, current + 1)
        };
    }
    None
}

/// The first `dd/mm[/yyyy]` of a raw text; `today` gives an omitted year.
pub(super) fn numeric_date(text: &str, today: NaiveDate) -> Option<NumericDate> {
    let captures = NUMERIC_DATE_REGEX.captures(text).ok()??;
    let whole = captures.get(0)?;
    let day: u32 = captures.get(1)?.as_str().parse().ok()?;
    let month: u32 = captures.get(2)?.as_str().parse().ok()?;
    let date: Option<NaiveDate> = match captures.get(3) {
        Some(year) => {
            let century: i32 = if year.as_str().len() == 2 { 2000 } else { 0 };
            let year: i32 = year.as_str().parse().ok()?;
            calendar_date(year + century, month, day)
        }
        None => day_of_month(today, day, Some(month)),
    };
    let start: usize = text[..whole.start()].chars().count();
    Some(NumericDate {
        date,
        text: whole.as_str().to_owned(),
        span: start..start + whole.as_str().len(),
    })
}
