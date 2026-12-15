//! A city and state resolved to its IBGE municipality, and the per-state /
//! per-city counts the location map draws: the database-free part of
//! `tempest_fastapi_sdk.geo.location`.
//!
//! `BRLocationMixin`, `BRLocationSchema` and `br_location_distribution`
//! (columns, an API-edge validator and three `GROUP BY` queries) come with
//! the admin location map.

use std::fmt;

use indexmap::IndexMap;
use serde::Serialize;

use super::municipalities::{Municipality, municipality_by_name};
use crate::python::repr_str;
use crate::text::CutoffError;

/// Width of the `city` column; the longest IBGE name has 32 characters.
pub const BR_CITY_MAX_LENGTH: usize = 64;

/// The state has no municipality by that name: `UnknownMunicipalityError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownMunicipalityError {
    /// The name that was looked up.
    pub city: String,
    /// The state it was looked up in, as given.
    pub state: String,
}

impl fmt::Display for UnknownMunicipalityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} has no municipality named {}",
            self.state,
            repr_str(&self.city)
        )
    }
}

impl std::error::Error for UnknownMunicipalityError {}

/// Why [`resolve_br_municipality`] found nothing. Python raises both as
/// `ValueError`; Rust keeps them apart.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolveMunicipalityError {
    /// No such municipality in the state, or the state is unknown.
    Unknown(UnknownMunicipalityError),
    /// The typo search ran with a cutoff outside `(0, 1]`.
    Cutoff(CutoffError),
}

impl fmt::Display for ResolveMunicipalityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(error) => error.fmt(formatter),
            Self::Cutoff(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ResolveMunicipalityError {}

/// The municipality a city name and a state point at:
/// `resolve_br_municipality`. See [`municipality_by_name`] for the matching
/// and `typo_cutoff`.
///
/// ```
/// use tempest_rust_sdk::geo::resolve_br_municipality;
///
/// let city = resolve_br_municipality("SAO LUIS", "ma", None).unwrap();
/// assert_eq!(city.name, "São Luís");
/// let error = resolve_br_municipality("Atlantis", "SP", None).unwrap_err();
/// assert_eq!(error.to_string(), "SP has no municipality named 'Atlantis'");
/// ```
///
/// # Errors
///
/// [`ResolveMunicipalityError::Unknown`] when the state has no such
/// municipality or `state` is not a Brazilian state;
/// [`ResolveMunicipalityError::Cutoff`] for a typo cutoff outside `(0, 1]`.
pub fn resolve_br_municipality(
    city: &str,
    state: &str,
    typo_cutoff: Option<f64>,
) -> Result<&'static Municipality, ResolveMunicipalityError> {
    municipality_by_name(city, state, typo_cutoff)
        .map_err(ResolveMunicipalityError::Cutoff)?
        .ok_or_else(|| {
            ResolveMunicipalityError::Unknown(UnknownMunicipalityError {
                city: city.to_owned(),
                state: state.to_owned(),
            })
        })
}

/// How many rows one state has: `BRStateCountSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrStateCountSchema {
    /// The state's acronym.
    pub state: String,
    /// Rows with that state.
    pub count: i64,
}

/// How many rows one city has: `BRCityCountSchema`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BrCityCountSchema {
    /// The city's IBGE code.
    pub city_ibge_code: u32,
    /// Its official name.
    pub city: String,
    /// Its state's acronym.
    pub state: String,
    /// Its municipal seat (or territory centroid).
    pub latitude: f64,
    /// Same point as `latitude`.
    pub longitude: f64,
    /// Rows with that city.
    pub count: i64,
}

/// Rows of a model per state and per city:
/// `BRLocationDistributionSchema`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BrLocationDistributionSchema {
    /// Rows counted.
    pub total: i64,
    /// Rows with a state.
    pub located: i64,
    /// Rows with no state.
    pub unlocated: i64,
    /// One entry per state with rows, largest first.
    pub states: Vec<BrStateCountSchema>,
    /// One entry per city with rows, largest first.
    pub cities: Vec<BrCityCountSchema>,
}

impl BrLocationDistributionSchema {
    /// The count of each state, for the map (`{"SP": 840, ...}`).
    #[must_use]
    pub fn state_counts(&self) -> IndexMap<String, i64> {
        self.states
            .iter()
            .map(|entry| (entry.state.clone(), entry.count))
            .collect()
    }
}
