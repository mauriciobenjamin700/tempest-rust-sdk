//! The CSV export of the sidecar as [`PlaceSchema`] items, with no I/O.

use std::collections::HashSet;
use std::sync::LazyLock;

use fancy_regex::Regex;
use serde_json::{Map, Value};

use crate::geo::{Coordinate, PlaceSchema, PlacesError, clean, joined, trimmed_object};
use crate::python::{is_python_whitespace, parse_float, strip};
use crate::spreadsheet::csv::read_newline_records;
use crate::text::{casefold, strip_accents};

/// [`PlaceSchema::source`] of every scraped record.
pub const GMAPS_SCRAPER_SOURCE: &str = "gmaps_scraper";

/// The Brazilian states, lower case and without accents, and their UF.
pub const BR_STATE_NAME_TO_UF: [(&str, &str); 27] = [
    ("acre", "AC"),
    ("alagoas", "AL"),
    ("amapa", "AP"),
    ("amazonas", "AM"),
    ("bahia", "BA"),
    ("ceara", "CE"),
    ("distrito federal", "DF"),
    ("espirito santo", "ES"),
    ("goias", "GO"),
    ("maranhao", "MA"),
    ("mato grosso", "MT"),
    ("mato grosso do sul", "MS"),
    ("minas gerais", "MG"),
    ("para", "PA"),
    ("paraiba", "PB"),
    ("parana", "PR"),
    ("pernambuco", "PE"),
    ("piaui", "PI"),
    ("rio de janeiro", "RJ"),
    ("rio grande do norte", "RN"),
    ("rio grande do sul", "RS"),
    ("rondonia", "RO"),
    ("roraima", "RR"),
    ("santa catarina", "SC"),
    ("sao paulo", "SP"),
    ("sergipe", "SE"),
    ("tocantins", "TO"),
];

const STATE_PREFIXES: [&str; 4] = ["state of ", "estado de ", "estado do ", "estado da "];

/// Python's `\d`: a decimal digit of any script.
static DIGIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\p{Nd}").unwrap_or_else(|error| panic!("invalid built-in pattern: {error}"))
});

