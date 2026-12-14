//! Indicator areas: a page of cards, one per field, collected by the
//! application's own service. The port of
//! `tempest_fastapi_sdk.admin.metrics` and `admin.metrics_page`.
//!
//! A [`MetricCard`](super::MetricCard) computes one number from the
//! database. A [`MetricsArea`] is the other shape: the service already
//! knows how to collect the indicators and returns them as one record, one
//! entry per declared [`MetricField`]. With a [`DateRangeFilter`] the page
//! draws a from/to form in the site's `display_timezone` and hands the
//! chosen [`DateRange`] to the provider.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{Duration, NaiveDate};
use indexmap::IndexMap;
use sea_orm::DatabaseConnection;
use serde_json::{Map, Value, json};

use super::dashboard::{CardData, MetricPartition, MetricTrend, MetricValue, card_entry};
use super::forms::python_date;
use super::series::MetricSeries;
use super::value::AdminValue;
use crate::exceptions::AppError;
use crate::python::{repr_str, strip};

/// A metrics option refused at construction: Python's `ValueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricsConfigError(pub String);

impl fmt::Display for MetricsConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for MetricsConfigError {}

/// The band a numeric indicator falls in: Python's `MetricLevelEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricLevel {
    /// Healthy.
    Green,
    /// Watch it.
    Yellow,
    /// Act on it.
    Red,
}

impl MetricLevel {
    /// The Python enum value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Red => "red",
        }
    }
}

/// Green / yellow / red bands for one numeric indicator: Python's
/// `Threshold`. Both limits are inclusive on the better side.
///
/// ```
/// use tempest_rust_sdk::admin::{MetricLevel, Threshold};
///
/// let rides = Threshold::new(100.0, 40.0, false).expect("ordered");
/// assert_eq!(rides.level(120.0), MetricLevel::Green);
/// assert_eq!(rides.level(40.0), MetricLevel::Yellow);
/// let wait = Threshold::new(5.0, 10.0, true).expect("ordered");
/// assert_eq!(wait.level(11.0), MetricLevel::Red);
/// assert!(Threshold::new(1.0, 2.0, false).is_err());
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Threshold {
    /// The limit of the green band.
    pub green: f64,
    /// The limit of the yellow band.
    pub yellow: f64,
    /// Whether smaller values are healthier.
    pub lower_is_better: bool,
}

impl Threshold {
    /// Bands `green` and `yellow`.
    ///
    /// # Errors
    ///
    /// [`MetricsConfigError`] when the limits are in the wrong order for
    /// the direction, which would leave the yellow band empty or inverted.
    pub fn new(green: f64, yellow: f64, lower_is_better: bool) -> Result<Self, MetricsConfigError> {
        if lower_is_better && green > yellow {
            return Err(MetricsConfigError(format!(
                "Threshold(lower_is_better=True) needs green <= yellow, got green={} yellow={}",
                number_text(green),
                number_text(yellow)
            )));
        }
        if !lower_is_better && green < yellow {
            return Err(MetricsConfigError(format!(
                "Threshold needs green >= yellow when higher is better, got green={} yellow={}",
                number_text(green),
                number_text(yellow)
            )));
        }
        Ok(Self {
            green,
            yellow,
            lower_is_better,
        })
    }

    /// The band `value` falls in.
    #[must_use]
    pub fn level(&self, value: f64) -> MetricLevel {
        let (green, yellow): (bool, bool) = if self.lower_is_better {
            (value <= self.green, value <= self.yellow)
        } else {
            (value >= self.green, value >= self.yellow)
        };
        if green {
            MetricLevel::Green
        } else if yellow {
            MetricLevel::Yellow
        } else {
            MetricLevel::Red
        }
    }
}

/// A float as Python's f-string prints it.
fn number_text(value: f64) -> String {
    crate::python::repr_float(value)
}

/// Why a requested period was refused: Python's `DateRangeProblemEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateRangeProblem {
    /// A value that is not `YYYY-MM-DD`.
    InvalidDate,
    /// `end` precedes `start`.
    EndBeforeStart,
    /// The period exceeds `max_days`.
    TooLong,
}

impl DateRangeProblem {
    /// The Python enum value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidDate => "invalid_date",
            Self::EndBeforeStart => "end_before_start",
            Self::TooLong => "too_long",
        }
    }
}

