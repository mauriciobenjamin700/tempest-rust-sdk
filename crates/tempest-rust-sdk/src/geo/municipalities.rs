//! Brazilian municipalities: lookup by code or name, and found in free
//! text. The port of `tempest_fastapi_sdk.geo.municipalities`.
//!
//! Every one of the 5571 IBGE municipalities (the 5570 plus Brasília)
//! ships offline with its IBGE code, official name, state, coordinate and
//! capital flag. `data/br_municipalities.json` holds the rows of Python's
//! `_br_municipalities_data.py`, written by `scripts/python_fixtures.py`
//! and parsed on first use. Matching is lexical ([`crate::text`]): no
//! model, no network, the index built once per process.

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::Deserialize;

use super::schemas::Coordinate;
use crate::locations::{UfEnum, list_states};
use crate::python::strip;
use crate::text::{CutoffError, FuzzyIndex, SearchOptions, normalize_text};

pub use super::text_search::{FindMunicipalitiesInTextOptions, find_municipalities_in_text};

/// The rows, as the recorder writes them.
const BR_MUNICIPALITIES_JSON: &str = include_str!("data/br_municipalities.json");

/// IBGE code of Brasília, the single municipality of the Federal District.
pub const BRASILIA_IBGE_CODE: u32 = 5_300_108;

/// Common nicknames and abbreviations, normalized on lookup, to IBGE codes:
/// Belo Horizonte, São Paulo, Florianópolis, Porto Alegre, Brasília, João
/// Pessoa, São José dos Campos and Rio de Janeiro.
pub const BR_CITY_NICKNAMES: [(&str, u32); 9] = [
    ("bh", 3_106_200),
    ("beagá", 3_106_200),
    ("sampa", 3_550_308),
    ("floripa", 4_205_407),
    ("poa", 4_314_902),
    ("bsb", 5_300_108),
    ("jampa", 2_507_507),
    ("sjc", 3_549_904),
    ("rio", 3_304_557),
];

/// Normalized words that, right before a name, make it read as a place.
pub const LOCATIVE_CUES: [&str; 18] = [
    "em",
    "de",
    "da",
    "do",
    "para",
    "pra",
    "pro",
    "ate",
    "moro",
    "morando",
    "vivo",
    "cidade",
    "municipio",
    "natural",
    "nasci",
    "perto",
    "proximo",
    "regiao",
];

/// Words a typo-tolerant window may not start or end with (`"está ao"` is
/// two edits from `"Estação"`).
pub const FUZZY_EDGE_STOPWORDS: [&str; 30] = [
    "a", "o", "as", "os", "e", "ao", "aos", "um", "uma", "que", "com", "na", "no", "nas", "nos",
    "se", "eu", "ele", "ela", "mas", "por", "sem", "muito", "mais", "esta", "estou", "foi", "vai",
    "vou", "tem",
];

/// Score factor for a one-word match with no sign of being a place
/// (`"estou feliz"`).
pub const UNCUED_SINGLE_WORD_FACTOR: f64 = 0.5;

/// Longest municipality name, in words (`São José do Vale do Rio Preto`).
pub const MAX_NAME_TOKENS: usize = 7;

/// What may sit between a name and the state that follows it, spaces
/// stripped.
pub const STATE_SEPARATORS: [&str; 8] = ["", "-", "/", ",", "\u{2013}", "\u{2014}", "(", ")"];

/// What a [`Municipality::coordinate`] is: Python's
/// `Literal["seat", "centroid"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MunicipalityPoint {
    /// `seat`: the town hall's city.
    Seat,
    /// `centroid`: the territory centroid, for the five municipalities
    /// whose source seat lies outside their own boundary.
    Centroid,
}

impl MunicipalityPoint {
    /// The literal, as Python writes it.
    #[must_use]
    pub const fn value(self) -> &'static str {
        match self {
            Self::Seat => "seat",
            Self::Centroid => "centroid",
        }
    }
}

/// A Brazilian municipality: `Municipality`.
#[derive(Debug, Clone, PartialEq)]
pub struct Municipality {
    /// The seven-digit IBGE code.
    pub ibge_code: u32,
    /// The official IBGE name.
    pub name: String,
    /// Its state.
    pub uf: UfEnum,
    /// The seat, or the territory centroid when `point` says so.
    pub coordinate: Coordinate,
    /// Whether it is the state capital.
    pub capital: bool,
    /// Other spellings in use (`"Açu"` for `"Assú"`).
    pub aliases: Vec<String>,
    /// What `coordinate` is.
    pub point: MunicipalityPoint,
}

