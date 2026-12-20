//! Brazil-specific helpers: the port of `tempest_fastapi_sdk.geo.br`.
//!
//! [`uf_centroid`] is an approximate centre for each of the 27 federative
//! units, [`extract_cep`] finds a CEP inside free text, [`cep_to_coordinate`]
//! resolves a CEP through any [`GeocodingBackend`], and
//! [`resolve_br_coordinate`] cascades CEP → full address → state centroid.

use std::sync::LazyLock;

use fancy_regex::Regex;

use super::geocoding::{GeocodingBackend, GeocodingError};
use super::schemas::{Coordinate, GeocodeResult};
use crate::locations::{UfEnum, normalize_uf};

/// A CEP written anywhere in free text, with or without the dash.
///
/// Word boundaries on both ends keep it from matching eight digits inside
/// a longer run: `"123456789"` does not match, `"CEP 01310-100, sala 4"`
/// does.
pub const CEP_PATTERN: &str = r"\b(\d{5})-?(\d{3})\b";

/// [`CEP_PATTERN`], compiled once.
static CEP_REGEX: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(CEP_PATTERN).ok());

/// The approximate geographic centre of each federative unit (WGS84), in
/// Python's order: a state-level pin, not a survey point.
pub const UF_CENTROIDS: [(UfEnum, Coordinate); 27] = [
    (UfEnum::AC, Coordinate::new(-9.0, -70.5)),
    (UfEnum::AL, Coordinate::new(-9.55, -36.6)),
    (UfEnum::AP, Coordinate::new(1.4, -51.8)),
    (UfEnum::AM, Coordinate::new(-3.9, -63.0)),
    (UfEnum::BA, Coordinate::new(-12.5, -41.7)),
    (UfEnum::CE, Coordinate::new(-5.1, -39.5)),
    (UfEnum::DF, Coordinate::new(-15.78, -47.9)),
    (UfEnum::ES, Coordinate::new(-19.6, -40.7)),
    (UfEnum::GO, Coordinate::new(-15.9, -49.7)),
    (UfEnum::MA, Coordinate::new(-5.1, -45.2)),
    (UfEnum::MT, Coordinate::new(-13.0, -55.9)),
    (UfEnum::MS, Coordinate::new(-20.5, -54.7)),
    (UfEnum::MG, Coordinate::new(-18.5, -44.5)),
    (UfEnum::PA, Coordinate::new(-4.0, -52.9)),
    (UfEnum::PB, Coordinate::new(-7.2, -36.7)),
    (UfEnum::PR, Coordinate::new(-24.6, -51.6)),
    (UfEnum::PE, Coordinate::new(-8.4, -37.9)),
    (UfEnum::PI, Coordinate::new(-7.4, -42.5)),
    (UfEnum::RJ, Coordinate::new(-22.25, -42.7)),
    (UfEnum::RN, Coordinate::new(-5.8, -36.6)),
    (UfEnum::RS, Coordinate::new(-30.0, -53.5)),
    (UfEnum::RO, Coordinate::new(-10.9, -63.4)),
    (UfEnum::RR, Coordinate::new(2.1, -61.4)),
    (UfEnum::SC, Coordinate::new(-27.2, -50.5)),
    (UfEnum::SP, Coordinate::new(-22.2, -48.7)),
    (UfEnum::SE, Coordinate::new(-10.6, -37.4)),
    (UfEnum::TO, Coordinate::new(-10.2, -48.3)),
];

/// The approximate geographic centre of a state: `uf_centroid`. Takes the
/// enum; parse an acronym with
/// [`normalize_uf`](crate::locations::normalize_uf), which carries
/// Python's `INVALID_UF` error.
///
/// ```
/// use tempest_rust_sdk::geo::{Coordinate, uf_centroid};
/// use tempest_rust_sdk::locations::UfEnum;
///
/// assert_eq!(uf_centroid(UfEnum::SP), Coordinate::new(-22.2, -48.7));
/// ```
#[must_use]
pub fn uf_centroid(uf: UfEnum) -> Coordinate {
    UF_CENTROIDS
        .iter()
        .find(|(state, _)| *state == uf)
        .map_or(Coordinate::new(0.0, 0.0), |(_, centroid)| *centroid)
}

