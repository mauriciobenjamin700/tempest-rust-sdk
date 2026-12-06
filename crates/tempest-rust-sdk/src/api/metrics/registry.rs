//! The metric registry and the three metric types: a port of the slice of
//! `prometheus_client` the SDK exposes.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use indexmap::IndexMap;

use super::exposition::{float_to_go_string, render_family};
use crate::core::Clock;
use crate::python::repr_str;

/// `prometheus_client`'s `Histogram.DEFAULT_BUCKETS`, the buckets of
/// [`BusinessMetrics::histogram`](super::BusinessMetrics::histogram) when
/// none are given.
///
/// Ported from `prometheus_client`'s `Histogram.DEFAULT_BUCKETS`.
pub const DEFAULT_BUCKETS: [f64; 15] = [
    0.005,
    0.01,
    0.025,
    0.05,
    0.075,
    0.1,
    0.25,
    0.5,
    0.75,
    1.0,
    2.5,
    5.0,
    7.5,
    10.0,
    f64::INFINITY,
];

/// A metric was declared or used the way `prometheus_client` refuses with
/// a `ValueError`; the message is Python's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricError {
    message: String,
}

impl MetricError {
    pub(super) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for MetricError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MetricError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MetricKind {
    Counter,
    Gauge,
    Histogram,
}

impl MetricKind {
    pub(super) const fn type_name(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Gauge => "gauge",
            Self::Histogram => "histogram",
        }
    }

    const fn suffixes(self) -> &'static [&'static str] {
        match self {
            Self::Counter => &["_total", "_created"],
            Self::Gauge => &[],
            Self::Histogram => &["_bucket", "_sum", "_count", "_created"],
        }
    }

    const fn has_created(self) -> bool {
        !matches!(self, Self::Gauge)
    }
}

#[derive(Debug, Default)]
pub(super) struct SeriesValue {
    pub(super) value: f64,
    pub(super) buckets: Vec<f64>,
    pub(super) sum: f64,
}

#[derive(Debug)]
pub(super) struct Series {
    pub(super) created: f64,
    pub(super) value: Mutex<SeriesValue>,
}

impl Series {
    pub(super) fn read(&self) -> std::sync::MutexGuard<'_, SeriesValue> {
        self.value.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct Family {
    pub(super) kind: MetricKind,
    pub(super) name: String,
    pub(super) documentation: String,
    pub(super) labelnames: Vec<String>,
    pub(super) upper_bounds: Vec<f64>,
    clock: Clock,
    pub(super) series: Mutex<IndexMap<Vec<String>, Arc<Series>>>,
}

impl fmt::Debug for Family {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Family")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("labelnames", &self.labelnames)
            .finish_non_exhaustive()
    }
}

impl Family {
    fn new_series(&self) -> Arc<Series> {
        let created: f64 = if self.kind.has_created() {
            (self.clock)()
        } else {
            0.0
        };
        Arc::new(Series {
            created,
            value: Mutex::new(SeriesValue {
                buckets: vec![0.0; self.upper_bounds.len()],
                ..SeriesValue::default()
            }),
        })
    }

    pub(super) fn snapshot(&self) -> Vec<(Vec<String>, Arc<Series>)> {
        self.series
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(labels, series)| (labels.clone(), Arc::clone(series)))
            .collect()
    }

    fn describe(&self) -> String {
        format!("{}:{}", self.kind.type_name(), self.name)
    }

    fn names(&self) -> Vec<String> {
        std::iter::once(self.name.clone())
            .chain(
                self.kind
                    .suffixes()
                    .iter()
                    .map(|suffix| format!("{}{suffix}", self.name)),
            )
            .collect()
    }
}

struct RegistryInner {
    clock: Clock,
    families: Mutex<Vec<Arc<Family>>>,
}

/// A set of metrics scraped together: `prometheus_client`'s
/// `CollectorRegistry`. Cheap to clone; the clones share the metrics.
///
/// The clock stamps the `_created` series of counters and histograms,
/// read once when a series is created, as `time.time()` in Python.
#[derive(Clone)]
pub struct CollectorRegistry {
    inner: Arc<RegistryInner>,
}

impl fmt::Debug for CollectorRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CollectorRegistry")
            .field("families", &self.families().len())
            .finish()
    }
}

