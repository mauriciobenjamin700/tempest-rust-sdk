//! A known list of names searched by meaning, and by meaning plus spelling:
//! the port of `tempest_fastapi_sdk.genai.rag.name_search`.
//!
//! [`FuzzyIndex`] answers "which name is spelled like this?" and needs no
//! model. It cannot answer "which name means this?": `"tênis de corrida"`
//! shares no letters with `"calçado esportivo"`.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use super::error::{RagError, invalid};
use super::fusion::{DEFAULT_RRF_K, reciprocal_rank_fusion, rrf_term};
use super::retriever::embed_one;
use crate::genai::SupportsEmbed;
use crate::genai::embeddings::{descending, dot, float_sum, normalized};
use crate::python::strip;
use crate::text::{CutoffError, FuzzyIndex, SearchOptions, normalize_text, similarity};

/// Shortest word the lexical side indexes or scores. `"de"`, `"da"` and
/// `"e"` sit in most Portuguese names; counted, they made `"tênis de
/// corrida"` spell a third of every name with a `"de"` in it.
pub const MIN_LEXICAL_WORD_LENGTH: usize = 3;

/// One entry a name search returned.
#[derive(Debug, Clone, PartialEq)]
pub struct NameMatch<T> {
    /// The name as it was added.
    pub key: String,
    /// The value stored under it.
    pub value: T,
    /// The ranking score: the cosine similarity for [`SemanticNameIndex`];
    /// the fused score for [`HybridNameIndex`], comparable only with the
    /// other matches of the same search.
    pub score: f64,
    /// How well the query's words are spelled in the name: the mean over
    /// them of the best [`similarity`] to a word of the name. Set when the
    /// lexical side found it.
    pub lexical_score: Option<f64>,
    /// The cosine similarity, when the semantic side ranked the name.
    pub semantic_score: Option<f64>,
}

/// The keyword arguments of [`SemanticNameIndex::search`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NameSearchOptions {
    /// Most matches returned; `None` for all.
    pub limit: Option<usize>,
    /// Lowest cosine similarity kept. What counts as close depends on the
    /// model: measure it on your names.
    pub min_score: f64,
}

impl Default for NameSearchOptions {
    fn default() -> Self {
        Self {
            limit: Some(5),
            min_score: 0.0,
        }
    }
}

/// The keyword arguments of [`HybridNameIndex::search`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HybridNameSearchOptions {
    /// Most matches returned; `None` for all.
    pub limit: Option<usize>,
    /// Lowest spelling similarity of a word, in `(0, 1]`.
    pub cutoff: f64,
    /// How many entries each side ranks before the fusion.
    pub candidates: usize,
    /// Lowest cosine similarity the semantic side keeps.
    pub min_semantic_score: f64,
}

impl Default for HybridNameSearchOptions {
    fn default() -> Self {
        Self {
            limit: Some(5),
            cutoff: 0.8,
            candidates: 20,
            min_semantic_score: 0.0,
        }
    }
}

/// Names mapped to values, ranked by meaning through an embedder.
///
/// The names are embedded all at once, by the first search after an
/// [`add`](Self::add) or by [`build`](Self::build): one batched call, not
/// one per name.
pub struct SemanticNameIndex<T> {
    embedder: Arc<dyn SupportsEmbed>,
    names: Vec<String>,
    values: Vec<T>,
    vectors: Mutex<Vec<Vec<f64>>>,
}

impl<T> fmt::Debug for SemanticNameIndex<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SemanticNameIndex")
            .field("len", &self.names.len())
            .finish_non_exhaustive()
    }
}

impl<T: Clone> SemanticNameIndex<T> {
    /// An index over `entries`; nothing is embedded yet.
    pub fn new<N: AsRef<str>>(
        embedder: Arc<dyn SupportsEmbed>,
        entries: impl IntoIterator<Item = (N, T)>,
    ) -> Self {
        let mut index: Self = Self {
            embedder,
            names: Vec::new(),
            values: Vec::new(),
            vectors: Mutex::default(),
        };
        for (name, value) in entries {
            index.add(name.as_ref(), value);
        }
        index
    }

    /// Store `value` under `name`, embedded by the next search. A blank name
    /// is ignored.
    pub fn add(&mut self, name: &str, value: T) {
        if !strip(name).is_empty() {
            self.names.push(name.to_owned());
            self.values.push(value);
        }
    }