/// A municipality found for a name or in a text: `MunicipalityMatch`.
#[derive(Debug, Clone, PartialEq)]
pub struct MunicipalityMatch {
    /// The match.
    pub municipality: &'static Municipality,
    /// `1.0` for an exact name with its state confirmed, lower for typos,
    /// a missing state or a one-word match with no sign of being a place.
    pub score: f64,
    /// The text that matched, as written.
    pub matched_text: String,
    /// Offset of `matched_text` in the input, in code points.
    pub start: usize,
    /// Offset just past it, in code points.
    pub end: usize,
    /// Whether the input named the municipality's state next to it.
    pub uf_confirmed: bool,
}

/// The recorded dataset.
#[derive(Deserialize)]
struct RawMunicipalities {
    /// Codes whose row holds the territory centroid.
    centroid_fallback_ibge_codes: Vec<u32>,
    /// `[code, name, uf, latitude, longitude, capital, aliases]`, as text.
    rows: Vec<[String; 7]>,
}

/// Every municipality, ordered by IBGE code.
static MUNICIPALITIES: LazyLock<Vec<Municipality>> = LazyLock::new(|| {
    let Ok(raw) = serde_json::from_str::<RawMunicipalities>(BR_MUNICIPALITIES_JSON) else {
        return Vec::new();
    };
    raw.rows
        .iter()
        .filter_map(|[code, name, uf, latitude, longitude, capital, aliases]| {
            let ibge_code: u32 = code.parse().ok()?;
            Some(Municipality {
                ibge_code,
                name: name.clone(),
                uf: UfEnum::from_value(uf)?,
                coordinate: Coordinate::new(latitude.parse().ok()?, longitude.parse().ok()?),
                capital: capital == "1",
                aliases: aliases
                    .split('|')
                    .filter(|alias| !alias.is_empty())
                    .map(str::to_owned)
                    .collect(),
                point: if raw.centroid_fallback_ibge_codes.contains(&ibge_code) {
                    MunicipalityPoint::Centroid
                } else {
                    MunicipalityPoint::Seat
                },
            })
        })
        .collect()
});

/// Every name (official, alias, nickname, DF region) to its municipality.
static NAME_INDEX: LazyLock<FuzzyIndex<&'static Municipality>> = LazyLock::new(|| {
    let mut index: FuzzyIndex<&'static Municipality> = FuzzyIndex::default();
    for municipality in br_municipalities() {
        index.add(&municipality.name, municipality);
        for alias in &municipality.aliases {
            index.add(alias, municipality);
        }
    }
    for (nickname, code) in BR_CITY_NICKNAMES {
        if let Some(municipality) = municipality_by_ibge_code(code) {
            index.add(nickname, municipality);
        }
    }
    if let Some(brasilia) = municipality_by_ibge_code(BRASILIA_IBGE_CODE) {
        let known: String = normalize_text(&brasilia.name);
        for state in list_states().iter().filter(|state| state.uf == UfEnum::DF) {
            for region in &state.cities {
                if normalize_text(region) != known {
                    index.add(region, brasilia);
                }
            }
        }
    }
    index
});

/// Every normalized state name and lowercase acronym to its state.
static STATE_NAMES: LazyLock<Vec<(String, UfEnum)>> = LazyLock::new(|| {
    let mut names: Vec<(String, UfEnum)> = Vec::new();
    for state in list_states() {
        names.push((normalize_text(&state.name), state.uf));
        names.push((state.uf.value().to_lowercase(), state.uf));
    }
    names
});

/// The name index, for the text search.
pub(super) fn name_index() -> &'static FuzzyIndex<&'static Municipality> {
    &NAME_INDEX
}

/// The state a normalized phrase names (`"sao paulo"`, `"sp"`).
pub(super) fn state_named(phrase: &str) -> Option<UfEnum> {
    STATE_NAMES
        .iter()
        .find(|(name, _)| name == phrase)
        .map(|(_, uf)| *uf)
}

/// Every Brazilian municipality, ordered by IBGE code:
/// `br_municipalities`.
#[must_use]
pub fn br_municipalities() -> &'static [Municipality] {
    &MUNICIPALITIES
}

