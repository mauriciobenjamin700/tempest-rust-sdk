//! A map of Brazil by state, drawn offline as SVG: the port of
//! `tempest_fastapi_sdk.geo.br_map`.
//!
//! The outlines of the 27 federative units ship with the crate:
//! `data/br_state_outlines.txt` is Python's `BR_STATE_OUTLINES` (the IBGE
//! meshes API at its lowest quality, about 5 000 points), written by
//! `scripts/python_fixtures.py`. Right for a distribution map, not for a
//! border-precise question.

use std::fmt::{self, Write as _};
use std::sync::LazyLock;

use indexmap::IndexMap;

use super::geometry::ring_contains;
use super::municipalities::br_municipalities;
use super::schemas::Coordinate;
use super::support::escape;
use crate::locations::UfEnum;
use crate::python::{repr_str, strip};

/// The outlines, as Python ships them.
const BR_STATE_OUTLINES: &str = include_str!("data/br_state_outlines.txt");

/// Width of the map's SVG `viewBox`; the height follows the projection.
pub const BR_MAP_WIDTH: f64 = 1000.0;

/// Blank margin, in SVG units, around the outline of the country.
pub const BR_MAP_PADDING: f64 = 10.0;

/// How many shades [`render_br_map_svg`] splits the state values into.
pub const BR_MAP_LEVELS: u32 = 5;

/// Radius, in SVG units, of the bubble of the smallest positive point.
pub const BR_MAP_MIN_RADIUS: f64 = 3.0;

/// Radius, in SVG units, of the bubble of the largest point.
pub const BR_MAP_MAX_RADIUS: f64 = 28.0;

/// The state drawn after the others and tested before them: the
/// lowest-quality mesh does not cut the Federal District out of Goiás.
const DRAW_LAST: UfEnum = UfEnum::DF;

/// One bubble on the map: `BRMapPoint`.
#[derive(Debug, Clone, PartialEq)]
pub struct BrMapPoint {
    /// What the bubble's tooltip names (`"São Paulo (SP)"`).
    pub label: String,
    /// Where it is drawn.
    pub coordinate: Coordinate,
    /// What it counts; sets the bubble's area. `0` or less draws nothing.
    pub value: i64,
}

/// One shade of the state fill, with the values it covers:
/// `BRMapLegendEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrMapLegendEntry {
    /// The shade, `1` (lightest) to `levels` (darkest); the state's CSS
    /// class is `tempest-br-map__state--l{level}`.
    pub level: u32,
    /// The smallest value shaded at this level.
    pub low: i64,
    /// The largest value shaded at this level.
    pub high: i64,
}

/// An argument Python refuses with `ValueError`, with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrMapError(pub String);

impl fmt::Display for BrMapError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for BrMapError {}

/// Every state's rings, parsed once.
static OUTLINES: LazyLock<IndexMap<UfEnum, Vec<Vec<Coordinate>>>> = LazyLock::new(|| {
    let mut rings: IndexMap<UfEnum, Vec<Vec<Coordinate>>> = IndexMap::new();
    let mut current: Option<UfEnum> = None;
    let mut points: Vec<&str> = Vec::new();
    let mut flush = |current: Option<UfEnum>, points: &[&str]| {
        let Some(uf) = current else {
            return;
        };
        if points.is_empty() {
            return;
        }
        let mut vertices: Vec<Coordinate> = points
            .iter()
            .filter_map(|pair| {
                let (lon, lat) = pair.split_once(',')?;
                Some(Coordinate::new(lat.parse().ok()?, lon.parse().ok()?))
            })
            .collect();
        if vertices.len() > 1 && vertices.first() == vertices.last() {
            vertices.pop();
        }
        rings.entry(uf).or_default().push(vertices);
    };
    for line in BR_STATE_OUTLINES.lines() {
        if let Some(acronym) = line.strip_prefix('>') {
            flush(current, &points);
            current = UfEnum::from_value(acronym);
            points.clear();
        } else if !line.is_empty() {
            points.extend(line.split_whitespace());
        }
    }
    flush(current, &points);
    rings
});

