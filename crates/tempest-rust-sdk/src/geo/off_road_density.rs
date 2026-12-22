//! Where the fleet drives off the map, counted k-anonymously: the
//! `OffRoadDensity` of `tempest_fastapi_sdk.geo.road_inference`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use super::distance::EARTH_RADIUS_KM;
use super::schemas::Coordinate;
use super::support::{Token, random_bytes, token, window_of};
use super::traffic_privacy::TRAFFIC_MIN_DEVICES_FLOOR;
use crate::schemas::{Schema, ValidateError};

/// A grid cell: column and row.
pub(super) type Cell = (i64, i64);

/// Side of a density cell, in meters: `DEFAULT_DENSITY_CELL_M`. Finer than a
/// lane, coarser than GPS noise.
pub const DEFAULT_DENSITY_CELL_M: f64 = 5.0;

/// Distance from every road beyond which a position counts as off-road, in
/// meters: `DEFAULT_OFF_ROAD_M`.
///
/// The phase-0 measurement of `tempest-react-sdk#667` (Kubicka et al.,
/// 247 251 fixes) found 9.4% of the fixes farther than 20 m from any road of
/// their `OpenStreetMap` excerpt.
pub const DEFAULT_OFF_ROAD_M: f64 = 20.0;

/// Side of a k-anonymity block, in cells: `DEFAULT_DENSITY_BLOCK_CELLS`
/// (5 × 5 m = 25 m).
///
/// k is decided per block, not per 5 m cell: with GPS noise a device spreads
/// its points over several cells across the road, so k distinct devices in
/// one cell is rare where k in a 25 m block is not. Counts stay per cell.
pub const DEFAULT_DENSITY_BLOCK_CELLS: u32 = 5;

/// Epoch of the density hashes, in seconds: `DEFAULT_DENSITY_EPOCH_SECONDS`.
/// One day, then only counts remain.
pub const DEFAULT_DENSITY_EPOCH_SECONDS: u32 = 86_400;

/// Why an [`OffRoadDensity`] could not be built: Python's `ValueError`.
#[derive(Debug, Clone, PartialEq)]
pub enum OffRoadDensityError {
    /// An option out of its domain, with Python's message.
    InvalidOptions(String),
    /// The persisted `reference` is not a valid [`Coordinate`].
    InvalidReference(ValidateError),
    /// The persisted key is missing or has the wrong JSON type.
    Shape(&'static str),
}

impl fmt::Display for OffRoadDensityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOptions(message) => formatter.write_str(message),
            Self::InvalidReference(error) => write!(formatter, "invalid reference: {error:?}"),
            Self::Shape(key) => write!(formatter, "a persisted density needs a valid '{key}'"),
        }
    }
}

impl std::error::Error for OffRoadDensityError {}

/// The keyword arguments of Python's `OffRoadDensity(...)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffRoadDensityOptions {
    /// Side of a cell, in meters.
    pub cell_m: f64,
    /// Distance from every road beyond which a position is counted, in
    /// meters.
    pub off_road_m: f64,
    /// The k: distinct devices a privacy block needs in one epoch for its
    /// cells to be committed.
    pub min_devices: usize,
    /// Side of a privacy block, in cells.
    pub block_cells: u32,
    /// Length of an epoch (the life of a salt), in seconds.
    pub epoch_seconds: u32,
}

impl Default for OffRoadDensityOptions {
    fn default() -> Self {
        Self {
            cell_m: DEFAULT_DENSITY_CELL_M,
            off_road_m: DEFAULT_OFF_ROAD_M,
            min_devices: 5,
            block_cells: DEFAULT_DENSITY_BLOCK_CELLS,
            epoch_seconds: DEFAULT_DENSITY_EPOCH_SECONDS,
        }
    }
}

