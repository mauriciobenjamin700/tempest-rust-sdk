//! OpenStreetMap extract to [`RoadGraph`], with no GIS dependency: the port
//! of `tempest_fastapi_sdk.geo.osm`.
//!
//! Two input shapes, both plain JSON: an **Overpass** answer (`[out:json]`,
//! `way["highway"](bbox); (._;>;); out;`) and a **`GeoJSON`**
//! `FeatureCollection` of lines, whose vertices are joined by rounded
//! coordinate. Each way becomes one edge per consecutive pair of vertices,
//! with id `"way/<id>:<n>"` and `highway`, `name` and `maxspeed` in `data`.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use serde_json::{Map, Value};

use super::road_graph::{RoadEdge, RoadGraph, RoadGraphError};
use super::schemas::Coordinate;
use super::support::python_round;
use crate::python::{is_truthy, parse_float, str_value, strip};

/// `highway` values kept by default, the roads a motor vehicle drives:
/// `OSM_DRIVABLE_HIGHWAYS`. Footways, cycleways, paths, steps and tracks are
/// left out.
pub const OSM_DRIVABLE_HIGHWAYS: &[&str] = &[
    "motorway",
    "motorway_link",
    "trunk",
    "trunk_link",
    "primary",
    "primary_link",
    "secondary",
    "secondary_link",
    "tertiary",
    "tertiary_link",
    "unclassified",
    "residential",
    "living_street",
    "service",
    "road",
];

/// Decimals a `GeoJSON` vertex is rounded to before vertices are joined, about
/// 1 cm: `OSM_GEOJSON_COORDINATE_DIGITS`.
pub const OSM_GEOJSON_COORDINATE_DIGITS: usize = 7;

/// Graphs [`load_road_graph`] keeps in memory, least recently used out:
/// `OSM_GRAPH_CACHE_SIZE`.
pub const OSM_GRAPH_CACHE_SIZE: usize = 8;

const KEPT_TAGS: [&str; 3] = ["highway", "name", "maxspeed"];

/// Which ways become roads: Python's `highways=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OsmHighways<'a> {
    /// The values in [`OSM_DRIVABLE_HIGHWAYS`].
    #[default]
    Drivable,
    /// Every way with a `highway` tag; in `GeoJSON`, every line (a hand-drawn
    /// network has no OSM tags). Python's `None`.
    All,
    /// Only these `highway` values.
    Only(&'a [&'a str]),
}

/// Why an extract did not become a graph.
#[derive(Debug)]
pub enum OsmError {
    /// The document is neither Overpass JSON nor a `FeatureCollection`.
    Shape,
    /// The document has the right shape and a part that cannot be read; the
    /// text names the part. Python raises whatever the bad value causes.
    Malformed(&'static str),
    /// The graph refused the edges.
    Graph(RoadGraphError),
    /// The file could not be read.
    Io(std::io::Error),
    /// The file is not JSON.
    Json(serde_json::Error),
}

impl fmt::Display for OsmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shape => formatter
                .write_str("expected Overpass JSON ('elements') or a GeoJSON FeatureCollection"),
            Self::Malformed(part) => write!(formatter, "malformed OpenStreetMap extract: {part}"),
            Self::Graph(error) => error.fmt(formatter),
            Self::Io(error) => write!(formatter, "could not read the extract: {error}"),
            Self::Json(error) => write!(formatter, "the extract is not JSON: {error}"),
        }
    }
}

impl std::error::Error for OsmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Shape | Self::Malformed(_) => None,
            Self::Graph(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
        }
    }
}

impl From<RoadGraphError> for OsmError {
    fn from(error: RoadGraphError) -> Self {
        Self::Graph(error)
    }
}

type Object = Map<String, Value>;

/// How a way is driven, relative to its drawing order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Both,
    Forward,
    Backward,
}

/// Python's `str(tags.get(name, ""))`.
fn tag(tags: &Object, name: &str) -> String {
    tags.get(name).map(str_value).unwrap_or_default()
}