impl Default for CollectorRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CollectorRegistry {
    /// An empty registry on the wall clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(crate::core::unix_clock())
    }

    /// An empty registry whose `_created` series read `clock` (seconds
    /// since the epoch).
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                clock,
                families: Mutex::new(Vec::new()),
            }),
        }
    }

    pub(super) fn families(&self) -> Vec<Arc<Family>> {
        self.inner
            .families
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn register(&self, family: &Arc<Family>) -> Result<(), MetricError> {
        let mut families = self
            .inner
            .families
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let taken: BTreeSet<String> = families.iter().flat_map(|family| family.names()).collect();
        let duplicates: Vec<String> = family
            .names()
            .into_iter()
            .filter(|name| taken.contains(name))
            .collect::<BTreeSet<String>>()
            .iter()
            .map(|name| repr_str(name))
            .collect();
        if !duplicates.is_empty() {
            return Err(MetricError::new(format!(
                "Duplicated timeseries in CollectorRegistry: {{{}}}",
                duplicates.join(", ")
            )));
        }
        families.push(Arc::clone(family));
        Ok(())
    }

    /// The registry in the Prometheus text format, as
    /// `prometheus_client.generate_latest` writes it: the metrics in
    /// registration order, the series of each in creation order, the
    /// `_created` series in a gauge of their own after each metric.
    #[must_use]
    pub fn generate_latest(&self) -> String {
        let mut output: String = String::new();
        for family in self.families() {
            render_family(&family, &mut output);
        }
        output
    }
}

fn is_legacy_rune(character: char, index: usize, colon: bool) -> bool {
    character.is_ascii_alphabetic()
        || character == '_'
        || (colon && character == ':')
        || (character.is_ascii_digit() && index > 0)
}

pub(super) fn is_valid_legacy_name(name: &str, colon: bool) -> bool {
    !name.is_empty()
        && name
            .chars()
            .enumerate()
            .all(|(index, character)| is_legacy_rune(character, index, colon))
}

/// `escape_metric_name` / `escape_label_name` with the `underscores`
/// scheme: a name outside the classic character set has every other
/// character replaced by `_`.
pub(super) fn escape_name(name: &str, colon: bool) -> String {
    if name.is_empty() || is_valid_legacy_name(name, colon) {
        return name.to_owned();
    }
    name.chars()
        .enumerate()
        .map(|(index, character)| {
            if is_legacy_rune(character, index, colon) {
                character
            } else {
                '_'
            }
        })
        .collect()
}

struct Declaration<'a> {
    kind: MetricKind,
    name: &'a str,
    documentation: &'a str,
    labelnames: &'a [&'a str],
    buckets: &'a [f64],
}

fn prepare_buckets(buckets: &[f64]) -> Result<Vec<f64>, MetricError> {
    if buckets.windows(2).any(|pair| pair[0] > pair[1])
        || buckets.iter().any(|bound| bound.is_nan())
    {
        return Err(MetricError::new("Buckets not in sorted order"));
    }
    let mut bounds: Vec<f64> = buckets.to_vec();
    if bounds.last().is_some_and(|last| *last != f64::INFINITY) {
        bounds.push(f64::INFINITY);
    }
    if bounds.len() < 2 {
        return Err(MetricError::new("Must have at least two buckets"));
    }
    Ok(bounds)
}

fn declare(
    registry: &CollectorRegistry,
    declaration: &Declaration<'_>,
) -> Result<Arc<Family>, MetricError> {
    let upper_bounds: Vec<f64> = if declaration.kind == MetricKind::Histogram {
        prepare_buckets(declaration.buckets)?
    } else {
        Vec::new()
    };
    if declaration.name.is_empty() {
        return Err(MetricError::new("Metric name should not be empty"));
    }
    let name: String = match declaration.kind {
        MetricKind::Counter => declaration
            .name
            .strip_suffix("_total")
            .unwrap_or(declaration.name)
            .to_owned(),
        MetricKind::Gauge | MetricKind::Histogram => declaration.name.to_owned(),
    };
    for label in declaration.labelnames {
        if label.starts_with("__") {
            return Err(MetricError::new(format!(
                "Reserved label metric name: {label}"
            )));
        }
        if declaration.kind == MetricKind::Histogram && *label == "le" {
            return Err(MetricError::new(format!(
                "Reserved label methe fric name: {label}"
            )));
        }
    }
    if name.is_empty() {
        return Err(MetricError::new("metric name cannot be empty"));
    }
    let family: Arc<Family> = Arc::new(Family {
        kind: declaration.kind,
        name,
        documentation: declaration.documentation.to_owned(),
        labelnames: declaration
            .labelnames
            .iter()
            .map(|label| (*label).to_owned())
            .collect(),
        upper_bounds,
        clock: Arc::clone(&registry.inner.clock),
        series: Mutex::new(IndexMap::new()),
    });
    if family.labelnames.is_empty() {
        let series: Arc<Series> = family.new_series();
        family
            .series
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(Vec::new(), series);
    }
    registry.register(&family)?;
    Ok(family)
}

