//! Read a trip request in Brazilian Portuguese: from where, to where,
//! when. The port of `tempest_fastapi_sdk.geo.trip_intent`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, LazyLock};

use chrono::{Days, NaiveDate, NaiveTime, Weekday};

use super::enums::TripRoleEnum;
use super::municipalities::Municipality;
use super::trip_dates::{day_of_month, next_weekday, numeric_date};
use super::trip_index::{TripCityIndex, vocalized_key};
use super::trip_vocabulary::{
    DAY_AFTER_TOMORROW, DAY_WORD, DESTINATION_MARKERS, DESTINATION_VERB_LINKERS, DESTINATION_VERBS,
    FALLBACK_STOPWORDS, MONTHS, NEXT_WEEK_PREFIXES, NEXT_WEEK_SUFFIX, NOW_PHRASES, ORIGIN_MARKERS,
    ORIGIN_VERB_LINKERS, ORIGIN_VERBS, PERIOD_LINKERS, PERIODS, STATE_QUALIFIERS, TODAY_WORDS,
    TOMORROW_WORD, TRIP_FUZZY_CUTOFF, TRIP_FUZZY_MIN_CHARS, TRIP_MAX_FUZZY_LOOKUPS, TRIP_SEPARATOR,
    UNRECOGNIZED_CITY_IGNORED_WORDS, WEEKDAYS,
};
use crate::locations::{UfEnum, list_states};
use crate::text::{normalize_text, sequence_ratio, tokenize};

/// Every state name in words, longest first, so `"mato grosso do sul"` is
/// tried before `"mato grosso"`.
static STATE_NAMES: LazyLock<Vec<(Vec<String>, UfEnum)>> = LazyLock::new(|| {
    let mut names: Vec<(Vec<String>, UfEnum)> = list_states()
        .iter()
        .map(|state| {
            let words: Vec<String> = normalize_text(&state.name)
                .split(' ')
                .map(str::to_owned)
                .collect();
            (words, state.uf)
        })
        .collect();
    names.sort_by_key(|(words, _)| std::cmp::Reverse(words.len()));
    names
});

/// A city recognized in the phrase: `CityMention`.
#[derive(Debug, Clone, PartialEq)]
pub struct CityMention {
    /// The normalized name that matched; on a phonetic collision or a
    /// similarity tie, the normalized words said.
    pub spoken: String,
    /// The municipalities it may be; more than one for a homonym the
    /// phrase did not settle, or for names the spoken words cannot tell
    /// apart.
    pub candidates: Vec<Arc<Municipality>>,
}

impl CityMention {
    /// The municipality, when a single candidate is left.
    #[must_use]
    pub fn resolved(&self) -> Option<&Municipality> {
        match self.candidates.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }

    /// The official name every candidate shares; `None` when they differ.
    ///
    /// A homonym (`"Batalha"` in PI and AL) has one name and a search may
    /// filter by it; a phonetic collision has different names, and picking
    /// one would be a guess.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        let first: &str = &self.candidates.first()?.name;
        self.candidates
            .iter()
            .all(|candidate| candidate.name == first)
            .then_some(first)
    }
}

/// What a trip phrase asks for: `TripIntent`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TripIntent {
    /// The origin city.
    pub origin: Option<CityMention>,
    /// The destination city.
    pub destination: Option<CityMention>,
    /// The departure date.
    pub departure_date: Option<NaiveDate>,
    /// The part of the day said (`"manha"`, `"noite"`), a key of
    /// [`PERIODS`].
    pub period: Option<&'static str>,
    /// Start of that part of the day.
    pub period_start: Option<NaiveTime>,
    /// End of it.
    pub period_end: Option<NaiveTime>,
    /// A date said that does not exist (`"30/02"`, `"dia 31 de abril"`),
    /// for the app to ask instead of searching with no date.
    pub unresolved_date: Option<String>,
    /// Role to the words said after its preposition that matched no city.
    /// Only a role left without a city is reported.
    pub unrecognized: BTreeMap<TripRoleEnum, String>,
    /// Whether the phrase asked to leave now ([`NOW_PHRASES`]) and
    /// `departure_date` is today.
    ///
    /// The parser receives a date, not a clock, so it sets no time: the
    /// caller keeps only the trips that leave from its own current time on.
    pub departure_now: bool,
}