/// A period the [`DateRangeFilter`] refuses: Python's `DateRangeError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRangeError {
    /// What is wrong with the period.
    pub problem: DateRangeProblem,
    /// The longest period the filter accepts.
    pub max_days: u32,
}

impl fmt::Display for DateRangeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid date range: {} (max {} days)",
            self.problem.as_str(),
            self.max_days
        )
    }
}

impl std::error::Error for DateRangeError {}

/// An inclusive period of whole days: Python's `DateRange`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRange {
    /// The first day.
    pub start: NaiveDate,
    /// The last day, included.
    pub end: NaiveDate,
}

impl DateRange {
    /// How many days the period covers: `end - start + 1`.
    #[must_use]
    pub fn days(&self) -> i64 {
        (self.end - self.start).num_days() + 1
    }
}

/// A from/to period for a [`MetricsArea`]: Python's `DateRangeFilter`.
///
/// Without `?start=` / `?end=` the period is the last `default_days` days
/// ending today, in the site's `display_timezone` (UTC when unset).
///
/// ```
/// use chrono::NaiveDate;
/// use tempest_rust_sdk::admin::{DateRangeFilter, DateRangeProblem};
///
/// let filter = DateRangeFilter::new(7, 90).expect("valid lengths");
/// let today = NaiveDate::from_ymd_opt(2026, 1, 10).expect("date");
/// let period = filter.resolve(None, None, today).expect("default period");
/// assert_eq!(period.start.to_string(), "2026-01-04");
/// assert_eq!(period.days(), 7);
/// let error = filter.resolve(Some("2026-01-05"), Some("2026-01-01"), today).expect_err("reversed");
/// assert_eq!(error.problem, DateRangeProblem::EndBeforeStart);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateRangeFilter {
    /// Length of the period shown on first open, today included.
    pub default_days: u32,
    /// The longest period accepted, both ends included.
    pub max_days: u32,
}

impl Default for DateRangeFilter {
    fn default() -> Self {
        Self {
            default_days: 7,
            max_days: 90,
        }
    }
}

impl DateRangeFilter {
    /// A filter opening on `default_days` and accepting up to `max_days`.
    ///
    /// # Errors
    ///
    /// [`MetricsConfigError`] when `default_days` is 0 or above
    /// `max_days`.
    pub fn new(default_days: u32, max_days: u32) -> Result<Self, MetricsConfigError> {
        if default_days < 1 {
            return Err(MetricsConfigError(format!(
                "DateRangeFilter default_days must be >= 1, got {default_days}"
            )));
        }
        if max_days < default_days {
            return Err(MetricsConfigError(format!(
                "DateRangeFilter max_days ({max_days}) must be >= default_days ({default_days})"
            )));
        }
        Ok(Self {
            default_days,
            max_days,
        })
    }

    /// The validated period of the `?start=` / `?end=` values: Python's
    /// `resolve`. An empty value counts as absent.
    ///
    /// # Errors
    ///
    /// [`DateRangeError`] with `InvalidDate`, `EndBeforeStart` or
    /// `TooLong`.
    pub fn resolve(
        &self,
        start: Option<&str>,
        end: Option<&str>,
        today: NaiveDate,
    ) -> Result<DateRange, DateRangeError> {
        let refuse = |problem: DateRangeProblem| DateRangeError {
            problem,
            max_days: self.max_days,
        };
        let first: Option<NaiveDate> =
            parse_day(start).map_err(|()| refuse(DateRangeProblem::InvalidDate))?;
        let last: Option<NaiveDate> =
            parse_day(end).map_err(|()| refuse(DateRangeProblem::InvalidDate))?;
        let last: NaiveDate = last.unwrap_or(today);
        let first: NaiveDate =
            first.unwrap_or_else(|| last - Duration::days(i64::from(self.default_days) - 1));
        let period: DateRange = DateRange {
            start: first,
            end: last,
        };
        if last < first {
            return Err(refuse(DateRangeProblem::EndBeforeStart));
        }
        if period.days() > i64::from(self.max_days) {
            return Err(refuse(DateRangeProblem::TooLong));
        }
        Ok(period)
    }
}

/// One `YYYY-MM-DD` query value: Python's `_parse_day`.
fn parse_day(raw: Option<&str>) -> Result<Option<NaiveDate>, ()> {
    let Some(text) = raw.map(strip).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    python_date(text).map(Some).ok_or(())
}

