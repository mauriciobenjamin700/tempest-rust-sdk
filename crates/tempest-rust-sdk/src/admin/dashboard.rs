//! Business-metric cards for the dashboard: value, trend, partition and
//! series cards computed from the application's own data. The port of
//! `tempest_fastapi_sdk.admin.dashboard`.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use serde_json::{Map, Value};

use super::series::{MetricSeries, series_view};
use super::value::AdminValue;
use crate::exceptions::AppError;

/// A single headline number: Python's `MetricValue`.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricValue {
    /// The value to show: a number or a preformatted string.
    pub value: AdminValue,
    /// Unit suffix (`orders`, `BRL`).
    pub unit: Option<String>,
}

impl MetricValue {
    /// `value` with no unit.
    ///
    /// ```
    /// use tempest_rust_sdk::admin::{AdminValue, MetricValue};
    ///
    /// let card = MetricValue::new(AdminValue::Int(42)).with_unit("orders");
    /// assert_eq!(card.unit.as_deref(), Some("orders"));
    /// ```
    #[must_use]
    pub const fn new(value: AdminValue) -> Self {
        Self { value, unit: None }
    }

    /// The same value with `unit`.
    #[must_use]
    pub fn with_unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }
}

/// A number compared against a previous period: Python's `MetricTrend`.
///
/// ```
/// use tempest_rust_sdk::admin::MetricTrend;
///
/// let trend = MetricTrend::new(12.0, 10.0);
/// assert_eq!(trend.delta(), 2.0);
/// assert_eq!(trend.pct(), Some(20.0));
/// assert_eq!(trend.direction(), "up");
/// assert_eq!(MetricTrend::new(1.0, 0.0).pct(), None);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct MetricTrend {
    /// The current value.
    pub value: f64,
    /// The value for the comparison period.
    pub previous: f64,
    /// Unit suffix.
    pub unit: Option<String>,
}

impl MetricTrend {
    /// `value` against `previous`, with no unit.
    #[must_use]
    pub const fn new(value: f64, previous: f64) -> Self {
        Self {
            value,
            previous,
            unit: None,
        }
    }

    /// The same trend with `unit`.
    #[must_use]
    pub fn with_unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }

    /// `value - previous`.
    #[must_use]
    pub fn delta(&self) -> f64 {
        self.value - self.previous
    }

    /// The percentage change; `None` when `previous` is zero.
    #[must_use]
    pub fn pct(&self) -> Option<f64> {
        if self.previous == 0.0 {
            return None;
        }
        Some((self.value - self.previous) / self.previous * 100.0)
    }

    /// `up`, `down` or `flat`.
    #[must_use]
    pub fn direction(&self) -> &'static str {
        if self.value > self.previous {
            "up"
        } else if self.value < self.previous {
            "down"
        } else {
            "flat"
        }
    }
}

/// A total split across labeled segments: Python's `MetricPartition`.
///
/// ```
/// use tempest_rust_sdk::admin::MetricPartition;
///
/// let plans = MetricPartition::new(vec![("Free".to_owned(), 3.0), ("Pro".to_owned(), 1.0)]);
/// assert_eq!(plans.total(), 4.0);
/// ```
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MetricPartition {
    /// `(label, value)` pairs.
    pub segments: Vec<(String, f64)>,
}

impl MetricPartition {
    /// A partition of `segments`.
    #[must_use]
    pub const fn new(segments: Vec<(String, f64)>) -> Self {
        Self { segments }
    }

    /// The sum of every segment value.
    #[must_use]
    pub fn total(&self) -> f64 {
        self.segments.iter().map(|(_, value)| *value).sum()
    }
}

/// What a card computes: Python's `CardData`.
#[derive(Debug, Clone, PartialEq)]
pub enum CardData {
    /// A headline number.
    Value(MetricValue),
    /// A number against a previous period.
    Trend(MetricTrend),
    /// A total split across segments.
    Partition(MetricPartition),
    /// Values over time.
    Series(MetricSeries),
}

impl From<MetricValue> for CardData {
    fn from(data: MetricValue) -> Self {
        Self::Value(data)
    }
}

impl From<MetricTrend> for CardData {
    fn from(data: MetricTrend) -> Self {
        Self::Trend(data)
    }
}

impl From<MetricPartition> for CardData {
    fn from(data: MetricPartition) -> Self {
        Self::Partition(data)
    }
}

impl From<MetricSeries> for CardData {
    fn from(data: MetricSeries) -> Self {
        Self::Series(data)
    }
}

/// The future a [`CardCompute`] returns.
pub type CardFuture = Pin<Box<dyn Future<Output = Result<CardData, AppError>> + Send>>;

/// The async function computing one card from the database: Python's
/// `CardCompute`.
pub type CardCompute = Arc<dyn Fn(DatabaseConnection) -> CardFuture + Send + Sync>;