/// Working state of one parse.
struct Parse<'a> {
    /// The result being filled.
    intent: TripIntent,
    /// Normalized words; consumed ones become [`TRIP_SEPARATOR`].
    tokens: Vec<String>,
    /// Each word as written, for case.
    originals: Vec<String>,
    /// The cities.
    index: &'a TripCityIndex,
    /// Token positions read as date or period.
    consumed: HashSet<usize>,
    /// Token positions read as a city or its preposition.
    used: HashSet<usize>,
    /// Similarity lookups still allowed.
    fuzzy_budget: usize,
    /// Similarity results already computed for this phrase.
    closest: HashMap<(usize, String), (f64, Vec<String>)>,
    /// Whether one of [`NOW_PHRASES`] was said.
    asked_now: bool,
}

/// The value of a word in a vocabulary table.
fn lookup<T: Copy>(table: &[(&str, T)], word: &str) -> Option<T> {
    table
        .iter()
        .find(|(name, _)| *name == word)
        .map(|(_, value)| *value)
}

/// Whether `words` are the tokens from `start` on.
fn phrase_at<W: AsRef<str>>(tokens: &[String], start: usize, words: &[W]) -> bool {
    tokens.get(start..start + words.len()).is_some_and(|slice| {
        slice
            .iter()
            .zip(words)
            .all(|(token, word)| token == word.as_ref())
    })
}

/// A run of ASCII digits as a number, saturating.
fn day_number(token: &str) -> Option<u32> {
    (!token.is_empty() && token.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| token.parse().unwrap_or(u32::MAX))
}

/// The state said right after a city (`"no Piauí"`, `"PI"`) and the
/// position after it.
///
/// The acronym counts alone or after a preposition; the state name only
/// after one. Without that rule, `"Belém para Teresina"` would read the
/// preposition `"para"` as the state of Pará.
fn state_from(tokens: &[String], start: usize) -> Option<(UfEnum, usize)> {
    let qualified: bool = tokens
        .get(start)
        .is_some_and(|token| STATE_QUALIFIERS.contains(&token.as_str()));
    let position: usize = start + usize::from(qualified);
    let token: &String = tokens.get(position)?;
    if let Some(uf) = UfEnum::from_value(&token.to_uppercase()) {
        return Some((uf, position + 1));
    }
    if !qualified {
        return None;
    }
    STATE_NAMES
        .iter()
        .find(|(words, _)| phrase_at(tokens, position, words))
        .map(|(words, uf)| (*uf, position + words.len()))
}

