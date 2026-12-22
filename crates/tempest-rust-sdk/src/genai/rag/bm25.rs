//! Okapi BM25 as the Python package `rank-bm25` 0.2.2 computes it.

use std::collections::HashMap;

use indexmap::IndexMap;

/// Term frequency saturation. Ported from `rank_bm25`'s `BM25Okapi(k1=1.5)`.
pub const BM25_K1: f64 = 1.5;

/// Weight of the document length. Ported from `rank_bm25`'s
/// `BM25Okapi(b=0.75)`.
pub const BM25_B: f64 = 0.75;

/// Share of the average IDF given to a term more than half of the documents
/// hold. Ported from `rank_bm25`'s `BM25Okapi(epsilon=0.25)`.
pub const BM25_EPSILON: f64 = 0.25;

/// A BM25 index over tokenized documents: `rank_bm25.BM25Okapi`, with its
/// default constants.
///
/// The IDF of a term in more than half of the documents would be negative;
/// it becomes [`BM25_EPSILON`] times the average IDF, which in a tiny corpus
/// can still be negative.
///
/// ```
/// use tempest_rust_sdk::genai::rag::Bm25Okapi;
///
/// let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_owned).collect() };
/// let index = Bm25Okapi::new(&[words("pix is instant"), words("a card"), words("a boleto")]);
/// let scores = index.scores(&words("pix"));
/// assert!(scores[0] > 0.0 && scores[1] == 0.0);
/// ```
#[derive(Debug, Clone, Default)]
pub struct Bm25Okapi {
    /// Occurrences of each term, per document.
    frequencies: Vec<HashMap<String, usize>>,
    /// Tokens per document.
    lengths: Vec<usize>,
    /// Mean of `lengths`.
    average_length: f64,
    /// Inverse document frequency of each term.
    idf: HashMap<String, f64>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "token counts are far below 2^52, as Python's int to float"
)]
impl Bm25Okapi {
    /// Index `corpus`, one list of tokens per document.
    ///
    /// Documents without tokens are accepted: `rank_bm25` divides by zero
    /// when no document has one.
    #[must_use]
    pub fn new(corpus: &[Vec<String>]) -> Self {
        let mut documents_with: IndexMap<&str, usize> = IndexMap::new();
        let mut frequencies: Vec<HashMap<String, usize>> = Vec::with_capacity(corpus.len());
        for document in corpus {
            let mut counts: IndexMap<&str, usize> = IndexMap::new();
            for word in document {
                *counts.entry(word).or_insert(0) += 1;
            }
            for word in counts.keys() {
                *documents_with.entry(word).or_insert(0) += 1;
            }
            frequencies.push(
                counts
                    .into_iter()
                    .map(|(word, count)| (word.to_owned(), count))
                    .collect(),
            );
        }
        let lengths: Vec<usize> = corpus.iter().map(Vec::len).collect();
        let size: f64 = corpus.len() as f64;
        let mut idf: HashMap<String, f64> = HashMap::with_capacity(documents_with.len());
        let mut sum: f64 = 0.0;
        for (word, &count) in &documents_with {
            let count: f64 = count as f64;
            let value: f64 = (size - count + 0.5).ln() - (count + 0.5).ln();
            sum += value;
            idf.insert((*word).to_owned(), value);
        }
        if !idf.is_empty() {
            let floor: f64 = BM25_EPSILON * (sum / idf.len() as f64);
            for value in idf.values_mut().filter(|value| **value < 0.0) {
                *value = floor;
            }
        }
        Self {
            average_length: if corpus.is_empty() {
                0.0
            } else {
                lengths.iter().sum::<usize>() as f64 / size
            },
            frequencies,
            lengths,
            idf,
        }
    }

    /// The score of every document for `query`, in corpus order:
    /// `BM25Okapi.get_scores`. A term repeated in the query counts each time.
    #[must_use]
    pub fn scores(&self, query: &[String]) -> Vec<f64> {
        let mut scores: Vec<f64> = vec![0.0; self.lengths.len()];
        for word in query {
            let Some(&idf) = self.idf.get(word) else {
                continue;
            };
            for ((score, counts), &length) in
                scores.iter_mut().zip(&self.frequencies).zip(&self.lengths)
            {
                let count: f64 = counts.get(word).copied().unwrap_or(0) as f64;
                let relative: f64 = 1.0 - BM25_B + BM25_B * length as f64 / self.average_length;
                *score += idf * (count * (BM25_K1 + 1.0) / (count + BM25_K1 * relative));
            }
        }
        scores
    }

    /// Whether document `position` holds `word`.
    pub(super) fn contains(&self, position: usize, word: &str) -> bool {
        self.frequencies
            .get(position)
            .is_some_and(|counts| counts.contains_key(word))
    }
}
