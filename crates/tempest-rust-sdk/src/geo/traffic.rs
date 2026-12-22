//! Anonymous traffic from fleet GPS, speed per road, k-anonymous by
//! construction: the port of `tempest_fastapi_sdk.geo.traffic`.
//!
//! [`TrafficAggregator`] takes live positions per device, puts them on a
//! [`RoadGraph`] with [`match_to_roads`], and keeps, per directed edge, the
//! speed samples of a sliding window. What leaves it is a
//! [`TrafficSnapshotSchema`]: median speed and distinct-device count per
//! edge, only for edges at least `min_devices` devices drove.
//!
//! The privacy rules (LGPD) are code here, each one with a test:
//!
//! - **Start and end of every trip are cut.** A position near where the trip
//!   started is dropped on arrival; one is only aggregated once the device
//!   is `trim_radius_m` away from it, and what is still waiting when the
//!   trip ends is dropped.
//! - **k-anonymity.** An edge is published only with `min_devices` distinct
//!   devices in the window.
//! - **No individual trace persisted or exposed.** Raw positions live in
//!   process memory only until they are released or dropped.
//! - **Device ids only as rotating hashes.** Trips are keyed by an HMAC
//!   under a secret that exists only in this process, and each sample
//!   carries an HMAC of that and the edge under a salt that rotates every
//!   window and is forgotten after it.
//!
//! One aggregator per process, and it must see every position of a device.
//! With several workers each one counts fewer devices, so the split
//! under-reports and never publishes an edge below k.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use serde_json::Value;

use super::live_schemas::LivePositionSchema;
use super::map_matching::{
    MatchedFix, ROAD_MATCH_DEFAULTS, RoadMatchError, RoadMatchOptions, RoadMatchResult,
    match_to_roads,
};
use super::match_quality::{MatchQualityOptions, MatchQualityTracker, QualityTrackPoint};
use super::match_quality_schemas::MatchQualitySnapshotSchema;
use super::off_road_density::OffRoadDensity;
use super::road_graph::RoadGraph;
use super::schemas::Coordinate;
use super::support::{
    Token, from_timestamp, keyed_hash, python_hypot, python_round, python_sum, random_bytes, token,
    window_of,
};
use super::traffic_privacy::{DEFAULT_TRAFFIC_PRIVACY, TrafficError, TrafficPrivacy};
use super::traffic_store::{TrafficEdgeSchema, TrafficSnapshotSchema, TrafficSnapshotStore};
use crate::core::{BoxFuture, Clock, unix_clock};
use crate::exceptions::AppError;
use crate::python::{parse_float, strip};

/// SSE event name [`TrafficAggregator::flush`] sends after a new snapshot:
/// `DEFAULT_TRAFFIC_EVENT`.
pub const DEFAULT_TRAFFIC_EVENT: &str = "traffic_updated";

/// Answers the SSE channels (usually user ids) told that traffic changed:
/// Python's `TrafficAudienceResolver`.
pub type TrafficAudienceResolver =
    Arc<dyn Fn() -> BoxFuture<'static, Result<Vec<String>, AppError>> + Send + Sync>;

/// Who [`TrafficAggregator::flush`] tells about a new snapshot: Python's
/// `broker=` and `audience=`, which only exist together.
#[cfg(feature = "sse")]
#[derive(Clone)]
pub struct TrafficDelivery {
    /// Where the update is announced.
    pub broker: crate::sse::SseBroker,
    /// Who is told. The SDK never decides who sees what.
    pub audience: TrafficAudienceResolver,
}

#[cfg(feature = "sse")]
impl fmt::Debug for TrafficDelivery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TrafficDelivery")
            .field("broker", &self.broker)
            .finish_non_exhaustive()
    }
}

