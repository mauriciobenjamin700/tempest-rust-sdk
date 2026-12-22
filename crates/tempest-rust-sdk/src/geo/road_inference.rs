//! Roads the base map lacks, inferred from anonymous fleet density: the port
//! of `tempest_fastapi_sdk.geo.road_inference`.
//!
//! [`infer_road_candidates`] turns the dense cells of an [`OffRoadDensity`]
//! into lines (morphological closing, Zhang-Suen thinning, skeleton to
//! polylines, Douglas-Peucker) and keeps the ones mostly away from every road
//! of the graph. Nothing is added to the graph: a candidate goes to human
//! review, and [`road_candidates_geojson`] opens in JOSM or QGIS.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::geometry::path_length_km;
use super::off_road_density::{Cell, OffRoadDensity, centre};
use super::road_graph::{RoadCandidate, RoadGraph};
use super::schemas::Coordinate;
use super::support::{python_hypot, python_round, python_sum};
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, literal};

/// Clockwise from north (`+y`).
const NEIGHBOURS_8: [Cell; 8] = [
    (0, 1),
    (1, 1),
    (1, 0),
    (1, -1),
    (0, -1),
    (-1, -1),
    (-1, 0),
    (-1, 1),
];
const ORTHOGONAL: [Cell; 4] = [(0, 1), (1, 0), (0, -1), (-1, 0)];
const DIAGONAL: [Cell; 4] = [(1, 1), (1, -1), (-1, -1), (-1, 1)];

/// What a [`RoadCandidateSchema`] is: Python's `Literal["candidate"]`.
/// Nothing enters the map without a person accepting it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RoadCandidateStatus {
    /// Waiting for human review.
    #[default]
    Candidate,
}

impl FromInput for RoadCandidateStatus {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &[("candidate", Self::Candidate)], loc, errors)
    }
}

/// A road the fleet drives that the graph does not have, for review:
/// `RoadCandidateSchema`.
#[derive(Debug, Clone, PartialEq, Serialize, crate::Schema)]
pub struct RoadCandidateSchema {
    /// Always `candidate`: human review decides.
    #[schema(title = "Status", default)]
    pub status: RoadCandidateStatus,
    /// The inferred centerline.
    #[schema(title = "Coordinates", default)]
    pub coordinates: Vec<Coordinate>,
    /// Length of the centerline, in meters.
    #[schema(title = "Length (m)", ge = 0)]
    pub length_m: f64,
    /// Off-road positions behind it.
    #[schema(title = "Points", ge = 0)]
    pub points: u64,
    /// Largest committed device count of its cells (per-epoch distinct
    /// devices, summed over the epochs).
    #[schema(title = "Devices", ge = 0)]
    pub devices: u64,
    /// Share of the line farther than `off_road_m` from every known road.
    #[schema(title = "Novel fraction", ge = 0, le = 1)]
    pub novel_fraction: f64,
}

/// The keyword arguments of Python's `infer_road_candidates(...)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InferRoadCandidatesOptions {
    /// Least positions for a cell to count.
    pub min_points: u64,
    /// Shorter lines are dropped (spurs, noise), in meters.
    pub min_length_m: f64,
    /// Least share of the line away from every road.
    pub min_novel_fraction: f64,
    /// An end of a line within this distance of a road, in meters, is
    /// extended to its projection on that road, so the candidate shows where
    /// it joins the network. `None` is twice the density's `off_road_m`; `0`
    /// disables it.
    pub connect_m: Option<f64>,
}

impl Default for InferRoadCandidatesOptions {
    fn default() -> Self {
        Self {
            min_points: 3,
            min_length_m: 40.0,
            min_novel_fraction: 0.8,
            connect_m: None,
        }
    }
}

const fn step(cell: Cell, offset: Cell) -> Cell {
    (cell.0 + offset.0, cell.1 + offset.1)
}

