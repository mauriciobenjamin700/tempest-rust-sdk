//! Typo-tolerant lookup over a fixed set of names: the port of
//! `tempest_fastapi_sdk.text.fuzzy`.
//!
//! [`FuzzyIndex`] keeps a trigram inverted index: a query's trigrams pull
//! only the names that share enough of them, and the exact edit distance
//! runs on that short list alone. The filter is lossless for the cutoff it
//! is given: a name within `d` edits shares at least
//! `|trigrams(query)| - 4 * d` trigrams with the query (one edit touches at
//! most three trigrams, a swap of neighbours four), and at least
//! `|trigrams(name)| - 4 * d` from the other side. When that bound reaches
//! zero the trigrams cannot rule anything out, and the search compares the
//! query with every name of a close enough length instead.

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use super::normalize::normalize_text;
use super::similarity::{levenshtein, trigrams};
use crate::python::repr_float;

/// One entry that matched a query.
#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyMatch<T> {
    /// The normalized name that matched.
    pub key: String,
    /// The value stored under it.
    pub value: T,
    /// `1.0` for an exact match, lower for each edit (see
    /// [`similarity`](super::similarity)).
    pub score: f64,
}

/// The most edits a query of `length` characters may have at `cutoff`.
///
/// `similarity = 1 - d / L` with `L` the longer length, and `L` is at most
/// `length + d`, so `d <= (1 - cutoff) * length / cutoff`.
///
/// ```
/// use tempest_rust_sdk::text::max_edits;
///
/// assert_eq!(max_edits(5, 0.8), 1);
/// ```
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Python's math.floor of the same float expression"
)]
pub fn max_edits(length: usize, cutoff: f64) -> usize {
    ((1.0 - cutoff) * length as f64 / cutoff + 1e-9).floor() as usize
}

/// A cutoff outside `(0, 1]`: Python's `ValueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutoffError(pub String);

impl fmt::Display for CutoffError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CutoffError {}

/// Options of [`FuzzyIndex::search`]: Python's keyword arguments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchOptions {
    /// Most matches to return; `None` for all. Default `Some(5)`.
    pub limit: Option<usize>,
    /// Lowest similarity accepted, in `(0, 1]`. Default `0.8`, one edit in
    /// five letters.
    pub cutoff: f64,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            limit: Some(5),
            cutoff: 0.8,
        }
    }
}

/// Names mapped to values, searchable exactly and with typos.
///
/// Keys are normalized with [`normalize_text`] on the way in and on every
/// query, so `"São Paulo"`, `"sao paulo"` and `"SAO PAULO"` are one key.
/// One key may hold several values (two towns with the same name); every
/// value comes back.
///
/// ```
/// use tempest_rust_sdk::text::{FuzzyIndex, SearchOptions};
///
/// let index = FuzzyIndex::new([("São Paulo", 1), ("Santos", 2)]);
/// let matches = index.search("sao paolo", SearchOptions::default()).unwrap();
/// assert_eq!(matches[0].value, 1);
/// ```
#[derive(Debug, Clone)]
pub struct FuzzyIndex<T> {
    /// Values per key.
    values: HashMap<String, Vec<T>>,
    /// Keys in insertion order; a key's position is its id.
    keys: Vec<String>,
    /// Trigrams of each key, by position.
    grams: Vec<BTreeSet<String>>,
    /// Positions of the keys holding each trigram.
    postings: HashMap<String, Vec<usize>>,
}

impl<T> Default for FuzzyIndex<T> {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            keys: Vec::new(),
            grams: Vec::new(),
            postings: HashMap::new(),
        }
    }
}

impl<T: Clone> FuzzyIndex<T> {
    /// Build the index from `(name, value)` pairs.
    pub fn new<N: AsRef<str>>(entries: impl IntoIterator<Item = (N, T)>) -> Self {
        let mut index: Self = Self::default();
        for (name, value) in entries {
            index.add(name.as_ref(), value);
        }
        index
    }

