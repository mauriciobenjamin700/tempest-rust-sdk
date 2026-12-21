//! The ratio of Python's `difflib.SequenceMatcher`, which the trip parser
//! uses to choose between names the edit distance cannot tell apart.

use std::collections::HashMap;

/// Length of the second sequence from which `difflib` drops its popular
/// characters (`autojunk`).
const AUTOJUNK_MIN_LENGTH: usize = 200;

/// A slice of both sequences still to be matched.
#[derive(Clone, Copy)]
struct Window {
    /// Start in the first sequence.
    left_start: usize,
    /// End in the first sequence.
    left_end: usize,
    /// Start in the second sequence.
    right_start: usize,
    /// End in the second sequence.
    right_end: usize,
}

/// Positions of each character of `right`, without the popular ones.
fn positions(right: &[char]) -> HashMap<char, Vec<usize>> {
    let mut found: HashMap<char, Vec<usize>> = HashMap::new();
    for (position, character) in right.iter().enumerate() {
        found.entry(*character).or_default().push(position);
    }
    if right.len() >= AUTOJUNK_MIN_LENGTH {
        let popular: usize = right.len() / 100 + 1;
        found.retain(|_, places| places.len() <= popular);
    }
    found
}

/// The longest common block of a window, `(left, right, size)`: the first
/// one in `left`, then in `right`, among those of the same size.
fn longest_match(
    left: &[char],
    right: &[char],
    places: &HashMap<char, Vec<usize>>,
    window: Window,
) -> (usize, usize, usize) {
    let mut best: (usize, usize, usize) = (window.left_start, window.right_start, 0);
    let mut lengths: HashMap<usize, usize> = HashMap::new();
    for (i, character) in left
        .iter()
        .enumerate()
        .take(window.left_end)
        .skip(window.left_start)
    {
        let mut current: HashMap<usize, usize> = HashMap::new();
        for &j in places.get(character).into_iter().flatten() {
            if j < window.right_start {
                continue;
            }
            if j >= window.right_end {
                break;
            }
            let previous: usize = j
                .checked_sub(1)
                .and_then(|before| lengths.get(&before))
                .copied()
                .unwrap_or(0);
            let size: usize = previous + 1;
            current.insert(j, size);
            if size > best.2 {
                best = (i + 1 - size, j + 1 - size, size);
            }
        }
        lengths = current;
    }
    while best.0 > window.left_start
        && best.1 > window.right_start
        && left[best.0 - 1] == right[best.1 - 1]
    {
        best = (best.0 - 1, best.1 - 1, best.2 + 1);
    }
    while best.0 + best.2 < window.left_end
        && best.1 + best.2 < window.right_end
        && left[best.0 + best.2] == right[best.1 + best.2]
    {
        best.2 += 1;
    }
    best
}

/// `SequenceMatcher(None, left, right).ratio()`: twice the characters in
/// matching blocks over the sum of both lengths, `1.0` for two empty texts.
#[expect(
    clippy::cast_precision_loss,
    reason = "string lengths are far below 2^52, as Python's int to float"
)]
pub(crate) fn sequence_ratio(left: &str, right: &str) -> f64 {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let total: usize = left.len() + right.len();
    if total == 0 {
        return 1.0;
    }
    let places: HashMap<char, Vec<usize>> = positions(&right);
    let mut matched: usize = 0;
    let mut pending: Vec<Window> = vec![Window {
        left_start: 0,
        left_end: left.len(),
        right_start: 0,
        right_end: right.len(),
    }];
    while let Some(window) = pending.pop() {
        let (i, j, size) = longest_match(&left, &right, &places, window);
        if size == 0 {
            continue;
        }
        matched += size;
        if window.left_start < i && window.right_start < j {
            pending.push(Window {
                left_end: i,
                right_end: j,
                ..window
            });
        }
        if i + size < window.left_end && j + size < window.right_end {
            pending.push(Window {
                left_start: i + size,
                right_start: j + size,
                ..window
            });
        }
    }
    2.0 * matched as f64 / total as f64
}