/// Morphological closing (3x3 dilation, then erosion): one-cell holes and
/// gaps are filled.
fn closing(cells: &HashSet<Cell>) -> HashSet<Cell> {
    let mut dilated: HashSet<Cell> = cells.clone();
    for &cell in cells {
        dilated.extend(NEIGHBOURS_8.map(|offset| step(cell, offset)));
    }
    dilated
        .iter()
        .copied()
        .filter(|&cell| {
            NEIGHBOURS_8
                .iter()
                .all(|&offset| dilated.contains(&step(cell, offset)))
        })
        .collect()
}

/// Whether Zhang-Suen removes `cell` in the first or the second sub-step.
fn removable(skeleton: &HashSet<Cell>, cell: Cell, first: bool) -> bool {
    let near: [bool; 8] = NEIGHBOURS_8.map(|offset| skeleton.contains(&step(cell, offset)));
    let count: usize = near.iter().filter(|&&set| set).count();
    if !(2..=6).contains(&count) {
        return false;
    }
    let rises: usize = (0..8).filter(|&i| !near[i] && near[(i + 1) % 8]).count();
    if rises != 1 {
        return false;
    }
    let [north, _, east, _, south, _, west, _] = near;
    if first {
        !(east && south && (north || west))
    } else {
        !(north && west && (east || south))
    }
}

/// Zhang-Suen thinning of a cell set down to a one-cell skeleton.
fn thin(cells: HashSet<Cell>) -> HashSet<Cell> {
    let mut skeleton: HashSet<Cell> = cells;
    loop {
        let mut changed: bool = false;
        for first in [true, false] {
            let remove: Vec<Cell> = skeleton
                .iter()
                .copied()
                .filter(|&cell| removable(&skeleton, cell, first))
                .collect();
            changed |= !remove.is_empty();
            for cell in remove {
                skeleton.remove(&cell);
            }
        }
        if !changed {
            return skeleton;
        }
    }
}

/// Skeleton neighbors of a cell. A diagonal one that an orthogonal one also
/// touches is left out, so a staircase reads as a line and not as a chain of
/// junctions.
fn adjacent(skeleton: &HashSet<Cell>, cell: Cell) -> Vec<Cell> {
    let present = |offsets: [Cell; 4]| {
        offsets
            .map(|offset| step(cell, offset))
            .into_iter()
            .filter(|near| skeleton.contains(near))
    };
    let mut found: Vec<Cell> = present(ORTHOGONAL).collect();
    let orthogonal: Vec<Cell> = found.clone();
    found.extend(present(DIAGONAL).filter(|diagonal| {
        orthogonal
            .iter()
            .all(|near| (near.0 - diagonal.0).abs() + (near.1 - diagonal.1).abs() != 1)
    }));
    found
}

/// A skeleton being split into paths, each link walked once.
struct Tracer {
    adjacency: HashMap<Cell, Vec<Cell>>,
    used: HashSet<(Cell, Cell)>,
}

impl Tracer {
    /// Mark the link between two cells, answering whether it was unused.
    fn take(&mut self, from: Cell, to: Cell) -> bool {
        self.used.insert((from.min(to), from.max(to)))
    }

    fn is_node(&self, cell: Cell) -> bool {
        self.adjacency[&cell].len() != 2
    }

    /// Follow the skeleton from `start` through `next`, whose link is
    /// already taken, to a junction, an end or back to `start`.
    fn walk(&mut self, start: Cell, next: Cell) -> Vec<Cell> {
        let mut path: Vec<Cell> = vec![start];
        let (mut previous, mut at): (Cell, Cell) = (start, next);
        loop {
            path.push(at);
            if at == start || self.is_node(at) {
                return path;
            }
            let onward: Option<Cell> = self.adjacency[&at]
                .iter()
                .copied()
                .find(|&cell| cell != previous);
            match onward {
                Some(onward) if self.take(at, onward) => (previous, at) = (at, onward),
                _ => return path,
            }
        }
    }
}

