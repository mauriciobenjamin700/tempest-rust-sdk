//! String similarity for typo-tolerant matching: the port of
//! `tempest_fastapi_sdk.text.similarity`.

use std::collections::BTreeSet;

/// The edit distance between two strings.
///
/// Insert, delete and substitute cost one each, and so does swapping two
/// adjacent characters (`"paolo"` to `"paulo"` is one substitution, `"soa"`
/// to `"sao"` one swap): the optimal-string-alignment distance, counted in
/// characters.
///
/// With `limit`, it stops early and returns `limit + 1` once every path is
/// already longer than `limit`; only the cells within `limit` of the
/// diagonal are computed, so the cost is `O(len * limit)` instead of
/// `O(len * len)`. `None` computes the exact distance.
///
/// ```
/// use tempest_rust_sdk::text::levenshtein;
///
/// assert_eq!(levenshtein("soa", "sao", None), 1);
/// assert_eq!(levenshtein("kitten", "sitting", Some(1)), 2);
/// ```
#[must_use]
pub fn levenshtein(left: &str, right: &str, limit: Option<usize>) -> usize {
    if left == right {
        return 0;
    }
    let mut left: Vec<char> = left.chars().collect();
    let mut right: Vec<char> = right.chars().collect();
    if left.len() < right.len() {
        std::mem::swap(&mut left, &mut right);
    }
    if let Some(limit) = limit
        && left.len() - right.len() > limit
    {
        return limit + 1;
    }
    if right.is_empty() {
        return left.len();
    }
    let width: usize = right.len();
    let big: usize = left.len() + width + 1;
    let band: usize = limit.unwrap_or(left.len());
    let mut previous_previous: Vec<usize> = Vec::new();
    let mut previous: Vec<usize> = (0..=width)
        .map(|column| if column <= band { column } else { big })
        .collect();
    for (row, &left_char) in left.iter().enumerate() {
        let i: usize = row + 1;
        let low: usize = 1.max(i.saturating_sub(band));
        let high: usize = width.min(i + band);
        if low > high && i > band {
            return limit.map_or(big, |limit| limit + 1);
        }
        let mut current: Vec<usize> = vec![big; width + 1];
        if i <= band {
            current[0] = i;
        }
        for j in low..=high {
            let right_char: char = right[j - 1];
            let cost: usize = usize::from(left_char != right_char);
            let mut best: usize = (previous[j] + 1)
                .min(current[j - 1] + 1)
                .min(previous[j - 1] + cost);
            if i > 1 && j > 1 && left_char == right[j - 2] && left[i - 2] == right_char {
                best = best.min(previous_previous[j - 2] + 1);
            }
            current[j] = best;
        }
        if let Some(limit) = limit
            && current[low.saturating_sub(1)..=high]
                .iter()
                .min()
                .is_some_and(|&smallest| smallest > limit)
        {
            return limit + 1;
        }
        previous_previous = std::mem::replace(&mut previous, current);
    }
    let distance: usize = previous[width];
    match limit {
        Some(limit) if distance > limit => limit + 1,
        _ => distance,
    }
}

/// How alike two strings are, from `0.0` to `1.0`.
///
/// `1 - levenshtein / length of the longer string`, in characters:
/// identical strings give `1.0` (two empty strings too), one typo in a
/// ten-letter name `0.9`.
///
/// ```
/// use tempest_rust_sdk::text::similarity;
///
/// assert_eq!(similarity("paulo", "paolo"), 0.8);
/// ```
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "string lengths are far below 2^52, as Python's int to float"
)]
pub fn similarity(left: &str, right: &str) -> f64 {
    let longest: usize = left.chars().count().max(right.chars().count());
    if longest == 0 {
        return 1.0;
    }
    1.0 - levenshtein(left, right, None) as f64 / longest as f64
}

/// The set of three-character slices of `text`, padded with one space on
/// each side, so the first and last letters take part (`"rio"` gives
/// `" ri"`, `"rio"` and `"io "`) and even a one-letter string has one.
///
/// ```
/// use tempest_rust_sdk::text::trigrams;
///
/// assert_eq!(trigrams("rio").len(), 3);
/// ```
#[must_use]
pub fn trigrams(text: &str) -> BTreeSet<String> {
    let padded: Vec<char> = std::iter::once(' ')
        .chain(text.chars())
        .chain(std::iter::once(' '))
        .collect();
    padded
        .windows(3)
        .map(|window| window.iter().collect())
        .collect()
}