/// OSM's one-way rules: the `oneway` tag, then roundabouts and motorways.
fn direction(tags: &Object) -> Direction {
    match strip(&tag(tags, "oneway")).to_lowercase().as_str() {
        "-1" | "reverse" => return Direction::Backward,
        "yes" | "true" | "1" => return Direction::Forward,
        "no" => return Direction::Both,
        _ => {}
    }
    let junction: String = tag(tags, "junction").to_lowercase();
    if junction == "roundabout"
        || junction == "circular"
        || tag(tags, "highway").to_lowercase() == "motorway"
    {
        return Direction::Forward;
    }
    Direction::Both
}

fn keep(tags: &Object, highways: OsmHighways<'_>) -> bool {
    let Some(highway) = tags.get("highway").filter(|value| !value.is_null()) else {
        return false;
    };
    if tag(tags, "area").to_lowercase() == "yes" {
        return false;
    }
    let allowed: &[&str] = match highways {
        OsmHighways::All => return true,
        OsmHighways::Drivable => OSM_DRIVABLE_HIGHWAYS,
        OsmHighways::Only(values) => values,
    };
    allowed.contains(&str_value(highway).as_str())
}

/// One edge per consecutive vertex pair of a way; a repeated vertex is
/// skipped and still counts in the numbering.
fn push_way(edges: &mut Vec<RoadEdge>, way_id: &str, vertices: &[usize], tags: &Object) {
    let direction: Direction = direction(tags);
    let data: Arc<Object> = Arc::new(
        KEPT_TAGS
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), tags.get(*name)?.clone())))
            .collect(),
    );
    for (n, pair) in vertices.windows(2).enumerate() {
        let (a, b): (usize, usize) = (pair[0], pair[1]);
        if a == b {
            continue;
        }
        let (start, end): (usize, usize) = if direction == Direction::Backward {
            (b, a)
        } else {
            (a, b)
        };
        edges.push(RoadEdge {
            start,
            end,
            two_way: Some(direction == Direction::Both),
            id: Some(format!("way/{way_id}:{n}")),
            data: Arc::clone(&data),
        });
    }
}

fn object<'a>(value: &'a Value, part: &'static str) -> Result<&'a Object, OsmError> {
    value.as_object().ok_or(OsmError::Malformed(part))
}

/// The list under `name`; a missing key is an empty list.
fn list<'a>(from: &'a Object, name: &str, part: &'static str) -> Result<&'a [Value], OsmError> {
    match from.get(name) {
        None => Ok(&[]),
        Some(Value::Array(items)) => Ok(items),
        Some(_) => Err(OsmError::Malformed(part)),
    }
}

/// An OSM id: an integer, or its decimal text.
fn osm_id(value: Option<&Value>) -> Result<i64, OsmError> {
    match value {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => strip(text).parse().ok(),
        _ => None,
    }
    .ok_or(OsmError::Malformed("an id is not an integer"))
}

fn degrees(value: &Value, limit: f64) -> Result<f64, OsmError> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => parse_float(text),
        _ => None,
    }
    .filter(|number| number.abs() <= limit)
    .ok_or(OsmError::Malformed("a coordinate is not in range"))
}

/// Build a graph from an Overpass API `[out:json]` answer:
/// `road_graph_from_overpass`.
///
/// Only nodes some kept way uses become graph nodes. A way that names a node
/// the answer does not carry (a query without `>;`) loses the edges touching
/// it instead of failing.
///
/// # Errors
///
/// [`OsmError::Malformed`] when an element cannot be read.
pub fn road_graph_from_overpass(
    data: &Value,
    highways: OsmHighways<'_>,
) -> Result<RoadGraph, OsmError> {
    let data: &Object = object(data, "the document is not an object")?;
    let mut coords: HashMap<i64, Coordinate> = HashMap::new();
    let mut ways: Vec<&Object> = Vec::new();
    for element in list(data, "elements", "'elements' is not a list")? {
        let element: &Object = object(element, "an element is not an object")?;
        match element.get("type").and_then(Value::as_str) {
            Some("node") => {
                if let (Some(lat), Some(lon)) = (element.get("lat"), element.get("lon")) {
                    coords.insert(
                        osm_id(element.get("id"))?,
                        Coordinate::new(degrees(lat, 90.0)?, degrees(lon, 180.0)?),
                    );
                }
            }
            Some("way") => ways.push(element),
            _ => {}
        }
    }
    let no_tags: Object = Object::new();
    let mut index: HashMap<i64, usize> = HashMap::new();
    let mut nodes: Vec<Coordinate> = Vec::new();
    let mut edges: Vec<RoadEdge> = Vec::new();
    for way in ways {
        let tags: &Object = match way.get("tags") {
            None => &no_tags,
            Some(tags) => object(tags, "a way's tags are not an object")?,
        };
        if !keep(tags, highways) {
            continue;
        }
        let way_id: String = str_value(way.get("id").unwrap_or(&Value::Null));
        let mut run: Vec<usize> = Vec::new();
        for reference in list(way, "nodes", "a way's nodes are not a list")? {
            let reference: i64 = osm_id(Some(reference))?;
            let Some(point) = coords.get(&reference) else {
                push_way(&mut edges, &way_id, &run, tags);
                run.clear();
                continue;
            };
            run.push(*index.entry(reference).or_insert_with(|| {
                nodes.push(*point);
                nodes.len() - 1
            }));
        }
        push_way(&mut edges, &way_id, &run, tags);
    }
    Ok(RoadGraph::new(nodes, edges, false)?)
}

