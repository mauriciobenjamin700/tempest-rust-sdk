//! Map-matching, putting a GPS trace on the roads it drove: the port of
//! `tempest_fastapi_sdk.geo.map_matching`.
//!
//! The method of Newson & Krumm (2009). Each fix's candidates are the
//! nearest roads, scored by a Gaussian on the distance; consecutive
//! candidates are linked by an exponential on how much the network distance
//! differs from the straight line between the fixes; Viterbi picks the most
//! likely sequence.

use std::collections::HashMap;
use std::fmt;

use indexmap::IndexMap;

use super::road_graph::{Directed, RoadCandidate, RoadEdge, RoadGraph, ShortestPaths};
use super::schemas::Coordinate;
use super::support::python_hypot;
use crate::python::repr_float;

/// Tuning of the model behind [`match_to_roads`]: `RoadMatchOptions`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoadMatchOptions {
    /// GPS noise, standard deviation in meters.
    pub sigma_m: f64,
    /// Scale of the transition, in meters: a move costs
    /// `|straight - network| / beta_m`.
    pub beta_m: f64,
    /// Roads farther than this from a fix are not candidates.
    pub radius_m: f64,
    /// At most this many nearest roads per fix.
    pub max_candidates: usize,
    /// A transition whose network distance exceeds the straight line by more
    /// than this is impossible; it bounds the shortest-path search.
    pub max_detour_m: f64,
    /// Extra detour allowed per second between two timed fixes, in meters.
    /// A sparse source (a fix every 5-30 s) turns corners between fixes; a
    /// bound fixed for 1 Hz would break its chain. `0` turns it off.
    pub detour_per_second_m: f64,
    /// Intervals longer than this, in seconds, grant no more detour.
    pub max_interval_s: f64,
    /// A fix closer than this to the previous kept fix skips the model.
    /// `None` is `2 * sigma_m`.
    pub min_spacing_m: Option<f64>,
}

/// Default tuning: `ROAD_MATCH_DEFAULTS`.
///
/// Ported from `tempest-react-sdk`'s `ROAD_MATCH_DEFAULTS`, chosen there by
/// sweeping every knob on the Kubicka et al. dataset (100 real drives):
/// 92.33% of the fixes on the right road.
pub const ROAD_MATCH_DEFAULTS: RoadMatchOptions = RoadMatchOptions {
    sigma_m: 7.0,
    beta_m: 3.0,
    radius_m: 200.0,
    max_candidates: 16,
    max_detour_m: 100.0,
    detour_per_second_m: 2.0,
    max_interval_s: 60.0,
    min_spacing_m: None,
};

impl Default for RoadMatchOptions {
    fn default() -> Self {
        ROAD_MATCH_DEFAULTS
    }
}

impl RoadMatchOptions {
    /// Check the numbers. [`match_to_roads`] does it on every call; call it
    /// at startup to fail early.
    ///
    /// # Errors
    ///
    /// [`RoadMatchError::InvalidOption`] when a value is not a positive
    /// finite number (`0` is allowed in `min_spacing_m` and
    /// `detour_per_second_m`) or `max_candidates` is `0`.
    pub fn validate(&self) -> Result<(), RoadMatchError> {
        let invalid = |name: &str, value: f64| -> Result<(), RoadMatchError> {
            Err(RoadMatchError::InvalidOption(format!(
                "road matching: invalid {name} ({})",
                repr_float(value)
            )))
        };
        for (name, value) in [
            ("sigma_m", self.sigma_m),
            ("beta_m", self.beta_m),
            ("radius_m", self.radius_m),
            ("max_detour_m", self.max_detour_m),
            ("max_interval_s", self.max_interval_s),
        ] {
            if !value.is_finite() || value <= 0.0 {
                return invalid(name, value);
            }
        }
        for (name, value) in [
            ("detour_per_second_m", Some(self.detour_per_second_m)),
            ("min_spacing_m", self.min_spacing_m),
        ] {
            if let Some(value) = value.filter(|value| !value.is_finite() || *value < 0.0) {
                return invalid(name, value);
            }
        }
        if self.max_candidates < 1 {
            return Err(RoadMatchError::InvalidOption(
                "road matching: max_candidates must be a positive int".to_owned(),
            ));
        }
        Ok(())
    }