impl Parse<'_> {
    /// The token at `position`, empty past the end.
    fn token(&self, position: usize) -> &str {
        self.tokens.get(position).map_or("", String::as_str)
    }

    /// The first position from `start` whose token is not in `words`.
    fn skip(&self, mut start: usize, words: &[&str]) -> usize {
        while words.contains(&self.token(start)) {
            start += 1;
        }
        start
    }

    /// Read relative dates, weekdays, `"dia N"` and "leave now" phrases;
    /// the latter only mark `asked_now`, so an explicit date wins.
    fn extract_dates(&mut self, today: NaiveDate) {
        for i in 0..self.tokens.len() {
            if self.consumed.contains(&i) {
                continue;
            }
            let now: Option<usize> = NOW_PHRASES
                .iter()
                .find(|phrase| phrase_at(&self.tokens, i, phrase))
                .map(|phrase| phrase.len());
            if let Some(size) = now {
                self.asked_now = true;
                self.consumed.extend(i..i + size);
            } else if phrase_at(&self.tokens, i, DAY_AFTER_TOMORROW) {
                self.intent.departure_date = today.checked_add_days(Days::new(2));
                self.consumed.extend(i..i + DAY_AFTER_TOMORROW.len());
            } else if self.tokens[i] == TOMORROW_WORD {
                self.intent.departure_date = today.checked_add_days(Days::new(1));
                self.consumed.insert(i);
            } else if TODAY_WORDS.contains(&self.token(i)) {
                self.intent.departure_date = Some(today);
                self.consumed.insert(i);
            } else if let Some(weekday) = lookup(WEEKDAYS, &self.tokens[i]) {
                self.read_weekday(i, weekday, today);
            } else if self.tokens[i] == DAY_WORD
                && let Some(day) = day_number(self.token(i + 1))
            {
                self.read_day(i, day, today);
            }
        }
    }

    /// Read a weekday at `i`, with `"feira"`, `"próxima"` and `"que vem"`.
    fn read_weekday(&mut self, i: usize, weekday: Weekday, today: NaiveDate) {
        let after: usize = i + 1 + usize::from(self.token(i + 1) == "feira");
        let prefixed: bool = i > 0 && NEXT_WEEK_PREFIXES.contains(&self.token(i - 1));
        let suffixed: bool = phrase_at(&self.tokens, after, NEXT_WEEK_SUFFIX);
        self.intent.departure_date = Some(next_weekday(today, weekday, prefixed || suffixed));
        let end: usize = after + if suffixed { NEXT_WEEK_SUFFIX.len() } else { 0 };
        self.consumed.extend(i - usize::from(prefixed)..end);
    }

    /// Read `"dia N"` or `"dia N de <mês>"` at `i`.
    fn read_day(&mut self, i: usize, day: u32, today: NaiveDate) {
        let month: Option<u32> = (self.token(i + 2) == "de")
            .then(|| lookup(MONTHS, self.token(i + 3)))
            .flatten();
        let span: Range<usize> = i..i + if month.is_some() { 4 } else { 2 };
        self.consumed.extend(span.clone());
        match day_of_month(today, day, month) {
            Some(date) => self.intent.departure_date = Some(date),
            None => self.intent.unresolved_date = Some(self.tokens[span].join(" ")),
        }
    }

    /// Read the part of the day (`"de manhã"`, `"à noite"`).
    fn extract_period(&mut self) {
        for i in 0..self.tokens.len() {
            if self.consumed.contains(&i) {
                continue;
            }
            let Some((name, start, end)) =
                PERIODS.iter().find(|(name, ..)| *name == self.tokens[i])
            else {
                continue;
            };
            self.intent.period = Some(name);
            self.intent.period_start = Some(*start);
            self.intent.period_end = Some(*end);
            self.consumed.insert(i);
            if i > 0 && PERIOD_LINKERS.contains(&self.token(i - 1)) {
                self.consumed.insert(i - 1);
            }
        }
    }

    /// The most similar names with `size` words and their ratio; a tie
    /// keeps all, nothing above the cutoff is `(0.0, [])`.
    ///
    /// Edit distance only gathers the candidates and the `difflib` ratio
    /// decides: `"teresinha"` is one edit from both Teresina and Terezinha,
    /// and the ratio prefers Teresina.
    fn closest(&mut self, phrase: &str, size: usize) -> (f64, Vec<String>) {
        let index: &TripCityIndex = self.index;
        self.closest
            .entry((size, phrase.to_owned()))
            .or_insert_with(|| {
                let mut best: f64 = 0.0;
                let mut names: Vec<String> = Vec::new();
                for hit in index.candidates(phrase, size) {
                    let ratio: f64 = sequence_ratio(phrase, &hit.key);
                    if ratio < TRIP_FUZZY_CUTOFF || ratio < best {
                        continue;
                    }
                    if ratio > best {
                        best = ratio;
                        names.clear();
                    }
                    names.push(hit.key);
                }
                (best, names)
            })
            .clone()
    }

    /// The names the longest piece from `start` matches: `(size, spoken,
    /// names)`. Exact first; then, with `fuzzy`, by phonetic key, and only
    /// then by similarity.
    fn find_names(&mut self, start: usize, fuzzy: bool) -> Option<(usize, String, Vec<String>)> {
        let index: &TripCityIndex = self.index;
        let limit: usize = index
            .max_words()
            .min(self.tokens.len().saturating_sub(start));
        let pieces: Vec<(usize, String)> = (1..=limit)
            .rev()
            .map(|size| (size, &self.tokens[start..start + size]))
            .filter(|(_, words)| words.iter().all(|word| word != TRIP_SEPARATOR))
            .map(|(size, words)| (size, words.join(" ")))
            .collect();
        if let Some((size, phrase)) = pieces
            .iter()
            .find(|(_, phrase)| !index.by_name(phrase).is_empty())
        {
            return Some((*size, phrase.clone(), vec![phrase.clone()]));
        }
        if !fuzzy {
            return None;
        }
        let spoken = |phrase: &str, names: &[String]| match names {
            [only] => only.clone(),
            _ => phrase.to_owned(),
        };
        for (size, phrase) in &pieces {
            let names: &[String] = index.by_vocalized(&vocalized_key(phrase));
            if !names.is_empty() {
                return Some((*size, spoken(phrase, names), names.to_vec()));
            }
        }
        let mut best: f64 = 0.0;
        let mut found: Option<(usize, String, Vec<String>)> = None;
        for (size, phrase) in &pieces {
            if phrase.chars().count() < TRIP_FUZZY_MIN_CHARS {
                continue;
            }
            let (score, names) = self.closest(phrase, *size);
            if score > best {
                best = score;
                found = Some((*size, spoken(phrase, &names), names));
            }
        }
        found
    }

    /// The longest city starting at `start` and the position after what it
    /// consumed; a state right after it narrows a homonym.
    fn match_city(&mut self, start: usize, fuzzy: bool) -> Option<(CityMention, usize)> {
        let (size, spoken, names) = self.find_names(start, fuzzy)?;
        let mut end: usize = start + size;
        let mut candidates: Vec<Arc<Municipality>> = Vec::new();
        for municipality in names.iter().flat_map(|name| self.index.by_name(name)) {
            if candidates
                .iter()
                .all(|item| item.ibge_code != municipality.ibge_code)
            {
                candidates.push(Arc::clone(municipality));
            }
        }
        if let Some((uf, after_state)) = state_from(&self.tokens, end)
            && candidates.iter().any(|candidate| candidate.uf == uf)
        {
            candidates.retain(|candidate| candidate.uf == uf);
            end = after_state;
        }
        Some((CityMention { spoken, candidates }, end))
    }

    /// The words said after a preposition, when they look like a city.
    fn spoken_after_marker(&self, start: usize) -> Option<String> {
        const STOPS: [&[&str]; 6] = [
            FALLBACK_STOPWORDS,
            ORIGIN_MARKERS,
            DESTINATION_MARKERS,
            ORIGIN_VERBS,
            DESTINATION_VERBS,
            STATE_QUALIFIERS,
        ];
        let words: Vec<&str> = self
            .tokens
            .iter()
            .skip(start)
            .take(self.index.max_words())
            .map(String::as_str)
            .take_while(|token| {
                *token != TRIP_SEPARATOR && !STOPS.iter().any(|stops| stops.contains(token))
            })
            .collect();
        if UNRECOGNIZED_CITY_IGNORED_WORDS.contains(words.first()?) {
            return None;
        }
        let spoken: String = words.join(" ");
        (spoken.chars().count() >= TRIP_FUZZY_MIN_CHARS).then_some(spoken)
    }

    /// The city ending right before `end`, with no preposition, and where
    /// it starts: the `"Teresina pra Parnaíba"` pattern.
    fn match_city_ending_at(&mut self, end: usize) -> Option<(CityMention, usize)> {
        for size in (1..=self.index.max_words().min(end)).rev() {
            let first: usize = end - size;
            let blocked: bool = (first..end)
                .any(|k| self.used.contains(&k) || FALLBACK_STOPWORDS.contains(&self.token(k)));
            if blocked {
                continue;
            }
            if let Some((mention, stop)) = self.match_city(first, true)
                && stop == end
            {
                return Some((mention, first));
            }
        }
        None
    }

    /// Whether a loose match counts on its own: any in a restricted index;
    /// country-wide, a name of several words or written with an uppercase
    /// first letter (`"estou feliz"` is not the town of Feliz).
    fn looks_like_place(&self, span: &Range<usize>) -> bool {
        self.index.restricted()
            || span.len() > 1
            || self.originals[span.start]
                .chars()
                .next()
                .is_some_and(char::is_uppercase)
    }

    /// Read origin and destination from prepositions and verbs.
    fn read_markers(&mut self) {
        let mut i: usize = 0;
        while i < self.tokens.len() {
            let Some((role, start)) = self.marker_at(i) else {
                i += 1;
                continue;
            };
            let fuzzy: bool = self.fuzzy_budget > 0
                && start < self.tokens.len()
                && !FALLBACK_STOPWORDS.contains(&self.token(start));
            if fuzzy {
                self.fuzzy_budget -= 1;
            }
            let Some((mention, end)) = self.match_city(start, fuzzy) else {
                if fuzzy
                    && !self.intent.unrecognized.contains_key(&role)
                    && let Some(spoken) = self.spoken_after_marker(start)
                {
                    self.intent.unrecognized.insert(role, spoken);
                }
                i += 1;
                continue;
            };
            let slot: &mut Option<CityMention> = match role {
                TripRoleEnum::Origin => &mut self.intent.origin,
                TripRoleEnum::Destination => &mut self.intent.destination,
            };
            slot.get_or_insert(mention);
            self.used.extend(i..end);
            i = end;
        }
    }

    /// The role the word at `i` introduces and where its city starts.
    ///
    /// A destination preposition with no origin yet also reads the city
    /// right before it as the origin.
    fn marker_at(&mut self, i: usize) -> Option<(TripRoleEnum, usize)> {
        let start: usize = i + 1;
        let token: &str = self.token(i);
        if ORIGIN_VERBS.contains(&token) {
            return Some((TripRoleEnum::Origin, self.skip(start, ORIGIN_VERB_LINKERS)));
        }
        if DESTINATION_VERBS.contains(&token) {
            let after: usize = self.skip(start, DESTINATION_VERB_LINKERS);
            return (after > start).then_some((TripRoleEnum::Destination, after));
        }
        if ORIGIN_MARKERS.contains(&token) {
            return Some((TripRoleEnum::Origin, start));
        }
        if !DESTINATION_MARKERS.contains(&token) {
            return None;
        }
        if self.intent.origin.is_none() && self.fuzzy_budget > 0 {
            self.fuzzy_budget -= 1;
            if let Some((mention, first)) = self.match_city_ending_at(i) {
                self.intent.origin = Some(mention);
                self.used.extend(first..i);
            }
        }
        Some((TripRoleEnum::Destination, start))
    }

    /// Fill the missing roles with cities said without a preposition, in
    /// order; a single city with nothing else is the destination.
    ///
    /// Country-wide, a lowercase one-word city counts only when the cities
    /// found are all the phrase says (`"picos sobral"`).
    fn fill_without_markers(&mut self) {
        let mut found: Vec<(CityMention, Range<usize>)> = Vec::new();
        let mut only_cities: bool = true;
        let mut i: usize = 0;
        while i < self.tokens.len() {
            if self.used.contains(&i) || FALLBACK_STOPWORDS.contains(&self.token(i)) {
                i += 1;
            } else if let Some((mention, end)) = self.match_city(i, false) {
                found.push((mention, i..end));
                i = end;
            } else {
                only_cities &= self.token(i) == TRIP_SEPARATOR;
                i += 1;
            }
        }
        let mut mentions = found
            .into_iter()
            .filter(|(_, span)| only_cities || self.looks_like_place(span))
            .map(|(mention, _)| mention)
            .filter(|mention| {
                self.intent.origin.as_ref() != Some(mention)
                    && self.intent.destination.as_ref() != Some(mention)
            })
            .collect::<Vec<CityMention>>()
            .into_iter();
        let Some(first) = mentions.next() else {
            return;
        };
        match (&self.intent.origin, &self.intent.destination) {
            (None, None) => match mentions.next() {
                Some(second) => {
                    self.intent.origin = Some(first);
                    self.intent.destination = Some(second);
                }
                None => self.intent.destination = Some(first),
            },
            (None, Some(_)) => self.intent.origin = Some(first),
            (Some(_), None) => self.intent.destination = Some(first),
            (Some(_), Some(_)) => {}
        }
    }
}

