//! Reciprocal Rank Fusion: the port of
//! `tempest_fastapi_sdk.genai.rag.fusion`.

use std::collections::HashSet;
use std::hash::Hash;

use indexmap::IndexMap;

use crate::genai::embeddings::descending;

/// The damping constant of the original RRF paper, the default everywhere.
pub const DEFAULT_RRF_K: u32 = 60;

/// One term of the fused score: `1 / (k + rank)`, with `rank` from 1.
#[expect(
    clippy::cast_precision_loss,
    reason = "a rank is far below 2^52, as Python's int to float"
)]
pub(super) fn rrf_term(k: u32, rank: usize) -> f64 {
    1.0 / (f64::from(k) + rank as f64)
}

/// Fuse several rankings, best first, into one, without needing their scores
/// on a common scale.
///
/// An item scores the sum of `1 / (k + rank)` over the rankings it is in; a
/// larger `k` flattens the weight of the first ranks. An item repeated inside
/// one ranking counts once, at its best rank, and the repeats still take
/// their positions. Ties keep the order items were first seen in.
///
/// ```
/// use tempest_rust_sdk::genai::rag::{DEFAULT_RRF_K, reciprocal_rank_fusion};
///
/// let fused = reciprocal_rank_fusion(&[vec!["a", "b", "c"], vec!["b", "d"]], DEFAULT_RRF_K);
/// assert_eq!(fused, ["b", "a", "d", "c"]);
/// ```
#[must_use]
pub fn reciprocal_rank_fusion<T: Clone + Eq + Hash>(rankings: &[Vec<T>], k: u32) -> Vec<T> {
    let mut scores: IndexMap<&T, f64> = IndexMap::new();
    for ranking in rankings {
        let mut counted: HashSet<&T> = HashSet::new();
        for (position, item) in ranking.iter().enumerate() {
            if counted.insert(item) {
                *scores.entry(item).or_insert(0.0) += rrf_term(k, position + 1);
            }
        }
    }
    let mut fused: Vec<(&T, f64)> = scores.into_iter().collect();
    fused.sort_by(|left, right| descending(left.1, right.1));
    fused.into_iter().map(|(item, _)| item.clone()).collect()
}