    /// The pre-filter distance used: `min_spacing_m`, or `2 * sigma_m`.
    #[must_use]
    pub fn spacing_m(&self) -> f64 {
        self.min_spacing_m.unwrap_or(2.0 * self.sigma_m)
    }
}

/// Why [`match_to_roads`] refused its arguments: Python's `ValueError`, with
/// the same messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoadMatchError {
    /// A tuning value out of its domain.
    InvalidOption(String),
    /// `timestamps` does not have one entry per fix.
    Timestamps {
        /// How many timestamps came.
        timestamps: usize,
        /// How many fixes came.
        fixes: usize,
    },
}

impl fmt::Display for RoadMatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOption(message) => formatter.write_str(message),
            Self::Timestamps { timestamps, fixes } => write!(
                formatter,
                "match_to_roads: {timestamps} timestamps for {fixes} fixes"
            ),
        }
    }
}

impl std::error::Error for RoadMatchError {}

/// A directed pass over one of the graph's edges: `RoadTraversal`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoadTraversal<'g> {
    /// The edge, borrowed from the graph.
    pub edge: &'g RoadEdge,
    /// Index of the edge in [`RoadGraph::edges`].
    pub edge_index: usize,
    /// `true` when a two-way edge is driven `end → start`.
    pub reversed: bool,
}

/// Where one fix landed on the network: `MatchedFix`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchedFix<'g> {
    /// The edge, borrowed from the graph.
    pub edge: &'g RoadEdge,
    /// Index of the edge in [`RoadGraph::edges`].
    pub edge_index: usize,
    /// Driven `end → start`.
    pub reversed: bool,
    /// Directed edge index in the graph.
    pub directed: usize,
    /// The fix projected onto the edge.
    pub point: Coordinate,
    /// Meters from the fix to `point`.
    pub distance_m: f64,
    /// Meters from the start of the edge, in the direction of travel, to
    /// `point`.
    pub offset_m: f64,
    /// `true` for a fix the model skipped (within the spacing of the
    /// previous kept fix), projected onto that fix's edge.
    pub inferred: bool,
}

/// One unbroken run of the matched route: `MatchedRoute`.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchedRoute<'g> {
    /// Edges driven, in order, consecutive repeats collapsed, including the
    /// ones recovered between fixes.
    pub edges: Vec<RoadTraversal<'g>>,
    /// Index of the first fix of this run.
    pub first_fix: usize,
    /// Index of the last fix of this run.
    pub last_fix: usize,
}

/// Output of [`match_to_roads`]: `RoadMatchResult`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoadMatchResult<'g> {
    /// One per input fix, same order; `None` when no road was in reach.
    pub matches: Vec<Option<MatchedFix<'g>>>,
    /// One per unbroken chain.
    pub routes: Vec<MatchedRoute<'g>>,
    /// Times the chain broke and restarted.
    pub breaks: usize,
    /// Fixes skipped by the spacing rule.
    pub dropped: usize,
    /// Fixes with no road within `radius_m`.
    pub unmatched: usize,
}

/// A fix attached to the column before it instead of getting its own:
/// skipped by spacing (`dropped`) or out of reach.
struct Follower {
    fix: usize,
    x: f64,
    y: f64,
    dropped: bool,
}

/// One Viterbi column. `time` is `NaN` for an untimed fix; `start` says it
/// (re)starts a chain.
struct Column {
    fix: usize,
    x: f64,
    y: f64,
    time: f64,
    candidates: Vec<RoadCandidate>,
    score: Vec<f64>,
    back: Vec<usize>,
    start: bool,
    followers: Vec<Follower>,
}

/// The scores of a column being filled, and the bound on a transition.
struct Transition<'c> {
    previous: &'c Column,
    straight: f64,
    limit: f64,
    beta: f64,
    score: Vec<f64>,
    back: Vec<usize>,
}

