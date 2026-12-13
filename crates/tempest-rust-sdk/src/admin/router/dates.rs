//! The list's date-range filters: Python's `_coerce_date_bound`,
//! `_date_shortcut_ranges` and `_date_shortcut_url`, plus the `daterange`
//! branch of `_resolve_filters_and_order` and `filter_specs`.

use chrono::{DateTime, Datelike, Days, NaiveDate, SecondsFormat, Utc};
use serde_json::{Value as Json, json};

use super::{AdminState, Incoming};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::ColumnKind;
use crate::admin::zone::DisplayZone;
use crate::db::Filters;
use crate::schemas::link_headers::urlencode;

/// Query parameters a shortcut drops: Python's `_NON_FILTER_PARAMS`.
const NON_FILTER_PARAMS: [&str; 3] = ["page", "flash", "flash_cat"];

/// The shortcut labels, in `_date_shortcut_ranges` order.
const SHORTCUTS: [&str; 5] = [
    "filter.shortcut.today",
    "filter.shortcut.last_7_days",
    "filter.shortcut.last_30_days",
    "filter.shortcut.this_month",
    "filter.shortcut.last_month",
];

/// The kind of a `list_filter` field filtered by date range: Python's
/// `_filter_kind(...) == "date"`, `None` for any other field.
pub(super) fn date_kind(admin: &AdminModel, field: &str) -> Option<ColumnKind> {
    admin
        .column(field)
        .filter(|column| column.foreign_key.is_none())
        .map(|column| column.kind)
        .filter(|kind| matches!(kind, ColumnKind::DateTime | ColumnKind::Date))
}

/// Python's `date.fromisoformat` on a `YYYY-MM-DD` input.
fn parse_day(raw: &str) -> Option<NaiveDate> {
    let bytes: &[u8] = raw.as_bytes();
    let shaped: bool = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit());
    shaped
        .then(|| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
        .flatten()
}

/// Python's `_coerce_date_bound`: a `datetime` column reads the day in
/// the admin's `display_timezone` (UTC without one) and returns its
/// midnight in UTC, the upper bound the next midnight (for an exclusive
/// `<`); a `date` column compares the day itself.
fn bound(raw: &str, kind: ColumnKind, end: bool, zone: Option<&DisplayZone>) -> Option<Json> {
    let day: NaiveDate = parse_day(raw)?;
    if kind != ColumnKind::DateTime {
        return Some(Json::from(day.to_string()));
    }
    let day: NaiveDate = if end {
        day.checked_add_days(Days::new(1))?
    } else {
        day
    };
    let wall = day.and_hms_opt(0, 0, 0)?;
    let midnight: DateTime<Utc> = match zone {
        Some(zone) => zone.instant_of(wall)?,
        None => wall.and_utc(),
    };
    Some(Json::from(
        midnight.to_rfc3339_opts(SecondsFormat::Secs, false),
    ))
}

/// The bounds of the date field `field` into `filters`, and the raw
/// values into `active`; an empty or malformed bound is skipped.
pub(super) fn resolve_bounds(
    admin: &AdminModel,
    field: &str,
    kind: ColumnKind,
    incoming: &Incoming,
    filters: &mut Filters,
    active: &mut Vec<(String, String)>,
) {
    let from_key: String = format!("filter_{field}_from");
    if let Some(raw) = incoming.query_param(&from_key)
        && let Some(value) = bound(raw, kind, false, admin.display_zone())
    {
        filters.insert(format!("{field}__gte"), value);
        active.push((from_key, raw.to_owned()));
    }
    let to_key: String = format!("filter_{field}_to");
    if let Some(raw) = incoming.query_param(&to_key)
        && let Some(value) = bound(raw, kind, true, admin.display_zone())
    {
        let lookup: &str = if kind == ColumnKind::DateTime {
            "lt"
        } else {
            "lte"
        };
        filters.insert(format!("{field}__{lookup}"), value);
        active.push((to_key, raw.to_owned()));
    }
}

/// Python's `_date_shortcut_ranges`: today, the last 7 and 30 days, this
/// month and last month, both ends inclusive.
fn shortcut_ranges(today: NaiveDate) -> Option<[(NaiveDate, NaiveDate); 5]> {
    let first_of_month: NaiveDate = today.with_day(1)?;
    let next_month: NaiveDate = first_of_month
        .checked_add_days(Days::new(32))?
        .with_day(1)?;
    let last_of_previous: NaiveDate = first_of_month.pred_opt()?;
    Some([
        (today, today),
        (today.checked_sub_days(Days::new(6))?, today),
        (today.checked_sub_days(Days::new(29))?, today),
        (first_of_month, next_month.pred_opt()?),
        (last_of_previous.with_day(1)?, last_of_previous),
    ])
}

/// Python's `_date_shortcut_url`: the list query with this field's bounds
/// replaced, paging and a pending flash dropped.
fn shortcut_url(incoming: &Incoming, field: &str, start: NaiveDate, end: NaiveDate) -> String {
    let (from_key, to_key) = (format!("filter_{field}_from"), format!("filter_{field}_to"));
    let mut kept: Vec<(String, String)> = incoming
        .query
        .iter()
        .filter(|(key, _)| {
            *key != from_key && *key != to_key && !NON_FILTER_PARAMS.contains(&key.as_str())
        })
        .cloned()
        .collect();
    kept.push((from_key, start.to_string()));
    kept.push((to_key, end.to_string()));
    format!("?{}", urlencode(&kept))
}

/// The `daterange` filter spec of `field`: two date inputs and the five
/// shortcuts, today read from the panel's clock in the admin's
/// `display_timezone`.
pub(super) fn date_spec<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    incoming: &Incoming,
    field: &str,
    label: &str,
) -> Json {
    let value_from: &str = incoming
        .query_param(&format!("filter_{field}_from"))
        .unwrap_or_default();
    let value_to: &str = incoming
        .query_param(&format!("filter_{field}_to"))
        .unwrap_or_default();
    let today: NaiveDate = admin
        .display_zone()
        .map_or_else(|| state.now().date_naive(), |zone| zone.day_of(state.now()));
    let shortcuts: Vec<Json> = shortcut_ranges(today)
        .map(|ranges| {
            SHORTCUTS
                .iter()
                .zip(ranges)
                .map(|(key, (start, end))| {
                    json!({
                        "label": state.text(key),
                        "url": shortcut_url(incoming, field, start, end),
                        "active": value_from == start.to_string() && value_to == end.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({
        "field": field,
        "label": label,
        "type": "daterange",
        "value_from": value_from,
        "value_to": value_to,
        "shortcuts": shortcuts,
    })
}
