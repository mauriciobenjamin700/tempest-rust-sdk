//! Series cards: one value per day (or per label) over time, drawn as a
//! line or as bars in an inline SVG. The port of
//! `tempest_fastapi_sdk.admin.series`.
//!
//! The geometry is computed here on a `0..100` box the SVG stretches to the
//! card width; the axis labels are HTML, at most [`MAX_TICKS`] of them.

use chrono::{Datelike as _, NaiveDate};
use serde_json::{Map, Value, json};

use super::metrics::MetricsConfigError;
use crate::python::{repr_float, repr_str};

/// Most axis labels a series card draws, so 90 points stay legible.
pub const MAX_TICKS: usize = 6;

/// Most points a line series marks with a dot; above it only the line.
pub const MARKER_LIMIT: usize = 31;

const PAD_X: f64 = 2.0;
const PAD_TOP: f64 = 6.0;
const PAD_BOTTOM: f64 = 2.0;
const BAR_FILL: f64 = 0.7;
const BAR_MAX_WIDTH: f64 = 8.0;

/// How a [`MetricSeries`] is drawn: Python's `MetricSeriesKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MetricSeriesKind {
    /// A line through the points (the default).
    #[default]
    Line,
    /// One bar per point.
    Bar,
}

impl MetricSeriesKind {
    /// The Python literal: `line` or `bar`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Line => "line",
            Self::Bar => "bar",
        }
    }
}

/// The label of one point: Python's `str | date`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeriesLabel {
    /// Shown as given.
    Text(String),
    /// Formatted for the site locale: `Nov 07` / `07/11` on the axis, the
    /// full date in the data table.
    Date(NaiveDate),
}

impl From<&str> for SeriesLabel {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for SeriesLabel {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<NaiveDate> for SeriesLabel {
    fn from(day: NaiveDate) -> Self {
        Self::Date(day)
    }
}

impl SeriesLabel {
    /// `(axis label, full label)`: Python's `_labels`.
    fn labels(&self, locale: &str) -> (String, String) {
        match self {
            Self::Text(text) => (text.clone(), text.clone()),
            Self::Date(day) => {
                let (short, full): (&str, &str) = if locale == "pt-BR" {
                    ("%d/%m", "%d/%m/%Y")
                } else {
                    ("%b %d", "%Y-%m-%d")
                };
                (day.format(short).to_string(), day.format(full).to_string())
            }
        }
    }

    fn repr(&self) -> String {
        match self {
            Self::Text(text) => repr_str(text),
            Self::Date(day) => {
                format!(
                    "datetime.date({}, {}, {})",
                    day.year(),
                    day.month(),
                    day.day()
                )
            }
        }
    }
}

/// Values over time, drawn as a line or as bars: Python's `MetricSeries`.
///
/// ```
/// use chrono::NaiveDate;
/// use tempest_rust_sdk::admin::{MetricSeries, MetricSeriesKind, SeriesLabel};
///
/// let first = NaiveDate::from_ymd_opt(2026, 1, 1).expect("date");
/// let series = MetricSeries::new(
///     vec![(SeriesLabel::from(first), 3.0), (SeriesLabel::from("later"), 5.0)],
///     MetricSeriesKind::Bar,
/// )
/// .expect("finite values");
/// assert_eq!(series.total(), 8.0);
/// assert_eq!(series.average(), Some(4.0));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct MetricSeries {
    /// `(label, value)` pairs in display order.
    pub points: Vec<(SeriesLabel, f64)>,
    /// Line or bars.
    pub kind: MetricSeriesKind,
    /// Unit shown after the total, the average and each value.
    pub unit: Option<String>,
    /// Whether the card heads with the sum of the values.
    pub show_total: bool,
    /// Whether the card heads with the mean of the values.
    pub show_average: bool,
}

impl MetricSeries {
    /// A series of `points` drawn as `kind`, with no unit, total or
    /// average.
    ///
    /// # Errors
    ///
    /// [`MetricsConfigError`] when a value is not finite: a `NaN` would
    /// draw no bar and say nothing about why.
    pub fn new(
        points: Vec<(SeriesLabel, f64)>,
        kind: MetricSeriesKind,
    ) -> Result<Self, MetricsConfigError> {
        if let Some((label, value)) = points.iter().find(|(_, value)| !value.is_finite()) {
            return Err(MetricsConfigError(format!(
                "MetricSeries point {} has a non-finite value {}",
                label.repr(),
                repr_float(*value)
            )));
        }
        Ok(Self {
            points,
            kind,
            unit: None,
            show_total: false,
            show_average: false,
        })
    }