/// Split a skeleton into paths between junctions and ends. A closed loop
/// comes back as one path that starts and ends on the same cell.
fn trace(skeleton: &HashSet<Cell>) -> Vec<Vec<Cell>> {
    let mut tracer: Tracer = Tracer {
        adjacency: skeleton
            .iter()
            .map(|&cell| (cell, adjacent(skeleton, cell)))
            .collect(),
        used: HashSet::new(),
    };
    let cells: BTreeSet<Cell> = skeleton.iter().copied().collect();
    let nodes: Vec<Cell> = cells
        .iter()
        .copied()
        .filter(|&cell| tracer.is_node(cell))
        .collect();
    let mut paths: Vec<Vec<Cell>> = Vec::new();
    for cell in nodes.into_iter().chain(cells) {
        for next in tracer.adjacency[&cell].clone() {
            if tracer.take(cell, next) {
                paths.push(tracer.walk(cell, next));
            }
        }
    }
    paths
}

/// Douglas-Peucker on plane points: the indices of the kept vertices, first
/// and last included.
fn simplify(points: &[(f64, f64)], tolerance: f64) -> BTreeSet<usize> {
    if points.len() < 3 {
        return (0..points.len()).collect();
    }
    let end: usize = points.len() - 1;
    let mut keep: BTreeSet<usize> = BTreeSet::from([0, end]);
    let mut stack: Vec<(usize, usize)> = vec![(0, end)];
    while let Some((first, last)) = stack.pop() {
        let (ax, ay): (f64, f64) = points[first];
        let (dx, dy): (f64, f64) = (points[last].0 - ax, points[last].1 - ay);
        let norm: f64 = python_hypot(dx, dy);
        let mut worst: Option<(f64, usize)> = None;
        for (index, &(px, py)) in points.iter().enumerate().take(last).skip(first + 1) {
            let distance: f64 = if norm == 0.0 {
                python_hypot(px - ax, py - ay)
            } else {
                (dy * (px - ax) - dx * (py - ay)).abs() / norm
            };
            if worst.is_none_or(|(largest, _)| distance > largest) {
                worst = Some((distance, index));
            }
        }
        if let Some((distance, index)) = worst
            && distance > tolerance
        {
            keep.insert(index);
            stack.extend([(first, index), (index, last)]);
        }
    }
    keep
}

/// Extend both ends of a line to the nearest road within `reach`.
fn connect(line: Vec<Coordinate>, graph: &RoadGraph, reach: f64) -> Vec<Coordinate> {
    if reach.is_nan() || reach <= 0.0 || line.len() < 2 {
        return line;
    }
    let joint = |end: &Coordinate| -> Option<Coordinate> {
        let (x, y): (f64, f64) = graph.to_plane(end);
        let found: Option<RoadCandidate> = graph.candidates_near(x, y, reach, 1).into_iter().next();
        found
            .filter(|road| road.distance > 0.0)
            .map(|road| graph.from_plane(road.px, road.py))
    };
    let start: Option<Coordinate> = joint(&line[0]);
    let end: Option<Coordinate> = joint(&line[line.len() - 1]);
    start.into_iter().chain(line).chain(end).collect()
}

/// Every cell within `reach` cells (Chebyshev) of a path, path included.
fn around(path: &[Cell], reach: i64) -> HashSet<Cell> {
    path.iter()
        .flat_map(|&cell| {
            (-reach..=reach)
                .flat_map(move |dx| (-reach..=reach).map(move |dy| step(cell, (dx, dy))))
        })
        .collect()
}

#[expect(
    clippy::cast_precision_loss,
    reason = "cell counts of a path are far below 2^53"
)]
fn share(part: usize, whole: usize) -> f64 {
    part as f64 / whole as f64
}

