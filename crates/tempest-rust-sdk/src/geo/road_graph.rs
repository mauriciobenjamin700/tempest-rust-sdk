//! Road network for map-matching, traffic and road inference: the port of
//! `tempest_fastapi_sdk.geo.road_graph`.
//!
//! **Nodes** are WGS84 points; **edges** refer to them by index, directed
//! `from → to` unless two-way. The wire shape is `tempest-react-sdk`'s, so a
//! graph the backend serves is the graph the app matches against, and every
//! other field of an edge comes back untouched.
//!
//! Building projects the nodes onto a local equirectangular plane in meters,
//! splits two-way edges into both directions and indexes the segments in a
//! 50 m grid. Queries cost what they explore, not the size of the graph.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::distance::EARTH_RADIUS_KM;
use super::schemas::{BoundingBox, Coordinate};
use super::support::python_hypot;
use crate::python::{is_truthy, str_value};
use crate::schemas::{Schema, ValidateError};

/// Edge length of a cell of the spatial index, in meters:
/// `ROAD_GRID_CELL_M`.
///
/// Each segment is registered in the cells it passes through, so a long
/// motorway segment costs cells along its length, not across its box.
pub const ROAD_GRID_CELL_M: f64 = 50.0;

const RESERVED_EDGE_KEYS: [&str; 4] = ["from", "to", "twoWay", "id"];

/// Why a road graph could not be built: Python's `ValueError`.
#[derive(Debug)]
pub enum RoadGraphError {
    /// An edge without `from` and `to` as non-negative integers.
    EdgeEnds,
    /// An edge that refers to a node that does not exist.
    UnknownNode {
        /// Position of the edge in the input.
        edge: usize,
        /// The node index it names.
        node: usize,
    },
    /// A node that is not a valid [`Coordinate`].
    InvalidNode(ValidateError),
    /// The document, its `nodes` or its `edges` have the wrong JSON type.
    Shape,
}

impl fmt::Display for RoadGraphError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EdgeEnds => formatter.write_str("a road edge needs integer 'from' and 'to'"),
            Self::UnknownNode { edge, node } => {
                write!(formatter, "road edge {edge} has no node {node}")
            }
            Self::InvalidNode(error) => write!(formatter, "invalid road node: {error:?}"),
            Self::Shape => {
                formatter.write_str("a road graph needs 'nodes' and 'edges' as lists of objects")
            }
        }
    }
}

impl std::error::Error for RoadGraphError {}

/// One road segment between two nodes of a [`RoadGraph`]: `RoadEdge`.
///
/// A road drawn as a polyline is several edges, one per consecutive pair of
/// its vertices: the matcher works on straight segments.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoadEdge {
    /// Index of the start node (`"from"` on the wire).
    pub start: usize,
    /// Index of the end node (`"to"` on the wire).
    pub end: usize,
    /// Whether the road can also be driven `end → start`. `None` takes the
    /// graph's default.
    pub two_way: Option<bool>,
    /// Stable identifier, the key traffic is reported under
    /// (`"way/123:4"` from an OpenStreetMap extract).
    pub id: Option<String>,
    /// Any other field of the app (road class, name, speed limit), returned
    /// untouched. Shared: every segment of one road holds the same map.
    pub data: Arc<Map<String, Value>>,
}