    /// The same series with `unit`.
    #[must_use]
    pub fn with_unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }

    /// The same series heading with its total.
    #[must_use]
    pub const fn with_total(mut self) -> Self {
        self.show_total = true;
        self
    }

    /// The same series heading with its average.
    #[must_use]
    pub const fn with_average(mut self) -> Self {
        self.show_average = true;
        self
    }

    /// The sum of every value; `0.0` for an empty series.
    #[must_use]
    pub fn total(&self) -> f64 {
        self.points.iter().map(|(_, value)| *value).sum()
    }

    /// The mean of the values; `None` for an empty series.
    #[must_use]
    pub fn average(&self) -> Option<f64> {
        if self.points.is_empty() {
            return None;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a point count fits a float, as in Python"
        )]
        let count: f64 = self.points.len() as f64;
        Some(self.total() / count)
    }
}

/// Python's `round(value, 3)`: the correctly rounded decimal, read back.
fn round3(value: f64) -> f64 {
    format!("{value:.3}").parse::<f64>().unwrap_or(value)
}

/// The indices of the points that get an axis label: Python's
/// `tick_indices`.
///
/// Every point when there are at most `max_ticks`; otherwise evenly
/// spaced indices that always include the first and the last point.
///
/// ```
/// use tempest_rust_sdk::admin::tick_indices;
///
/// assert_eq!(tick_indices(4, 6), vec![0, 1, 2, 3]);
/// assert_eq!(tick_indices(35, 6), vec![0, 7, 14, 21, 28, 34]);
/// ```
#[must_use]
pub fn tick_indices(count: usize, max_ticks: usize) -> Vec<usize> {
    if count <= max_ticks {
        return (0..count).collect();
    }
    let step: usize = (count - 1).div_ceil(max_ticks.saturating_sub(1).max(1));
    let mut indices: Vec<usize> = (0..count).step_by(step).collect();
    let last: usize = count - 1;
    if let Some(tail) = indices.last_mut().filter(|tail| **tail != last) {
        if 2 * (last - *tail) < step {
            *tail = last;
        } else {
            indices.push(last);
        }
    }
    indices.truncate(max_ticks);
    indices
}

/// The vertical scale of a series: Python's `low`, `high` and `y_of`.
struct Scale {
    low: f64,
    high: f64,
}

impl Scale {
    fn of(values: &[f64]) -> Self {
        let low: f64 = values.iter().copied().fold(0.0, f64::min);
        let mut high: f64 = values.iter().copied().fold(0.0, f64::max);
        #[expect(clippy::float_cmp, reason = "Python compares the bounds exactly")]
        let flat: bool = high == low;
        if flat {
            high = low + 1.0;
        }
        Self { low, high }
    }

    /// The box `y` of `value`: `PAD_TOP` for the largest, growing down.
    fn y_of(&self, value: f64) -> f64 {
        let span_y: f64 = 100.0 - PAD_TOP - PAD_BOTTOM;
        round3(PAD_TOP + (self.high - value) / (self.high - self.low) * span_y)
    }
}

/// One point's template descriptor.
type Point = Map<String, Value>;

/// The point descriptors and their `(x, y)`: the loop of Python's
/// `series_view`.
fn series_points(
    data: &MetricSeries,
    locale: &str,
    scale: &Scale,
) -> (Vec<Point>, Vec<(f64, f64)>) {
    let count: usize = data.points.len();
    #[expect(
        clippy::cast_precision_loss,
        reason = "a point count fits a float, as in Python"
    )]
    let count_f: f64 = count as f64;
    let slot: f64 = if count > 0 { 100.0 / count_f } else { 100.0 };
    let span_x: f64 = 2.0f64.mul_add(-PAD_X, 100.0);
    let baseline: f64 = scale.y_of(0.0);
    let bar_width: f64 = (slot * BAR_FILL).min(BAR_MAX_WIDTH);
    let mut points: Vec<Point> = Vec::with_capacity(count);
    let mut coordinates: Vec<(f64, f64)> = Vec::with_capacity(count);
    for (index, (label, value)) in data.points.iter().enumerate() {
        let (short, full) = label.labels(locale);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a point index fits a float, as in Python"
        )]
        let index_f: f64 = index as f64;
        let x: f64 = if data.kind == MetricSeriesKind::Bar {
            round3((index_f + 0.5) * slot)
        } else if count == 1 {
            50.0
        } else {
            round3(PAD_X + index_f * span_x / (count_f - 1.0))
        };
        let y: f64 = scale.y_of(*value);
        let mut point: Map<String, Value> = Map::new();
        point.insert("label".to_owned(), Value::from(short));
        point.insert("full".to_owned(), Value::from(full));
        point.insert("value".to_owned(), Value::from(*value));
        point.insert("x".to_owned(), Value::from(x));
        point.insert("y".to_owned(), Value::from(y));
        if data.kind == MetricSeriesKind::Bar {
            point.insert("bar_x".to_owned(), Value::from(round3(x - bar_width / 2.0)));
            point.insert("bar_w".to_owned(), Value::from(round3(bar_width)));
            point.insert("bar_y".to_owned(), Value::from(y.min(baseline)));
            point.insert(
                "bar_h".to_owned(),
                Value::from(round3((baseline - y).abs())),
            );
        }
        points.push(point);
        coordinates.push((x, y));
    }
    (points, coordinates)
}

