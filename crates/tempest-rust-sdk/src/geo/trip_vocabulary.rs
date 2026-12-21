//! Brazilian Portuguese vocabulary of
//! [`parse_trip_intent`](super::parse_trip_intent): the port of
//! `tempest_fastapi_sdk.geo.trip_vocabulary`.
//!
//! Every word is already normalized (lowercase, no accents), the form
//! [`normalize_text`](crate::text::normalize_text) produces.

use chrono::{NaiveTime, Weekday};

/// Prepositions that introduce the origin city.
pub const ORIGIN_MARKERS: &[&str] = &["de", "da", "do", "desde"];

/// Departure verbs; the preposition after them is skipped.
pub const ORIGIN_VERBS: &[&str] = &["saindo", "partindo", "sair", "sai", "saio", "partir"];

/// Words that introduce the destination city.
pub const DESTINATION_MARKERS: &[&str] = &["para", "pra", "pro", "ate", "destino", "rumo"];

/// Arrival verbs; the preposition after them is skipped.
pub const DESTINATION_VERBS: &[&str] = &[
    "indo", "ir", "vou", "chegando", "chegar", "viajar", "voltar",
];

/// Prepositions skipped after a departure verb (`"saindo de"`).
pub const ORIGIN_VERB_LINKERS: &[&str] = &["de", "da", "do"];

/// Prepositions skipped after an arrival verb (`"indo para"`).
///
/// `"de"` is left out on purpose: in `"ir de Teresina"` the arrival verb
/// comes before the origin, and the preposition decides.
pub const DESTINATION_VERB_LINKERS: &[&str] =
    &["para", "pra", "pro", "a", "ao", "em", "no", "na", "ate"];

/// Prepositions that may tie a city to its state (`"Batalha no Piauí"`).
pub const STATE_QUALIFIERS: &[&str] = &["no", "na", "em", "do", "da", "de"];

/// Words never read as a city when the phrase has no preposition.
pub const FALLBACK_STOPWORDS: &[&str] = &[
    "quero",
    "queria",
    "gostaria",
    "preciso",
    "uma",
    "um",
    "viagem",
    "passagem",
    "passagens",
    "carona",
    "onibus",
    "carro",
    "vaga",
    "vagas",
    "tem",
    "algum",
    "alguma",
    "com",
    "por",
    "favor",
    "e",
    "o",
    "a",
    "os",
    "as",
    "que",
];

/// Words after a preposition that are not a city the user said (`"pra
/// casa"`, `"de novo"`), so they never come back as unrecognized.
pub const UNRECOGNIZED_CITY_IGNORED_WORDS: &[&str] = &[
    "aqui", "ali", "casa", "novo", "volta", "onde", "qualquer", "lugar",
];

/// An `l` closing a syllable, which spoken Brazilian Portuguese says as
/// `u` (`"sobral"` is transcribed `"sobrau"`); the `lh` digraph does not
/// vocalize (`"ilha"`).
///
/// Python's `\b` is spelled out as a class, because its `\w` leaves out the
/// combining marks the Rust one accepts.
pub const VOCALIZED_L: &str = r"l(?=[bcdfgjklmnpqrstvwxyz]|(?![\p{L}\p{N}_]))";

/// Roman numerals closing a municipality name to the way people say them
/// (`"Pedro II"` is said `"Pedro Segundo"`).
pub const ROMAN_ORDINALS: &[(&str, &str)] = &[
    ("i", "primeiro"),
    ("ii", "segundo"),
    ("iii", "terceiro"),
    ("iv", "quarto"),
    ("v", "quinto"),
    ("vi", "sexto"),
    ("vii", "setimo"),
    ("viii", "oitavo"),
    ("ix", "nono"),
    ("x", "decimo"),
    ("xiii", "treze"),
    ("xxiii", "vinte e tres"),
];

/// Words meaning today.
pub const TODAY_WORDS: &[&str] = &["hoje"];