/// The first CEP written in the given texts, as `"00000-000"`:
/// `extract_cep`. Texts are scanned in order; `None` and empty ones are
/// skipped. Only the shape is checked.
///
/// ```
/// use tempest_rust_sdk::geo::extract_cep;
///
/// let cep = extract_cep(&[None, Some("Av. Paulista, 1578 - 01310200")]);
/// assert_eq!(cep.as_deref(), Some("01310-200"));
/// ```
#[must_use]
pub fn extract_cep(texts: &[Option<&str>]) -> Option<String> {
    let regex: &Regex = CEP_REGEX.as_ref()?;
    texts.iter().flatten().find_map(|text| {
        let captures = regex.captures(text).ok()??;
        Some(format!(
            "{}-{}",
            captures.get(1)?.as_str(),
            captures.get(2)?.as_str()
        ))
    })
}

/// Keyword arguments of [`cep_to_coordinate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CepToCoordinateOptions {
    /// Country appended to the CEP query to disambiguate. Default `"Brasil"`.
    pub country: String,
}

impl Default for CepToCoordinateOptions {
    fn default() -> Self {
        Self {
            country: "Brasil".to_owned(),
        }
    }
}

/// Resolve a Brazilian CEP (postal code) to a coordinate via `geocoder`:
/// `cep_to_coordinate`.
///
/// Geocodes `"{cep}, {country}"` and returns its coordinate, or `None` when
/// nothing matches.
///
/// # Errors
///
/// Propagates [`GeocodingError`] from `geocoder`.
pub async fn cep_to_coordinate(
    cep: &str,
    geocoder: &dyn GeocodingBackend,
    options: &CepToCoordinateOptions,
) -> Result<Option<Coordinate>, GeocodingError> {
    let query: String = format!("{cep}, {}", options.country);
    let result: Option<GeocodeResult> = geocoder.geocode(&query).await?;
    Ok(result.map(|found| found.coordinate))
}

/// Optional arguments of [`resolve_br_coordinate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveBrCoordinateOptions<'a> {
    /// Street address, free text.
    pub address: Option<&'a str>,
    /// City name.
    pub city: Option<&'a str>,
    /// Extra address text, scanned for a CEP after `address` but not sent in
    /// the address query.
    pub complement: Option<&'a str>,
    /// Country appended to both geocoding queries. Default `"Brasil"`.
    pub country: &'a str,
}

impl Default for ResolveBrCoordinateOptions<'_> {
    fn default() -> Self {
        Self {
            address: None,
            city: None,
            complement: None,
            country: "Brasil",
        }
    }
}

/// Resolve the best known point for a Brazilian address:
/// `resolve_br_coordinate`.
///
/// Tries three sources, most precise first, returning the first that answers:
///
/// 1. the CEP found in `address` or `complement` ([`extract_cep`]), through
///    [`cep_to_coordinate`];
/// 2. the full address — `"address, city, UF, country"` with empty parts
///    omitted — geocoded as one query (skipped when both `address` and `city`
///    are absent or empty);
/// 3. the offline state centroid ([`uf_centroid`]), when `uf` is a valid
///    federative unit.
///
/// Geocoder failures are logged at `WARN` and fall through to the next step;
/// passing `geocoder = None` skips straight to the state centroid.
pub async fn resolve_br_coordinate(
    geocoder: Option<&dyn GeocodingBackend>,
    uf: &str,
    options: &ResolveBrCoordinateOptions<'_>,
) -> Option<Coordinate> {
    let state: Option<UfEnum> = normalize_uf(uf).ok();
    let sigla: Option<&str> = state.as_ref().map(AsRef::as_ref);
    if let Some(geocoder) = geocoder {
        if let Some(cep) = extract_cep(&[options.address, options.complement]) {
            let cep_options: CepToCoordinateOptions = CepToCoordinateOptions {
                country: options.country.to_owned(),
            };
            match cep_to_coordinate(&cep, geocoder, &cep_options).await {
                Ok(Some(point)) => return Some(point),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(error = %error, "CEP geocoding failed, trying the full address");
                }
            }
        }
        let has_address: bool = options.address.is_some_and(|text| !text.is_empty());
        let has_city: bool = options.city.is_some_and(|text| !text.is_empty());
        if has_address || has_city {
            let parts: Vec<&str> = [options.address, options.city, sigla, Some(options.country)]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect();
            let query: String = parts.join(", ");
            match geocoder.geocode(&query).await {
                Ok(Some(found)) => return Some(found.coordinate),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "Address geocoding failed, falling back to the UF centroid"
                    );
                }
            }
        }
    }
    state.map(uf_centroid)
}
