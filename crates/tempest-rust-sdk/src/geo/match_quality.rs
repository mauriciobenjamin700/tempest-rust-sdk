//! Quality of the map-matching on the real fleet, published only in
//! aggregate: the port of `tempest_fastapi_sdk.geo.match_quality`.
//!
//! `TrafficAggregator` already matches every released stretch of every trip.
//! With `quality` set it also measures, on that same match, the chain
//! breaks, the distance to the matched point, the matched and inferred
//! shares, the sampling interval and the switches to a parallel road.
//!
//! Nothing per trip or per device is kept. Each stretch is folded at once
//! into the counters and fixed-size histograms of one cell of the current
//! window. The distinct-device count of a cell is a set of HMACs under a
//! salt drawn for the window; when the window closes, the aggregate is
//! computed and the salt, the hashes and the counters are dropped.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;

use super::map_matching::{MatchedFix, RoadMatchResult};
use super::match_quality_schemas::{MatchQualityCellSchema, MatchQualitySnapshotSchema};
use super::road_graph::RoadGraph;
use super::support::{
    Token, from_epoch, python_hypot, python_round, random_bytes, token, window_of,
};
use crate::python::{repr_str, strip};

/// Track length before and after a position that decides if it is straight,
/// in meters: `STRAIGHT_HALF_M`.
///
/// Ported from `tempest-react-sdk`'s `scripts/bench-br-osm.mjs`
/// (`STRAIGHT_HALF_M`).
pub const STRAIGHT_HALF_M: f64 = 75.0;

/// Largest bearing change, over [`STRAIGHT_HALF_M`] each side, of a straight
/// stretch: `STRAIGHT_MAX_TURN_DEG`.
///
/// Ported from `tempest-react-sdk`'s `scripts/bench-br-osm.mjs`
/// (`STRAIGHT_MAX_TURN_DEG`).
pub const STRAIGHT_MAX_TURN_DEG: f64 = 10.0;

/// Largest angle between two edges for a switch between them to be parallel:
/// `PARALLEL_MAX_DEG`.
///
/// Ported from `tempest-react-sdk`'s `scripts/bench-br-osm.mjs`
/// (`PARALLEL_MAX_DEG`).
pub const PARALLEL_MAX_DEG: f64 = 20.0;

/// Least distance from the new matched point to the old edge's line for a
/// switch to count as parallel, in meters: `PARALLEL_MIN_OFFSET_M`. A
/// collinear continuation does not reach it.
///
/// Ported from `tempest-react-sdk`'s `scripts/bench-br-osm.mjs`
/// (`PARALLEL_MIN_OFFSET_M`).
pub const PARALLEL_MIN_OFFSET_M: f64 = 8.0;

/// Length of a quality window, one hour, so a cell gathers k devices:
/// `DEFAULT_MATCH_QUALITY_WINDOW_SECONDS`.
pub const DEFAULT_MATCH_QUALITY_WINDOW_SECONDS: u32 = 3600;

/// Most coarse dimensions a quality cell can be split by:
/// `MATCH_QUALITY_MAX_DIMENSIONS`.
pub const MATCH_QUALITY_MAX_DIMENSIONS: usize = 4;

/// Value of a declared dimension the app did not give for a trip:
/// `UNKNOWN_DIMENSION_VALUE`.
pub const UNKNOWN_DIMENSION_VALUE: &str = "unknown";

/// Upper bounds of consecutive buckets, from `(limit, width, count)` ranges
/// where each one starts where the previous ended.
fn bounds(ranges: &[(f64, f64, u32)]) -> Arc<[f64]> {
    let mut low: f64 = 0.0;
    let mut out: Vec<f64> = Vec::new();
    for &(limit, width, count) in ranges {
        out.extend((1..=count).map(|step| python_round(low + width * f64::from(step), 6)));
        low = limit;
    }
    out.into()
}