impl Transition<'_> {
    /// Offer the move from the previous candidate `from` to `to` over
    /// `route` meters of network.
    fn consider(&mut self, from: usize, to: usize, route: f64) {
        if route > self.limit {
            return;
        }
        let value: f64 = self.previous.score[from] - (route - self.straight).abs() / self.beta;
        if value > self.score[to] {
            self.score[to] = value;
            self.back[to] = from;
        }
    }
}

/// Fill one Viterbi column from the previous one.
///
/// One bounded Dijkstra per distinct end node of the previous candidates.
/// When no previous candidate reaches any current one, the column restarts
/// the chain from its emissions alone. An untimed fix, a repeated clock and
/// one that goes back grant no slack.
fn advance(
    graph: &RoadGraph,
    previous: Option<&Column>,
    column: &mut Column,
    options: &RoadMatchOptions,
) {
    let count: usize = column.candidates.len();
    let emission: Vec<f64> = column
        .candidates
        .iter()
        .map(|candidate| {
            let deviations: f64 = candidate.distance / options.sigma_m;
            -0.5 * (deviations * deviations)
        })
        .collect();
    column.start = true;
    column.back = vec![0; count];
    if let Some(previous) = previous {
        let straight: f64 = python_hypot(column.x - previous.x, column.y - previous.y);
        let elapsed: f64 = column.time - previous.time;
        let elapsed: f64 = if elapsed > 0.0 { elapsed } else { 0.0 };
        let slack: f64 = options.detour_per_second_m * elapsed.min(options.max_interval_s);
        let mut transition: Transition<'_> = Transition {
            previous,
            straight,
            limit: straight + options.max_detour_m + slack,
            beta: options.beta_m,
            score: vec![f64::NEG_INFINITY; count],
            back: vec![0; count],
        };
        transitions(graph, &column.candidates, &mut transition);
        if transition
            .score
            .iter()
            .any(|score| *score > f64::NEG_INFINITY)
        {
            column.start = false;
            column.score = transition
                .score
                .iter()
                .zip(&emission)
                .map(|(score, emission)| score + emission)
                .collect();
            column.back = transition.back;
            return;
        }
    }
    column.score = emission;
}

/// Offer every move from the previous column to `candidates`: along the
/// same edge first, then through the network.
fn transitions(graph: &RoadGraph, candidates: &[RoadCandidate], transition: &mut Transition<'_>) {
    let previous: &Column = transition.previous;
    let mut by_directed: HashMap<usize, Vec<usize>> = HashMap::new();
    for (to, candidate) in candidates.iter().enumerate() {
        by_directed.entry(candidate.directed).or_default().push(to);
    }
    let mut by_end: IndexMap<usize, Vec<usize>> = IndexMap::new();
    for (from, candidate) in previous.candidates.iter().enumerate() {
        if previous.score[from] == f64::NEG_INFINITY {
            continue;
        }
        for &to in by_directed.get(&candidate.directed).into_iter().flatten() {
            if candidates[to].offset >= candidate.offset {
                transition.consider(from, to, candidates[to].offset - candidate.offset);
            }
        }
        by_end
            .entry(graph.directed(candidate.directed).to)
            .or_default()
            .push(from);
    }
    let targets: Vec<usize> = candidates
        .iter()
        .map(|candidate| graph.directed(candidate.directed).from)
        .collect();
    let remaining = |from: usize| -> f64 {
        let candidate: &RoadCandidate = &previous.candidates[from];
        graph.directed(candidate.directed).length - candidate.offset
    };
    for (end, group) in by_end {
        let rest: f64 = group
            .iter()
            .map(|&from| remaining(from))
            .fold(f64::INFINITY, f64::min);
        if rest > transition.limit {
            continue;
        }
        let paths: ShortestPaths =
            graph.shortest_paths(end, targets.iter().copied(), transition.limit - rest);
        for (to, target) in targets.iter().enumerate() {
            let Some(via) = paths.dist.get(target) else {
                continue;
            };
            for &from in &group {
                transition.consider(from, to, remaining(from) + via + candidates[to].offset);
            }
        }
    }
}