/// The projection frame: `(west, north, scale, squeeze, height)`.
static FRAME: LazyLock<(f64, f64, f64, f64, f64)> = LazyLock::new(|| {
    let vertices = OUTLINES.values().flatten().flatten().copied().chain(
        br_municipalities()
            .iter()
            .map(|municipality| municipality.coordinate),
    );
    let (mut west, mut east, mut north, mut south): (f64, f64, f64, f64) = (
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
    );
    for vertex in vertices {
        west = west.min(vertex.longitude);
        east = east.max(vertex.longitude);
        north = north.max(vertex.latitude);
        south = south.min(vertex.latitude);
    }
    #[expect(
        clippy::manual_midpoint,
        reason = "Python's (north + south) / 2, bit for bit"
    )]
    let squeeze: f64 = ((north + south) / 2.0).to_radians().cos();
    let scale: f64 = (BR_MAP_WIDTH - 2.0 * BR_MAP_PADDING) / ((east - west) * squeeze);
    let height: f64 = (north - south) * scale + 2.0 * BR_MAP_PADDING;
    (west, north, scale, squeeze, height)
});

/// Each state's SVG path data, computed once.
static STATE_PATHS: LazyLock<IndexMap<UfEnum, String>> = LazyLock::new(|| {
    OUTLINES
        .iter()
        .map(|(uf, rings)| {
            let data: Vec<String> = rings.iter().map(|ring| path(ring)).collect();
            (*uf, data.join(" "))
        })
        .collect()
});

/// Every state's outline: the rings in source order, none closed; a state
/// with islands has more than one: `br_state_outlines`.
#[must_use]
pub fn br_state_outlines() -> &'static IndexMap<UfEnum, Vec<Vec<Coordinate>>> {
    &OUTLINES
}

/// The states in drawing order, the Federal District last.
fn drawing_order() -> Vec<UfEnum> {
    let mut states: Vec<UfEnum> = OUTLINES
        .keys()
        .copied()
        .filter(|uf| *uf != DRAW_LAST)
        .collect();
    states.push(DRAW_LAST);
    states
}

/// The state a coordinate falls in, or `None` off the map: `uf_at`.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, uf_at};
/// use tempest_rust_sdk::locations::UfEnum;
///
/// assert_eq!(uf_at(&Coordinate::new(-23.5505, -46.6333)), Some(UfEnum::SP));
/// assert_eq!(uf_at(&Coordinate::new(0.0, 0.0)), None);
/// ```
#[must_use]
pub fn uf_at(coordinate: &Coordinate) -> Option<UfEnum> {
    drawing_order().into_iter().rev().find(|uf| {
        OUTLINES.get(uf).is_some_and(|rings| {
            rings
                .iter()
                .any(|ring| ring.len() >= 3 && ring_contains(coordinate, ring))
        })
    })
}

/// The height of the map's SVG `viewBox`, for a width of
/// [`BR_MAP_WIDTH`]: `br_map_height`.
#[must_use]
pub fn br_map_height() -> f64 {
    FRAME.4
}

/// Where a coordinate lands on the map, `(x, y)` in the `viewBox` of
/// [`render_br_map_svg`]: `project_br`. Equirectangular, longitude
/// squeezed by the cosine of the middle latitude, north up.
#[must_use]
pub fn project_br(coordinate: &Coordinate) -> (f64, f64) {
    let (west, north, scale, squeeze, _height) = *FRAME;
    let x: f64 = BR_MAP_PADDING + (coordinate.longitude - west) * squeeze * scale;
    let y: f64 = BR_MAP_PADDING + (north - coordinate.latitude) * scale;
    (x, y)
}

/// An unsigned integer of any size, little-endian 32-bit limbs: enough
/// to compare `value ** levels` with `peak ** level` exactly, as Python's
/// integers do.
fn big_pow(base: u64, exponent: u32) -> Vec<u32> {
    let mut limbs: Vec<u32> = vec![1];
    for _ in 0..exponent {
        let mut carry: u128 = 0;
        for limb in &mut limbs {
            let product: u128 = u128::from(*limb) * u128::from(base) + carry;
            *limb = u32::try_from(product & 0xFFFF_FFFF).unwrap_or(0);
            carry = product >> 32;
        }
        while carry > 0 {
            limbs.push(u32::try_from(carry & 0xFFFF_FFFF).unwrap_or(0));
            carry >>= 32;
        }
    }
    while limbs.len() > 1 && limbs.last() == Some(&0) {
        limbs.pop();
    }
    limbs
}

