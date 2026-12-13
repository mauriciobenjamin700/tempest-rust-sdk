//! The admin's `display_timezone`: the conversions of Python's
//! `to_display_timezone`, `from_display_timezone`, `_localized` and
//! `today_in`, over the host's tz database as `zoneinfo` reads it.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeDelta, Timelike, Utc};
use jiff::tz::TimeZone;

use super::display::CellView;

/// A zone the panel reads and writes datetimes in: the IANA name the
/// operator configured and the zone it resolved to.
#[derive(Debug, Clone)]
pub(crate) struct DisplayZone {
    pub(crate) name: String,
    zone: TimeZone,
}

impl DisplayZone {
    /// Python's `ZoneInfo(name)`; `None` when the host's tz database does
    /// not know the name.
    pub(crate) fn resolve(name: &str) -> Option<Self> {
        TimeZone::get(name).ok().map(|zone| Self {
            name: name.to_owned(),
            zone,
        })
    }

    /// The UTC offset of the zone at `instant`, in seconds.
    fn offset_at(&self, instant: DateTime<Utc>) -> i32 {
        jiff::Timestamp::new(
            instant.timestamp(),
            i32::try_from(instant.timestamp_subsec_nanos()).unwrap_or_default(),
        )
        .map_or(0, |timestamp| self.zone.to_offset(timestamp).seconds())
    }

    /// The wall-clock time of `instant` in the zone, with its offset.
    fn wall_clock(&self, instant: DateTime<Utc>) -> (NaiveDateTime, i32) {
        let offset: i32 = self.offset_at(instant);
        (
            instant.naive_utc() + TimeDelta::seconds(i64::from(offset)),
            offset,
        )
    }

    /// The instant a wall-clock time names in the zone: Python's
    /// `replace(tzinfo=zone)` (`fold=0`), so a time in a gap moves forward
    /// and a repeated time takes its first occurrence.
    pub(crate) fn instant_of(&self, wall: NaiveDateTime) -> Option<DateTime<Utc>> {
        let civil: jiff::civil::DateTime = jiff::civil::DateTime::new(
            i16::try_from(wall.year()).ok()?,
            i8::try_from(wall.month()).ok()?,
            i8::try_from(wall.day()).ok()?,
            i8::try_from(wall.hour()).ok()?,
            i8::try_from(wall.minute()).ok()?,
            i8::try_from(wall.second()).ok()?,
            i32::try_from(wall.nanosecond()).ok()?,
        )
        .ok()?;
        let timestamp: jiff::Timestamp =
            self.zone.to_ambiguous_timestamp(civil).compatible().ok()?;
        DateTime::from_timestamp(
            timestamp.as_second(),
            u32::try_from(timestamp.subsec_nanosecond()).ok()?,
        )
    }

    /// Python's `isoformat()` of the instant expressed in the zone:
    /// `YYYY-MM-DDTHH:MM:SS[.ffffff]+HH:MM`.
    pub(crate) fn isoformat(&self, instant: DateTime<Utc>) -> String {
        let (wall, offset) = self.wall_clock(instant);
        let micros: u32 = wall.nanosecond() / 1_000;
        let fraction: String = if micros == 0 {
            String::new()
        } else {
            format!(".{micros:06}")
        };
        format!(
            "{}{fraction}{}",
            wall.format("%Y-%m-%dT%H:%M:%S"),
            python_offset(offset)
        )
    }

    /// Python's `str()` of the instant expressed in the zone.
    pub(crate) fn python_str(&self, instant: DateTime<Utc>) -> String {
        self.isoformat(instant).replacen('T', " ", 1)
    }

    /// Python's `cell_view` of the instant expressed in the zone: the
    /// minute, the ISO tooltip and the offset label (`UTC` when zero).
    pub(crate) fn cell_view(&self, instant: DateTime<Utc>) -> CellView {
        let (wall, offset) = self.wall_clock(instant);
        let suffix: String = if offset == 0 {
            "UTC".to_owned()
        } else {
            python_offset(offset - offset % 60)
        };
        CellView {
            kind: "datetime",
            text: wall.format("%Y-%m-%d %H:%M").to_string(),
            title: Some(self.isoformat(instant)),
            state: None,
            suffix: Some(suffix),
        }
    }

    /// The value of a `datetime-local` input for `instant`: Python's
    /// `to_display_timezone(value, zone).isoformat()[:16]`.
    pub(crate) fn input_value(&self, instant: DateTime<Utc>) -> String {
        self.wall_clock(instant)
            .0
            .format("%Y-%m-%dT%H:%M")
            .to_string()
    }

    /// The day `instant` falls on in the zone.
    pub(crate) fn day_of(&self, instant: DateTime<Utc>) -> NaiveDate {
        self.wall_clock(instant).0.date()
    }
}

/// Python's `utcoffset` text in `str(datetime)`: `+HH:MM`, with `:SS` only
/// when the offset has seconds.
fn python_offset(offset: i32) -> String {
    let sign: char = if offset < 0 { '-' } else { '+' };
    let total: u32 = offset.unsigned_abs();
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if seconds == 0 {
        format!("{sign}{hours:02}:{minutes:02}")
    } else {
        format!("{sign}{hours:02}:{minutes:02}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_offsets() {
        assert_eq!(python_offset(0), "+00:00");
        assert_eq!(python_offset(-10_800), "-03:00");
        assert_eq!(python_offset(19_800), "+05:30");
        assert_eq!(python_offset(-2_670), "-00:44:30");
    }

    #[test]
    fn a_gap_moves_forward_and_a_fold_takes_the_first() {
        let zone: DisplayZone = DisplayZone::resolve("America/New_York").expect("zone");
        let gap: NaiveDateTime = NaiveDate::from_ymd_opt(2026, 3, 8)
            .and_then(|day| day.and_hms_opt(2, 30, 0))
            .expect("wall");
        assert_eq!(
            zone.instant_of(gap).map(|instant| instant.to_rfc3339()),
            Some("2026-03-08T07:30:00+00:00".to_owned())
        );
        let fold: NaiveDateTime = NaiveDate::from_ymd_opt(2026, 11, 1)
            .and_then(|day| day.and_hms_opt(1, 30, 0))
            .expect("wall");
        assert_eq!(
            zone.instant_of(fold).map(|instant| instant.to_rfc3339()),
            Some("2026-11-01T05:30:00+00:00".to_owned())
        );
    }
}