/// Index of the best state of a column, the first on ties.
fn best(column: &Column) -> usize {
    let mut at: usize = 0;
    for (index, score) in column.score.iter().enumerate() {
        if *score > column.score[at] {
            at = index;
        }
    }
    at
}

/// The chosen state of each column, walked newest to oldest; a chain start
/// cuts the walk.
fn backtrack(columns: &[Column]) -> Vec<usize> {
    let mut states: Vec<usize> = vec![0; columns.len()];
    let mut next: Option<(&Column, usize)> = None;
    for (index, column) in columns.iter().enumerate().rev() {
        let state: usize = match next {
            Some((after, state)) if !after.start => after.back[state],
            _ => best(column),
        };
        states[index] = state;
        next = Some((column, state));
    }
    states
}

fn to_match<'g>(graph: &'g RoadGraph, candidate: &RoadCandidate, inferred: bool) -> MatchedFix<'g> {
    let entry: &Directed = graph.directed(candidate.directed);
    MatchedFix {
        edge: &graph.edges()[entry.edge],
        edge_index: entry.edge,
        reversed: entry.reversed,
        directed: candidate.directed,
        point: graph.from_plane(candidate.px, candidate.py),
        distance_m: candidate.distance,
        offset_m: candidate.offset,
        inferred,
    }
}

fn traversal(graph: &RoadGraph, directed: usize) -> RoadTraversal<'_> {
    let entry: &Directed = graph.directed(directed);
    RoadTraversal {
        edge: &graph.edges()[entry.edge],
        edge_index: entry.edge,
        reversed: entry.reversed,
    }
}

/// The columns of a trace and what was skipped while building them.
struct Lattice {
    columns: Vec<Column>,
    breaks: usize,
    dropped: usize,
    unmatched: usize,
}

fn lattice(
    fixes: &[Coordinate],
    graph: &RoadGraph,
    options: &RoadMatchOptions,
    timestamps: Option<&[Option<f64>]>,
) -> Lattice {
    let spacing: f64 = options.spacing_m();
    let mut out: Lattice = Lattice {
        columns: Vec::new(),
        breaks: 0,
        dropped: 0,
        unmatched: 0,
    };
    for (fix, coordinate) in fixes.iter().enumerate() {
        let (x, y): (f64, f64) = graph.to_plane(coordinate);
        if let Some(last) = out.columns.last_mut()
            && python_hypot(x - last.x, y - last.y) < spacing
        {
            last.followers.push(Follower {
                fix,
                x,
                y,
                dropped: true,
            });
            out.dropped += 1;
            continue;
        }
        let candidates: Vec<RoadCandidate> =
            graph.candidates_near(x, y, options.radius_m, options.max_candidates);
        if candidates.is_empty() {
            out.unmatched += 1;
            if let Some(last) = out.columns.last_mut() {
                last.followers.push(Follower {
                    fix,
                    x,
                    y,
                    dropped: false,
                });
            }
            continue;
        }
        let mut column: Column = Column {
            fix,
            x,
            y,
            time: timestamps
                .and_then(|timestamps| timestamps[fix])
                .unwrap_or(f64::NAN),
            candidates,
            score: Vec::new(),
            back: Vec::new(),
            start: true,
            followers: Vec::new(),
        };
        advance(graph, out.columns.last(), &mut column, options);
        if column.start && !out.columns.is_empty() {
            out.breaks += 1;
        }
        out.columns.push(column);
    }
    out
}