#[derive(Clone)]
struct Handle {
    family: Arc<Family>,
    series: Option<Arc<Series>>,
}

impl fmt::Debug for Handle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Metric")
            .field("name", &self.family.name)
            .field("labelled", &self.series.is_some())
            .finish()
    }
}

impl Handle {
    fn new(family: Arc<Family>) -> Self {
        let series: Option<Arc<Series>> = if family.labelnames.is_empty() {
            family
                .series
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&Vec::new())
                .cloned()
        } else {
            None
        };
        Self { family, series }
    }

    fn labels(&self, values: &[&str]) -> Result<Self, MetricError> {
        if self.family.labelnames.is_empty() {
            return Err(MetricError::new(format!(
                "No label names were set when constructing {}",
                self.family.describe()
            )));
        }
        if let Some(series) = &self.series {
            let labels: String = self
                .family
                .snapshot()
                .into_iter()
                .find(|(_, candidate)| Arc::ptr_eq(candidate, series))
                .map(|(labels, _)| {
                    let pairs: Vec<String> = self
                        .family
                        .labelnames
                        .iter()
                        .zip(&labels)
                        .map(|(name, value)| format!("{}: {}", repr_str(name), repr_str(value)))
                        .collect();
                    format!("{{{}}}", pairs.join(", "))
                })
                .unwrap_or_default();
            return Err(MetricError::new(format!(
                "{} already has labels set ({labels}); can not chain calls to .labels()",
                self.family.describe()
            )));
        }
        if values.len() != self.family.labelnames.len() {
            return Err(MetricError::new("Incorrect label count"));
        }
        let key: Vec<String> = values.iter().map(|value| (*value).to_owned()).collect();
        let mut series = self
            .family
            .series
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let child: Arc<Series> = if let Some(existing) = series.get(&key) {
            Arc::clone(existing)
        } else {
            let created: Arc<Series> = self.family.new_series();
            series.insert(key, Arc::clone(&created));
            created
        };
        Ok(Self {
            family: Arc::clone(&self.family),
            series: Some(child),
        })
    }

    fn observable(&self) -> Result<&Arc<Series>, MetricError> {
        self.series.as_ref().ok_or_else(|| {
            MetricError::new(format!(
                "{} metric is missing label values",
                self.family.kind.type_name()
            ))
        })
    }
}

/// A monotonically increasing counter: `prometheus_client.Counter`.
///
/// A name ending in `_total` loses the suffix, which the exposition adds
/// back: `orders_total` and `orders` are the same metric.
#[derive(Debug, Clone)]
pub struct Counter {
    handle: Handle,
}

impl Counter {
    /// Declare a counter on `registry`.
    ///
    /// # Errors
    ///
    /// [`MetricError`] for an empty name, a label name starting with `__`
    /// or a name another metric of the registry already produces.
    pub fn new(
        registry: &CollectorRegistry,
        name: &str,
        documentation: &str,
        labelnames: &[&str],
    ) -> Result<Self, MetricError> {
        let family: Arc<Family> = declare(
            registry,
            &Declaration {
                kind: MetricKind::Counter,
                name,
                documentation,
                labelnames,
                buckets: &[],
            },
        )?;
        Ok(Self {
            handle: Handle::new(family),
        })
    }

    /// The series of these label values, created on first use.
    ///
    /// # Errors
    ///
    /// [`MetricError`] when the counter has no labels, is already a
    /// series, or `values` does not have one value per label.
    pub fn labels(&self, values: &[&str]) -> Result<Self, MetricError> {
        Ok(Self {
            handle: self.handle.labels(values)?,
        })
    }

    /// Add `amount`.
    ///
    /// # Errors
    ///
    /// [`MetricError`] for a negative amount or a labelled counter used
    /// without [`labels`](Self::labels).
    pub fn inc(&self, amount: f64) -> Result<(), MetricError> {
        let series: &Arc<Series> = self.handle.observable()?;
        if amount < 0.0 {
            return Err(MetricError::new(
                "Counters can only be incremented by non-negative amounts.",
            ));
        }
        series.read().value += amount;
        Ok(())
    }