/// Lower case, without accents, each run of blanks as one space.
fn folded(text: &str) -> String {
    casefold(&strip_accents(text))
        .split(is_python_whitespace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<&str>>()
        .join(" ")
}

/// The UF of a Brazilian state written in full, prefixed or as its UF; any
/// other region stays as it came.
fn normalize_br_state(state: String) -> String {
    let upper: String = state.to_uppercase();
    if BR_STATE_NAME_TO_UF.iter().any(|(_, uf)| *uf == upper) {
        return upper;
    }
    let folded: String = folded(&state);
    let name: &str = STATE_PREFIXES
        .iter()
        .find_map(|prefix| folded.strip_prefix(prefix))
        .unwrap_or(&folded);
    BR_STATE_NAME_TO_UF
        .iter()
        .find(|(known, _)| *known == name)
        .map_or(state, |(_, uf)| (*uf).to_owned())
}

/// `+55 DD NNNNN-NNNN` or `+55 DD NNNN-NNNN`; a foreign number, a `0800` and
/// anything else that does not fit stay as they came.
fn normalize_br_phone(phone: String) -> String {
    if phone.starts_with('+') && !phone.starts_with("+55") {
        return phone;
    }
    let digits: Vec<&str> = DIGIT
        .find_iter(&phone)
        .flatten()
        .map(|digit| digit.as_str())
        .collect();
    let national: &[&str] = if digits.starts_with(&["5", "5"]) && matches!(digits.len(), 12 | 13) {
        &digits[2..]
    } else {
        &digits
    };
    let split: usize = match national {
        ["0", ..] | [_, "0", ..] => return phone,
        [_, _, "9", ..] if national.len() == 11 => 7,
        _ if national.len() == 10 => 6,
        _ => return phone,
    };
    format!(
        "+55 {} {}-{}",
        national[..2].concat(),
        national[2..split].concat(),
        national[split..].concat()
    )
}

/// The distinct labels of `category`, then of `categories`: a JSON list, or
/// text split at `,`.
fn categories_of(row: &Map<String, Value>) -> Vec<String> {
    let mut labels: Vec<Value> = row.get("category").cloned().into_iter().collect();
    if let Some(many) = clean(row.get("categories")) {
        let decoded: Option<Value> = many
            .starts_with('[')
            .then(|| serde_json::from_str(&many).ok())
            .flatten();
        match decoded {
            Some(Value::Array(entries)) => labels.extend(entries),
            _ => labels.extend(many.split(',').map(Value::from)),
        }
    }
    let mut categories: Vec<String> = Vec::new();
    for label in labels.iter().filter_map(|label| clean(Some(label))) {
        if !categories.contains(&label) {
            categories.push(label);
        }
    }
    categories
}

/// One row as a place, `None` without an id, a title or a valid coordinate.
fn place_of(row: &Map<String, Value>) -> Option<PlaceSchema> {
    let cell = |name: &str| clean(row.get(name));
    let number = |name: &str| parse_float(&cell(name)?).filter(|number| number.is_finite());
    let external_id: String = cell("place_id")?;
    let name: String = cell("title")?;
    let (latitude, longitude): (f64, f64) = (number("latitude")?, number("longitude")?);
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return None;
    }
    let parts: Value = cell("complete_address")
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let part = |name: &str| clean(parts.get(name));
    let neighborhood: Option<String> = part("borough");
    let city: Option<String> = part("city");
    let state: Option<String> = part("state").map(normalize_br_state);
    let postal_code: Option<String> = part("postal_code");
    let address: Option<String> = cell("address").or_else(|| {
        let present: Vec<String> = [
            part("street"),
            neighborhood.clone(),
            joined(city.as_ref(), " - ", state.as_ref()),
            postal_code.clone(),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!present.is_empty()).then(|| present.join(", "))
    });
    Some(PlaceSchema {
        source: GMAPS_SCRAPER_SOURCE.to_owned(),
        external_id,
        name,
        coordinate: Some(Coordinate::new(latitude, longitude)),
        address,
        categories: categories_of(row),
        phone: cell("phone").map(normalize_br_phone),
        website_uri: cell("website").or_else(|| cell("web_site")),
        rating: number("review_rating").filter(|rating| *rating > 0.0),
        neighborhood,
        city,
        state,
        postal_code,
        raw_data: trimmed_object(row),
    })
}

/// Read the CSV of `GET /api/v1/jobs/{id}/download`: `parse_gmaps_csv`.
///
/// Rows without a `place_id`, a `title` or a valid coordinate are left out,
/// and so is a `place_id` already read. A zero rating is `None`, a Brazilian
/// state becomes its UF and a Brazilian phone `+55 DD ...`, the format of the
/// Google Places API. A malformed `complete_address` only loses its parts.
///
/// # Errors
///
/// [`PlacesError::Backend`] with the message of Python's `csv.Error`, for a
/// cell longer than 131072 characters or a stray `\r` outside quotes.
pub fn parse_gmaps_csv(text: &str) -> Result<Vec<PlaceSchema>, PlacesError> {
    let text: &str = text.trim_start_matches('\u{feff}');
    if strip(text).is_empty() {
        return Ok(Vec::new());
    }
    let mut records = read_newline_records(text)
        .map_err(|error| PlacesError::Backend(error.0))?
        .into_iter();
    let header: Vec<String> = records.next().unwrap_or_default();
    let mut places: Vec<PlaceSchema> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for record in records {
        let mut cells = record.into_iter();
        let row: Map<String, Value> = header
            .iter()
            .map(|name| (name.clone(), cells.next().into()))
            .collect();
        if let Some(place) = place_of(&row)
            && seen.insert(place.external_id.clone())
        {
            places.push(place);
        }
    }
    Ok(places)
}