/// The keyword arguments of Python's `TrafficAggregator(...)`.
#[derive(Clone)]
pub struct TrafficAggregatorOptions {
    /// Trim radius, k, window and cleaning.
    pub privacy: TrafficPrivacy,
    /// Map-matching tuning.
    pub match_options: RoadMatchOptions,
    /// Where [`TrafficAggregator::flush`] saves the snapshot. `None` keeps
    /// it only in [`TrafficAggregator::snapshot`].
    pub store: Option<Arc<dyn TrafficSnapshotStore>>,
    /// Who [`TrafficAggregator::flush`] tells about a new snapshot. `None`
    /// tells nobody.
    #[cfg(feature = "sse")]
    pub delivery: Option<TrafficDelivery>,
    /// SSE event name of an update.
    pub event_name: String,
    /// Also measure the map-matching quality of every released stretch,
    /// published only per window and k-anonymously.
    pub quality: Option<MatchQualityOptions>,
    /// Counts the released positions far from every road, k-anonymously:
    /// the raw material of
    /// [`infer_road_candidates`](super::infer_road_candidates).
    pub density: Option<Arc<OffRoadDensity>>,
    /// Server time, in epoch seconds.
    pub clock: Clock,
}

impl Default for TrafficAggregatorOptions {
    fn default() -> Self {
        Self {
            privacy: DEFAULT_TRAFFIC_PRIVACY,
            match_options: ROAD_MATCH_DEFAULTS,
            store: None,
            #[cfg(feature = "sse")]
            delivery: None,
            event_name: DEFAULT_TRAFFIC_EVENT.to_owned(),
            quality: None,
            density: None,
            clock: unix_clock(),
        }
    }
}

impl fmt::Debug for TrafficAggregatorOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TrafficAggregatorOptions")
            .field("privacy", &self.privacy)
            .field("match_options", &self.match_options)
            .field("store", &self.store.is_some())
            .field("event_name", &self.event_name)
            .field("quality", &self.quality)
            .field("density", &self.density)
            .finish_non_exhaustive()
    }
}

/// One kept position, on the graph's plane.
#[derive(Clone, Copy)]
struct Fix {
    x: f64,
    y: f64,
    t: f64,
    coordinate: Coordinate,
}

impl Fix {
    fn distance(&self, x: f64, y: f64) -> f64 {
        python_hypot(self.x - x, self.y - y)
    }
}

/// Distance and time on the edge a device is on, not yet a sample. `t` is
/// the device time of the last step.
struct Carry {
    directed: usize,
    meters: f64,
    seconds: f64,
    t: f64,
}

/// In-memory state of one device's trip. Never stored, never exposed.
struct Trip {
    /// Where the trip started, plane meters.
    origin: (f64, f64),
    /// Latest kept position, for outliers and the end trim.
    last: Fix,
    /// Server time of the latest position, for the gap.
    seen_at: f64,
    /// Positions waiting to be far enough behind.
    pending: Vec<Fix>,
    /// Last aggregated position, joining the next stretch to the previous.
    tail: Option<Fix>,
    carry: Option<Carry>,
    /// Quality cell of the trip.
    cell: Vec<String>,
}

/// One device's pass over one directed edge.
struct Sample {
    t: f64,
    epoch: i64,
    token: Token,
    speed_mps: f64,
}

/// The device pseudonym: an HMAC under the process secret.
type Pseudonym = [u8; 32];

/// The samples of the window and the salts their hashes use.
#[derive(Default)]
struct Samples {
    salts: HashMap<i64, [u8; 32]>,
    by_edge: IndexMap<usize, Vec<Sample>>,
}

struct State {
    trips: IndexMap<Pseudonym, Trip>,
    samples: Samples,
    quality: Option<MatchQualityTracker>,
}

/// Parse an OSM `maxspeed` (`"50"`, `"30 mph"`, `60`) into km/h.
fn speed_limit_kmh(raw: Option<&Value>) -> Option<f64> {
    let limit: f64 = match raw? {
        Value::Number(number) => number.as_f64()?,
        Value::String(text) => {
            let text: String = strip(text).to_lowercase();
            match text.strip_suffix("mph") {
                Some(miles) => parse_float(strip(miles))? * 1.609_344,
                None => parse_float(&text)?,
            }
        }
        _ => return None,
    };
    (limit >= 0.0).then_some(limit)
}