/// The nodes of a `GeoJSON` network, joined by rounded coordinate.
#[derive(Default)]
struct Vertices {
    index: HashMap<(u64, u64), usize>,
    nodes: Vec<Coordinate>,
}

impl Vertices {
    fn node_of(&mut self, position: &Value) -> Result<usize, OsmError> {
        let part: OsmError = OsmError::Malformed("a position is not [longitude, latitude]");
        let Some([lon, lat, ..]) = position.as_array().map(Vec::as_slice) else {
            return Err(part);
        };
        let lon: f64 = python_round(degrees(lon, 180.0)?, OSM_GEOJSON_COORDINATE_DIGITS);
        let lat: f64 = python_round(degrees(lat, 90.0)?, OSM_GEOJSON_COORDINATE_DIGITS);
        let key: (u64, u64) = ((lat + 0.0).to_bits(), (lon + 0.0).to_bits());
        Ok(*self.index.entry(key).or_insert_with(|| {
            self.nodes.push(Coordinate::new(lat, lon));
            self.nodes.len() - 1
        }))
    }
}

/// Python's `feature.get(name) or {}`.
fn object_or_empty<'a>(
    feature: &'a Object,
    name: &str,
    empty: &'a Object,
    part: &'static str,
) -> Result<&'a Object, OsmError> {
    match feature.get(name).filter(|value| is_truthy(value)) {
        None => Ok(empty),
        Some(value) => object(value, part),
    }
}

/// Build a graph from a `GeoJSON` `FeatureCollection` of road lines:
/// `road_graph_from_geojson`.
///
/// The way id is the feature's `id`, `properties["@id"]` or
/// `properties["id"]`, else its position in the collection. Features that
/// are not a `LineString` or `MultiLineString` are skipped.
///
/// # Errors
///
/// [`OsmError::Malformed`] when a feature cannot be read.
pub fn road_graph_from_geojson(
    data: &Value,
    highways: OsmHighways<'_>,
) -> Result<RoadGraph, OsmError> {
    let data: &Object = object(data, "the document is not an object")?;
    let empty: Object = Object::new();
    let mut vertices: Vertices = Vertices::default();
    let mut edges: Vec<RoadEdge> = Vec::new();
    for (position, feature) in list(data, "features", "'features' is not a list")?
        .iter()
        .enumerate()
    {
        let feature: &Object = object(feature, "a feature is not an object")?;
        let props: &Object = object_or_empty(
            feature,
            "properties",
            &empty,
            "a feature's properties are not an object",
        )?;
        if highways != OsmHighways::All && !keep(props, highways) {
            continue;
        }
        let geometry: &Object = object_or_empty(
            feature,
            "geometry",
            &empty,
            "a feature's geometry is not an object",
        )?;
        let part: &'static str = "a line's coordinates are not a list";
        let coordinates: &[Value] = match geometry.get("type").and_then(Value::as_str) {
            Some("LineString" | "MultiLineString") => list(geometry, "coordinates", part)?,
            _ => continue,
        };
        let lines: Vec<&[Value]> = if geometry["type"] == "LineString" {
            vec![coordinates]
        } else {
            coordinates
                .iter()
                .map(|line| line.as_array().map(Vec::as_slice))
                .collect::<Option<_>>()
                .ok_or(OsmError::Malformed(part))?
        };
        let raw_id: String = [feature.get("id"), props.get("@id"), props.get("id")]
            .into_iter()
            .flatten()
            .find(|value| is_truthy(value))
            .map_or_else(|| position.to_string(), str_value);
        let way_id: &str = raw_id.strip_prefix("way/").unwrap_or(&raw_id);
        for line in lines {
            let line: Vec<usize> = line
                .iter()
                .map(|position| vertices.node_of(position))
                .collect::<Result<_, _>>()?;
            push_way(&mut edges, way_id, &line, props);
        }
    }
    Ok(RoadGraph::new(vertices.nodes, edges, false)?)
}