/// Upper bounds of the position to matched point histogram, in meters:
/// `SNAP_DISTANCE_BUCKETS_M`.
///
/// 0.1 m wide up to 5 m, 0.25 m up to 20 m, 1 m up to 50 m, 5 m up to 200 m
/// (the default candidate radius), 50 m up to 500 m; above, one overflow
/// bucket.
pub static SNAP_DISTANCE_BUCKETS_M: LazyLock<Arc<[f64]>> = LazyLock::new(|| {
    bounds(&[
        (5.0, 0.1, 50),
        (20.0, 0.25, 60),
        (50.0, 1.0, 30),
        (200.0, 5.0, 30),
        (500.0, 50.0, 6),
    ])
});

/// Upper bounds of the sampling interval histogram, in seconds:
/// `SAMPLING_INTERVAL_BUCKETS_S`.
///
/// Whole seconds are bounds up to 30 s, so a 1 Hz or 2 s source reads
/// exactly.
pub static SAMPLING_INTERVAL_BUCKETS_S: LazyLock<Arc<[f64]>> = LazyLock::new(|| {
    bounds(&[
        (2.0, 0.25, 8),
        (10.0, 0.5, 16),
        (30.0, 1.0, 20),
        (120.0, 5.0, 18),
        (300.0, 30.0, 6),
    ])
});

/// Why the quality measure refused its arguments: Python's `ValueError`,
/// with the same messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchQualityError {
    /// An option out of its domain.
    InvalidOption(&'static str),
    /// The trip named dimensions that are not declared, sorted.
    UndeclaredDimensions(Vec<String>),
    /// A dimension value is empty or too long.
    DimensionValue {
        /// The dimension.
        name: String,
        /// `max_value_length` of the options.
        max_value_length: usize,
    },
    /// Histogram bounds that are empty or not increasing.
    Bounds,
    /// Two histograms with different bounds cannot be merged.
    BoundsMismatch,
    /// A quantile outside `[0, 1]`.
    Quantile,
}

impl fmt::Display for MatchQualityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOption(message) => formatter.write_str(message),
            Self::UndeclaredDimensions(names) => {
                let names: Vec<String> = names.iter().map(|name| repr_str(name)).collect();
                write!(
                    formatter,
                    "undeclared quality dimensions: [{}]",
                    names.join(", ")
                )
            }
            Self::DimensionValue {
                name,
                max_value_length,
            } => write!(
                formatter,
                "quality dimension {} needs 1 to {max_value_length} characters",
                repr_str(name)
            ),
            Self::Bounds => formatter.write_str("bounds must be a non-empty increasing sequence"),
            Self::BoundsMismatch => {
                formatter.write_str("cannot merge histograms with different bounds")
            }
            Self::Quantile => formatter.write_str("q must be within [0, 1]"),
        }
    }
}

impl std::error::Error for MatchQualityError {}

/// A histogram with fixed buckets, whose memory does not grow with the
/// count: `QualityHistogram`.
///
/// Buckets are right-closed, `(bounds[i - 1], bounds[i]]`; values above the
/// last bound go to one overflow bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct QualityHistogram {
    bounds: Arc<[f64]>,
    counts: Vec<u64>,
    total: u64,
    largest: f64,
}