/// Whether `left ** left_exp <= right ** right_exp`, both bases positive.
fn pow_le(left: i64, left_exp: u32, right: i64, right_exp: u32) -> bool {
    let left: Vec<u32> = big_pow(left.unsigned_abs(), left_exp);
    let right: Vec<u32> = big_pow(right.unsigned_abs(), right_exp);
    left.len()
        .cmp(&right.len())
        .then_with(|| left.iter().rev().cmp(right.iter().rev()))
        .is_le()
}

/// The largest `v` with `v ** levels <= peak ** level`.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "a starting guess only; the loops make the answer exact"
)]
fn ceiling(peak: i64, level: u32, levels: u32) -> i64 {
    let estimate: f64 = (peak as f64).powf(f64::from(level) / f64::from(levels));
    let mut guess: i64 = (estimate.round_ties_even() as i64).max(1);
    while guess > 1 && !pow_le(guess, levels, peak, level) {
        guess -= 1;
    }
    while pow_le(guess + 1, levels, peak, level) {
        guess += 1;
    }
    guess
}

/// The shade of a value on a logarithmic scale: `0` for `0` or less, else
/// the smallest `n` with `value ** levels <= peak ** n`.
fn level_of(value: i64, peak: i64, levels: u32) -> u32 {
    if value <= 0 || peak <= 0 {
        return 0;
    }
    (1..=levels)
        .find(|&level| pow_le(value, levels, peak, level))
        .unwrap_or(levels)
}

/// The shades a set of state values uses, lightest first, with their
/// ranges (empty when no state has a positive value): `br_map_legend`.
/// A shade no integer falls in is left out.
///
/// ```
/// use tempest_rust_sdk::geo::{BR_MAP_LEVELS, br_map_legend};
///
/// let legend = br_map_legend([("SP", 100), ("RJ", 3)], BR_MAP_LEVELS).unwrap();
/// assert_eq!(legend.last().map(|entry| entry.high), Some(100));
/// ```
///
/// # Errors
///
/// [`BrMapError`] when `levels` is below 1.
pub fn br_map_legend<K>(
    state_values: impl IntoIterator<Item = (K, i64)>,
    levels: u32,
) -> Result<Vec<BrMapLegendEntry>, BrMapError> {
    if levels < 1 {
        return Err(BrMapError("levels must be at least 1".to_owned()));
    }
    let peak: i64 = state_values
        .into_iter()
        .map(|(_, value)| value)
        .max()
        .unwrap_or(0);
    if peak <= 0 {
        return Ok(Vec::new());
    }
    let mut entries: Vec<BrMapLegendEntry> = Vec::new();
    let mut low: i64 = 1;
    for level in 1..=levels {
        let high: i64 = ceiling(peak, level, levels);
        if low <= high {
            entries.push(BrMapLegendEntry { level, low, high });
            low = high + 1;
        }
    }
    Ok(entries)
}

/// A ring as SVG path data: `M x,y L x,y ... Z`, one decimal place.
fn path(ring: &[Coordinate]) -> String {
    let mut commands: Vec<String> = Vec::with_capacity(ring.len() + 1);
    for (index, vertex) in ring.iter().enumerate() {
        let (x, y) = project_br(vertex);
        commands.push(format!(
            "{}{x:.1},{y:.1}",
            if index == 0 { 'M' } else { 'L' }
        ));
    }
    let mut data: String = commands.join(" ");
    data.push_str(" Z");
    data
}

/// Options of [`render_br_map_svg`]: Python's keyword arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderBrMapSvgOptions {
    /// How many shades the state values split into. Defaults to
    /// [`BR_MAP_LEVELS`].
    pub levels: u32,
    /// The SVG's accessible name. Defaults to `"Brazil"`.
    pub title: String,
    /// Word after each number in the tooltips (`"users"`); empty shows the
    /// number alone.
    pub value_label: String,
}

impl Default for RenderBrMapSvgOptions {
    fn default() -> Self {
        Self {
            levels: BR_MAP_LEVELS,
            title: "Brazil".to_owned(),
            value_label: String::new(),
        }
    }
}