    /// How many names are stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether no name is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    fn embedded(&self) -> usize {
        self.vectors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Embed the names not embedded yet.
    ///
    /// Two searches racing for the first build may both call the embedder;
    /// only one result is kept.
    ///
    /// # Errors
    ///
    /// What the embedder raised, or [`RagError::Invalid`] when it did not
    /// answer one vector per name.
    pub async fn build(&self) -> Result<(), RagError> {
        let done: usize = self.embedded();
        let pending: &[String] = &self.names[done..];
        if pending.is_empty() {
            return Ok(());
        }
        let vectors: Vec<Vec<f64>> = self.embedder.embed_passages(pending, None).await?;
        if vectors.len() != pending.len() {
            return Err(invalid(format!(
                "the embedder returned {} vectors for {} names",
                vectors.len(),
                pending.len()
            )));
        }
        let mut stored = self.vectors.lock().unwrap_or_else(PoisonError::into_inner);
        if stored.len() == done {
            stored.extend(vectors.into_iter().map(normalized));
        }
        Ok(())
    }

    /// The names closest in meaning to `query`, best first.
    ///
    /// # Errors
    ///
    /// What the embedder raised, or [`RagError::Invalid`] when it answered
    /// the wrong number of vectors, or vectors of another dimension.
    pub async fn search(
        &self,
        query: &str,
        options: NameSearchOptions,
    ) -> Result<Vec<NameMatch<T>>, RagError> {
        if strip(query).is_empty() || self.names.is_empty() {
            return Ok(Vec::new());
        }
        self.build().await?;
        let vector: Vec<f64> = normalized(embed_one(self.embedder.as_ref(), query).await?);
        let mut ranked: Vec<(usize, f64)> = self
            .vectors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .enumerate()
            .map(|(position, stored)| Ok((position, dot(stored, &vector)?)))
            .collect::<Result<_, RagError>>()?;
        ranked.sort_by(|left, right| descending(left.1, right.1));
        Ok(ranked
            .into_iter()
            .filter(|(_, score)| *score >= options.min_score)
            .take(options.limit.unwrap_or(usize::MAX))
            .map(|(position, score)| NameMatch {
                key: self.names[position].clone(),
                value: self.values[position].clone(),
                score,
                lexical_score: None,
                semantic_score: Some(score),
            })
            .collect())
    }
}

/// Spelling and meaning together: fuzzy lookup and embeddings, fused.
///
/// A name typed with a typo ranks high on the lexical side, a name described
/// with other words on the semantic one, and
/// [`reciprocal_rank_fusion`] merges the two without putting edit distance
/// and cosine similarity on one scale. The lexical side works word by word:
/// `"camizeta basica"` finds `"Camiseta básica de algodão"`.
pub struct HybridNameIndex<T> {
    rrf_k: u32,
    lexical: FuzzyIndex<usize>,
    semantic: SemanticNameIndex<usize>,
    names: Vec<String>,
    values: Vec<T>,
}

impl<T> fmt::Debug for HybridNameIndex<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HybridNameIndex")
            .field("rrf_k", &self.rrf_k)
            .field("len", &self.names.len())
            .finish_non_exhaustive()
    }
}

/// The words of `text` the lexical side looks at, in order.
fn lexical_words(text: &str) -> Vec<String> {
    normalize_text(text)
        .split(' ')
        .filter(|word| word.chars().count() >= MIN_LEXICAL_WORD_LENGTH)
        .map(str::to_owned)
        .collect()
}

impl<T: Clone> HybridNameIndex<T> {
    /// An index over `entries`, with [`DEFAULT_RRF_K`]; nothing is embedded
    /// yet. Two entries with the same name keep both values.
    pub fn new<N: AsRef<str>>(
        embedder: Arc<dyn SupportsEmbed>,
        entries: impl IntoIterator<Item = (N, T)>,
    ) -> Self {
        let mut index: Self = Self {
            rrf_k: DEFAULT_RRF_K,
            lexical: FuzzyIndex::new(std::iter::empty::<(&str, usize)>()),
            semantic: SemanticNameIndex::new(embedder, std::iter::empty::<(&str, usize)>()),
            names: Vec::new(),
            values: Vec::new(),
        };
        for (name, value) in entries {
            index.add(name.as_ref(), value);
        }
        index
    }

