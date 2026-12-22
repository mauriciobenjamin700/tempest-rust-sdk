//! The decimal spatial grid: the port of `tempest_fastapi_sdk.geo.grid`
//! and its `GridCellSchema`.
//!
//! Cells are [`GridDecimal`] pairs, so stepping across a box never drifts
//! and a cell is a reliable `HashMap`/`HashSet` key for deduplication and
//! tile caching.

use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value};

use super::schemas::{BoundingBox, Coordinate};
use crate::decimal::Decimal as GridDecimal;
use crate::schemas::Loc;
use crate::schemas::input::{
    FromInput, InputErrors, InputKind, Schema, SchemaField, SchemaFields, field_loc, not_an_object,
};

/// Default number of decimal places of a grid cell (about 1.11 km per
/// step of latitude): `DEFAULT_GRID_DECIMAL_PLACES`.
pub const DEFAULT_GRID_DECIMAL_PLACES: u32 = 2;

/// Why a grid helper refused its input: Python's `ValueError` and
/// `decimal.InvalidOperation`, with their messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridError {
    /// A `NaN` or infinite float: `"value must be finite"`.
    NotFinite,
    /// A box whose minimum passes its maximum on either axis.
    InvertedBox,
    /// The quantized value needs more than the 28 digits of Python's
    /// default `decimal` context (`decimal.InvalidOperation`).
    InvalidOperation,
}

impl fmt::Display for GridError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotFinite => "value must be finite",
            Self::InvertedBox => "bbox min coordinates must be <= max coordinates",
            Self::InvalidOperation => "[<class 'decimal.InvalidOperation'>]",
        })
    }
}

impl std::error::Error for GridError {}

/// A coordinate component [`round_to_grid`] takes: Python's
/// `float | Decimal`.
pub trait GridValue {
    /// The exact decimal value: a float through `Decimal(str(value))`,
    /// `None` when it is `NaN` or infinite.
    fn to_grid_decimal(self) -> Option<GridDecimal>;
}

impl GridValue for f64 {
    fn to_grid_decimal(self) -> Option<GridDecimal> {
        GridDecimal::from_f64(self)
    }
}

impl GridValue for GridDecimal {
    fn to_grid_decimal(self) -> Option<GridDecimal> {
        Some(self)
    }
}

/// An immutable, hashable cell on a decimal-degree grid: `GridCellSchema`.
///
/// Parsed from input ([`Schema`]), each component is a decimal (integer,
/// float or text) in `[-90, 90]` / `[-180, 180]`, with Pydantic's errors.
/// Built in code, the fields are taken as given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct GridCellSchema {
    /// Quantized cell latitude in decimal degrees.
    pub latitude: GridDecimal,
    /// Quantized cell longitude in decimal degrees.
    pub longitude: GridDecimal,
}

impl GridCellSchema {
    /// The cell anchor as a float [`Coordinate`]: `to_coordinate`.
    #[must_use]
    pub fn to_coordinate(&self) -> Coordinate {
        Coordinate::new(self.latitude.to_f64(), self.longitude.to_f64())
    }
}

/// The `(name, title, minimum, maximum)` of each cell field.
const CELL_FIELDS: [(&str, &str, i128); 2] = [
    ("latitude", "Grid cell latitude", 90),
    ("longitude", "Grid cell longitude", 180),
];

fn bound_error(loc: &[Loc], raw: &Value, key: &str, bound: i128, errors: &mut InputErrors) {
    let (kind, words): (&str, &str) = if key == "ge" {
        ("greater_than_equal", "greater than or equal to")
    } else {
        ("less_than_equal", "less than or equal to")
    };
    errors.push(
        loc,
        kind,
        format!("Input should be {words} {bound}"),
        raw,
        Some(Map::from_iter([(
            key.to_owned(),
            Value::from(bound.to_string()),
        )])),
    );
}

fn cell_field(
    object: &Map<String, Value>,
    loc: &[Loc],
    errors: &mut InputErrors,
    missing_input: &Value,
    (name, _, limit): (&str, &str, i128),
) -> Option<GridDecimal> {
    let loc: Vec<Loc> = field_loc(loc, name);
    let Some(raw) = object.get(name) else {
        errors.missing(&loc, missing_input);
        return None;
    };
    let value: GridDecimal = GridDecimal::from_input(raw, &loc, errors)?;
    if value < GridDecimal::new(-limit, 0) {
        bound_error(&loc, raw, "ge", -limit, errors);
        return None;
    }
    if value > GridDecimal::new(limit, 0) {
        bound_error(&loc, raw, "le", limit, errors);
        return None;
    }
    Some(value)
}

impl Schema for GridCellSchema {
    const FIELDS: &'static [(&'static str, bool)] = &[("latitude", false), ("longitude", false)];

    fn from_object(
        object: &Map<String, Value>,
        loc: &[Loc],
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self> {
        let latitude: Option<GridDecimal> =
            cell_field(object, loc, errors, missing_input, CELL_FIELDS[0]);
        let longitude: Option<GridDecimal> =
            cell_field(object, loc, errors, missing_input, CELL_FIELDS[1]);
        Some(Self {
            latitude: latitude?,
            longitude: longitude?,
        })
    }
}