/// Brazil with each state shaded by its value and a bubble per point, as
/// an `<svg>` string: `render_br_map_svg`.
///
/// The markup carries class names only (`tempest-br-map__state`,
/// `tempest-br-map__state--l{n}`, `tempest-br-map__point`), so the page's
/// stylesheet paints it. Every text is HTML-escaped. Bubbles are drawn
/// largest first, their area growing with the value. A key is a state
/// acronym in any case (a [`UfEnum`] works too); a missing state counts
/// as `0`, and a repeated one keeps its last value.
///
/// ```
/// use tempest_rust_sdk::geo::{BrMapPoint, Coordinate, RenderBrMapSvgOptions, render_br_map_svg};
///
/// let points = [BrMapPoint {
///     label: "São Paulo (SP)".to_owned(),
///     coordinate: Coordinate::new(-23.5505, -46.6333),
///     value: 840,
/// }];
/// let svg = render_br_map_svg([("SP", 840)], &points, &RenderBrMapSvgOptions::default()).unwrap();
/// assert!(svg.starts_with("<svg class=\"tempest-br-map\""));
/// ```
///
/// # Errors
///
/// [`BrMapError`] when `levels` is below 1 or a key is not a Brazilian
/// state.
pub fn render_br_map_svg<K: AsRef<str>>(
    state_values: impl IntoIterator<Item = (K, i64)>,
    points: &[BrMapPoint],
    options: &RenderBrMapSvgOptions,
) -> Result<String, BrMapError> {
    if options.levels < 1 {
        return Err(BrMapError("levels must be at least 1".to_owned()));
    }
    let mut values: IndexMap<UfEnum, i64> = IndexMap::new();
    for (key, value) in state_values {
        let key: &str = key.as_ref();
        let uf: UfEnum = UfEnum::from_value(&strip(key).to_uppercase())
            .ok_or_else(|| BrMapError(format!("{} is not a Brazilian state", repr_str(key))))?;
        values.insert(uf, value);
    }
    let peak: i64 = values.values().copied().max().unwrap_or(0);
    let suffix: String = escape(&if options.value_label.is_empty() {
        String::new()
    } else {
        format!(" {}", options.value_label)
    });
    let title: String = escape(&options.title);
    let mut svg: String = format!(
        "<svg class=\"tempest-br-map\" viewBox=\"0 0 {BR_MAP_WIDTH:.0} {:.0}\" role=\"img\" \
         aria-label=\"{title}\" xmlns=\"http://www.w3.org/2000/svg\"><title>{title}</title>",
        br_map_height()
    );
    for uf in drawing_order() {
        let value: i64 = values.get(&uf).copied().unwrap_or(0);
        let level: u32 = level_of(value, peak, options.levels);
        let data: &str = STATE_PATHS.get(&uf).map_or("", String::as_str);
        let _ = write!(
            svg,
            "<path class=\"tempest-br-map__state tempest-br-map__state--l{level}\" data-uf=\"{uf}\" \
             d=\"{data}\"><title>{uf}: {value}{suffix}</title></path>"
        );
    }
    let mut drawn: Vec<&BrMapPoint> = points.iter().filter(|point| point.value > 0).collect();
    drawn.sort_by_key(|point| std::cmp::Reverse(point.value));
    let top: i64 = drawn.iter().map(|point| point.value).max().unwrap_or(0);
    for point in drawn {
        let (x, y) = project_br(&point.coordinate);
        let radius: f64 = BR_MAP_MIN_RADIUS
            + (BR_MAP_MAX_RADIUS - BR_MAP_MIN_RADIUS) * share_root(point.value, top);
        let _ = write!(
            svg,
            "<circle class=\"tempest-br-map__point\" cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{radius:.1}\">\
             <title>{}: {}{suffix}</title></circle>",
            escape(&point.label),
            point.value
        );
    }
    svg.push_str("</svg>");
    Ok(svg)
}

/// `sqrt(value / top)`, Python's true division of two integers; `0.0`
/// when `top` is zero.
#[expect(
    clippy::cast_precision_loss,
    reason = "Python's int / int, exact for counts below 2^53"
)]
fn share_root(value: i64, top: i64) -> f64 {
    if top == 0 {
        0.0
    } else {
        (value as f64 / top as f64).sqrt()
    }
}