impl OffRoadDensityOptions {
    /// Check the options. [`OffRoadDensity::new`] does it too.
    ///
    /// # Errors
    ///
    /// [`OffRoadDensityError::InvalidOptions`] when `min_devices` is below
    /// [`TRAFFIC_MIN_DEVICES_FLOOR`] or a size is not positive.
    pub fn validate(&self) -> Result<(), OffRoadDensityError> {
        if self.min_devices < TRAFFIC_MIN_DEVICES_FLOOR {
            return Err(OffRoadDensityError::InvalidOptions(format!(
                "min_devices must be at least {TRAFFIC_MIN_DEVICES_FLOOR}"
            )));
        }
        let positive = |value: f64| value.is_finite() && value > 0.0;
        if !positive(self.cell_m)
            || !positive(self.off_road_m)
            || self.block_cells < 1
            || self.epoch_seconds < 1
        {
            return Err(OffRoadDensityError::InvalidOptions(
                "cell_m, off_road_m, block_cells and epoch_seconds must be positive".to_owned(),
            ));
        }
        Ok(())
    }
}

/// The open epoch of one privacy block: hashes of who passed, and points per
/// cell.
#[derive(Default)]
struct Block {
    tokens: HashSet<Token>,
    counts: HashMap<Cell, u64>,
}

#[derive(Default)]
struct State {
    cells: BTreeMap<Cell, (u64, u64)>,
    open: HashMap<i64, HashMap<Cell, Block>>,
    salts: HashMap<i64, [u8; 32]>,
    closed_before: Option<i64>,
}

/// k-anonymous density of off-road positions on a fixed metric grid:
/// Python's `OffRoadDensity`.
///
/// Give it to a [`TrafficAggregator`](super::TrafficAggregator) in
/// `density`: the positions it releases (already trimmed at both ends of
/// each trip) that are farther than `off_road_m` from every road are counted
/// here. A cell is only committed when `min_devices` distinct devices hit
/// its block in one epoch; until then it lives in memory as rotating
/// per-block hashes, and at the end of the epoch the hashes and the salt are
/// dropped. What survives is `points` and `devices` per cell, nothing per
/// device.
///
/// The grid is anchored at the `reference`, not at any graph, so a persisted
/// density stays valid when the road extract is reloaded.
///
/// Share it in an [`Arc`](std::sync::Arc): every method takes `&self`.
pub struct OffRoadDensity {
    reference: Coordinate,
    options: OffRoadDensityOptions,
    kx: f64,
    ky: f64,
    state: Mutex<State>,
}

impl fmt::Debug for OffRoadDensity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OffRoadDensity")
            .field("reference", &self.reference)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "meters over a cell are far inside i64, and the cast saturates"
)]
fn floor(value: f64) -> i64 {
    value.floor() as i64
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a cell index is far below 2^53 anywhere on Earth"
)]
pub(super) fn centre(index: i64, cell_m: f64) -> f64 {
    (index as f64 + 0.5) * cell_m
}

impl OffRoadDensity {
    /// An empty density with its grid anchored at `reference` (the city
    /// center).
    ///
    /// # Errors
    ///
    /// [`OffRoadDensityError::InvalidOptions`] as in
    /// [`OffRoadDensityOptions::validate`].
    pub fn new(
        reference: Coordinate,
        options: OffRoadDensityOptions,
    ) -> Result<Self, OffRoadDensityError> {
        options.validate()?;
        let ky: f64 = EARTH_RADIUS_KM * 1000.0 * 1.0_f64.to_radians();
        Ok(Self {
            reference,
            options,
            kx: ky * reference.latitude.to_radians().cos(),
            ky,
            state: Mutex::new(State::default()),
        })
    }

    /// Origin of the grid.
    #[must_use]
    pub const fn reference(&self) -> &Coordinate {
        &self.reference
    }

