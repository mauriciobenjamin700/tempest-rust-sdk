//! Contract tests: a trip phrase reads as the Python SDK reads it.
//!
//! `tests/fixtures/geo_trip_intent.json` is recorded by
//! `scripts/python_geo_trip_intent_fixtures.py`: the vocabulary, the spoken
//! names and phonetic key of every municipality, `next_weekday` and
//! `day_of_month` over a grid of dates, and the whole `TripIntent` of each
//! phrase, over the country, a restricted and an empty index.

#![cfg(feature = "geo")]

use std::fmt::Write as _;

use chrono::{NaiveDate, NaiveTime, Weekday};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tempest_rust_sdk::geo::trip_vocabulary as vocabulary;
use tempest_rust_sdk::geo::{
    CityMention, Municipality, TripCityIndex, br_municipalities, build_trip_city_index,
    day_of_month, municipality_by_ibge_code, next_weekday, parse_trip_intent, spoken_names,
    vocalized_key,
};

const FIXTURES: &str = include_str!("fixtures/geo_trip_intent.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn cases<'a>(fixture: &'a Value, name: &str) -> &'a [Value] {
    let found: &[Value] = fixture[name].as_array().expect("an array");
    assert!(!found.is_empty(), "{name} has cases");
    found
}

fn day(value: &Value) -> NaiveDate {
    value.as_str().expect("text").parse().expect("ISO date")
}

fn number(value: &Value) -> u32 {
    u32::try_from(value.as_u64().expect("unsigned")).expect("fits")
}

fn mention(city: Option<&CityMention>) -> Value {
    city.map_or(Value::Null, |city| {
        json!({
            "spoken": city.spoken,
            "candidates": city.candidates.iter().map(|item| item.ibge_code).collect::<Vec<u32>>(),
            "resolved": city.resolved().map(|item| item.ibge_code),
            "name": city.name(),
        })
    })
}

fn clock(time: Option<NaiveTime>) -> Option<String> {
    time.map(|time| time.format("%H:%M:%S").to_string())
}

fn check(fixture: &Value, name: &str, index: &TripCityIndex) {
    for case in cases(fixture, name) {
        let intent = parse_trip_intent(
            case["text"].as_str().expect("text"),
            day(&case["today"]),
            index,
        );
        let unrecognized: Map<String, Value> = intent
            .unrecognized
            .iter()
            .map(|(role, said)| (role.value().to_owned(), json!(said)))
            .collect();
        let answered = json!({
            "text": case["text"],
            "today": case["today"],
            "origin": mention(intent.origin.as_ref()),
            "destination": mention(intent.destination.as_ref()),
            "departure_date": intent.departure_date.map(|date| date.to_string()),
            "period": intent.period,
            "period_start": clock(intent.period_start),
            "period_end": clock(intent.period_end),
            "unresolved_date": intent.unresolved_date,
            "unrecognized": unrecognized,
            "departure_now": intent.departure_now,
        });
        assert_eq!(&answered, case, "{name}: {}", case["text"]);
    }
}

#[test]
fn the_vocabulary_is_the_same() {
    let sorted = |words: &[&str]| {
        let mut words: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        words.sort();
        json!(words)
    };
    let weekdays: Map<String, Value> = vocabulary::WEEKDAYS
        .iter()
        .map(|(name, weekday)| ((*name).to_owned(), json!(weekday.num_days_from_monday())))
        .collect();
    let months: Map<String, Value> = vocabulary::MONTHS
        .iter()
        .map(|(name, month)| ((*name).to_owned(), json!(month)))
        .collect();
    let ordinals: Map<String, Value> = vocabulary::ROMAN_ORDINALS
        .iter()
        .map(|(numeral, said)| ((*numeral).to_owned(), json!(said)))
        .collect();
    let periods: Map<String, Value> = vocabulary::PERIODS
        .iter()
        .map(|(name, start, end)| {
            (
                (*name).to_owned(),
                json!([clock(Some(*start)), clock(Some(*end))]),
            )
        })
        .collect();
    let written = json!({
        "DAY_AFTER_TOMORROW": vocabulary::DAY_AFTER_TOMORROW,
        "DAY_WORD": vocabulary::DAY_WORD,
        "DESTINATION_MARKERS": sorted(vocabulary::DESTINATION_MARKERS),
        "DESTINATION_VERBS": sorted(vocabulary::DESTINATION_VERBS),
        "DESTINATION_VERB_LINKERS": sorted(vocabulary::DESTINATION_VERB_LINKERS),
        "FALLBACK_STOPWORDS": sorted(vocabulary::FALLBACK_STOPWORDS),
        "MONTHS": months,
        "MONTH_LOOKAHEAD": vocabulary::MONTH_LOOKAHEAD,
        "NEXT_WEEK_PREFIXES": sorted(vocabulary::NEXT_WEEK_PREFIXES),
        "NEXT_WEEK_SUFFIX": vocabulary::NEXT_WEEK_SUFFIX,
        "NOW_PHRASES": vocabulary::NOW_PHRASES,
        "ORIGIN_MARKERS": sorted(vocabulary::ORIGIN_MARKERS),
        "ORIGIN_VERBS": sorted(vocabulary::ORIGIN_VERBS),
        "ORIGIN_VERB_LINKERS": sorted(vocabulary::ORIGIN_VERB_LINKERS),
        "PERIODS": periods,
        "PERIOD_LINKERS": sorted(vocabulary::PERIOD_LINKERS),
        "ROMAN_ORDINALS": ordinals,
        "STATE_QUALIFIERS": sorted(vocabulary::STATE_QUALIFIERS),
        "TODAY_WORDS": sorted(vocabulary::TODAY_WORDS),
        "TOMORROW_WORD": vocabulary::TOMORROW_WORD,
        "TRIP_FUZZY_CANDIDATE_CUTOFF": vocabulary::TRIP_FUZZY_CANDIDATE_CUTOFF,
        "TRIP_FUZZY_CUTOFF": vocabulary::TRIP_FUZZY_CUTOFF,
        "TRIP_FUZZY_MIN_CHARS": vocabulary::TRIP_FUZZY_MIN_CHARS,
        "TRIP_MAX_FUZZY_LOOKUPS": vocabulary::TRIP_MAX_FUZZY_LOOKUPS,
        "TRIP_SEPARATOR": vocabulary::TRIP_SEPARATOR,
        "UNRECOGNIZED_CITY_IGNORED_WORDS": sorted(vocabulary::UNRECOGNIZED_CITY_IGNORED_WORDS),
        "WEEKDAYS": weekdays,
    });
    assert_eq!(written, fixtures()["vocabulary"]);
}