    /// The current value of this series.
    ///
    /// # Errors
    ///
    /// [`MetricError`] on a labelled counter used without
    /// [`labels`](Self::labels).
    pub fn get(&self) -> Result<f64, MetricError> {
        Ok(self.handle.observable()?.read().value)
    }
}

/// A value that goes up and down: `prometheus_client.Gauge`.
#[derive(Debug, Clone)]
pub struct Gauge {
    handle: Handle,
}

impl Gauge {
    /// Declare a gauge on `registry`.
    ///
    /// # Errors
    ///
    /// As [`Counter::new`].
    pub fn new(
        registry: &CollectorRegistry,
        name: &str,
        documentation: &str,
        labelnames: &[&str],
    ) -> Result<Self, MetricError> {
        let family: Arc<Family> = declare(
            registry,
            &Declaration {
                kind: MetricKind::Gauge,
                name,
                documentation,
                labelnames,
                buckets: &[],
            },
        )?;
        Ok(Self {
            handle: Handle::new(family),
        })
    }

    /// The series of these label values, created on first use.
    ///
    /// # Errors
    ///
    /// As [`Counter::labels`].
    pub fn labels(&self, values: &[&str]) -> Result<Self, MetricError> {
        Ok(Self {
            handle: self.handle.labels(values)?,
        })
    }

    fn update(&self, change: impl FnOnce(&mut f64)) -> Result<(), MetricError> {
        change(&mut self.handle.observable()?.read().value);
        Ok(())
    }

    /// Add `amount`.
    ///
    /// # Errors
    ///
    /// [`MetricError`] on a labelled gauge used without
    /// [`labels`](Self::labels).
    pub fn inc(&self, amount: f64) -> Result<(), MetricError> {
        self.update(|value| *value += amount)
    }

    /// Subtract `amount`.
    ///
    /// # Errors
    ///
    /// As [`inc`](Self::inc).
    pub fn dec(&self, amount: f64) -> Result<(), MetricError> {
        self.update(|value| *value += -amount)
    }

    /// Set the value.
    ///
    /// # Errors
    ///
    /// As [`inc`](Self::inc).
    pub fn set(&self, value: f64) -> Result<(), MetricError> {
        self.update(|current| *current = value)
    }

    /// The current value of this series.
    ///
    /// # Errors
    ///
    /// As [`inc`](Self::inc).
    pub fn get(&self) -> Result<f64, MetricError> {
        Ok(self.handle.observable()?.read().value)
    }
}

/// A distribution of observations in buckets:
/// `prometheus_client.Histogram`.
#[derive(Debug, Clone)]
pub struct Histogram {
    handle: Handle,
}

impl Histogram {
    /// Declare a histogram on `registry`. `+Inf` is appended to `buckets`
    /// when it is not the last bound.
    ///
    /// # Errors
    ///
    /// As [`Counter::new`], plus buckets out of order, fewer than two
    /// bounds, and a label named `le`.
    pub fn new(
        registry: &CollectorRegistry,
        name: &str,
        documentation: &str,
        labelnames: &[&str],
        buckets: &[f64],
    ) -> Result<Self, MetricError> {
        let family: Arc<Family> = declare(
            registry,
            &Declaration {
                kind: MetricKind::Histogram,
                name,
                documentation,
                labelnames,
                buckets,
            },
        )?;
        Ok(Self {
            handle: Handle::new(family),
        })
    }

    /// The series of these label values, created on first use.
    ///
    /// # Errors
    ///
    /// As [`Counter::labels`].
    pub fn labels(&self, values: &[&str]) -> Result<Self, MetricError> {
        Ok(Self {
            handle: self.handle.labels(values)?,
        })
    }

    /// Record one observation in the first bucket whose bound is not
    /// below it.
    ///
    /// # Errors
    ///
    /// [`MetricError`] on a labelled histogram used without
    /// [`labels`](Self::labels).
    pub fn observe(&self, amount: f64) -> Result<(), MetricError> {
        let series: &Arc<Series> = self.handle.observable()?;
        let mut value = series.read();
        value.sum += amount;
        if let Some(index) = self
            .handle
            .family
            .upper_bounds
            .iter()
            .position(|bound| amount <= *bound)
        {
            value.buckets[index] += 1.0;
        }
        Ok(())
    }

    /// The bucket upper bounds as the `le` label writes them.
    #[must_use]
    pub fn upper_bounds(&self) -> Vec<String> {
        self.handle
            .family
            .upper_bounds
            .iter()
            .map(|bound| float_to_go_string(*bound))
            .collect()
    }
}