    /// The options in use.
    #[must_use]
    pub const fn options(&self) -> &OffRoadDensityOptions {
        &self.options
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The committed `(points, devices)` per cell, by column and row.
    /// `devices` sums the per-epoch distinct counts of the cell's block.
    #[must_use]
    pub fn cells(&self) -> BTreeMap<(i64, i64), (u64, u64)> {
        self.state().cells.clone()
    }

    /// The cell a coordinate falls in: column and row.
    #[must_use]
    pub fn cell_of(&self, coordinate: &Coordinate) -> (i64, i64) {
        let x: f64 = (coordinate.longitude - self.reference.longitude) * self.kx;
        let y: f64 = (coordinate.latitude - self.reference.latitude) * self.ky;
        (
            floor(x / self.options.cell_m),
            floor(y / self.options.cell_m),
        )
    }

    /// The coordinate of a cell's center.
    #[must_use]
    pub fn centre_of(&self, cell: (i64, i64)) -> Coordinate {
        let x: f64 = centre(cell.0, self.options.cell_m);
        let y: f64 = centre(cell.1, self.options.cell_m);
        Coordinate::new(
            self.reference.latitude + y / self.ky,
            self.reference.longitude + x / self.kx,
        )
    }

    /// Count one off-road position. The aggregator calls this.
    ///
    /// `device_key` is the device pseudonym (already an HMAC) and `t` the
    /// device time, in epoch seconds. A position of an epoch already closed
    /// is ignored.
    pub fn add(&self, device_key: &[u8], coordinate: &Coordinate, t: f64) {
        let epoch: i64 = window_of(t, self.options.epoch_seconds);
        let cell: Cell = self.cell_of(coordinate);
        let side: i64 = i64::from(self.options.block_cells);
        let block: Cell = (cell.0.div_euclid(side), cell.1.div_euclid(side));
        let mut state: MutexGuard<'_, State> = self.state();
        if state.closed_before.is_some_and(|closed| epoch < closed) {
            return;
        }
        let salt: &[u8; 32] = state.salts.entry(epoch).or_insert_with(random_bytes);
        let place: String = format!("|{},{}", block.0, block.1);
        let hash: Token = token(salt, &[device_key, place.as_bytes()]);
        let open: &mut Block = state
            .open
            .entry(epoch)
            .or_default()
            .entry(block)
            .or_default();
        open.tokens.insert(hash);
        *open.counts.entry(cell).or_default() += 1;
    }

    /// Commit every epoch that ended before `now` (server time, in epoch
    /// seconds) and drop its hashes.
    ///
    /// Blocks with fewer than `min_devices` distinct devices in the epoch
    /// are discarded with their cells, not carried over.
    pub fn roll(&self, now: f64) {
        let current: i64 = window_of(now, self.options.epoch_seconds);
        let mut guard: MutexGuard<'_, State> = self.state();
        let State {
            cells,
            open,
            salts,
            closed_before,
        } = &mut *guard;
        *closed_before = Some(current);
        open.retain(|&epoch, blocks| {
            if epoch >= current {
                return true;
            }
            for block in blocks.values() {
                if block.tokens.len() < self.options.min_devices {
                    continue;
                }
                for (&cell, &points) in &block.counts {
                    let committed: &mut (u64, u64) = cells.entry(cell).or_default();
                    committed.0 += points;
                    committed.1 += block.tokens.len() as u64;
                }
            }
            false
        });
        salts.retain(|&epoch, _| epoch >= current);
    }

    /// The committed counts, safe to persist (no device data): the grid
    /// parameters and `cells` as `[[column, row, points, devices], ...]`.
    #[must_use]
    pub fn to_dict(&self) -> Map<String, Value> {
        let cells: Vec<Value> = self
            .state()
            .cells
            .iter()
            .map(|(cell, (points, devices))| json!([cell.0, cell.1, points, devices]))
            .collect();
        Map::from_iter([
            (
                "reference".to_owned(),
                json!({
                    "latitude": self.reference.latitude,
                    "longitude": self.reference.longitude,
                }),
            ),
            ("cell_m".to_owned(), json!(self.options.cell_m)),
            ("off_road_m".to_owned(), json!(self.options.off_road_m)),
            ("min_devices".to_owned(), json!(self.options.min_devices)),
            ("block_cells".to_owned(), json!(self.options.block_cells)),
            (
                "epoch_seconds".to_owned(),
                json!(self.options.epoch_seconds),
            ),
            ("cells".to_owned(), Value::Array(cells)),
        ])
    }

    /// Restore what [`to_dict`](Self::to_dict) wrote. `block_cells` and
    /// `cells` may be missing.
    ///
    /// # Errors
    ///
    /// [`OffRoadDensityError`] when a key is missing or malformed, or an
    /// option is out of its domain.
    pub fn from_dict(raw: &Map<String, Value>) -> Result<Self, OffRoadDensityError> {
        let number = |key: &'static str| -> Result<f64, OffRoadDensityError> {
            raw.get(key)
                .and_then(Value::as_f64)
                .ok_or(OffRoadDensityError::Shape(key))
        };
        let whole = |key: &'static str| -> Result<u32, OffRoadDensityError> {
            raw.get(key)
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or(OffRoadDensityError::Shape(key))
        };
        let reference: Coordinate = Coordinate::model_validate(
            raw.get("reference")
                .ok_or(OffRoadDensityError::Shape("reference"))?,
        )
        .map_err(OffRoadDensityError::InvalidReference)?;
        let options: OffRoadDensityOptions = OffRoadDensityOptions {
            cell_m: number("cell_m")?,
            off_road_m: number("off_road_m")?,
            min_devices: whole("min_devices")? as usize,
            block_cells: if raw.contains_key("block_cells") {
                whole("block_cells")?
            } else {
                DEFAULT_DENSITY_BLOCK_CELLS
            },
            epoch_seconds: whole("epoch_seconds")?,
        };
        let cells: Vec<(i64, i64, u64, u64)> = raw
            .get("cells")
            .map(|cells| serde_json::from_value(cells.clone()))
            .transpose()
            .map_err(|_| OffRoadDensityError::Shape("cells"))?
            .unwrap_or_default();
        let density: Self = Self::new(reference, options)?;
        density.state().cells = cells
            .into_iter()
            .map(|(column, row, points, devices)| ((column, row), (points, devices)))
            .collect();
        Ok(density)
    }
}