/// The edges driven, one route per chain, with the ones between two fixes
/// recovered by the shortest path.
fn routes<'g>(graph: &'g RoadGraph, columns: &[Column], states: &[usize]) -> Vec<MatchedRoute<'g>> {
    let mut routes: Vec<MatchedRoute<'g>> = Vec::new();
    let mut last_directed: Option<usize> = None;
    let mut before: Option<&RoadCandidate> = None;
    for (column, &state) in columns.iter().zip(states) {
        let current: &RoadCandidate = &column.candidates[state];
        let mut driven: Vec<usize> = Vec::new();
        match before {
            Some(previous) if !column.start => {
                if previous.directed != current.directed || current.offset < previous.offset {
                    let target: usize = graph.directed(current.directed).from;
                    let paths: ShortestPaths = graph.shortest_paths(
                        graph.directed(previous.directed).to,
                        [target],
                        f64::INFINITY,
                    );
                    driven = graph.path_to(&paths, target);
                }
            }
            _ => {
                routes.push(MatchedRoute {
                    edges: Vec::new(),
                    first_fix: column.fix,
                    last_fix: column.fix,
                });
                last_directed = None;
            }
        }
        driven.push(current.directed);
        if let Some(route) = routes.last_mut() {
            for directed in driven {
                if last_directed != Some(directed) {
                    last_directed = Some(directed);
                    route.edges.push(traversal(graph, directed));
                }
            }
            route.last_fix = column
                .followers
                .last()
                .map_or(column.fix, |follower| follower.fix);
        }
        before = Some(current);
    }
    routes
}

/// Match a GPS trace to a road network: `match_to_roads`.
///
/// - **Breaks**: when no transition is possible (a gap, a missing road) the
///   chain restarts at that fix; `routes` gets one entry per chain.
/// - **Close fixes** (within the spacing of the last kept one) skip the
///   model and are projected onto that fix's edge, `inferred`.
/// - **No road in reach**: the match is `None` and the chain goes on.
/// - **Sparse fixes**: pass `timestamps` (epoch seconds, one per fix) and
///   the detour allowed between two fixes grows with the interval. A
///   missing or `NaN` time, a repeated one or one that goes back grants no
///   slack.
///
/// CPU-bound: from async code, run it in `tokio::task::spawn_blocking` when
/// the trace is long.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, ROAD_MATCH_DEFAULTS, RoadEdge, RoadGraph, match_to_roads};
///
/// let graph = RoadGraph::new(
///     vec![Coordinate::new(-5.09, -42.80), Coordinate::new(-5.09, -42.79)],
///     vec![RoadEdge::new(0, 1)],
///     false,
/// )
/// .unwrap();
/// let trace = [Coordinate::new(-5.09005, -42.799), Coordinate::new(-5.08996, -42.798)];
/// let result = match_to_roads(&trace, &graph, &ROAD_MATCH_DEFAULTS, None).unwrap();
/// assert_eq!(result.routes.len(), 1);
/// assert!((result.matches[0].unwrap().point.latitude - -5.09).abs() < 1e-9);
/// ```
///
/// # Errors
///
/// [`RoadMatchError`] when an option is out of its domain or `timestamps`
/// does not have one entry per fix.
pub fn match_to_roads<'g>(
    fixes: &[Coordinate],
    graph: &'g RoadGraph,
    options: &RoadMatchOptions,
    timestamps: Option<&[Option<f64>]>,
) -> Result<RoadMatchResult<'g>, RoadMatchError> {
    options.validate()?;
    if let Some(timestamps) = timestamps
        && timestamps.len() != fixes.len()
    {
        return Err(RoadMatchError::Timestamps {
            timestamps: timestamps.len(),
            fixes: fixes.len(),
        });
    }
    let lattice: Lattice = lattice(fixes, graph, options, timestamps);
    let states: Vec<usize> = backtrack(&lattice.columns);
    let mut matches: Vec<Option<MatchedFix<'g>>> = vec![None; fixes.len()];
    for (column, &state) in lattice.columns.iter().zip(&states) {
        let chosen: &RoadCandidate = &column.candidates[state];
        matches[column.fix] = Some(to_match(graph, chosen, false));
        for follower in column.followers.iter().filter(|follower| follower.dropped) {
            let projected: RoadCandidate =
                graph.project_onto(chosen.directed, follower.x, follower.y);
            matches[follower.fix] = Some(to_match(graph, &projected, true));
        }
    }
    Ok(RoadMatchResult {
        matches,
        routes: routes(graph, &lattice.columns, &states),
        breaks: lattice.breaks,
        dropped: lattice.dropped,
        unmatched: lattice.unmatched,
    })
}