impl QualityHistogram {
    /// An empty histogram over bucket upper bounds.
    ///
    /// # Errors
    ///
    /// [`MatchQualityError::Bounds`] when `bounds` is empty or not
    /// increasing.
    pub fn new(bounds: impl Into<Arc<[f64]>>) -> Result<Self, MatchQualityError> {
        let bounds: Arc<[f64]> = bounds.into();
        if bounds.is_empty() || bounds.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(MatchQualityError::Bounds);
        }
        Ok(Self::over(&bounds))
    }

    /// An empty histogram over bounds known to be valid.
    fn over(bounds: &Arc<[f64]>) -> Self {
        Self {
            bounds: Arc::clone(bounds),
            counts: vec![0; bounds.len() + 1],
            total: 0,
            largest: f64::NEG_INFINITY,
        }
    }

    /// The bucket upper bounds.
    #[must_use]
    pub fn bounds(&self) -> &[f64] {
        &self.bounds
    }

    /// One count per bucket, plus the overflow.
    #[must_use]
    pub fn counts(&self) -> &[u64] {
        &self.counts
    }

    /// How many values were added.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.total
    }

    /// The largest value added, `-inf` when empty.
    #[must_use]
    pub const fn largest(&self) -> f64 {
        self.largest
    }

    /// Count one value; NaN is ignored.
    pub fn add(&mut self, value: f64) {
        if value.is_nan() {
            return;
        }
        let bucket: usize = self.bounds.partition_point(|bound| *bound < value);
        self.counts[bucket] += 1;
        self.total += 1;
        self.largest = self.largest.max(value);
    }

    /// Add another histogram into this one.
    ///
    /// # Errors
    ///
    /// [`MatchQualityError::BoundsMismatch`] when the bounds differ.
    pub fn merge(&mut self, other: &Self) -> Result<(), MatchQualityError> {
        if other.bounds != self.bounds {
            return Err(MatchQualityError::BoundsMismatch);
        }
        self.absorb(other);
        Ok(())
    }

    /// [`merge`](Self::merge) of a histogram known to have the same bounds.
    fn absorb(&mut self, other: &Self) {
        for (count, more) in self.counts.iter_mut().zip(&other.counts) {
            *count += more;
        }
        self.total += other.total;
        self.largest = self.largest.max(other.largest);
    }

    /// The `q`-quantile by nearest rank, at bucket resolution: the upper
    /// bound of the bucket holding the rank, clamped to the largest value
    /// seen. `None` when empty.
    ///
    /// It overestimates by less than one bucket width, and is exact for
    /// values that sit on a bound.
    ///
    /// # Errors
    ///
    /// [`MatchQualityError::Quantile`] when `q` is outside `[0, 1]`.
    pub fn quantile(&self, q: f64) -> Result<Option<f64>, MatchQualityError> {
        if !(0.0..=1.0).contains(&q) {
            return Err(MatchQualityError::Quantile);
        }
        Ok(self.rank_value(q))
    }

    /// [`quantile`](Self::quantile) of a `q` known to be in range.
    fn rank_value(&self, q: f64) -> Option<f64> {
        let last: u64 = self.total.checked_sub(1)?;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            clippy::cast_sign_loss,
            reason = "q is in 0..=1, so the rank is between 0 and the total"
        )]
        let rank: u64 = last.min((q * self.total as f64).floor() as u64);
        let mut seen: u64 = 0;
        for (index, count) in self.counts.iter().enumerate() {
            seen += count;
            if seen > rank {
                return Some(
                    self.bounds
                        .get(index)
                        .map_or(self.largest, |bound| bound.min(self.largest)),
                );
            }
        }
        Some(self.largest)
    }
}

/// How `TrafficAggregator` measures quality: `MatchQualityOptions`.
///
/// The k of every cell is the aggregator's `TrafficPrivacy::min_devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchQualityOptions {
    /// Length of a window. Windows are aligned to the epoch; only closed
    /// ones are published.
    pub window_seconds: u32,
    /// Names of the coarse dimensions the app may give a trip (`os`,
    /// `app_version`). A trip without a value for one is counted under
    /// [`UNKNOWN_DIMENSION_VALUE`].
    pub dimensions: Vec<String>,
    /// Most cells a window holds. Trips of a new combination past it are
    /// counted only in the total.
    pub max_cells: usize,
    /// Longest dimension value accepted, in characters.
    pub max_value_length: usize,
}

impl Default for MatchQualityOptions {
    fn default() -> Self {
        Self {
            window_seconds: DEFAULT_MATCH_QUALITY_WINDOW_SECONDS,
            dimensions: Vec::new(),
            max_cells: 64,
            max_value_length: 32,
        }
    }
}