#[cfg(test)]
mod tests {
    use super::{OffRoadDensity, OffRoadDensityOptions};
    use crate::geo::Coordinate;

    const DAY: f64 = 86_400.0;

    fn density() -> OffRoadDensity {
        OffRoadDensity::new(
            Coordinate::new(-5.09, -42.8),
            OffRoadDensityOptions::default(),
        )
        .expect("options")
    }

    #[test]
    fn hashes_and_salts_die_with_the_epoch() {
        let density: OffRoadDensity = density();
        for device in 0..5_u8 {
            density.add(&[device], &Coordinate::new(-5.09, -42.8), 10.0);
        }
        assert!(density.cells().is_empty());
        assert_eq!(density.state().salts.len(), 1);
        density.roll(DAY);
        let state = density.state();
        assert!(state.open.is_empty());
        assert!(state.salts.is_empty());
        assert_eq!(state.cells.values().next(), Some(&(5, 5)));
    }

    #[test]
    fn a_closed_epoch_takes_nothing_more() {
        let density: OffRoadDensity = density();
        density.roll(DAY);
        density.add(b"late", &Coordinate::new(-5.09, -42.8), 10.0);
        assert!(density.state().open.is_empty());
        assert!(density.state().salts.is_empty());
    }

    #[test]
    fn one_device_has_a_new_hash_per_block_and_epoch() {
        let density: OffRoadDensity = density();
        for (longitude, t) in [(-42.8, 1.0), (-42.8, 2.0), (-42.79, 3.0), (-42.8, DAY)] {
            density.add(b"bus", &Coordinate::new(-5.09, longitude), t);
        }
        let state = density.state();
        let hashes: Vec<[u8; 16]> = state
            .open
            .values()
            .flat_map(|blocks| blocks.values())
            .flat_map(|block| block.tokens.iter().copied())
            .collect();
        let distinct: std::collections::HashSet<[u8; 16]> = hashes.iter().copied().collect();
        assert_eq!(hashes.len(), 3);
        assert_eq!(distinct.len(), 3);
    }
}