/// The municipality with this IBGE code, or `None`:
/// `municipality_by_ibge_code`.
///
/// ```
/// use tempest_rust_sdk::geo::municipality_by_ibge_code;
///
/// assert_eq!(municipality_by_ibge_code(3550308).map(|city| city.name.as_str()), Some("São Paulo"));
/// ```
#[must_use]
pub fn municipality_by_ibge_code(code: u32) -> Option<&'static Municipality> {
    MUNICIPALITIES
        .binary_search_by_key(&code, |municipality| municipality.ibge_code)
        .ok()
        .map(|position| &MUNICIPALITIES[position])
}

/// The municipality with this name in a state: `municipality_by_name`.
///
/// Case, accents and punctuation do not matter, and IBGE aliases count.
/// `uf` is an acronym (any case; [`UfEnum::value`] for the enum); an
/// unknown one answers `None`, as in Python. With `typo_cutoff` set and no
/// exact name, the most similar name in the state at that similarity or
/// above is accepted when it is the only best one.
///
/// # Errors
///
/// [`CutoffError`] when the typo search runs with a cutoff outside
/// `(0, 1]` (Python's `ValueError`).
#[expect(clippy::float_cmp, reason = "Python's tie test: two identical scores")]
pub fn municipality_by_name(
    name: &str,
    uf: &str,
    typo_cutoff: Option<f64>,
) -> Result<Option<&'static Municipality>, CutoffError> {
    let Some(state) = UfEnum::from_value(&strip(uf).to_uppercase()) else {
        return Ok(None);
    };
    if let Some(found) = NAME_INDEX
        .exact(name)
        .into_iter()
        .find(|municipality| municipality.uf == state)
    {
        return Ok(Some(found));
    }
    let Some(cutoff) = typo_cutoff else {
        return Ok(None);
    };
    let hits: Vec<MunicipalityMatch> = search_municipalities(
        name,
        SearchMunicipalitiesOptions {
            uf: Some(state),
            limit: Some(2),
            cutoff,
        },
    )?;
    if hits.is_empty() || (hits.len() == 2 && hits[0].score == hits[1].score) {
        return Ok(None);
    }
    Ok(Some(hits[0].municipality))
}

/// Options of [`search_municipalities`]: Python's keyword arguments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchMunicipalitiesOptions {
    /// Keep only this state.
    pub uf: Option<UfEnum>,
    /// Most matches to return; `None` for all. Defaults to `Some(5)`.
    pub limit: Option<usize>,
    /// Lowest name similarity accepted, in `(0, 1]`. Defaults to `0.8`.
    pub cutoff: f64,
}

impl Default for SearchMunicipalitiesOptions {
    fn default() -> Self {
        Self {
            uf: None,
            limit: Some(5),
            cutoff: 0.8,
        }
    }
}

/// The municipalities whose name looks like `name`, typos included, best
/// first: `search_municipalities`. Homonyms tie.
///
/// ```
/// use tempest_rust_sdk::geo::{SearchMunicipalitiesOptions, search_municipalities};
///
/// let hits = search_municipalities("sao paolo", SearchMunicipalitiesOptions::default()).unwrap();
/// assert_eq!(hits[0].municipality.ibge_code, 3550308);
/// ```
///
/// # Errors
///
/// [`CutoffError`] when `cutoff` is outside `(0, 1]`.
pub fn search_municipalities(
    name: &str,
    options: SearchMunicipalitiesOptions,
) -> Result<Vec<MunicipalityMatch>, CutoffError> {
    let hits = NAME_INDEX.search(
        name,
        SearchOptions {
            limit: None,
            cutoff: options.cutoff,
        },
    )?;
    let mut matches: Vec<MunicipalityMatch> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let length: usize = name.chars().count();
    for hit in hits {
        let municipality: &'static Municipality = hit.value;
        if options.uf.is_some_and(|state| municipality.uf != state) {
            continue;
        }
        if !seen.insert(municipality.ibge_code) {
            continue;
        }
        matches.push(MunicipalityMatch {
            municipality,
            score: hit.score,
            matched_text: name.to_owned(),
            start: 0,
            end: length,
            uf_confirmed: options.uf.is_some(),
        });
    }
    if let Some(limit) = options.limit {
        matches.truncate(limit);
    }
    Ok(matches)
}