/// Build a graph from either shape, told apart by the document:
/// `road_graph_from_osm_json`.
///
/// ```
/// use serde_json::json;
/// use tempest_rust_sdk::geo::{OsmHighways, road_graph_from_osm_json};
///
/// let answer = json!({"elements": [
///     {"type": "node", "id": 1, "lat": -5.09, "lon": -42.80},
///     {"type": "node", "id": 2, "lat": -5.09, "lon": -42.79},
///     {"type": "way", "id": 7, "nodes": [1, 2], "tags": {"highway": "primary", "oneway": "yes"}},
/// ]});
/// let graph = road_graph_from_osm_json(&answer, OsmHighways::Drivable).unwrap();
/// assert_eq!(graph.edge_key(0), "way/7:0");
/// assert!(!graph.is_two_way(0));
/// ```
///
/// # Errors
///
/// [`OsmError::Shape`] when the document is neither;
/// [`OsmError::Malformed`] when a part of it cannot be read.
pub fn road_graph_from_osm_json(
    data: &Value,
    highways: OsmHighways<'_>,
) -> Result<RoadGraph, OsmError> {
    if data.get("elements").is_some() {
        return road_graph_from_overpass(data, highways);
    }
    if data.get("type").and_then(Value::as_str) == Some("FeatureCollection") {
        return road_graph_from_geojson(data, highways);
    }
    Err(OsmError::Shape)
}

/// Path, size and modification time of a cached extract.
type CacheKey = (PathBuf, u64, SystemTime);

/// The cached graphs, least recently used first.
static CACHE: Mutex<Vec<(CacheKey, Arc<RoadGraph>)>> = Mutex::new(Vec::new());

/// Read an OSM extract from disk, cached by path, size and modification
/// time: `load_road_graph`.
///
/// The same file loaded twice answers the same graph; rewriting it rebuilds.
/// At most [`OSM_GRAPH_CACHE_SIZE`] graphs stay cached, and only those of
/// [`OsmHighways::Drivable`]. Synchronous: call it at startup or through
/// `tokio::task::spawn_blocking`.
///
/// # Errors
///
/// [`OsmError`] when the file cannot be read or is neither shape.
pub fn load_road_graph(
    path: impl AsRef<Path>,
    highways: OsmHighways<'_>,
) -> Result<Arc<RoadGraph>, OsmError> {
    let path: PathBuf = path.as_ref().canonicalize().map_err(OsmError::Io)?;
    let metadata: std::fs::Metadata = std::fs::metadata(&path).map_err(OsmError::Io)?;
    let modified: SystemTime = metadata.modified().map_err(OsmError::Io)?;
    let key: CacheKey = (path, metadata.len(), modified);
    let cacheable: bool = highways == OsmHighways::Drivable;
    if cacheable {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(position) = cache.iter().position(|(cached, _)| *cached == key) {
            let entry: (CacheKey, Arc<RoadGraph>) = cache.remove(position);
            let graph: Arc<RoadGraph> = Arc::clone(&entry.1);
            cache.push(entry);
            return Ok(graph);
        }
    }
    let bytes: Vec<u8> = std::fs::read(&key.0).map_err(OsmError::Io)?;
    let data: Value = serde_json::from_slice(&bytes).map_err(OsmError::Json)?;
    let graph: Arc<RoadGraph> = Arc::new(road_graph_from_osm_json(&data, highways)?);
    if cacheable {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|(cached, _)| cached.0 != key.0);
        cache.push((key, Arc::clone(&graph)));
        let excess: usize = cache.len().saturating_sub(OSM_GRAPH_CACHE_SIZE);
        cache.drain(..excess);
    }
    Ok(graph)
}