impl MatchQualityOptions {
    /// Check the options. [`MatchQualityTracker::new`] does it too.
    ///
    /// # Errors
    ///
    /// [`MatchQualityError::InvalidOption`] when a number is `0`, or
    /// `dimensions` has more than [`MATCH_QUALITY_MAX_DIMENSIONS`] names, a
    /// repeated or an empty one.
    pub fn validate(&self) -> Result<(), MatchQualityError> {
        let refuse = |message: &'static str| Err(MatchQualityError::InvalidOption(message));
        if self.window_seconds < 1 {
            return refuse("window_seconds must be at least 1");
        }
        if self.max_cells < 1 {
            return refuse("max_cells must be at least 1");
        }
        if self.max_value_length < 1 {
            return refuse("max_value_length must be at least 1");
        }
        if self.dimensions.len() > MATCH_QUALITY_MAX_DIMENSIONS {
            return refuse(
                "at most 4 dimensions: every one multiplies the cells, and a small cell is never \
                 published",
            );
        }
        let distinct: HashSet<&String> = self.dimensions.iter().collect();
        if distinct.len() != self.dimensions.len()
            || self.dimensions.iter().any(|name| strip(name).is_empty())
        {
            return refuse("dimension names must be unique and non-empty");
        }
        Ok(())
    }
}

/// One position of a released stretch, on the graph's plane:
/// `QualityTrackPoint`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QualityTrackPoint {
    /// Plane x, in meters.
    pub x: f64,
    /// Plane y, in meters.
    pub y: f64,
    /// Device time, epoch seconds.
    pub t: f64,
}

/// Meters between two positions of the track.
fn step(from: &QualityTrackPoint, to: &QualityTrackPoint) -> f64 {
    python_hypot(to.x - from.x, to.y - from.y)
}

/// Which positions sit on a straight stretch of the raw track.
///
/// The bearing over the [`STRAIGHT_HALF_M`] before a position and the one
/// after differ by less than [`STRAIGHT_MAX_TURN_DEG`]; positions without
/// that much track on both sides are not straight. Measured on the GPS, not
/// on the match, so the match cannot vouch for itself. Ported from
/// `tempest-react-sdk`'s `straightFlags` (`scripts/bench-br-osm.mjs`).
fn straight_flags(points: &[QualityTrackPoint]) -> Vec<bool> {
    let mut driven: Vec<f64> = vec![0.0];
    for pair in points.windows(2) {
        driven.push(driven[driven.len() - 1] + step(&pair[0], &pair[1]));
    }
    let (mut back, mut ahead): (usize, usize) = (0, 0);
    (0..points.len())
        .map(|index| {
            while back + 1 < index && driven[index] - driven[back + 1] >= STRAIGHT_HALF_M {
                back += 1;
            }
            ahead = ahead.max(index);
            while ahead < points.len() - 1 && driven[ahead] - driven[index] < STRAIGHT_HALF_M {
                ahead += 1;
            }
            if driven[index] - driven[back] < STRAIGHT_HALF_M
                || driven[ahead] - driven[index] < STRAIGHT_HALF_M
            {
                return false;
            }
            let (from, at, to) = (&points[back], &points[index], &points[ahead]);
            let before: f64 = (at.y - from.y).atan2(at.x - from.x);
            let after: f64 = (to.y - at.y).atan2(to.x - at.x);
            let turn: f64 = (before - after).abs().to_degrees();
            let turn: f64 = if turn > 180.0 { 360.0 - turn } else { turn };
            turn < STRAIGHT_MAX_TURN_DEG
        })
        .collect()
}

/// The road an edge belongs to, to tell a road change from a new segment:
/// the edge `id` without its `:<n>` segment suffix, or `#<index>`.
fn road_of(found: &MatchedFix<'_>) -> String {
    match &found.edge.id {
        None => format!("#{}", found.edge_index),
        Some(id) => id
            .rsplit_once(':')
            .map_or(id.as_str(), |(road, _)| road)
            .to_owned(),
    }
}