#[test]
fn municipalities_are_called_by_the_same_names() {
    let fixture = fixtures();
    for (word, key) in fixture["vocalized_key"].as_object().expect("an object") {
        assert_eq!(&json!(vocalized_key(word)), key, "{word}");
    }
    for (code, names) in fixture["spoken_names"].as_object().expect("an object") {
        let city = municipality_by_ibge_code(code.parse().expect("a code")).expect("known");
        assert_eq!(&json!(spoken_names(city)), names, "{code}");
    }
    let lines: Vec<String> = br_municipalities()
        .iter()
        .map(|city| {
            let names: Vec<String> = spoken_names(city);
            let keys: Vec<String> = names.iter().map(|name| vocalized_key(name)).collect();
            format!("{}:{}:{}", city.ibge_code, names.join("|"), keys.join("|"))
        })
        .collect();
    let digest = Sha256::digest(lines.join("\n").as_bytes());
    let written = digest.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("writes to a string");
        text
    });
    assert_eq!(json!(written), fixture["spoken_names_sha256"]);
}

#[test]
fn dates_resolve_to_the_same_day() {
    let fixture = fixtures();
    for case in cases(&fixture, "next_weekday") {
        let weekday =
            Weekday::try_from(u8::try_from(number(&case[1])).expect("fits")).expect("a weekday");
        let found = next_weekday(day(&case[0]), weekday, case[2].as_bool().expect("a bool"));
        assert_eq!(json!(found.to_string()), case[3], "{case}");
    }
    for case in cases(&fixture, "day_of_month") {
        let month: Option<u32> = (!case[2].is_null()).then(|| number(&case[2]));
        let found = day_of_month(day(&case[0]), number(&case[1]), month);
        assert_eq!(json!(found.map(|date| date.to_string())), case[3], "{case}");
    }
}

#[test]
fn country_wide_phrases_read_the_same() {
    let fixture = fixtures();
    let index = TripCityIndex::country();
    assert_eq!(
        json!({"max_words": index.max_words(), "restricted": index.restricted()}),
        fixture["country"]
    );
    check(&fixture, "country_phrases", index);
}

#[test]
fn restricted_phrases_read_the_same() {
    let fixture = fixtures();
    let served: Vec<&Municipality> = cases(&fixture, "served")
        .iter()
        .map(|code| municipality_by_ibge_code(number(code)).expect("known"))
        .collect();
    let index = build_trip_city_index(served);
    assert_eq!(
        json!({"max_words": index.max_words(), "restricted": index.restricted()}),
        fixture["restricted"]
    );
    check(&fixture, "restricted_phrases", &index);

    let empty = build_trip_city_index(Vec::<Municipality>::new());
    assert_eq!(json!(empty.max_words()), fixture["empty_max_words"]);
    check(&fixture, "empty_phrases", &empty);
}

#[test]
fn a_day_past_every_calendar_is_unresolved_instead_of_an_overflow() {
    let today = NaiveDate::from_ymd_opt(2026, 10, 14).expect("a date");
    let intent = parse_trip_intent(
        "pra Picos dia 99999999999999999999",
        today,
        TripCityIndex::country(),
    );
    assert_eq!(intent.departure_date, None);
    assert_eq!(
        intent.unresolved_date.as_deref(),
        Some("dia 99999999999999999999")
    );
}