/// The axis labels: Python's `ticks`.
fn series_ticks(points: &[Map<String, Value>], coordinates: &[(f64, f64)]) -> Vec<Value> {
    tick_indices(coordinates.len(), MAX_TICKS)
        .into_iter()
        .map(|index| {
            let x: f64 = coordinates[index].0;
            let align: &str = if x < 10.0 {
                "start"
            } else if x > 90.0 {
                "end"
            } else {
                "middle"
            };
            json!({"label": points[index]["label"], "x": x, "align": align})
        })
        .collect()
}

/// The SVG `line` and `area` path data.
fn series_paths(coordinates: &[(f64, f64)], baseline: f64) -> (String, String) {
    let line: String = coordinates
        .iter()
        .enumerate()
        .map(|(position, (x, y))| {
            format!(
                "{}{} {}",
                if position == 0 { "M" } else { "L" },
                repr_float(*x),
                repr_float(*y)
            )
        })
        .collect::<Vec<String>>()
        .join(" ");
    let area: String = match (coordinates.first(), coordinates.last()) {
        (Some(first), Some(last)) if coordinates.len() > 1 => format!(
            "{line} L{} {} L{} {} Z",
            repr_float(last.0),
            repr_float(baseline),
            repr_float(first.0),
            repr_float(baseline)
        ),
        _ => String::new(),
    };
    (line, area)
}

/// The template descriptor of a series card: Python's `series_view`.
///
/// Coordinates live on a `0..100` box in both axes. A bar fills 70% of its
/// slot, capped at 8 units, so one or two points do not paint a wall.
#[must_use]
pub fn series_view(data: &MetricSeries, locale: &str) -> Map<String, Value> {
    let values: Vec<f64> = data.points.iter().map(|(_, value)| *value).collect();
    let count: usize = values.len();
    let scale: Scale = Scale::of(&values);
    let baseline: f64 = scale.y_of(0.0);
    let (points, coordinates) = series_points(data, locale, &scale);
    let ticks: Vec<Value> = series_ticks(&points, &coordinates);
    let (line, area) = series_paths(&coordinates, baseline);
    let minimum: Option<f64> = values.iter().copied().reduce(f64::min);
    let maximum: Option<f64> = values.iter().copied().reduce(f64::max);
    let optional = |value: Option<f64>| value.map_or(Value::Null, Value::from);
    let entries: [(&str, Value); 15] = [
        ("kind", Value::from("series")),
        ("chart", Value::from(data.kind.as_str())),
        ("unit", data.unit.clone().map_or(Value::Null, Value::from)),
        ("count", Value::from(count)),
        ("total", optional(data.show_total.then(|| data.total()))),
        (
            "average",
            optional(data.average().filter(|_| data.show_average)),
        ),
        ("min", optional(minimum)),
        ("max", optional(maximum)),
        (
            "points",
            Value::from(
                points
                    .into_iter()
                    .map(Value::Object)
                    .collect::<Vec<Value>>(),
            ),
        ),
        ("ticks", Value::from(ticks)),
        ("baseline", Value::from(baseline)),
        (
            "max_y",
            Value::from(maximum.map_or(baseline, |value| scale.y_of(value))),
        ),
        ("line", Value::from(line)),
        ("area", Value::from(area)),
        (
            "markers",
            Value::from(data.kind == MetricSeriesKind::Line && count <= MARKER_LIMIT),
        ),
    ];
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}
