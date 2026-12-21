//! The municipalities a trip phrase may name, indexed for
//! [`parse_trip_intent`](super::parse_trip_intent).

use std::borrow::Borrow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use fancy_regex::Regex;
use indexmap::IndexMap;

use super::municipalities::{
    BR_CITY_NICKNAMES, BRASILIA_IBGE_CODE, Municipality, br_municipalities,
};
use super::trip_vocabulary::{ROMAN_ORDINALS, TRIP_FUZZY_CANDIDATE_CUTOFF, VOCALIZED_L};
use crate::locations::{UfEnum, cities_by_uf};
use crate::text::{FuzzyIndex, FuzzyMatch, SearchOptions, normalize_text};

/// [`VOCALIZED_L`], compiled.
static VOCALIZED_L_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(VOCALIZED_L).expect("a valid pattern"));

/// The country-wide index.
static COUNTRY_INDEX: LazyLock<TripCityIndex> =
    LazyLock::new(|| TripCityIndex::build(br_municipalities(), false));

/// The phonetic key of the spoken syllable-final `l`: `vocalized_key`.
///
/// Replaces with `u` every `l` before a consonant or at a word end, as
/// Brazilian Portuguese is spoken and transcribed. Takes a text already
/// normalized by [`normalize_text`].
///
/// ```
/// use tempest_rust_sdk::geo::vocalized_key;
///
/// assert_eq!(vocalized_key("sobral"), "sobrau");
/// assert_eq!(vocalized_key("ilha"), "ilha");
/// ```
#[must_use]
pub fn vocalized_key(text: &str) -> String {
    VOCALIZED_L_REGEX.replace_all(text, "u").into_owned()
}

/// Every normalized name a municipality is called by, official first:
/// `spoken_names`.
///
/// The official name, the IBGE aliases and, for a name ending in a Roman
/// numeral, the way it is said (`"pedro ii"` and `"pedro segundo"`).
#[must_use]
pub fn spoken_names(municipality: &Municipality) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for raw in std::iter::once(&municipality.name).chain(&municipality.aliases) {
        let key: String = normalize_text(raw);
        let spoken: Option<String> = key.rsplit_once(' ').and_then(|(head, last)| {
            ROMAN_ORDINALS
                .iter()
                .find(|(numeral, _)| *numeral == last)
                .map(|(_, ordinal)| format!("{head} {ordinal}"))
        });
        for name in std::iter::once(key).chain(spoken) {
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

/// The municipalities a trip phrase may name: `TripCityIndex`.
///
/// Build one with [`build_trip_city_index`] over the cities a service
/// serves and reuse it across phrases; [`TripCityIndex::country`] is the
/// whole country, built once per process.
#[derive(Debug, Clone)]
pub struct TripCityIndex {
    /// Normalized name to the municipalities with it.
    by_name: IndexMap<String, Vec<Arc<Municipality>>>,
    /// Phonetic key to the names that share it.
    by_vocalized: HashMap<String, Vec<String>>,
    /// The names by word count, searchable with typos.
    fuzzy: HashMap<usize, FuzzyIndex<()>>,
    /// Words in the longest name.
    max_words: usize,
    /// Whether the index holds a chosen subset of the country.
    restricted: bool,
}

/// Index a set of municipalities: `build_trip_city_index(municipalities)`.
///
/// Holds every name of [`spoken_names`], the [`BR_CITY_NICKNAMES`] whose
/// city is in the set, and the Federal District's administrative regions
/// when Brasília is. Python's `build_trip_city_index(None)` is
/// [`TripCityIndex::country`].
#[must_use]
pub fn build_trip_city_index<M: Borrow<Municipality>>(
    municipalities: impl IntoIterator<Item = M>,
) -> TripCityIndex {
    TripCityIndex::build(municipalities, true)
}

impl TripCityIndex {
    /// The index of every Brazilian municipality, built on first use.
    #[must_use]
    pub fn country() -> &'static Self {
        &COUNTRY_INDEX
    }

    /// The municipalities a normalized name belongs to; more than one is a
    /// homonym, none is an unknown name.
    #[must_use]
    pub fn by_name(&self, name: &str) -> &[Arc<Municipality>] {
        self.by_name.get(name).map_or(&[], Vec::as_slice)
    }

    /// The names that share a phonetic key ([`vocalized_key`]); more than
    /// one is a collision, which becomes an ambiguity.
    #[must_use]
    pub fn by_vocalized(&self, key: &str) -> &[String] {
        self.by_vocalized.get(key).map_or(&[], Vec::as_slice)
    }

    /// Words in the longest name, `1` for an empty index.
    #[must_use]
    pub fn max_words(&self) -> usize {
        self.max_words
    }

    /// Whether the index holds a chosen subset rather than the whole
    /// country.
    ///
    /// A subset accepts a lowercase one-word city with no preposition; the
    /// whole country does not, because `"estou feliz"` would be the town of
    /// Feliz (RS).
    #[must_use]
    pub fn restricted(&self) -> bool {
        self.restricted
    }

    /// The names of `size` words close enough to `phrase` for the ratio to
    /// decide, best first.
    pub(super) fn candidates(&self, phrase: &str, size: usize) -> Vec<FuzzyMatch<()>> {
        self.fuzzy
            .get(&size)
            .and_then(|bucket| {
                bucket
                    .search(
                        phrase,
                        SearchOptions {
                            limit: None,
                            cutoff: TRIP_FUZZY_CANDIDATE_CUTOFF,
                        },
                    )
                    .ok()
            })
            .unwrap_or_default()
    }

    /// Store a municipality under a normalized name, once.
    fn add_name(&mut self, name: String, municipality: &Arc<Municipality>) {
        let bucket: &mut Vec<Arc<Municipality>> = self.by_name.entry(name).or_default();
        if bucket
            .iter()
            .all(|item| item.ibge_code != municipality.ibge_code)
        {
            bucket.push(Arc::clone(municipality));
        }
    }

    /// Build the index over a set of municipalities.
    fn build<M: Borrow<Municipality>>(
        municipalities: impl IntoIterator<Item = M>,
        restricted: bool,
    ) -> Self {
        let mut index: Self = Self {
            by_name: IndexMap::new(),
            by_vocalized: HashMap::new(),
            fuzzy: HashMap::new(),
            max_words: 1,
            restricted,
        };
        let mut by_code: HashMap<u32, Arc<Municipality>> = HashMap::new();
        for item in municipalities {
            let municipality: Arc<Municipality> = Arc::new(item.borrow().clone());
            for name in spoken_names(&municipality) {
                index.add_name(name, &municipality);
            }
            by_code.insert(municipality.ibge_code, municipality);
        }
        for (nickname, code) in BR_CITY_NICKNAMES {
            if let Some(municipality) = by_code.get(&code) {
                index.add_name(normalize_text(nickname), municipality);
            }
        }
        if let Some(brasilia) = by_code.get(&BRASILIA_IBGE_CODE) {
            for region in cities_by_uf(UfEnum::DF) {
                let key: String = normalize_text(region);
                if !key.is_empty() && !index.by_name.contains_key(&key) {
                    index.add_name(key, brasilia);
                }
            }
        }
        for name in index.by_name.keys() {
            let words: usize = name.split(' ').count();
            index.max_words = index.max_words.max(words);
            index
                .by_vocalized
                .entry(vocalized_key(name))
                .or_default()
                .push(name.clone());
            index.fuzzy.entry(words).or_default().add(name, ());
        }
        index
    }
}