/// Whether a road change lands on a parallel road, off the old one's line.
///
/// Ported from `tempest-react-sdk`'s `zigzag` (`scripts/bench-br-osm.mjs`):
/// the two edges within [`PARALLEL_MAX_DEG`] of each other and the new point
/// more than [`PARALLEL_MIN_OFFSET_M`] from the old edge's line.
fn is_parallel_switch(graph: &RoadGraph, before: &MatchedFix<'_>, after: &MatchedFix<'_>) -> bool {
    let vector = |found: &MatchedFix<'_>| -> ((f64, f64), f64, f64) {
        let start: (f64, f64) = graph.node_xy(found.edge.start);
        let end: (f64, f64) = graph.node_xy(found.edge.end);
        (start, end.0 - start.0, end.1 - start.1)
    };
    let ((ax, ay), old_x, old_y) = vector(before);
    let (_, new_x, new_y) = vector(after);
    let old_length: f64 = python_hypot(old_x, old_y);
    let new_length: f64 = python_hypot(new_x, new_y);
    if old_length <= 1.0 || new_length <= 1.0 {
        return false;
    }
    let cosine: f64 = ((old_x * new_x + old_y * new_y) / (old_length * new_length)).abs();
    let angle: f64 = cosine.min(1.0).acos().to_degrees();
    let (px, py): (f64, f64) = graph.to_plane(&after.point);
    let offset: f64 = (old_x * (py - ay) - old_y * (px - ax)).abs() / old_length;
    angle < PARALLEL_MAX_DEG && offset > PARALLEL_MIN_OFFSET_M
}

/// Counters of one cell of the open window. Nothing per device but hashes.
#[derive(Clone)]
struct Cell {
    tokens: HashSet<Token>,
    positions: u64,
    matched: u64,
    inferred: u64,
    breaks: u64,
    straight_m: f64,
    parallel: u64,
    snap: QualityHistogram,
    interval: QualityHistogram,
}

impl Cell {
    fn new() -> Self {
        Self {
            tokens: HashSet::new(),
            positions: 0,
            matched: 0,
            inferred: 0,
            breaks: 0,
            straight_m: 0.0,
            parallel: 0,
            snap: QualityHistogram::over(&SNAP_DISTANCE_BUCKETS_M),
            interval: QualityHistogram::over(&SAMPLING_INTERVAL_BUCKETS_S),
        }
    }

    fn merge(&mut self, other: &Self) {
        self.tokens.extend(&other.tokens);
        self.positions += other.positions;
        self.matched += other.matched;
        self.inferred += other.inferred;
        self.breaks += other.breaks;
        self.straight_m += other.straight_m;
        self.parallel += other.parallel;
        self.snap.absorb(&other.snap);
        self.interval.absorb(&other.interval);
    }

    /// The published indicators of this cell.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a window counts far fewer than 2^53 positions"
    )]
    fn publish(&self, dimensions: IndexMap<String, String>) -> MatchQualityCellSchema {
        let per = |count: u64, total: f64, places: usize| -> Option<f64> {
            (total > 0.0).then(|| python_round(count as f64 / total, places))
        };
        let positions: f64 = self.positions as f64;
        let km: f64 = self.straight_m / 1000.0;
        let quantile = |histogram: &QualityHistogram, q: f64| -> Option<f64> {
            histogram.rank_value(q).map(|value| python_round(value, 2))
        };
        MatchQualityCellSchema {
            positions: self.positions,
            straight_km: python_round(km, 3),
            breaks_per_1000_positions: per(1000 * self.breaks, positions, 3),
            matched_share: per(self.matched, positions, 4),
            inferred_share: per(self.inferred, positions, 4),
            snap_distance_median_m: quantile(&self.snap, 0.5),
            snap_distance_p90_m: quantile(&self.snap, 0.9),
            sampling_interval_median_s: quantile(&self.interval, 0.5),
            sampling_interval_p90_s: quantile(&self.interval, 0.9),
            parallel_switches_per_km: per(self.parallel, km, 3),
            dimensions,
            devices: self.tokens.len() as u64,
        }
    }
}

/// The open window: its number, its salt and its cells. The key `None`
/// gathers the trips past `max_cells`, never published alone.
struct Window {
    epoch: i64,
    salt: [u8; 32],
    cells: IndexMap<Option<Vec<String>>, Cell>,
}

/// The open window of quality cells and the last published one:
/// `MatchQualityTracker`.
///
/// Owned by `TrafficAggregator` when its `quality` is set; usable alone to
/// measure a matcher on stretches you already matched.
pub struct MatchQualityTracker {
    options: MatchQualityOptions,
    min_devices: usize,
    window: Option<Window>,
    published: MatchQualitySnapshotSchema,
}

