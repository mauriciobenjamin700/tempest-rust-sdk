//! Contract tests: the text helpers answer what the Python SDK answers.
//!
//! `tests/fixtures/text.json` is recorded by
//! `scripts/python_text_fixtures.py`. The normalization is checked over the
//! whole code space through a SHA-256 of `strip_accents` and
//! `normalize_text` of every code point, so a table the Rust port reads
//! wrong, or a mapping the Rust toolchain's Unicode changed, fails here.

use std::fmt::Write as _;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tempest_rust_sdk::text::{
    FuzzyIndex, SearchOptions, levenshtein, max_edits, normalize_text, similarity, strip_accents,
    tokenize, trigrams, unidata_version,
};

const FIXTURES: &str = include_str!("fixtures/text.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn usize_of(value: &Value) -> usize {
    usize::try_from(value.as_u64().expect("unsigned")).expect("fits")
}

#[test]
fn every_code_point_normalizes_as_python() {
    let fixtures: Value = fixtures();
    let unicode: &Value = &fixtures["unicode"];
    assert_eq!(unidata_version(), text(&unicode["unidata_version"]));
    let mut hasher = Sha256::new();
    let mut count: u64 = 0;
    let mut line: String = String::new();
    for character in (0..=0x0010_FFFF_u32).filter_map(char::from_u32) {
        let single: String = character.to_string();
        line.clear();
        writeln!(
            line,
            "{:x}\t{}\t{}",
            u32::from(character),
            strip_accents(&single),
            normalize_text(&single)
        )
        .expect("write to string");
        hasher.update(line.as_bytes());
        count += 1;
    }
    assert_eq!(count, unicode["count"].as_u64().expect("count"));
    let digest: String = hasher
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("write to string");
            hex
        });
    assert_eq!(digest, text(&unicode["sha256"]));
}

#[test]
fn strings_normalize_as_python() {
    for case in fixtures()["normalize"].as_array().expect("cases") {
        let input: &str = text(&case["text"]);
        assert_eq!(
            strip_accents(input),
            text(&case["strip_accents"]),
            "{input:?}"
        );
        assert_eq!(
            normalize_text(input),
            text(&case["normalize_text"]),
            "{input:?}"
        );
    }
}

#[test]
fn tokens_and_offsets_match_python() {
    for case in fixtures()["tokenize"].as_array().expect("cases") {
        let input: &str = text(&case["text"]);
        let tokens: Vec<Value> = tokenize(input)
            .into_iter()
            .map(|token| {
                serde_json::json!({
                    "text": token.text,
                    "start": token.start,
                    "end": token.end,
                    "original": token.original,
                })
            })
            .collect();
        assert_eq!(Value::from(tokens), case["tokens"], "{input:?}");
    }
}

#[test]
fn edit_distances_match_python() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["levenshtein"].as_array().expect("cases");
    assert!(cases.len() > 300);
    for case in cases {
        let (left, right) = (text(&case["left"]), text(&case["right"]));
        for distance in case["distances"].as_array().expect("distances") {
            let limit: Option<usize> = distance["limit"]
                .as_u64()
                .map(|limit| usize::try_from(limit).expect("fits"));
            assert_eq!(
                levenshtein(left, right, limit),
                usize_of(&distance["distance"]),
                "{left:?} {right:?} {limit:?}"
            );
        }
        assert_eq!(
            similarity(left, right).to_bits(),
            case["similarity"].as_f64().expect("float").to_bits(),
            "{left:?} {right:?}"
        );
    }
}

#[test]
fn trigrams_match_python() {
    for case in fixtures()["trigrams"].as_array().expect("cases") {
        let grams: Vec<String> = trigrams(text(&case["text"])).into_iter().collect();
        assert_eq!(serde_json::to_value(grams).expect("json"), case["trigrams"]);
    }
}

#[test]
fn max_edits_matches_python() {
    for case in fixtures()["max_edits"].as_array().expect("cases") {
        let cutoff: f64 = case["cutoff"].as_f64().expect("cutoff");
        assert_eq!(
            max_edits(usize_of(&case["length"]), cutoff),
            usize_of(&case["edits"]),
            "{case}"
        );
    }
}

fn index(fuzzy: &Value) -> FuzzyIndex<i64> {
    FuzzyIndex::new(
        fuzzy["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| {
                (
                    text(&entry[0]).to_owned(),
                    entry[1].as_i64().expect("value"),
                )
            }),
    )
}

#[test]
fn the_index_answers_as_python() {
    let fixtures: Value = fixtures();
    let fuzzy: &Value = &fixtures["fuzzy"];
    let index: FuzzyIndex<i64> = index(fuzzy);
    assert_eq!(index.len(), usize_of(&fuzzy["len"]));
    let empty: FuzzyIndex<i64> = FuzzyIndex::default();
    assert_eq!(empty.len(), usize_of(&fuzzy["empty_len"]));
    assert!(empty.is_empty());
    let options = SearchOptions {
        cutoff: 0.1,
        ..SearchOptions::default()
    };
    assert_eq!(
        Value::from(
            empty
                .search("abc", options)
                .expect("search")
                .into_iter()
                .map(|found| found.key)
                .collect::<Vec<String>>()
        ),
        fuzzy["empty_search"]
    );
    for case in fuzzy["exact"].as_array().expect("exact") {
        assert_eq!(
            Value::from(index.exact(text(&case["query"]))),
            case["values"],
            "{case}"
        );
    }
    for case in fuzzy["searches"].as_array().expect("searches") {
        let mut options: SearchOptions = SearchOptions::default();
        if let Some(cutoff) = case.get("cutoff") {
            options.cutoff = cutoff.as_f64().expect("cutoff");
        }
        if let Some(limit) = case.get("limit") {
            options.limit = limit
                .as_u64()
                .map(|limit| usize::try_from(limit).expect("fits"));
        }
        let result = index.search(text(&case["query"]), options);
        if let Some(error) = case.get("error") {
            assert_eq!(result.expect_err("refused").to_string(), text(error));
            continue;
        }
        let found: Vec<Value> = result
            .expect("search")
            .into_iter()
            .map(|found| serde_json::json!({"key": found.key, "value": found.value, "score": found.score}))
            .collect();
        assert_eq!(Value::from(found), case["matches"], "{case}");
    }
}