/// A dashboard business-metric card: Python's `MetricCard`.
///
/// A card whose `compute` fails is left off the dashboard, with the error
/// in the log, so one broken metric never blanks the page.
///
/// ```
/// use tempest_rust_sdk::admin::{AdminValue, MetricCard, MetricValue};
///
/// let card = MetricCard::new("Orders today", |_db| async {
///     Ok(MetricValue::new(AdminValue::Int(7)).with_unit("orders").into())
/// })
/// .with_help_text("Since midnight");
/// assert_eq!(card.label, "Orders today");
/// ```
#[derive(Clone)]
pub struct MetricCard {
    /// The card heading.
    pub label: String,
    /// Computes the card.
    pub compute: CardCompute,
    /// Sub-label shown under the value.
    pub help_text: Option<String>,
}

impl fmt::Debug for MetricCard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MetricCard")
            .field("label", &self.label)
            .field("help_text", &self.help_text)
            .finish_non_exhaustive()
    }
}

impl MetricCard {
    /// A card titled `label` computed by `compute`.
    pub fn new<F, Fut>(label: impl Into<String>, compute: F) -> Self
    where
        F: Fn(DatabaseConnection) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<CardData, AppError>> + Send + 'static,
    {
        Self {
            label: label.into(),
            compute: Arc::new(move |db: DatabaseConnection| -> CardFuture {
                Box::pin(compute(db))
            }),
            help_text: None,
        }
    }

    /// The same card with `help_text` under the value.
    #[must_use]
    pub fn with_help_text(mut self, help_text: impl Into<String>) -> Self {
        self.help_text = Some(help_text.into());
        self
    }
}

/// The template discriminator of a card: Python's `card_kind`.
#[must_use]
pub const fn card_kind(data: &CardData) -> &'static str {
    match data {
        CardData::Value(_) => "value",
        CardData::Trend(_) => "trend",
        CardData::Partition(_) => "partition",
        CardData::Series(_) => "series",
    }
}

/// A metric value as the template reads it.
fn scalar_json(value: &AdminValue) -> Value {
    match value {
        AdminValue::None => Value::Null,
        AdminValue::Bool(flag) => Value::from(*flag),
        AdminValue::Int(number) => Value::from(*number),
        AdminValue::Float(number) => Value::from(*number),
        AdminValue::Text(text) => Value::from(text.clone()),
        other => Value::from(other.python_str()),
    }
}

fn unit_json(unit: Option<&String>) -> Value {
    unit.map_or(Value::Null, |unit| Value::from(unit.clone()))
}

/// The template descriptor of one computed card: Python's `card_entry`,
/// shared by the dashboard and the indicator areas.
///
/// ```
/// use tempest_rust_sdk::admin::{CardData, MetricTrend, card_entry};
///
/// let entry = card_entry("Revenue", None, &CardData::Trend(MetricTrend::new(12.0, 10.0)), "en");
/// assert_eq!(entry["kind"], "trend");
/// assert_eq!(entry["direction"], "up");
/// ```
#[must_use]
pub fn card_entry(
    label: &str,
    help_text: Option<&str>,
    data: &CardData,
    locale: &str,
) -> Map<String, Value> {
    let mut entry: Map<String, Value> = Map::new();
    entry.insert("label".to_owned(), Value::from(label));
    entry.insert(
        "help".to_owned(),
        help_text.map_or(Value::Null, Value::from),
    );
    match data {
        CardData::Series(series) => entry.extend(series_view(series, locale)),
        CardData::Trend(trend) => {
            entry.insert("kind".to_owned(), Value::from("trend"));
            entry.insert("value".to_owned(), Value::from(trend.value));
            entry.insert("previous".to_owned(), Value::from(trend.previous));
            entry.insert("unit".to_owned(), unit_json(trend.unit.as_ref()));
            entry.insert("delta".to_owned(), Value::from(trend.delta()));
            entry.insert(
                "pct".to_owned(),
                trend.pct().map_or(Value::Null, Value::from),
            );
            entry.insert("direction".to_owned(), Value::from(trend.direction()));
        }
        CardData::Partition(partition) => {
            let total: f64 = partition.total();
            let segments: Vec<Value> = partition
                .segments
                .iter()
                .map(|(label, value)| {
                    let pct: f64 = if total == 0.0 {
                        0.0
                    } else {
                        value / total * 100.0
                    };
                    serde_json::json!({"label": label, "value": value, "pct": pct})
                })
                .collect();
            entry.insert("kind".to_owned(), Value::from("partition"));
            entry.insert("total".to_owned(), Value::from(total));
            entry.insert("segments".to_owned(), Value::from(segments));
        }
        CardData::Value(value) => {
            entry.insert("kind".to_owned(), Value::from("value"));
            entry.insert("value".to_owned(), scalar_json(&value.value));
            entry.insert("unit".to_owned(), unit_json(value.unit.as_ref()));
        }
    }
    entry
}