/// Read origin, destination, date and part of the day from a trip phrase:
/// `parse_trip_intent`.
///
/// Origin and destination come from prepositions and verbs (`"de X"`,
/// `"pra Y"`, `"saindo de X"`, `"indo para Y"`, `"X pra Y"`); without them,
/// the cities said count in order, by exact name only. Dates: `hoje`,
/// `amanhã`, `depois de amanhã`, a weekday (`"próxima sexta"`), `"dia 20"`,
/// `"dia 20 de outubro"`, `"20/10"`; periods: `madrugada`, `manhã`,
/// `tarde`, `noite`. A "leave now" phrase (`"agora"`, `"o quanto antes"`)
/// with no other date is today, with [`TripIntent::departure_now`] set.
///
/// `today` is the reference date. `index` holds the cities that may be
/// recognized: [`TripCityIndex::country`], or the ones a service serves
/// ([`build_trip_city_index`](super::build_trip_city_index)), and a real
/// city outside them comes back in [`TripIntent::unrecognized`].
///
/// ```
/// use chrono::NaiveDate;
/// use tempest_rust_sdk::geo::{TripCityIndex, parse_trip_intent};
///
/// let today = NaiveDate::from_ymd_opt(2026, 10, 14).unwrap();
/// let intent = parse_trip_intent("de Pico pra Sobrau amanhã", today, TripCityIndex::country());
/// assert_eq!(intent.origin.unwrap().name(), Some("Picos"));
/// assert_eq!(intent.destination.unwrap().name(), Some("Sobral"));
/// assert_eq!(intent.departure_date, today.succ_opt());
/// ```
#[must_use]
pub fn parse_trip_intent(text: &str, today: NaiveDate, index: &TripCityIndex) -> TripIntent {
    let words = tokenize(text);
    let mut state: Parse<'_> = Parse {
        intent: TripIntent::default(),
        tokens: words.iter().map(|word| word.text.clone()).collect(),
        originals: words.iter().map(|word| word.original.clone()).collect(),
        index,
        consumed: HashSet::new(),
        used: HashSet::new(),
        fuzzy_budget: TRIP_MAX_FUZZY_LOOKUPS,
        closest: HashMap::new(),
        asked_now: false,
    };
    if let Some(numeric) = numeric_date(text, today) {
        state.intent.departure_date = numeric.date;
        if numeric.date.is_none() {
            state.intent.unresolved_date = Some(numeric.text);
        }
        state.consumed.extend(
            words
                .iter()
                .enumerate()
                .filter(|(_, word)| word.start < numeric.span.end && numeric.span.start < word.end)
                .map(|(position, _)| position),
        );
    }
    state.extract_dates(today);
    if state.asked_now
        && state.intent.departure_date.is_none()
        && state.intent.unresolved_date.is_none()
    {
        state.intent.departure_date = Some(today);
    }
    state.intent.departure_now = state.asked_now && state.intent.departure_date == Some(today);
    state.extract_period();
    for &position in &state.consumed {
        TRIP_SEPARATOR.clone_into(&mut state.tokens[position]);
    }
    state.read_markers();
    if state.intent.origin.is_none() || state.intent.destination.is_none() {
        state.fill_without_markers();
    }
    if state.intent.origin.is_some() {
        state.intent.unrecognized.remove(&TripRoleEnum::Origin);
    }
    if state.intent.destination.is_some() {
        state.intent.unrecognized.remove(&TripRoleEnum::Destination);
    }
    state.intent
}