/// Python's `statistics.median` of a non-empty list.
fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle: usize = values.len() / 2;
    if values.len() % 2 == 1 {
        values[middle]
    } else {
        f64::midpoint(values[middle - 1], values[middle])
    }
}

/// Speed per road from fleet positions, published only k-anonymously:
/// Python's `TrafficAggregator`.
///
/// Feed it with [`add_position`](Self::add_position) (every position of
/// every device), end trips with [`end_trip`](Self::end_trip) when known,
/// and call [`flush`](Self::flush) every 30-60 s: it releases what is far
/// enough behind each device, matches it to the roads, expires silent trips,
/// saves the new snapshot and tells the audience.
///
/// Share it in an [`Arc`]: every method takes `&self`, and the state sits
/// behind a lock that is never held across an `await`.
pub struct TrafficAggregator {
    graph: Arc<RoadGraph>,
    options: TrafficAggregatorOptions,
    secret: [u8; 32],
    state: Mutex<State>,
}

impl fmt::Debug for TrafficAggregator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TrafficAggregator")
            .field("graph", &self.graph)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl TrafficAggregator {
    /// An aggregator over `graph`.
    ///
    /// # Errors
    ///
    /// [`TrafficError`] when the privacy rules, the matching options or the
    /// quality options are not valid.
    pub fn new(
        graph: Arc<RoadGraph>,
        options: TrafficAggregatorOptions,
    ) -> Result<Self, TrafficError> {
        options.privacy.validate()?;
        options.match_options.validate()?;
        let quality: Option<MatchQualityTracker> = options
            .quality
            .clone()
            .map(|quality| MatchQualityTracker::new(quality, options.privacy.min_devices))
            .transpose()?;
        Ok(Self {
            graph,
            options,
            secret: random_bytes(),
            state: Mutex::new(State {
                trips: IndexMap::new(),
                samples: Samples::default(),
                quality,
            }),
        })
    }

    /// The road network positions are matched to.
    #[must_use]
    pub const fn graph(&self) -> &Arc<RoadGraph> {
        &self.graph
    }

    /// The options in use.
    #[must_use]
    pub const fn options(&self) -> &TrafficAggregatorOptions {
        &self.options
    }

    /// How many devices have an open trip in memory.
    #[must_use]
    pub fn active_trips(&self) -> usize {
        self.state().trips.len()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> f64 {
        (self.options.clock)()
    }

    fn pseudonym(&self, device_id: &str) -> Pseudonym {
        keyed_hash(&self.secret, &[device_id.as_bytes()])
    }

    /// Take one position of a device, answering whether it was kept for
    /// aggregation. The raw id is hashed at once and not kept.
    ///
    /// Dropped when `accuracy_m` is worse than `max_accuracy_m`; when it is
    /// not newer than the previous one; when it implies a move faster than
    /// `max_speed_kmh`; or when it is within `trim_radius_m` of where the
    /// trip started. A position after `trip_gap_seconds` of silence ends the
    /// previous trip and starts a new one.
    ///
    /// `dimensions` are the coarse values of the dimensions declared in
    /// [`MatchQualityOptions`] for this trip; the latest given applies to
    /// the whole trip, and `None` keeps them.
    ///
    /// # Errors
    ///
    /// [`TrafficError`] when `dimensions` comes without `quality`, or names
    /// an undeclared dimension or a value out of bounds. The position is not
    /// taken.
    pub fn add_position(
        &self,
        device_id: &str,
        position: &LivePositionSchema,
        dimensions: Option<&BTreeMap<String, String>>,
    ) -> Result<bool, TrafficError> {
        let mut state: MutexGuard<'_, State> = self.state();
        let cell: Option<Vec<String>> = match (dimensions, &state.quality) {
            (None, _) => None,
            (Some(_), None) => return Err(TrafficError::DimensionsWithoutQuality),
            (Some(dimensions), Some(quality)) => Some(quality.cell_of(dimensions)?),
        };
        let privacy: &TrafficPrivacy = &self.options.privacy;
        if position
            .accuracy_m
            .is_some_and(|accuracy| accuracy > privacy.max_accuracy_m)
        {
            return Ok(false);
        }
        let now: f64 = self.now();
        let key: Pseudonym = self.pseudonym(device_id);
        let coordinate: Coordinate = position.coordinate();
        let (x, y): (f64, f64) = self.graph.to_plane(&coordinate);
        #[expect(
            clippy::cast_precision_loss,
            reason = "epoch microseconds stay below 2^53 until the year 2255"
        )]
        let t: f64 = position.recorded_at.timestamp_micros() as f64 / 1e6;
        let fix: Fix = Fix {
            x,
            y,
            t,
            coordinate,
        };
        if state
            .trips
            .get(&key)
            .is_some_and(|trip| now - trip.seen_at > privacy.trip_gap_seconds)
        {
            self.finish(&mut state, &key);
        }
        let Some(trip) = state.trips.get_mut(&key) else {
            state.trips.insert(
                key,
                Trip {
                    origin: (x, y),
                    last: fix,
                    seen_at: now,
                    pending: Vec::new(),
                    tail: None,
                    carry: None,
                    cell: cell.unwrap_or_default(),
                },
            );
            return Ok(false);
        };
        if let Some(cell) = cell {
            trip.cell = cell;
        }
        if fix.t <= trip.last.t {
            return Ok(false);
        }
        let moved: f64 = fix.distance(trip.last.x, trip.last.y);
        if moved / (fix.t - trip.last.t) * 3.6 > privacy.max_speed_kmh {
            return Ok(false);
        }
        trip.last = fix;
        trip.seen_at = now;
        if fix.distance(trip.origin.0, trip.origin.1) < privacy.trim_radius_m {
            return Ok(false);
        }
        trip.pending.push(fix);
        Ok(true)
    }

    /// End a device's trip now: the trip, delivery or shift is over.
    ///
    /// What is still pending within `trim_radius_m` of the last position is
    /// dropped; the rest is aggregated. The trip state is forgotten.
    pub fn end_trip(&self, device_id: &str) {
        let key: Pseudonym = self.pseudonym(device_id);
        self.finish(&mut self.state(), &key);
    }

    /// Aggregate a trip's releasable rest and forget it, answering how many
    /// positions were released.
    fn finish(&self, state: &mut State, key: &Pseudonym) -> usize {
        let Some(mut trip) = state.trips.shift_remove(key) else {
            return 0;
        };
        let radius: f64 = self.options.privacy.trim_radius_m;
        let last: Fix = trip.last;
        let mut keep: Vec<Fix> = std::mem::take(&mut trip.pending);
        keep.retain(|fix| fix.distance(last.x, last.y) >= radius);
        self.aggregate(
            &mut state.samples,
            state.quality.as_mut(),
            key,
            &mut trip,
            &keep,
        );
        if let Some(carry) = trip.carry.take() {
            self.emit(&mut state.samples, key, &carry);
        }
        keep.len()
    }

    /// Release, match and aggregate what is far enough behind each device,
    /// answering how many positions were aggregated.
    ///
    /// Also ends trips silent for `trip_gap_seconds`, prunes samples older
    /// than the window and forgets salts no sample can use. CPU work with no
    /// `await`: with a large fleet, call it in
    /// `tokio::task::spawn_blocking`.
    pub fn process(&self) -> usize {
        let now: f64 = self.now();
        let privacy: &TrafficPrivacy = &self.options.privacy;
        let mut guard: MutexGuard<'_, State> = self.state();
        let state: &mut State = &mut guard;
        let mut released: usize = 0;
        let keys: Vec<Pseudonym> = state.trips.keys().copied().collect();
        for key in keys {
            let Some(trip) = state.trips.get_mut(&key) else {
                continue;
            };
            if now - trip.seen_at > privacy.trip_gap_seconds {
                released += self.finish(state, &key);
                continue;
            }
            let last: Fix = trip.last;
            let cut: usize = trip
                .pending
                .iter()
                .take_while(|fix| fix.distance(last.x, last.y) >= privacy.trim_radius_m)
                .count();
            if cut > 0 {
                let chunk: Vec<Fix> = trip.pending.drain(..cut).collect();
                self.aggregate(
                    &mut state.samples,
                    state.quality.as_mut(),
                    &key,
                    trip,
                    &chunk,
                );
                released += cut;
            }
        }
        self.prune(state, now);
        released
    }

    /// Match a released stretch and turn it into speed samples, updating
    /// the trip's `tail` and `carry`.
    fn aggregate(
        &self,
        samples: &mut Samples,
        quality: Option<&mut MatchQualityTracker>,
        key: &Pseudonym,
        trip: &mut Trip,
        chunk: &[Fix],
    ) {
        let Some(newest) = chunk.last() else {
            return;
        };
        if let Some(density) = &self.options.density {
            let radius: f64 = density.options().off_road_m;
            for fix in chunk {
                if self
                    .graph
                    .candidates_near(fix.x, fix.y, radius, 1)
                    .is_empty()
                {
                    density.add(key, &fix.coordinate, fix.t);
                }
            }
        }
        let fixes: Vec<Fix> = trip.tail.iter().chain(chunk).copied().collect();
        trip.tail = Some(*newest);
        if fixes.len() < 2 && quality.is_none() {
            return;
        }
        let points: Vec<Coordinate> = fixes.iter().map(|fix| fix.coordinate).collect();
        let times: Vec<Option<f64>> = fixes.iter().map(|fix| Some(fix.t)).collect();
        let matched: Result<RoadMatchResult<'_>, RoadMatchError> = match_to_roads(
            &points,
            &self.graph,
            &self.options.match_options,
            Some(&times),
        );
        let result: RoadMatchResult<'_> = match matched {
            Ok(result) => result,
            Err(error) => unreachable!("options are checked and every fix is timed: {error}"),
        };
        if fixes.len() >= 2 {
            self.accumulate(samples, key, trip, &fixes, &result);
        }
        if let Some(quality) = quality {
            let track: Vec<QualityTrackPoint> = fixes
                .iter()
                .map(|fix| QualityTrackPoint {
                    x: fix.x,
                    y: fix.y,
                    t: fix.t,
                })
                .collect();
            quality.record(
                self.now(),
                key,
                &trip.cell,
                &self.graph,
                &track,
                &result,
                fixes.len() - chunk.len(),
            );
        }
    }

    /// Spread distance and time of each step over the edges it drove.
    fn accumulate(
        &self,
        samples: &mut Samples,
        key: &Pseudonym,
        trip: &mut Trip,
        fixes: &[Fix],
        result: &RoadMatchResult<'_>,
    ) {
        let mut chain_of: Vec<Option<usize>> = vec![None; fixes.len()];
        for (number, route) in result.routes.iter().enumerate() {
            chain_of[route.first_fix..=route.last_fix].fill(Some(number));
        }
        let mut previous: Option<(usize, &MatchedFix<'_>)> = None;
        for (index, found) in result.matches.iter().enumerate() {
            let Some(found) = found.as_ref().filter(|found| !found.inferred) else {
                continue;
            };
            if let Some((before, from)) = previous
                && chain_of[before] == chain_of[index]
            {
                let elapsed: f64 = fixes[index].t - fixes[before].t;
                let pieces: Vec<(usize, f64)> = self.pieces(from, found);
                let total: f64 = python_sum(pieces.iter().map(|(_, meters)| *meters));
                if total > 0.0 && elapsed > 0.0 {
                    for (directed, meters) in pieces {
                        let piece: Carry = Carry {
                            directed,
                            meters,
                            seconds: elapsed * meters / total,
                            t: fixes[index].t,
                        };
                        self.carry(samples, key, trip, piece);
                    }
                }
            }
            previous = Some((index, found));
        }
    }

    /// The directed edges driven between two matched positions of a chain,
    /// with the meters driven on each.
    fn pieces(&self, from: &MatchedFix<'_>, to: &MatchedFix<'_>) -> Vec<(usize, f64)> {
        if from.directed == to.directed && to.offset_m >= from.offset_m {
            return vec![(from.directed, to.offset_m - from.offset_m)];
        }
        let graph: &RoadGraph = &self.graph;
        let target: usize = graph.directed(to.directed).from;
        let start = graph.directed(from.directed);
        let paths = graph.shortest_paths(start.to, [target], f64::INFINITY);
        let mut pieces: Vec<(usize, f64)> = vec![(from.directed, start.length - from.offset_m)];
        pieces.extend(
            graph
                .path_to(&paths, target)
                .into_iter()
                .map(|directed| (directed, graph.directed(directed).length)),
        );
        pieces.push((to.directed, to.offset_m));
        pieces
    }

    /// Add a piece to the open edge, closing the edge open before it.
    fn carry(&self, samples: &mut Samples, key: &Pseudonym, trip: &mut Trip, piece: Carry) {
        if let Some(open) = trip
            .carry
            .as_mut()
            .filter(|open| open.directed == piece.directed)
        {
            open.meters += piece.meters;
            open.seconds += piece.seconds;
            open.t = piece.t;
        } else if let Some(closed) = trip.carry.replace(piece) {
            self.emit(samples, key, &closed);
        }
    }

    /// Record one pass as a speed sample, if it is long, recent and
    /// plausible.
    fn emit(&self, samples: &mut Samples, key: &Pseudonym, pass: &Carry) {
        let privacy: &TrafficPrivacy = &self.options.privacy;
        if pass.meters < privacy.min_edge_coverage_m || pass.seconds <= 0.0 {
            return;
        }
        let speed_mps: f64 = pass.meters / pass.seconds;
        if speed_mps * 3.6 > privacy.max_speed_kmh
            || pass.t <= self.now() - f64::from(privacy.window_seconds)
        {
            return;
        }
        let epoch: i64 = window_of(pass.t, privacy.window_seconds);
        let salt: &[u8; 32] = samples.salts.entry(epoch).or_insert_with(random_bytes);
        let edge: String = self.graph.edge_key(pass.directed);
        let sample: Sample = Sample {
            t: pass.t,
            epoch,
            token: token(salt, &[key, b"|", edge.as_bytes()]),
            speed_mps,
        };
        samples
            .by_edge
            .entry(pass.directed)
            .or_default()
            .push(sample);
    }

    /// Drop samples older than the window and salts no sample can use, and
    /// close the finished density epochs and quality window.
    fn prune(&self, state: &mut State, now: f64) {
        let window: u32 = self.options.privacy.window_seconds;
        let horizon: f64 = now - f64::from(window);
        state.samples.by_edge.retain(|_, passes| {
            passes.retain(|sample| sample.t > horizon);
            !passes.is_empty()
        });
        let oldest: i64 = window_of(horizon, window);
        state.samples.salts.retain(|epoch, _| *epoch >= oldest);
        if let Some(density) = &self.options.density {
            density.roll(now);
        }
        if let Some(quality) = &mut state.quality {
            quality.roll(now);
        }
    }

    /// The k-anonymous edges of the current window, sorted by `edge_id`.
    pub fn snapshot(&self) -> TrafficSnapshotSchema {
        let now: f64 = self.now();
        let mut state: MutexGuard<'_, State> = self.state();
        self.prune(&mut state, now);
        let min_devices: usize = self.options.privacy.min_devices;
        let mut edges: Vec<TrafficEdgeSchema> = state
            .samples
            .by_edge
            .iter()
            .filter_map(|(&directed, passes)| {
                let mut per_epoch: HashMap<i64, HashSet<Token>> = HashMap::new();
                for sample in passes {
                    per_epoch
                        .entry(sample.epoch)
                        .or_default()
                        .insert(sample.token);
                }
                let devices: usize = per_epoch.values().map(HashSet::len).max()?;
                (devices >= min_devices).then(|| self.edge(directed, passes, devices))
            })
            .collect();
        edges.sort_by(|left, right| left.edge_id.cmp(&right.edge_id));
        TrafficSnapshotSchema {
            generated_at: Some(from_timestamp(now)),
            window_seconds: Some(self.options.privacy.window_seconds),
            min_devices: Some(min_devices as u64),
            edges,
            quality: state
                .quality
                .as_mut()
                .map(|quality| quality.snapshot(self.now())),
        }
    }

    /// What is published for one directed edge.
    fn edge(&self, directed: usize, passes: &[Sample], devices: usize) -> TrafficEdgeSchema {
        let (start, end): (Coordinate, Coordinate) = self.graph.edge_coordinates(directed);
        let speeds: Vec<f64> = passes.iter().map(|sample| sample.speed_mps).collect();
        let road = &self.graph.edges()[self.graph.directed(directed).edge];
        TrafficEdgeSchema {
            edge_id: strip(&self.graph.edge_key(directed)).to_owned(),
            start,
            end,
            speed_kmh: python_round(median(speeds) * 3.6, 1),
            devices: devices as u64,
            speed_limit_kmh: speed_limit_kmh(road.data.get("maxspeed")),
        }
    }

    /// The map-matching quality of the last closed quality window: the
    /// default schema before the first one closed, `None` when the
    /// aggregator does not measure quality.
    pub fn quality_snapshot(&self) -> Option<MatchQualitySnapshotSchema> {
        let now: f64 = self.now();
        self.state()
            .quality
            .as_mut()
            .map(|quality| quality.snapshot(now))
    }

    /// Process, publish the snapshot to the store and tell the audience,
    /// answering the snapshot just published.
    ///
    /// The snapshot is saved for twice the window. Each recipient gets one
    /// event with `generated_at` and the number of `edges`; the client
    /// re-reads its box on it.
    ///
    /// # Errors
    ///
    /// The error of the store, of the audience resolver or of the broker's
    /// bus.
    pub async fn flush(&self) -> Result<TrafficSnapshotSchema, AppError> {
        self.process();
        let snapshot: TrafficSnapshotSchema = self.snapshot();
        if let Some(store) = &self.options.store {
            let ttl_seconds: u64 = u64::from(self.options.privacy.window_seconds) * 2;
            store.save(&snapshot, ttl_seconds).await?;
        }
        #[cfg(feature = "sse")]
        if let Some(delivery) = &self.options.delivery {
            self.announce(delivery, &snapshot).await?;
        }
        Ok(snapshot)
    }

    /// Tell each recipient once that traffic changed.
    #[cfg(feature = "sse")]
    async fn announce(
        &self,
        delivery: &TrafficDelivery,
        snapshot: &TrafficSnapshotSchema,
    ) -> Result<(), AppError> {
        let payload: Value = serde_json::json!({
            "generated_at": crate::python::isoformat(&from_timestamp(self.now())),
            "edges": snapshot.edges.len(),
        });
        let mut told: HashSet<String> = HashSet::new();
        for recipient in (delivery.audience)().await? {
            if !told.insert(recipient.clone()) {
                continue;
            }
            delivery
                .broker
                .publish(
                    &recipient,
                    crate::sse::SseData::Json(payload.clone()),
                    crate::sse::PublishOptions {
                        event: Some(self.options.event_name.clone()),
                        ..crate::sse::PublishOptions::default()
                    },
                )
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use chrono::DateTime;

    use super::{
        MatchQualityOptions, RoadGraph, TrafficAggregator, TrafficAggregatorOptions, TrafficPrivacy,
    };
    use crate::geo::{Coordinate, LivePositionSchema, RoadEdge};

    /// A multiple of the 300 s window.
    const START: i64 = 1_793_534_400;

    fn aggregator(options: TrafficAggregatorOptions) -> (TrafficAggregator, Arc<AtomicI64>) {
        let nodes: Vec<Coordinate> = (0..31)
            .map(|block| Coordinate::new(-5.09, -42.8 + 0.0009 * f64::from(block)))
            .collect();
        let edges: Vec<RoadEdge> = (0..30)
            .map(|block| RoadEdge::new(block, block + 1))
            .collect();
        let graph: RoadGraph = RoadGraph::new(nodes, edges, true).expect("graph");
        let now: Arc<AtomicI64> = Arc::new(AtomicI64::new(START));
        let reading: Arc<AtomicI64> = Arc::clone(&now);
        let options: TrafficAggregatorOptions = TrafficAggregatorOptions {
            clock: Arc::new(move || {
                f64::from(u32::try_from(reading.load(Ordering::SeqCst)).expect("u32"))
            }),
            ..options
        };
        let aggregator: TrafficAggregator =
            TrafficAggregator::new(Arc::new(graph), options).expect("options");
        (aggregator, now)
    }

    fn drive(aggregator: &TrafficAggregator, now: &AtomicI64, device: &str, start: i64) {
        for second in 0..200 {
            let at: i64 = start + i64::from(second);
            now.store(at, Ordering::SeqCst);
            let position: LivePositionSchema = LivePositionSchema {
                lat: -5.09,
                lng: -42.8 + 0.000_09 * f64::from(second),
                accuracy_m: None,
                speed_kmh: None,
                heading: None,
                recorded_at: DateTime::from_timestamp(at, 0).expect("instant"),
            };
            aggregator
                .add_position(device, &position, None)
                .expect("no dimensions");
            if second % 20 == 19 {
                aggregator.process();
            }
        }
    }

    #[test]
    fn samples_of_two_edges_or_windows_share_no_hash() {
        let (aggregator, now) = aggregator(TrafficAggregatorOptions::default());
        drive(&aggregator, &now, "plate-ABC1D23", START + 100);
        aggregator.end_trip("plate-ABC1D23");
        let state = aggregator.state();
        let mut places: HashMap<[u8; 16], HashSet<(usize, i64)>> = HashMap::new();
        for (directed, passes) in &state.samples.by_edge {
            for sample in passes {
                places
                    .entry(sample.token)
                    .or_default()
                    .insert((*directed, sample.epoch));
            }
        }
        let epochs: HashSet<i64> = places.values().flatten().map(|place| place.1).collect();
        assert!(places.len() > 5);
        assert_eq!(epochs.len(), 1);
        assert!(places.values().all(|found| found.len() == 1));
        drop(state);
        drive(&aggregator, &now, "plate-ABC1D23", START + 300);
        let state = aggregator.state();
        assert_eq!(state.samples.salts.len(), 2);
        assert!(
            state
                .samples
                .by_edge
                .values()
                .flatten()
                .filter(|sample| !epochs.contains(&sample.epoch))
                .all(|sample| !places.contains_key(&sample.token))
        );
    }

    #[test]
    fn salts_and_samples_are_forgotten_after_the_window() {
        let (aggregator, now) = aggregator(TrafficAggregatorOptions::default());
        drive(&aggregator, &now, "a", START + 10);
        assert!(!aggregator.state().samples.salts.is_empty());
        now.fetch_add(900, Ordering::SeqCst);
        aggregator.process();
        let state = aggregator.state();
        assert!(state.trips.is_empty());
        assert!(state.samples.by_edge.is_empty());
        assert!(state.samples.salts.is_empty());
    }

    #[test]
    fn a_trip_without_dimensions_counts_as_unknown() {
        let (aggregator, now) = aggregator(TrafficAggregatorOptions {
            privacy: TrafficPrivacy {
                min_devices: 2,
                ..TrafficPrivacy::default()
            },
            quality: Some(MatchQualityOptions {
                dimensions: vec!["os".to_owned()],
                ..MatchQualityOptions::default()
            }),
            ..TrafficAggregatorOptions::default()
        });
        drive(&aggregator, &now, "a", START);
        drive(&aggregator, &now, "b", START + 5);
        now.store(START + 3600, Ordering::SeqCst);
        let snapshot = aggregator.quality_snapshot().expect("measured");
        assert_eq!(snapshot.cells.len(), 1);
        assert_eq!(snapshot.cells[0].dimensions["os"], "unknown");
        assert_eq!(snapshot.cells[0].devices, 2);
    }
}