impl fmt::Debug for MatchQualityTracker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MatchQualityTracker")
            .field("options", &self.options)
            .field("min_devices", &self.min_devices)
            .field("open_cells", &self.open_cells())
            .finish_non_exhaustive()
    }
}

impl MatchQualityTracker {
    /// A tracker with no window open and nothing published. `min_devices`
    /// is the k of every published cell.
    ///
    /// # Errors
    ///
    /// [`MatchQualityError::InvalidOption`] when an option is invalid or
    /// `min_devices` is below 2.
    pub fn new(
        options: MatchQualityOptions,
        min_devices: usize,
    ) -> Result<Self, MatchQualityError> {
        options.validate()?;
        if min_devices < 2 {
            return Err(MatchQualityError::InvalidOption(
                "min_devices must be at least 2",
            ));
        }
        Ok(Self {
            options,
            min_devices,
            window: None,
            published: MatchQualitySnapshotSchema::default(),
        })
    }

    /// The options in use.
    #[must_use]
    pub const fn options(&self) -> &MatchQualityOptions {
        &self.options
    }

    /// The k of every published cell.
    #[must_use]
    pub const fn min_devices(&self) -> usize {
        self.min_devices
    }

    /// How many dimension combinations the open window holds.
    #[must_use]
    pub fn open_cells(&self) -> usize {
        self.window.as_ref().map_or(0, |window| window.cells.len())
    }