    /// Change the damping constant of the fusion.
    #[must_use]
    pub fn with_rrf_k(mut self, rrf_k: u32) -> Self {
        self.rrf_k = rrf_k;
        self
    }

    /// Store `value` under `name` on both sides. A blank name is ignored.
    pub fn add(&mut self, name: &str, value: T) {
        if strip(name).is_empty() {
            return;
        }
        let position: usize = self.names.len();
        self.names.push(name.to_owned());
        self.values.push(value);
        let words: BTreeSet<String> = lexical_words(name).into_iter().collect();
        for word in words {
            self.lexical.add(&word, position);
        }
        self.semantic.add(name, position);
    }

    /// How many entries are stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Whether nothing is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// Embed the names not embedded yet.
    ///
    /// # Errors
    ///
    /// As [`SemanticNameIndex::build`].
    pub async fn build(&self) -> Result<(), RagError> {
        self.semantic.build().await
    }

    /// The entries whose name is spelled, or means, like `query`, best
    /// first. `lexical_score` and `semantic_score` tell which side found
    /// each.
    ///
    /// # Errors
    ///
    /// As [`SemanticNameIndex::search`], and [`RagError::Invalid`] when
    /// `cutoff` is outside `(0, 1]`.
    pub async fn search(
        &self,
        query: &str,
        options: HybridNameSearchOptions,
    ) -> Result<Vec<NameMatch<T>>, RagError> {
        if normalize_text(query).is_empty() || self.names.is_empty() {
            return Ok(Vec::new());
        }
        let lexical_scores: HashMap<usize, f64> = self
            .lexical_scores(query, options.cutoff)
            .map_err(|error| invalid(error.0))?;
        let mut lexical: Vec<(usize, f64)> = lexical_scores
            .iter()
            .map(|(position, score)| (*position, *score))
            .collect();
        lexical.sort_by(|left, right| descending(left.1, right.1).then(left.0.cmp(&right.0)));
        let semantic_options: NameSearchOptions = NameSearchOptions {
            limit: Some(options.candidates),
            min_score: options.min_semantic_score,
        };
        let semantic: Vec<NameMatch<usize>> = self.semantic.search(query, semantic_options).await?;
        let semantic_scores: HashMap<usize, f64> = semantic
            .iter()
            .map(|found| (found.value, found.score))
            .collect();
        let rankings: [Vec<usize>; 2] = [
            lexical
                .into_iter()
                .take(options.candidates)
                .map(|(position, _)| position)
                .collect(),
            semantic.into_iter().map(|found| found.value).collect(),
        ];
        let score = |position: usize| -> f64 {
            float_sum(rankings.iter().filter_map(|ranking| {
                let rank: usize = ranking.iter().position(|item| *item == position)?;
                Some(rrf_term(self.rrf_k, rank + 1))
            }))
        };
        Ok(reciprocal_rank_fusion(&rankings, self.rrf_k)
            .into_iter()
            .take(options.limit.unwrap_or(usize::MAX))
            .map(|position| NameMatch {
                key: self.names[position].clone(),
                value: self.values[position].clone(),
                score: score(position),
                lexical_score: lexical_scores.get(&position).copied(),
                semantic_score: semantic_scores.get(&position).copied(),
            })
            .collect())
    }

    /// How well each entry spells the words of `query`; only the entries
    /// that match at least one.
    #[expect(
        clippy::cast_precision_loss,
        reason = "a word count is far below 2^52, as Python's int to float"
    )]
    fn lexical_scores(&self, query: &str, cutoff: f64) -> Result<HashMap<usize, f64>, CutoffError> {
        let words: Vec<String> = lexical_words(query);
        let mut best: HashMap<usize, Vec<f64>> = HashMap::new();
        let options: SearchOptions = SearchOptions {
            limit: None,
            cutoff,
        };
        for (index, word) in words.iter().enumerate() {
            for found in self.lexical.search(word, options)? {
                let scores: &mut Vec<f64> = best
                    .entry(found.value)
                    .or_insert_with(|| vec![0.0; words.len()]);
                scores[index] = scores[index].max(similarity(word, &found.key));
            }
        }
        Ok(best
            .into_iter()
            .map(|(position, scores)| (position, float_sum(scores) / words.len() as f64))
            .collect())
    }
}