impl RoadEdge {
    /// An edge from `start` to `end`, with nothing else set.
    #[must_use]
    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            ..Self::default()
        }
    }

    /// The edge in the `tempest-react-sdk` shape:
    /// `{...data, "from", "to", "twoWay"?, "id"?}`.
    #[must_use]
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out: Map<String, Value> = self
            .data
            .iter()
            .filter(|(key, _)| !RESERVED_EDGE_KEYS.contains(&key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        out.insert("from".to_owned(), json!(self.start));
        out.insert("to".to_owned(), json!(self.end));
        if let Some(two_way) = self.two_way {
            out.insert("twoWay".to_owned(), json!(two_way));
        }
        if let Some(id) = &self.id {
            out.insert("id".to_owned(), json!(id));
        }
        out
    }

    /// Parse an edge in the `tempest-react-sdk` shape; unknown keys land in
    /// `data`.
    ///
    /// # Errors
    ///
    /// [`RoadGraphError::EdgeEnds`] when `from` or `to` is not a
    /// non-negative integer.
    pub fn from_dict(raw: &Map<String, Value>) -> Result<Self, RoadGraphError> {
        let end_of = |name: &str| -> Result<usize, RoadGraphError> {
            raw.get(name)
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok())
                .ok_or(RoadGraphError::EdgeEnds)
        };
        let present = |name: &str| raw.get(name).filter(|value| !value.is_null());
        Ok(Self {
            start: end_of("from")?,
            end: end_of("to")?,
            two_way: present("twoWay").map(is_truthy),
            id: present("id").map(str_value),
            data: Arc::new(
                raw.iter()
                    .filter(|(key, _)| !RESERVED_EDGE_KEYS.contains(&key.as_str()))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            ),
        })
    }
}

/// A matching candidate, a directed edge and a point projected onto it:
/// `RoadCandidate`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoadCandidate {
    /// Directed edge index (`dir` in Python).
    pub directed: usize,
    /// Projection, plane x in meters.
    pub px: f64,
    /// Projection, plane y in meters.
    pub py: f64,
    /// Meters from the start of the directed edge to the projection.
    pub offset: f64,
    /// Meters from the point to the projection.
    pub distance: f64,
}

/// What [`RoadGraph::shortest_paths`] reached.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ShortestPaths {
    /// Distance of every node reached, in meters.
    pub dist: HashMap<usize, f64>,
    /// The directed edge each node was reached by; absent for the source.
    pub prev: HashMap<usize, usize>,
}

/// One direction of an edge.
#[derive(Debug, Clone, Copy)]
pub(super) struct Directed {
    pub(super) from: usize,
    pub(super) to: usize,
    pub(super) edge: usize,
    pub(super) reversed: bool,
    pub(super) length: f64,
}

/// A heap entry popped nearest first, then by the lowest node, as Python's
/// `(distance, node)` tuple in `heapq`.
struct Visit(f64, usize);

impl Ord for Visit {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .0
            .total_cmp(&self.0)
            .then_with(|| other.1.cmp(&self.1))
    }
}

impl PartialOrd for Visit {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Visit {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Visit {}

type Cell = (i64, i64);

#[expect(
    clippy::cast_possible_truncation,
    reason = "a plane coordinate over 50 m is far inside i64, and the cast saturates"
)]
fn cell_index(value: f64) -> i64 {
    (value / ROAD_GRID_CELL_M).floor() as i64
}

fn cell_of(x: f64, y: f64) -> Cell {
    (cell_index(x), cell_index(y))
}

/// The middle of the range of `values`; `0` when there is none.
fn middle(values: impl Iterator<Item = f64>) -> f64 {
    values
        .fold(None, |range: Option<(f64, f64)>, value| {
            Some(range.map_or((value, value), |(low, high)| {
                (low.min(value), high.max(value))
            }))
        })
        .map_or(0.0, |(low, high)| f64::midpoint(low, high))
}