    /// Validate a trip's dimensions into its cell key: the values in
    /// declared order, [`UNKNOWN_DIMENSION_VALUE`] for the ones not given.
    ///
    /// # Errors
    ///
    /// [`MatchQualityError`] when a name is not declared, or a value is
    /// empty or longer than `max_value_length`.
    pub fn cell_of(
        &self,
        dimensions: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, MatchQualityError> {
        let declared: &[String] = &self.options.dimensions;
        let undeclared: Vec<String> = dimensions
            .keys()
            .filter(|name| !declared.contains(name))
            .cloned()
            .collect();
        if !undeclared.is_empty() {
            return Err(MatchQualityError::UndeclaredDimensions(undeclared));
        }
        declared
            .iter()
            .map(|name| {
                let value: &str = strip(
                    dimensions
                        .get(name)
                        .map_or(UNKNOWN_DIMENSION_VALUE, String::as_str),
                );
                if value.is_empty() || value.chars().count() > self.options.max_value_length {
                    return Err(MatchQualityError::DimensionValue {
                        name: name.clone(),
                        max_value_length: self.options.max_value_length,
                    });
                }
                Ok(value.to_owned())
            })
            .collect()
    }

    /// Close the open window when `now` (server time, epoch seconds) is past
    /// it, and publish it. Closing drops the salt, the device hashes and the
    /// counters.
    pub fn roll(&mut self, now: f64) {
        let current: i64 = window_of(now, self.options.window_seconds);
        if let Some(window) = self.window.take_if(|window| current > window.epoch) {
            self.published = self.build(&window);
        }
    }

    /// Fold one matched stretch into its cell of the open window.
    ///
    /// `pseudonym` identifies the device; only its HMAC under the window
    /// salt is kept. `cell` comes from [`cell_of`](Self::cell_of); a value it
    /// lacks counts under [`UNKNOWN_DIMENSION_VALUE`]. `result` is `match_to_roads` of `points` on
    /// `graph`. `skip` counts the leading positions already measured with
    /// the previous stretch: they are not counted again, but the step from
    /// them is.
    #[expect(
        clippy::too_many_arguments,
        reason = "Python's signature: one matched stretch and where it goes"
    )]
    pub fn record(
        &mut self,
        now: f64,
        pseudonym: &[u8],
        cell: &[String],
        graph: &RoadGraph,
        points: &[QualityTrackPoint],
        result: &RoadMatchResult<'_>,
        skip: usize,
    ) {
        self.roll(now);
        let epoch: i64 = window_of(now, self.options.window_seconds);
        let window: &mut Window = self.window.get_or_insert_with(|| Window {
            epoch,
            salt: random_bytes(),
            cells: IndexMap::new(),
        });
        let mut key: Option<Vec<String>> = Some(
            cell.iter()
                .map(String::as_str)
                .chain(std::iter::repeat(UNKNOWN_DIMENSION_VALUE))
                .take(self.options.dimensions.len())
                .map(str::to_owned)
                .collect(),
        );
        if !window.cells.contains_key(&key) && window.cells.len() >= self.options.max_cells {
            key = None;
        }
        let device: Token = token(&window.salt, &[pseudonym]);
        let target: &mut Cell = window.cells.entry(key).or_insert_with(Cell::new);
        target.tokens.insert(device);
        target.positions += points.len().saturating_sub(skip) as u64;
        for found in result.matches.iter().skip(skip).flatten() {
            target.matched += 1;
            target.inferred += u64::from(found.inferred);
            target.snap.add(found.distance_m);
        }
        target.breaks += result.breaks as u64;
        let straight: Vec<bool> = straight_flags(points);
        for (pair, flags) in points.windows(2).zip(straight.windows(2)) {
            target.interval.add(pair[1].t - pair[0].t);
            if flags[0] && flags[1] {
                target.straight_m += step(&pair[0], &pair[1]);
            }
        }
        let mut before: Option<(usize, &MatchedFix<'_>)> = None;
        for (index, found) in result.matches.iter().enumerate() {
            let Some(found) = found else { continue };
            if let Some((previous, last)) = before
                && index >= skip
                && straight[index]
                && straight[previous]
                && road_of(last) != road_of(found)
                && is_parallel_switch(graph, last, found)
            {
                target.parallel += 1;
            }
            before = Some((index, found));
        }
    }

    /// The k-anonymous aggregate of a closing window.
    fn build(&self, window: &Window) -> MatchQualitySnapshotSchema {
        let k: usize = self.min_devices;
        let names: Vec<String> = self
            .options
            .dimensions
            .iter()
            .map(|name| strip(name).to_owned())
            .collect();
        let edge = |epoch: i64| from_epoch(epoch * i64::from(self.options.window_seconds));
        let mut snapshot: MatchQualitySnapshotSchema = MatchQualitySnapshotSchema {
            window_start: Some(edge(window.epoch)),
            window_end: Some(edge(window.epoch + 1)),
            min_devices: Some(k as u64),
            dimensions: names.clone(),
            ..MatchQualitySnapshotSchema::default()
        };
        let mut total: Cell = Cell::new();
        for cell in window.cells.values() {
            total.merge(cell);
        }
        if total.tokens.len() < k {
            return snapshot;
        }
        snapshot.overall = Some(total.publish(IndexMap::new()));
        if names.is_empty() {
            return snapshot;
        }
        let mut kept: Vec<(&Vec<String>, &Cell)> = Vec::new();
        let mut rest: Cell = Cell::new();
        for (key, cell) in &window.cells {
            match key {
                Some(key) if cell.tokens.len() >= k => kept.push((key, cell)),
                _ => rest.merge(cell),
            }
        }
        kept.sort_by(|left, right| {
            (right.1.tokens.len(), right.0).cmp(&(left.1.tokens.len(), left.0))
        });
        while (1..k).contains(&rest.tokens.len()) {
            let Some((_, smallest)) = kept.pop() else {
                break;
            };
            rest.merge(smallest);
        }
        kept.sort_by(|left, right| left.0.cmp(right.0));
        snapshot.cells = kept
            .iter()
            .map(|(key, cell)| {
                cell.publish(names.iter().cloned().zip(key.iter().cloned()).collect())
            })
            .collect();
        if !rest.tokens.is_empty() && !kept.is_empty() {
            snapshot.other = Some(rest.publish(IndexMap::new()));
        }
        snapshot
    }

    /// The last closed window's aggregate, closing first a window that ended
    /// before `now`. The default schema before the first one closed.
    pub fn snapshot(&mut self, now: f64) -> MatchQualitySnapshotSchema {
        self.roll(now);
        self.published.clone()
    }
}