/// One indicator of a [`MetricsArea`]: a field of Python's schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricField {
    /// The key the provider's record uses.
    pub name: String,
    /// The card label; the name when `None`.
    pub title: Option<String>,
    /// The line under the value.
    pub description: Option<String>,
}

impl MetricField {
    /// A field `name` with no title or description.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            title: None,
            description: None,
        }
    }

    /// The same field labeled `title`.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// The same field with `description` under the value.
    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// The value of one indicator: a plain scalar, shown as a value card with
/// the area's unit, or a card of its own.
#[derive(Debug, Clone, PartialEq)]
pub enum MetricFieldValue {
    /// A number or text, rendered as a value card.
    Scalar(AdminValue),
    /// A value, trend, partition or series card.
    Card(CardData),
}

impl From<AdminValue> for MetricFieldValue {
    fn from(value: AdminValue) -> Self {
        Self::Scalar(value)
    }
}

impl From<i64> for MetricFieldValue {
    fn from(value: i64) -> Self {
        Self::Scalar(AdminValue::Int(value))
    }
}

impl From<f64> for MetricFieldValue {
    fn from(value: f64) -> Self {
        Self::Scalar(AdminValue::Float(value))
    }
}

impl From<&str> for MetricFieldValue {
    fn from(value: &str) -> Self {
        Self::Scalar(AdminValue::Text(value.to_owned()))
    }
}

impl From<CardData> for MetricFieldValue {
    fn from(value: CardData) -> Self {
        Self::Card(value)
    }
}

impl From<MetricValue> for MetricFieldValue {
    fn from(value: MetricValue) -> Self {
        Self::Card(value.into())
    }
}

impl From<MetricTrend> for MetricFieldValue {
    fn from(value: MetricTrend) -> Self {
        Self::Card(value.into())
    }
}

impl From<MetricPartition> for MetricFieldValue {
    fn from(value: MetricPartition) -> Self {
        Self::Card(value.into())
    }
}

impl From<MetricSeries> for MetricFieldValue {
    fn from(value: MetricSeries) -> Self {
        Self::Card(value.into())
    }
}

/// What a provider returns: field name to value.
pub type MetricsRecord = HashMap<String, MetricFieldValue>;

/// The future a [`MetricsProvider`] returns.
pub type MetricsFuture = Pin<Box<dyn Future<Output = Result<MetricsRecord, AppError>> + Send>>;

/// Collects an area's indicators from the database and, with a
/// [`DateRangeFilter`], the chosen period: Python's `provider` and
/// `method` in one function.
pub type MetricsProvider =
    Arc<dyn Fn(DatabaseConnection, Option<DateRange>) -> MetricsFuture + Send + Sync>;

/// The options of [`MetricsArea::new`]: Python's keyword arguments.
#[derive(Debug, Clone, Default)]
pub struct MetricsAreaOptions {
    /// Field name to bands; applies to a number or to a trend's value.
    pub thresholds: IndexMap<String, Threshold>,
    /// Field name to the unit shown after a plain number.
    pub units: IndexMap<String, String>,
    /// When set, the page draws a from/to form and the provider receives
    /// the chosen period.
    pub date_range: Option<DateRangeFilter>,
}

/// A page of indicators, one card per field: Python's `MetricsArea`.
///
/// ```
/// use tempest_rust_sdk::admin::{
///     MetricField, MetricsArea, MetricsAreaOptions, MetricsRecord, Threshold,
/// };
///
/// let area = MetricsArea::new(
///     "Rides",
///     vec![MetricField::new("rides_created").with_title("Rides created")],
///     |_db, _period| async {
///         Ok(MetricsRecord::from([("rides_created".to_owned(), 42_i64.into())]))
///     },
///     MetricsAreaOptions {
///         thresholds: [("rides_created".to_owned(), Threshold::new(100.0, 40.0, false).expect("ordered"))]
///             .into_iter()
///             .collect(),
///         ..MetricsAreaOptions::default()
///     },
/// )
/// .expect("valid area");
/// assert_eq!(area.slug, "rides");
/// ```
#[derive(Clone)]
pub struct MetricsArea {
    /// The page heading and the sidebar label.
    pub title: String,
    /// The indicators, in card order.
    pub fields: Vec<MetricField>,
    /// Collects the indicators.
    pub provider: MetricsProvider,
    /// Bands per field.
    pub thresholds: IndexMap<String, Threshold>,
    /// Unit per field.
    pub units: IndexMap<String, String>,
    /// The period filter, if any.
    pub date_range: Option<DateRangeFilter>,
    /// The URL segment, derived from the title.
    pub slug: String,
}