/// A road network ready for matching, with nodes, edges, spatial index and
/// adjacency: `RoadGraph`.
///
/// Build it once per region and share it in an `Arc`: building is the
/// expensive part. The plane is equirectangular around the center of the
/// nodes' box, so within a city the scale error is a fraction of a percent.
/// Graphs that cross the antimeridian are not supported: split them.
///
/// An index passed to a method must come from this graph; one out of range
/// panics, as slice indexing does.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, RoadEdge, RoadGraph};
///
/// let graph = RoadGraph::new(
///     vec![Coordinate::new(-5.09, -42.80), Coordinate::new(-5.09, -42.79)],
///     vec![RoadEdge { id: Some("way/1:0".to_owned()), ..RoadEdge::new(0, 1) }],
///     true,
/// )
/// .unwrap();
/// assert_eq!(graph.directed_edge_count(), 2);
/// assert_eq!(graph.edge_key(1), "way/1:0~");
/// let near = graph.distance_to_road_m(&Coordinate::new(-5.0901, -42.795), 50.0).unwrap();
/// assert!((near - 11.1).abs() < 0.1);
/// ```
#[derive(Clone)]
pub struct RoadGraph {
    nodes: Vec<Coordinate>,
    edges: Vec<RoadEdge>,
    two_way: bool,
    lat0: f64,
    lon0: f64,
    kx: f64,
    ky: f64,
    plane: Vec<(f64, f64)>,
    directed: Vec<Directed>,
    edge_dirs: Vec<(usize, Option<usize>)>,
    out: Vec<Vec<usize>>,
    cells: HashMap<Cell, Vec<usize>>,
}

impl fmt::Debug for RoadGraph {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RoadGraph")
            .field("nodes", &self.nodes.len())
            .field("edges", &self.edges.len())
            .field("two_way", &self.two_way)
            .finish_non_exhaustive()
    }
}

impl RoadGraph {
    /// Build the graph. `two_way` is the default of the edges that leave
    /// theirs unset.
    ///
    /// # Errors
    ///
    /// [`RoadGraphError::UnknownNode`] when an edge refers to a node that
    /// does not exist.
    pub fn new(
        nodes: Vec<Coordinate>,
        edges: Vec<RoadEdge>,
        two_way: bool,
    ) -> Result<Self, RoadGraphError> {
        let lat0: f64 = middle(nodes.iter().map(|node| node.latitude));
        let lon0: f64 = middle(nodes.iter().map(|node| node.longitude));
        let ky: f64 = EARTH_RADIUS_KM * 1000.0 * 1.0_f64.to_radians();
        let kx: f64 = ky * lat0.to_radians().cos();
        let mut graph: Self = Self {
            plane: nodes
                .iter()
                .map(|node| ((node.longitude - lon0) * kx, (node.latitude - lat0) * ky))
                .collect(),
            out: vec![Vec::new(); nodes.len()],
            directed: Vec::with_capacity(edges.len()),
            edge_dirs: Vec::with_capacity(edges.len()),
            cells: HashMap::new(),
            nodes,
            edges,
            two_way,
            lat0,
            lon0,
            kx,
            ky,
        };
        for index in 0..graph.edges.len() {
            graph.add_edge(index)?;
        }
        Ok(graph)
    }

    /// Split one input edge into its directions and index its segment.
    fn add_edge(&mut self, index: usize) -> Result<(), RoadGraphError> {
        let (start, end): (usize, usize) = (self.edges[index].start, self.edges[index].end);
        for node in [start, end] {
            if node >= self.nodes.len() {
                return Err(RoadGraphError::UnknownNode { edge: index, node });
            }
        }
        let (ax, ay): (f64, f64) = self.plane[start];
        let (bx, by): (f64, f64) = self.plane[end];
        let length: f64 = python_hypot(bx - ax, by - ay);
        let forward: usize = self.add_directed(Directed {
            from: start,
            to: end,
            edge: index,
            reversed: false,
            length,
        });
        let back: Option<usize> = self.is_two_way(index).then(|| {
            self.add_directed(Directed {
                from: end,
                to: start,
                edge: index,
                reversed: true,
                length,
            })
        });
        self.edge_dirs.push((forward, back));
        let steps: f64 = (length / ROAD_GRID_CELL_M).ceil().max(1.0);
        let mut step: f64 = 0.0;
        let mut last: Option<Cell> = None;
        while step <= steps {
            let cell: Cell = cell_of(ax + (bx - ax) * step / steps, ay + (by - ay) * step / steps);
            step += 1.0;
            if last == Some(cell) {
                continue;
            }
            last = Some(cell);
            let bucket: &mut Vec<usize> = self.cells.entry(cell).or_default();
            if bucket.last() != Some(&index) {
                bucket.push(index);
            }
        }
        Ok(())
    }