impl SchemaFields for GridCellSchema {
    fn fields() -> Vec<SchemaField> {
        CELL_FIELDS
            .iter()
            .map(|(name, title, _)| SchemaField {
                name,
                title: Some(title),
                required: true,
                kind: InputKind::Number,
                default: None,
            })
            .collect()
    }
}

impl FromInput for GridCellSchema {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        if let Value::Object(object) = input {
            Self::from_object(object, loc, errors, input)
        } else {
            not_an_object(loc, input, errors);
            None
        }
    }
}

/// Quantize a coordinate component onto the grid, rounding half up:
/// `round_to_grid`.
///
/// A float goes through `Decimal(str(value))` first, so binary artefacts do
/// not shift boundary values (`2.675` rounds to `2.68`), and `-0.00`
/// becomes `0.00`, so zero never splits a key in two.
///
/// ```
/// use tempest_rust_sdk::geo::{DEFAULT_GRID_DECIMAL_PLACES, round_to_grid};
///
/// let rounded = round_to_grid(-23.5505, DEFAULT_GRID_DECIMAL_PLACES).expect("finite");
/// assert_eq!(rounded.to_string(), "-23.55");
/// ```
///
/// # Errors
///
/// [`GridError::NotFinite`] for `NaN` and the infinities;
/// [`GridError::InvalidOperation`] when the result needs more than 28
/// digits.
pub fn round_to_grid(value: impl GridValue, decimal_places: u32) -> Result<GridDecimal, GridError> {
    value
        .to_grid_decimal()
        .ok_or(GridError::NotFinite)?
        .quantize_half_up(decimal_places)
        .ok_or(GridError::InvalidOperation)
}

/// Snap a coordinate to the cell that contains it: `cell_for`.
///
/// # Errors
///
/// As [`round_to_grid`].
pub fn cell_for(coordinate: &Coordinate, decimal_places: u32) -> Result<GridCellSchema, GridError> {
    Ok(GridCellSchema {
        latitude: round_to_grid(coordinate.latitude, decimal_places)?,
        longitude: round_to_grid(coordinate.longitude, decimal_places)?,
    })
}

/// Every cell covering `bbox`, sweeping latitude south to north and
/// longitude west to east, both edges included: `generate_grid`.
///
/// ```
/// use tempest_rust_sdk::geo::{BoundingBox, generate_grid};
///
/// let bbox = BoundingBox {
///     min_latitude: -23.56,
///     max_latitude: -23.54,
///     min_longitude: -46.64,
///     max_longitude: -46.62,
/// };
/// let cells = generate_grid(&bbox, 2).expect("valid box");
/// assert_eq!(cells.len(), 9);
/// assert_eq!(cells[0].latitude.to_string(), "-23.56");
/// ```
///
/// # Errors
///
/// [`GridError::InvertedBox`] when a minimum passes its maximum;
/// [`GridError::InvalidOperation`] as [`round_to_grid`].
pub fn generate_grid(
    bbox: &BoundingBox,
    decimal_places: u32,
) -> Result<Vec<GridCellSchema>, GridError> {
    if bbox.min_latitude > bbox.max_latitude || bbox.min_longitude > bbox.max_longitude {
        return Err(GridError::InvertedBox);
    }
    let start_lat: i128 = round_to_grid(bbox.min_latitude, decimal_places)?.units();
    let end_lat: i128 = round_to_grid(bbox.max_latitude, decimal_places)?.units();
    let start_lon: i128 = round_to_grid(bbox.min_longitude, decimal_places)?.units();
    let end_lon: i128 = round_to_grid(bbox.max_longitude, decimal_places)?.units();
    let mut cells: Vec<GridCellSchema> = Vec::new();
    for lat in start_lat..=end_lat {
        for lon in start_lon..=end_lon {
            cells.push(GridCellSchema {
                latitude: GridDecimal::new(lat, decimal_places),
                longitude: GridDecimal::new(lon, decimal_places),
            });
        }
    }
    Ok(cells)
}

/// `cell` and its eight surrounding cells, south-west to north-east:
/// `neighbor_cells`.
///
/// The center is quantized first. A neighbor past `[-90, 90]` or
/// `[-180, 180]` is left out, not wrapped, so a pole or antimeridian cell
/// has six neighbors and a corner four.
///
/// # Errors
///
/// [`GridError::InvalidOperation`] as [`round_to_grid`].
pub fn neighbor_cells(
    cell: &GridCellSchema,
    decimal_places: u32,
) -> Result<Vec<GridCellSchema>, GridError> {
    let center_lat: i128 = round_to_grid(cell.latitude, decimal_places)?.units();
    let center_lon: i128 = round_to_grid(cell.longitude, decimal_places)?.units();
    let within = |units: i128, limit: i128| -> Option<GridDecimal> {
        let value: GridDecimal = GridDecimal::new(units, decimal_places);
        (GridDecimal::new(-limit, 0) <= value && value <= GridDecimal::new(limit, 0))
            .then_some(value)
    };
    let mut cells: Vec<GridCellSchema> = Vec::with_capacity(9);
    for lat_offset in -1..=1 {
        let Some(latitude) = within(center_lat + lat_offset, 90) else {
            continue;
        };
        for lon_offset in -1..=1 {
            if let Some(longitude) = within(center_lon + lon_offset, 180) {
                cells.push(GridCellSchema {
                    latitude,
                    longitude,
                });
            }
        }
    }
    Ok(cells)
}