impl fmt::Debug for MetricsArea {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MetricsArea")
            .field("title", &self.title)
            .field("slug", &self.slug)
            .field("fields", &self.fields)
            .finish_non_exhaustive()
    }
}

/// The URL slug of an area title: Python's `_slugify`.
fn slugify(title: &str) -> String {
    let mut slug: String = String::new();
    let mut pending: bool = false;
    for character in title.to_lowercase().chars() {
        if character.is_ascii_lowercase() || character.is_ascii_digit() {
            if pending && !slug.is_empty() {
                slug.push('-');
            }
            pending = false;
            slug.push(character);
        } else {
            pending = true;
        }
    }
    slug
}

/// A Python list of strings as `repr` prints it.
fn repr_list<'a>(names: impl IntoIterator<Item = &'a String>) -> String {
    let items: Vec<String> = names.into_iter().map(|name| repr_str(name)).collect();
    format!("[{}]", items.join(", "))
}

impl MetricsArea {
    /// An area titled `title` showing `fields`, collected by `provider`.
    ///
    /// # Errors
    ///
    /// [`MetricsConfigError`] when the title has no letter or digit to
    /// build a slug, or `thresholds` / `units` name a field `fields` does
    /// not declare: a typo there would otherwise leave the card uncoloured
    /// in silence.
    pub fn new<F, Fut>(
        title: impl Into<String>,
        fields: Vec<MetricField>,
        provider: F,
        options: MetricsAreaOptions,
    ) -> Result<Self, MetricsConfigError>
    where
        F: Fn(DatabaseConnection, Option<DateRange>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<MetricsRecord, AppError>> + Send + 'static,
    {
        let title: String = title.into();
        let slug: String = slugify(&title);
        if slug.is_empty() {
            return Err(MetricsConfigError(format!(
                "MetricsArea title {} has no letter or digit",
                repr_str(&title)
            )));
        }
        let mut known: Vec<&String> = fields.iter().map(|field| &field.name).collect();
        known.sort();
        for (option, names) in [
            (
                "thresholds",
                options.thresholds.keys().collect::<Vec<&String>>(),
            ),
            ("units", options.units.keys().collect::<Vec<&String>>()),
        ] {
            let mut unknown: Vec<&String> = names
                .into_iter()
                .filter(|name| !known.contains(name))
                .collect();
            unknown.sort();
            unknown.dedup();
            if !unknown.is_empty() {
                return Err(MetricsConfigError(format!(
                    "MetricsArea {}: {option} name {} not in fields {}",
                    repr_str(&title),
                    repr_list(unknown),
                    repr_list(known.iter().copied())
                )));
            }
        }
        Ok(Self {
            title,
            fields,
            provider: Arc::new(
                move |db: DatabaseConnection, period: Option<DateRange>| -> MetricsFuture {
                    Box::pin(provider(db, period))
                },
            ),
            thresholds: options.thresholds,
            units: options.units,
            date_range: options.date_range,
            slug,
        })
    }

    /// Run the provider: Python's `collect`.
    ///
    /// # Errors
    ///
    /// The provider's error, or an internal error naming the first
    /// declared field the record lacks (Python's `TypeError` for a method
    /// returning another schema).
    pub async fn collect(
        &self,
        db: DatabaseConnection,
        period: Option<DateRange>,
    ) -> Result<MetricsRecord, AppError> {
        let record: MetricsRecord = (self.provider)(db, period).await?;
        if let Some(missing) = self
            .fields
            .iter()
            .find(|field| !record.contains_key(&field.name))
        {
            return Err(AppError {
                message: format!(
                    "MetricsArea {} provider returned no {}",
                    repr_str(&self.title),
                    repr_str(&missing.name)
                ),
                ..AppError::default()
            });
        }
        Ok(record)
    }

    /// The card data of a record, in field order: Python's `cards`, as
    /// `(label, help, data, level)`.
    #[must_use]
    pub fn cards(
        &self,
        record: &MetricsRecord,
    ) -> Vec<(String, Option<String>, CardData, Option<MetricLevel>)> {
        self.fields
            .iter()
            .filter_map(|field| {
                let data: CardData = match record.get(&field.name)? {
                    MetricFieldValue::Card(card) => card.clone(),
                    MetricFieldValue::Scalar(value) => CardData::Value(MetricValue {
                        value: value.clone(),
                        unit: self.units.get(&field.name).cloned(),
                    }),
                };
                let current: Option<f64> = match &data {
                    CardData::Value(MetricValue {
                        value: AdminValue::Int(number),
                        ..
                    }) => {
                        #[expect(clippy::cast_precision_loss, reason = "Python's float(value)")]
                        let number: f64 = *number as f64;
                        Some(number)
                    }
                    CardData::Value(MetricValue {
                        value: AdminValue::Float(number),
                        ..
                    }) => Some(*number),
                    CardData::Trend(trend) => Some(trend.value),
                    _ => None,
                };
                let level: Option<MetricLevel> = self
                    .thresholds
                    .get(&field.name)
                    .zip(current)
                    .map(|(threshold, value)| threshold.level(value));
                let label: String = field
                    .title
                    .clone()
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| field.name.clone());
                Some((label, field.description.clone(), data, level))
            })
            .collect()
    }
}

