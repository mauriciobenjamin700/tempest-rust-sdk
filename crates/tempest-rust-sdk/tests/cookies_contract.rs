//! Contract tests: `set_cookie` and `clear_cookie` write the Python headers.
//!
//! `tests/fixtures/cookies.json` is recorded by
//! `scripts/python_idempotency_fixtures.py` with `time.time` frozen at
//! 2026-01-02T03:04:05Z, so the `expires` of a deletion is compared apart.

#![cfg(feature = "api")]

use axum::http::HeaderMap;
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{
    ClearCookieOptions, CookieError, SameSite, SetCookieOptions, clear_cookie, set_cookie,
};

const FIXTURES: &str = include_str!("fixtures/cookies.json");

const FROZEN_EXPIRES: &str = "expires=Fri, 02 Jan 2026 03:04:05 GMT";

fn samesite(options: &Map<String, Value>) -> SameSite {
    match options.get("samesite").and_then(Value::as_str) {
        Some("strict") => SameSite::Strict,
        Some("none") => SameSite::None,
        _ => SameSite::Lax,
    }
}

fn flag(options: &Map<String, Value>, name: &str) -> bool {
    options.get(name).and_then(Value::as_bool).unwrap_or(true)
}

fn path(options: &Map<String, Value>) -> String {
    options
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("/")
        .to_owned()
}

fn domain(options: &Map<String, Value>) -> Option<String> {
    options
        .get("domain")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn latin1(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all("set-cookie")
        .iter()
        .map(|value| value.as_bytes().iter().copied().map(char::from).collect())
        .collect()
}

/// The `expires` of a deletion is the current instant: check it is a valid
/// HTTP date within a few seconds of now, then swap in the frozen one.
fn freeze_expires(header: &str, before: DateTime<Utc>) -> String {
    let Some(start) = header.find("expires=") else {
        return header.to_owned();
    };
    let end: usize = header[start..]
        .find(';')
        .map_or(header.len(), |end| start + end);
    let written: &str = &header[start + "expires=".len()..end];
    let parsed: DateTime<Utc> = NaiveDateTime::parse_from_str(written, "%a, %d %b %Y %H:%M:%S GMT")
        .expect("HTTP date")
        .and_utc();
    assert!(parsed >= before - TimeDelta::seconds(1) && parsed <= Utc::now());
    format!("{}{FROZEN_EXPIRES}{}", &header[..start], &header[end..])
}

#[test]
fn every_case_matches_starlette() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures.as_array().expect("cases") {
        let options: &Map<String, Value> = case["options"].as_object().expect("options");
        let name: &str = case["name"].as_str().expect("name");
        let mut headers: HeaderMap = HeaderMap::new();
        let before: DateTime<Utc> = Utc::now();
        let result: Result<(), CookieError> = if case["function"] == "set" {
            set_cookie(
                &mut headers,
                name,
                case["value"].as_str().expect("value"),
                &SetCookieOptions {
                    max_age: options.get("max_age").and_then(Value::as_i64),
                    path: path(options),
                    domain: domain(options),
                    http_only: flag(options, "http_only"),
                    secure: flag(options, "secure"),
                    samesite: samesite(options),
                },
            )
        } else {
            clear_cookie(
                &mut headers,
                name,
                &ClearCookieOptions {
                    path: path(options),
                    domain: domain(options),
                    http_only: flag(options, "http_only"),
                    secure: flag(options, "secure"),
                    samesite: samesite(options),
                },
            )
        };
        let actual: Value = match result {
            Ok(()) => json!({
                "headers": latin1(&headers)
                    .iter()
                    .map(|header| freeze_expires(header, before))
                    .collect::<Vec<String>>()
            }),
            Err(CookieError::InvalidHeaderValue(_)) => {
                assert!(headers.is_empty());
                json!({"error": "UnicodeEncodeError"})
            }
            Err(error) => {
                assert!(headers.is_empty());
                json!({"error": "CookieError", "message": error.to_string()})
            }
        };
        let wanted: Value = match (case.get("headers"), case["error"].as_str()) {
            (Some(headers), _) => json!({"headers": headers}),
            (None, Some("UnicodeEncodeError")) => json!({"error": "UnicodeEncodeError"}),
            (None, _) => json!({"error": case["error"], "message": case["message"]}),
        };
        if actual != wanted {
            failures.push(format!("{case}\n  rust: {actual}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_control_character_is_refused_instead_of_written() {
    let mut headers: HeaderMap = HeaderMap::new();
    let error: CookieError = set_cookie(
        &mut headers,
        "n",
        "v",
        &SetCookieOptions {
            path: "/a\nb".to_owned(),
            ..SetCookieOptions::default()
        },
    )
    .expect_err("refused");
    assert!(matches!(error, CookieError::InvalidHeaderValue(_)));
    assert!(headers.is_empty());
}