    /// Store `value` under `name`, normalized here. A name that normalizes
    /// to an empty string is ignored.
    pub fn add(&mut self, name: &str, value: T) {
        let key: String = normalize_text(name);
        if key.is_empty() {
            return;
        }
        if let Some(bucket) = self.values.get_mut(&key) {
            bucket.push(value);
            return;
        }
        self.values.insert(key.clone(), vec![value]);
        let position: usize = self.keys.len();
        let grams: BTreeSet<String> = trigrams(&key);
        for gram in &grams {
            self.postings
                .entry(gram.clone())
                .or_default()
                .push(position);
        }
        self.grams.push(grams);
        self.keys.push(key);
    }

    /// The number of distinct keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether no key was stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The values whose name normalizes to the query's, in insertion order;
    /// empty when none.
    #[must_use]
    pub fn exact(&self, query: &str) -> Vec<T> {
        self.values
            .get(&normalize_text(query))
            .cloned()
            .unwrap_or_default()
    }

    /// The entries whose name is at least `cutoff` similar to `query`.
    ///
    /// Best first; ties by key. One match per value, so a key holding two
    /// values yields two matches with the same score.
    ///
    /// # Errors
    ///
    /// [`CutoffError`] when `cutoff` is outside `(0, 1]`, with Python's
    /// message (`cutoff must be in (0, 1], got 1.5`).
    pub fn search(
        &self,
        query: &str,
        options: SearchOptions,
    ) -> Result<Vec<FuzzyMatch<T>>, CutoffError> {
        let cutoff: f64 = options.cutoff;
        if !(cutoff > 0.0 && cutoff <= 1.0) {
            return Err(CutoffError(format!(
                "cutoff must be in (0, 1], got {}",
                repr_float(cutoff)
            )));
        }
        let key: String = normalize_text(query);
        if key.is_empty() {
            return Ok(Vec::new());
        }
        let key_length: usize = key.chars().count();
        let mut scored: Vec<(f64, &str)> = Vec::new();
        if cutoff >= 1.0 {
            if self.values.contains_key(&key) {
                scored.push((1.0, key.as_str()));
            }
        } else {
            let edits: usize = max_edits(key_length, cutoff);
            self.score_candidates(&key, key_length, edits, cutoff, &mut scored);
        }
        scored.sort_by(|left, right| right.0.total_cmp(&left.0).then_with(|| left.1.cmp(right.1)));
        let matches = scored.into_iter().flat_map(|(score, candidate)| {
            self.values
                .get(candidate)
                .into_iter()
                .flatten()
                .map(move |value| FuzzyMatch {
                    key: candidate.to_owned(),
                    value: value.clone(),
                    score,
                })
        });
        Ok(match options.limit {
            Some(limit) => matches.take(limit).collect(),
            None => matches.collect(),
        })
    }

    /// Score every key the trigram filter lets through.
    #[expect(
        clippy::cast_precision_loss,
        reason = "string lengths are far below 2^52, as Python's int to float"
    )]
    fn score_candidates<'a>(
        &'a self,
        key: &str,
        key_length: usize,
        edits: usize,
        cutoff: f64,
        scored: &mut Vec<(f64, &'a str)>,
    ) {
        let query_grams: BTreeSet<String> = trigrams(key);
        let needed: Option<usize> = query_grams.len().checked_sub(4 * edits).filter(|&n| n > 0);
        let mut shared: HashMap<usize, usize> = HashMap::new();
        if needed.is_some() {
            for gram in &query_grams {
                for &position in self.postings.get(gram).into_iter().flatten() {
                    *shared.entry(position).or_insert(0) += 1;
                }
            }
        } else {
            shared.extend((0..self.keys.len()).map(|position| (position, 0)));
        }
        for (position, count) in shared {
            if let Some(needed) = needed
                && (count < needed
                    || self.grams[position]
                        .len()
                        .checked_sub(4 * edits)
                        .is_some_and(|floor| count < floor))
            {
                continue;
            }
            let candidate: &str = &self.keys[position];
            let candidate_length: usize = candidate.chars().count();
            if candidate_length.abs_diff(key_length) > edits {
                continue;
            }
            let distance: usize = levenshtein(key, candidate, Some(edits));
            if distance > edits {
                continue;
            }
            let score: f64 = 1.0 - distance as f64 / candidate_length.max(key_length) as f64;
            if score >= cutoff {
                scored.push((score, candidate));
            }
        }
    }
}
