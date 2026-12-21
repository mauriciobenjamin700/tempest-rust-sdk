//! "Which city is the user talking about?": the
//! `find_municipalities_in_text` half of
//! `tempest_fastapi_sdk.geo.municipalities`.

use std::collections::{HashMap, HashSet};

use super::municipalities::{
    FUZZY_EDGE_STOPWORDS, LOCATIVE_CUES, MAX_NAME_TOKENS, Municipality, MunicipalityMatch,
    STATE_SEPARATORS, UNCUED_SINGLE_WORD_FACTOR, name_index, state_named,
};
use super::support::char_slice;
use crate::locations::UfEnum;
use crate::text::{CutoffError, SearchOptions, Token, tokenize};

/// Options of [`find_municipalities_in_text`]: Python's keyword arguments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FindMunicipalitiesInTextOptions {
    /// Most matches to return; `None` for all. Defaults to `Some(5)`.
    pub limit: Option<usize>,
    /// Lowest name similarity for a typo, in `(0, 1]`. Defaults to `0.85`.
    pub cutoff: f64,
    /// Drop matches scoring below this. Defaults to `0.6`.
    pub min_score: f64,
}

impl Default for FindMunicipalitiesInTextOptions {
    fn default() -> Self {
        Self {
            limit: Some(5),
            cutoff: 0.85,
            min_score: 0.6,
        }
    }
}