/// What the indicator area route renders: Python's `MetricsPage`.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsPage {
    /// Template variables: `area`, `cards`, `failed`, `period`,
    /// `period_error` and `max_days`.
    pub context: Map<String, Value>,
    /// `400` for a refused period, `200` otherwise.
    pub status_code: u16,
}

/// Validate the period, collect the indicators and build the page:
/// Python's `build_metrics_page`.
///
/// A refused period renders the form with the submitted values and the
/// error, without calling the provider, and answers `400`. A provider that
/// fails renders the error banner with the error in the log, so one broken
/// service never turns the panel into a 500.
pub async fn build_metrics_page(
    area: &MetricsArea,
    db: DatabaseConnection,
    start: Option<&str>,
    end: Option<&str>,
    today: NaiveDate,
    locale: &str,
) -> MetricsPage {
    let mut page: MetricsPage = MetricsPage {
        context: Map::from_iter([
            (
                "area".to_owned(),
                json!({"title": area.title, "slug": area.slug}),
            ),
            ("cards".to_owned(), json!([])),
            ("failed".to_owned(), Value::from(false)),
            ("period".to_owned(), Value::Null),
            ("period_error".to_owned(), Value::Null),
            (
                "max_days".to_owned(),
                area.date_range
                    .map_or(Value::Null, |filter| Value::from(filter.max_days)),
            ),
        ]),
        status_code: 200,
    };
    let mut period: Option<DateRange> = None;
    if let Some(filter) = area.date_range {
        match filter.resolve(start, end, today) {
            Ok(resolved) => {
                page.context.insert(
                    "period".to_owned(),
                    json!({"start": resolved.start.to_string(), "end": resolved.end.to_string()}),
                );
                period = Some(resolved);
            }
            Err(error) => {
                page.context.insert(
                    "period".to_owned(),
                    json!({"start": start.unwrap_or_default(), "end": end.unwrap_or_default()}),
                );
                page.context.insert(
                    "period_error".to_owned(),
                    Value::from(error.problem.as_str()),
                );
                page.status_code = 400;
                return page;
            }
        }
    }
    let record: MetricsRecord = match area.collect(db, period).await {
        Ok(record) => record,
        Err(error) => {
            tracing::error!(area = %area.title, message = %error.message, "admin metrics area failed to collect; rendering the error");
            page.context.insert("failed".to_owned(), Value::from(true));
            return page;
        }
    };
    let cards: Vec<Value> = area
        .cards(&record)
        .into_iter()
        .map(|(label, help, data, level)| {
            let mut entry: Map<String, Value> = card_entry(&label, help.as_deref(), &data, locale);
            entry.insert(
                "level".to_owned(),
                level.map_or(Value::Null, |level| Value::from(level.as_str())),
            );
            Value::Object(entry)
        })
        .collect();
    page.context.insert("cards".to_owned(), Value::from(cards));
    page
}