    fn add_directed(&mut self, directed: Directed) -> usize {
        let index: usize = self.directed.len();
        self.out[directed.from].push(index);
        self.directed.push(directed);
        index
    }

    /// The nodes as given.
    #[must_use]
    pub fn nodes(&self) -> &[Coordinate] {
        &self.nodes
    }

    /// The edges as given; matches point back into this slice.
    #[must_use]
    pub fn edges(&self) -> &[RoadEdge] {
        &self.edges
    }

    /// The default of the edges that leave `two_way` unset.
    #[must_use]
    pub const fn two_way(&self) -> bool {
        self.two_way
    }

    /// How many directed edges there are, after two-way roads are split
    /// into both directions.
    #[must_use]
    pub fn directed_edge_count(&self) -> usize {
        self.directed.len()
    }

    pub(super) fn directed(&self, directed: usize) -> &Directed {
        &self.directed[directed]
    }

    /// Whether an input edge is driven in both directions.
    #[must_use]
    pub fn is_two_way(&self, edge_index: usize) -> bool {
        self.edges[edge_index].two_way.unwrap_or(self.two_way)
    }

    /// The opposite direction of a directed edge; `None` (Python's `-1`) on
    /// a one-way road.
    #[must_use]
    pub fn reverse_of(&self, directed: usize) -> Option<usize> {
        let entry: &Directed = self.directed(directed);
        let (forward, back): (usize, Option<usize>) = self.edge_dirs[entry.edge];
        if entry.reversed { Some(forward) } else { back }
    }

    /// Project a coordinate onto the graph's plane, as `(x, y)` in meters.
    #[must_use]
    pub fn to_plane(&self, coordinate: &Coordinate) -> (f64, f64) {
        (
            (coordinate.longitude - self.lon0) * self.kx,
            (coordinate.latitude - self.lat0) * self.ky,
        )
    }

    /// Inverse of [`to_plane`](Self::to_plane).
    #[must_use]
    pub fn from_plane(&self, x: f64, y: f64) -> Coordinate {
        Coordinate::new(self.lat0 + y / self.ky, self.lon0 + x / self.kx)
    }

    /// A node on the plane, as `(x, y)` in meters.
    #[must_use]
    pub fn node_xy(&self, node: usize) -> (f64, f64) {
        self.plane[node]
    }

    /// Project a plane point onto a directed edge, clamped to the segment.
    #[must_use]
    pub fn project_onto(&self, directed: usize, x: f64, y: f64) -> RoadCandidate {
        let entry: &Directed = self.directed(directed);
        let (ax, ay): (f64, f64) = self.plane[entry.from];
        let (bx, by): (f64, f64) = self.plane[entry.to];
        let (dx, dy): (f64, f64) = (bx - ax, by - ay);
        let squared: f64 = dx * dx + dy * dy;
        let along: f64 = if squared == 0.0 {
            0.0
        } else {
            (((x - ax) * dx + (y - ay) * dy) / squared).clamp(0.0, 1.0)
        };
        let (px, py): (f64, f64) = (ax + along * dx, ay + along * dy);
        RoadCandidate {
            directed,
            px,
            py,
            offset: along * entry.length,
            distance: python_hypot(x - px, y - py),
        }
    }