/// Phrases asking to leave now, in tokens, longest first: the longest one
/// at a position wins.
pub const NOW_PHRASES: &[&[&str]] = &[
    &["o", "mais", "rapido", "possivel"],
    &["mais", "rapido", "possivel"],
    &["o", "quanto", "antes"],
    &["quanto", "antes"],
    &["neste", "momento"],
    &["nesse", "momento"],
    &["agora", "mesmo"],
    &["imediatamente"],
    &["agora"],
    &["ja"],
];

/// Tomorrow, normalized.
pub const TOMORROW_WORD: &str = "amanha";

/// The day after tomorrow, in tokens.
pub const DAY_AFTER_TOMORROW: &[&str] = &["depois", "de", "amanha"];

/// Spoken weekday to the weekday.
pub const WEEKDAYS: &[(&str, Weekday)] = &[
    ("segunda", Weekday::Mon),
    ("terca", Weekday::Tue),
    ("quarta", Weekday::Wed),
    ("quinta", Weekday::Thu),
    ("sexta", Weekday::Fri),
    ("sabado", Weekday::Sat),
    ("domingo", Weekday::Sun),
];

/// Prefixes that push the weekday past today (`"próxima sexta"`).
pub const NEXT_WEEK_PREFIXES: &[&str] = &["proxima", "proximo"];

/// Suffix with the same effect (`"sexta que vem"`).
pub const NEXT_WEEK_SUFFIX: &[&str] = &["que", "vem"];

/// Spoken month to its number.
pub const MONTHS: &[(&str, u32)] = &[
    ("janeiro", 1),
    ("fevereiro", 2),
    ("marco", 3),
    ("abril", 4),
    ("maio", 5),
    ("junho", 6),
    ("julho", 7),
    ("agosto", 8),
    ("setembro", 9),
    ("outubro", 10),
    ("novembro", 11),
    ("dezembro", 12),
];

/// The word introducing a day of the month (`"dia 20"`).
pub const DAY_WORD: &str = "dia";

/// `hour:minute` as a constant.
const fn clock(hour: u32, minute: u32) -> NaiveTime {
    match NaiveTime::from_hms_opt(hour, minute, 0) {
        Some(time) => time,
        None => NaiveTime::MIN,
    }
}

/// Spoken part of the day to its departure window, `(name, start, end)`.
pub const PERIODS: &[(&str, NaiveTime, NaiveTime)] = &[
    ("madrugada", clock(0, 0), clock(5, 59)),
    ("manha", clock(6, 0), clock(11, 59)),
    ("tarde", clock(12, 0), clock(17, 59)),
    ("noite", clock(18, 0), clock(23, 59)),
];

/// Word before a period that belongs to it (`"de manhã"`, `"à noite"`).
pub const PERIOD_LINKERS: &[&str] = &["de", "a", "na", "pela", "da"];

/// A `dd/mm` or `dd/mm/yyyy` date in the raw text, in ASCII digits, with
/// Python's `\b` spelled out as in [`VOCALIZED_L`].
pub const NUMERIC_DATE: &str =
    r"(?<![\p{L}\p{N}_])([0-9]{1,2})/([0-9]{1,2})(?:/([0-9]{2,4}))?(?![\p{L}\p{N}_])";

/// Months searched ahead for a `"dia N"` that does not exist this month.
pub const MONTH_LOOKAHEAD: u32 = 12;

/// Token replacing a date or period, so it breaks a city n-gram.
pub const TRIP_SEPARATOR: &str = "|";

/// Lowest `difflib.SequenceMatcher` ratio accepted for a typo:
/// `"teresinha"` to `"teresina"` is `0.941`, `"pico"` to `"picos"` `0.889`.
pub const TRIP_FUZZY_CUTOFF: f64 = 0.84;

/// Edit-distance similarity that makes a name a candidate for the ratio;
/// wider than [`TRIP_FUZZY_CUTOFF`], which decides.
pub const TRIP_FUZZY_CANDIDATE_CUTOFF: f64 = 0.75;

/// A piece shorter than this never matches by similarity (`"pra lá"`).
pub const TRIP_FUZZY_MIN_CHARS: usize = 4;

/// Similarity lookups one phrase may trigger, so a long phrase full of
/// `"de"` does not scan the index dozens of times.
pub const TRIP_MAX_FUZZY_LOOKUPS: usize = 8;