/// Turn committed off-road density into road candidates for review, longest
/// first: `infer_road_candidates`.
///
/// Cells with at least `min_points` positions are closed (3x3), thinned
/// (Zhang-Suen), traced into lines between junctions, simplified
/// (Douglas-Peucker at one cell), joined at each end to the road within
/// `connect_m`, and kept when long enough and mostly farther than the
/// density's `off_road_m` from every road of `graph`.
///
/// CPU work with no `await`: over a whole city, call it in
/// `tokio::task::spawn_blocking`.
#[must_use]
pub fn infer_road_candidates(
    density: &OffRoadDensity,
    graph: &RoadGraph,
    options: &InferRoadCandidatesOptions,
) -> Vec<RoadCandidateSchema> {
    let (cell_m, off_road_m): (f64, f64) = (density.options().cell_m, density.options().off_road_m);
    let reach: f64 = options.connect_m.unwrap_or(2.0 * off_road_m);
    let cells: BTreeMap<Cell, (u64, u64)> = density.cells();
    let dense: HashSet<Cell> = cells
        .iter()
        .filter(|(_, (points, _))| *points >= options.min_points)
        .map(|(&cell, _)| cell)
        .collect();
    let mut candidates: Vec<RoadCandidateSchema> = Vec::new();
    for path in trace(&thin(closing(&dense))) {
        let plane: Vec<(f64, f64)> = path
            .iter()
            .map(|cell| (centre(cell.0, cell_m), centre(cell.1, cell_m)))
            .collect();
        let length: f64 = python_sum(
            plane
                .windows(2)
                .map(|pair| python_hypot(pair[0].0 - pair[1].0, pair[0].1 - pair[1].1)),
        );
        if length < options.min_length_m {
            continue;
        }
        let away: usize = path
            .iter()
            .filter(|&&cell| {
                graph
                    .distance_to_road_m(&density.centre_of(cell), off_road_m)
                    .is_none()
            })
            .count();
        let novel: f64 = share(away, path.len());
        if novel < options.min_novel_fraction {
            continue;
        }
        let line: Vec<Coordinate> = simplify(&plane, cell_m)
            .into_iter()
            .map(|index| density.centre_of(path[index]))
            .collect();
        let coordinates: Vec<Coordinate> = connect(line, graph, reach);
        let near: Vec<(u64, u64)> = around(&path, 2)
            .iter()
            .filter_map(|cell| cells.get(cell).copied())
            .collect();
        candidates.push(RoadCandidateSchema {
            status: RoadCandidateStatus::Candidate,
            length_m: python_round(path_length_km(&coordinates) * 1000.0, 1),
            coordinates,
            points: near.iter().map(|(points, _)| points).sum(),
            devices: near
                .iter()
                .map(|(_, devices)| *devices)
                .max()
                .unwrap_or_default(),
            novel_fraction: python_round(novel, 3),
        });
    }
    candidates.sort_by(|left, right| right.length_m.total_cmp(&left.length_m));
    candidates
}

/// Candidates as a `GeoJSON` `FeatureCollection` to review in JOSM or QGIS:
/// `road_candidates_geojson`. One `LineString` per candidate, its numbers in
/// `properties`.
#[must_use]
pub fn road_candidates_geojson(candidates: &[RoadCandidateSchema]) -> Map<String, Value> {
    let features: Vec<Value> = candidates
        .iter()
        .map(|candidate| {
            let line: Vec<[f64; 2]> = candidate
                .coordinates
                .iter()
                .map(|point| [point.longitude, point.latitude])
                .collect();
            json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": line},
                "properties": {
                    "status": candidate.status,
                    "length_m": candidate.length_m,
                    "points": candidate.points,
                    "devices": candidate.devices,
                    "novel_fraction": candidate.novel_fraction,
                },
            })
        })
        .collect();
    Map::from_iter([
        ("type".to_owned(), Value::from("FeatureCollection")),
        ("features".to_owned(), Value::Array(features)),
    ])
}