    /// The roads within `radius` meters of a plane point, nearest first, one
    /// candidate per direction.
    ///
    /// `limit` counts **roads** (input edges), not directions: a two-way
    /// road yields two candidates. Ties keep the scan order of the grid.
    #[must_use]
    pub fn candidates_near(&self, x: f64, y: f64, radius: f64, limit: usize) -> Vec<RoadCandidate> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a search radius over 50 m is far inside i64, and the cast saturates"
        )]
        let reach: i64 = (radius / ROAD_GRID_CELL_M + 0.5).ceil() as i64;
        let (cx, cy): Cell = cell_of(x, y);
        let mut seen: HashSet<usize> = HashSet::new();
        let mut found: Vec<RoadCandidate> = Vec::new();
        for column in cx.saturating_sub(reach)..=cx.saturating_add(reach) {
            for row in cy.saturating_sub(reach)..=cy.saturating_add(reach) {
                for &edge in self.cells.get(&(column, row)).into_iter().flatten() {
                    if !seen.insert(edge) {
                        continue;
                    }
                    let candidate: RoadCandidate = self.project_onto(self.edge_dirs[edge].0, x, y);
                    if candidate.distance <= radius {
                        found.push(candidate);
                    }
                }
            }
        }
        found.sort_by(|left, right| left.distance.total_cmp(&right.distance));
        let mut out: Vec<RoadCandidate> = Vec::new();
        for forward in found.into_iter().take(limit) {
            out.push(forward);
            if let Some(back) = self.reverse_of(forward.directed) {
                out.push(RoadCandidate {
                    directed: back,
                    offset: self.directed(back).length - forward.offset,
                    ..forward
                });
            }
        }
        out
    }

    /// Bounded Dijkstra from `source`: stops once every target is settled or
    /// the nearest unsettled node is farther than `limit` meters
    /// (`f64::INFINITY` for no bound).
    #[must_use]
    pub fn shortest_paths(
        &self,
        source: usize,
        targets: impl IntoIterator<Item = usize>,
        limit: f64,
    ) -> ShortestPaths {
        let mut pending: HashSet<usize> = targets.into_iter().collect();
        let mut paths: ShortestPaths = ShortestPaths::default();
        paths.dist.insert(source, 0.0);
        let mut heap: BinaryHeap<Visit> = BinaryHeap::from([Visit(0.0, source)]);
        while let Some(Visit(key, node)) = heap.pop() {
            if paths.dist.get(&node).is_some_and(|best| key > *best) {
                continue;
            }
            if key > limit || (pending.remove(&node) && pending.is_empty()) {
                break;
            }
            for &directed in &self.out[node] {
                let entry: &Directed = self.directed(directed);
                let candidate: f64 = key + entry.length;
                if candidate > limit {
                    continue;
                }
                if paths
                    .dist
                    .get(&entry.to)
                    .is_none_or(|best| candidate < *best)
                {
                    paths.dist.insert(entry.to, candidate);
                    paths.prev.insert(entry.to, directed);
                    heap.push(Visit(candidate, entry.to));
                }
            }
        }
        paths
    }

    /// The directed edges of the shortest path to `node`, in travel order;
    /// empty when `node` is the source or was not reached.
    #[must_use]
    pub fn path_to(&self, paths: &ShortestPaths, node: usize) -> Vec<usize> {
        let mut path: Vec<usize> = Vec::new();
        let mut at: usize = node;
        while let Some(&directed) = paths.prev.get(&at) {
            path.push(directed);
            at = self.directed(directed).from;
        }
        path.reverse();
        path
    }

    /// Meters from a point to the nearest road, or `None` when no road is
    /// within `radius_m`.
    #[must_use]
    pub fn distance_to_road_m(&self, coordinate: &Coordinate, radius_m: f64) -> Option<f64> {
        let (x, y): (f64, f64) = self.to_plane(coordinate);
        self.candidates_near(x, y, radius_m, 1)
            .first()
            .map(|candidate| candidate.distance)
    }

    /// Start and end of a directed edge, in travel order.
    #[must_use]
    pub fn edge_coordinates(&self, directed: usize) -> (Coordinate, Coordinate) {
        let entry: &Directed = self.directed(directed);
        (self.nodes[entry.from], self.nodes[entry.to])
    }

    /// Stable key of a directed edge: `"<id>"` forward, `"<id>~"` reversed.
    /// `<id>` falls back to `"#<index>"` when the edge has no `id`.
    #[must_use]
    pub fn edge_key(&self, directed: usize) -> String {
        let entry: &Directed = self.directed(directed);
        let mut key: String = self.edges[entry.edge]
            .id
            .clone()
            .unwrap_or_else(|| format!("#{}", entry.edge));
        if entry.reversed {
            key.push('~');
        }
        key
    }

    /// The sub-graph of the edges with an end inside `bbox`: one map tile.
    ///
    /// Nodes are re-indexed; `id` and `data` are kept, so traffic keyed by
    /// [`edge_key`](Self::edge_key) still lines up with the tile.
    #[must_use]
    pub fn extract(&self, bbox: &BoundingBox) -> Self {
        let mut remap: HashMap<usize, usize> = HashMap::new();
        let mut nodes: Vec<Coordinate> = Vec::new();
        let mut index_of = |node: usize| -> usize {
            *remap.entry(node).or_insert_with(|| {
                nodes.push(self.nodes[node]);
                nodes.len() - 1
            })
        };
        let edges: Vec<RoadEdge> = self
            .edges
            .iter()
            .filter(|edge| {
                bbox.contains(&self.nodes[edge.start]) || bbox.contains(&self.nodes[edge.end])
            })
            .map(|edge| RoadEdge {
                start: index_of(edge.start),
                end: index_of(edge.end),
                ..edge.clone()
            })
            .collect();
        Self::from_valid(nodes, edges, self.two_way)
    }

    /// Build from edges known to name only nodes of `nodes`.
    fn from_valid(nodes: Vec<Coordinate>, edges: Vec<RoadEdge>, two_way: bool) -> Self {
        match Self::new(nodes, edges, two_way) {
            Ok(graph) => graph,
            Err(error) => unreachable!("re-indexed edges name existing nodes: {error}"),
        }
    }

    /// The graph in the shape `tempest-react-sdk`'s `createRoadGraph` takes:
    /// `{"nodes": [{"latitude", "longitude"}], "edges": [...], "twoWay"}`.
    #[must_use]
    pub fn to_dict(&self) -> Map<String, Value> {
        let nodes: Vec<Value> = self
            .nodes
            .iter()
            .map(|node| json!({"latitude": node.latitude, "longitude": node.longitude}))
            .collect();
        let edges: Vec<Value> = self
            .edges
            .iter()
            .map(|edge| Value::Object(edge.to_dict()))
            .collect();
        Map::from_iter([
            ("nodes".to_owned(), Value::Array(nodes)),
            ("edges".to_owned(), Value::Array(edges)),
            ("twoWay".to_owned(), Value::Bool(self.two_way)),
        ])
    }

    /// Build a graph from the shape of [`to_dict`](Self::to_dict); a missing
    /// key is empty, and `twoWay` defaults to `false`.
    ///
    /// # Errors
    ///
    /// [`RoadGraphError`] when a node or an edge is not valid.
    pub fn from_dict(raw: &Map<String, Value>) -> Result<Self, RoadGraphError> {
        let list = |name: &str| -> Result<&[Value], RoadGraphError> {
            match raw.get(name) {
                None => Ok(&[]),
                Some(Value::Array(items)) => Ok(items),
                Some(_) => Err(RoadGraphError::Shape),
            }
        };
        let nodes: Vec<Coordinate> = list("nodes")?
            .iter()
            .map(|node| Coordinate::model_validate(node).map_err(RoadGraphError::InvalidNode))
            .collect::<Result<_, _>>()?;
        let edges: Vec<RoadEdge> = list("edges")?
            .iter()
            .map(|edge| RoadEdge::from_dict(edge.as_object().ok_or(RoadGraphError::Shape)?))
            .collect::<Result<_, _>>()?;
        Self::new(nodes, edges, raw.get("twoWay").is_some_and(is_truthy))
    }
}