/// One window that matched: `(score, start, end, municipality, state end)`.
type Candidate = (f64, usize, usize, &'static Municipality, Option<usize>);

/// Python's `str.isupper()`: at least one cased character and no
/// lowercase one.
fn is_upper(text: &str) -> bool {
    text.chars()
        .any(|character| character.is_uppercase() || character.is_lowercase())
        && !text.chars().any(char::is_lowercase)
}

/// A state written right after a name (`"Campinas/SP"`): the state and the
/// token index just past it.
fn state_after(text: &str, tokens: &[Token], end: usize) -> Option<(UfEnum, usize)> {
    if end >= tokens.len() || end == 0 {
        return None;
    }
    let gap: String = char_slice(text, tokens[end - 1].end, tokens[end].start).replace(' ', "");
    if !STATE_SEPARATORS.contains(&gap.as_str()) {
        return None;
    }
    for length in [3, 2, 1] {
        if end + length > tokens.len() {
            continue;
        }
        let phrase: String = tokens[end..end + length]
            .iter()
            .map(|token| token.text.as_str())
            .collect::<Vec<&str>>()
            .join(" ");
        let Some(state) = state_named(&phrase) else {
            continue;
        };
        if length == 1
            && phrase.chars().count() == 2
            && !is_upper(&tokens[end].original)
            && gap.is_empty()
        {
            continue;
        }
        return Some((state, end + length));
    }
    None
}

/// Whether a one-word name reads as a place: more than one word, the whole
/// text (optionally with its state), an uppercase first letter, a locative
/// cue before it, or a state after it.
fn looks_like_place(text: &str, tokens: &[Token], start: usize, end: usize) -> bool {
    if end - start > 1 {
        return true;
    }
    if start == 0 {
        let state: Option<(UfEnum, usize)> = state_after(text, tokens, end);
        if end == tokens.len() || state.is_some_and(|(_, past)| past == tokens.len()) {
            return true;
        }
    }
    if tokens[start]
        .original
        .chars()
        .next()
        .is_some_and(char::is_uppercase)
    {
        return true;
    }
    if start > 0 && LOCATIVE_CUES.contains(&tokens[start - 1].text.as_str()) {
        return true;
    }
    state_after(text, tokens, end).is_some()
}

/// The exact hits of a window, else its typo hits when the window may be
/// searched with typos.
fn window_hits(
    tokens: &[Token],
    start: usize,
    end: usize,
    cutoff: f64,
    cache: &mut HashMap<String, Vec<(f64, &'static Municipality)>>,
) -> Result<Vec<(f64, &'static Municipality)>, CutoffError> {
    let phrase: String = tokens[start..end]
        .iter()
        .map(|token| token.text.as_str())
        .collect::<Vec<&str>>()
        .join(" ");
    let hits: Vec<(f64, &'static Municipality)> = name_index()
        .exact(&phrase)
        .into_iter()
        .map(|value| (1.0, value))
        .collect();
    if !hits.is_empty()
        || phrase.chars().count() < 5
        || end - start > 4
        || FUZZY_EDGE_STOPWORDS.contains(&tokens[start].text.as_str())
        || FUZZY_EDGE_STOPWORDS.contains(&tokens[end - 1].text.as_str())
    {
        return Ok(hits);
    }
    if let Some(cached) = cache.get(&phrase) {
        return Ok(cached.clone());
    }
    let found: Vec<(f64, &'static Municipality)> = name_index()
        .search(
            &phrase,
            SearchOptions {
                limit: None,
                cutoff,
            },
        )?
        .into_iter()
        .map(|hit| (hit.score, hit.value))
        .collect();
    cache.insert(phrase, found.clone());
    Ok(found)
}

/// Every window of the text that names a municipality, scored.
fn candidates(text: &str, tokens: &[Token], cutoff: f64) -> Result<Vec<Candidate>, CutoffError> {
    let mut cache: HashMap<String, Vec<(f64, &'static Municipality)>> = HashMap::new();
    let mut found: Vec<Candidate> = Vec::new();
    for start in 0..tokens.len() {
        if LOCATIVE_CUES.contains(&tokens[start].text.as_str()) {
            continue;
        }
        for end in start + 1..=(start + MAX_NAME_TOKENS).min(tokens.len()) {
            if LOCATIVE_CUES.contains(&tokens[end - 1].text.as_str()) {
                continue;
            }
            let hits: Vec<(f64, &'static Municipality)> =
                window_hits(tokens, start, end, cutoff, &mut cache)?;
            if hits.is_empty() {
                continue;
            }
            let state: Option<(UfEnum, usize)> = state_after(text, tokens, end);
            let place: bool = looks_like_place(text, tokens, start, end);
            for (similarity, municipality) in hits {
                let confirmed: bool = state.is_some_and(|(uf, _)| uf == municipality.uf);
                if state.is_some() && !confirmed {
                    continue;
                }
                let mut score: f64 = similarity * if confirmed { 1.0 } else { 0.9 };
                if !place {
                    score *= UNCUED_SINGLE_WORD_FACTOR;
                }
                let state_end: Option<usize> = if confirmed {
                    state.map(|(_, past)| past)
                } else {
                    None
                };
                found.push((score, start, end, municipality, state_end));
            }
        }
    }
    Ok(found)
}

/// The municipalities a free-form text mentions: `find_municipalities_in_text`.
///
/// Every run of up to [`MAX_NAME_TOKENS`] words is looked up, exactly
/// first and then with typos. A state written right after the name keeps
/// only the homonyms in that state and marks them `uf_confirmed`.
/// Overlapping matches keep the best (longer on a tie). Scores: the name
/// similarity, times `0.9` with no state confirming it, times
/// [`UNCUED_SINGLE_WORD_FACTOR`] for a one-word name that does not look
/// like a place. Best first, then in text order.
///
/// ```
/// use tempest_rust_sdk::geo::{FindMunicipalitiesInTextOptions, find_municipalities_in_text};
///
/// let found = find_municipalities_in_text(
///     "moro em sao jose dos campos - sp",
///     FindMunicipalitiesInTextOptions::default(),
/// )
/// .unwrap();
/// assert_eq!(found[0].municipality.name, "São José dos Campos");
/// assert!(found[0].uf_confirmed);
/// ```
///
/// # Errors
///
/// [`CutoffError`] when a typo search runs with a cutoff outside `(0, 1]`.
#[expect(
    clippy::float_cmp,
    reason = "Python's span test: the same score, not a close one"
)]
pub fn find_municipalities_in_text(
    text: &str,
    options: FindMunicipalitiesInTextOptions,
) -> Result<Vec<MunicipalityMatch>, CutoffError> {
    let tokens: Vec<Token> = tokenize(text);
    let mut found: Vec<Candidate> = candidates(text, &tokens, options.cutoff)?;
    found.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| (right.2 - right.1).cmp(&(left.2 - left.1)))
            .then_with(|| left.1.cmp(&right.1))
    });
    let mut taken: Vec<(usize, usize, f64)> = Vec::new();
    let mut chosen: Vec<MunicipalityMatch> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    for (score, start, end, municipality, state_end) in found {
        if score < options.min_score || seen.contains(&municipality.ibge_code) {
            continue;
        }
        let clashes: bool = taken
            .iter()
            .filter(|span| start < span.1 && span.0 < end)
            .any(|span| !(span.0 == start && span.1 == end && span.2 == score));
        if clashes {
            continue;
        }
        taken.push((start, end, score));
        if let Some(past) = state_end {
            taken.push((end, past, -1.0));
        }
        seen.insert(municipality.ibge_code);
        let first: usize = tokens[start].start;
        let last: usize = tokens[end - 1].end;
        chosen.push(MunicipalityMatch {
            municipality,
            score,
            matched_text: char_slice(text, first, last),
            start: first,
            end: last,
            uf_confirmed: state_end.is_some(),
        });
    }
    chosen.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.start.cmp(&right.start))
    });
    if let Some(limit) = options.limit {
        chosen.truncate(limit);
    }
    Ok(chosen)
}
