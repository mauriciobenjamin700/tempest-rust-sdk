//! Contract tests: TOTP and opaque tokens behave as the Python SDK.
//!
//! `tests/fixtures/totp.json` is recorded by `scripts/python_totp_fixtures.py`
//! with `time.time` frozen per case.
#![cfg(feature = "mfa")]

use serde_json::{Value, json};
use tempest_rust_sdk::auth::{
    DEFAULT_OPAQUE_TOKEN_BYTES, TOTP_SECRET_LENGTH, TotpError, TotpHelper, TotpVerifyOptions,
    generate_opaque_token, hash_opaque_token, verify_opaque_token,
};

const FIXTURES: &str = include_str!("fixtures/totp.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

/// Codes that are digits for Python's `str.isdigit` but not ASCII: Python
/// passes them to `hmac.compare_digest`, which raises `TypeError` (a 500).
/// Rust answers `None` (D11).
fn is_non_ascii_digit_case(case: &Value) -> bool {
    case["error_type"] == "TypeError"
}

#[test]
fn provisioning_uris_match_pyotp() {
    for case in fixtures()["uris"].as_array().expect("uris") {
        let helper: TotpHelper = TotpHelper::new(case["issuer"].as_str().expect("issuer"));
        assert_eq!(
            helper.provisioning_uri(
                case["secret"].as_str().expect("secret"),
                case["account_name"].as_str().expect("account"),
            ),
            case["expected"].as_str().expect("expected"),
        );
    }
}

#[test]
fn matching_step_matches_pyotp() {
    let fixtures: Value = fixtures();
    let cases: &Vec<Value> = fixtures["matching"].as_array().expect("cases");
    let mut failures: Vec<String> = Vec::new();
    for case in cases {
        let now: i64 = case["now"].as_i64().expect("now");
        let helper: TotpHelper = TotpHelper::new("Tempest").with_clock(move || now);
        let options: TotpVerifyOptions = TotpVerifyOptions {
            window: case["window"].as_i64().expect("window"),
        };
        let secret: &str = case["secret"].as_str().expect("secret");
        let code: &str = case["code"].as_str().expect("code");
        let actual: Value = match helper.matching_step(secret, code, options) {
            Ok(step) => json!({"step": step}),
            Err(error) => json!({"error": error.to_string()}),
        };
        let expected: Value = if is_non_ascii_digit_case(case) {
            json!({"step": null})
        } else if let Some(error) = case.get("error") {
            json!({"error": error})
        } else {
            json!({"step": case["step"]})
        };
        if actual != expected {
            failures.push(format!("{case}\n  rust: {actual}"));
        }
        let verified: Result<bool, TotpError> = helper.verify(secret, code, options);
        assert_eq!(
            verified.ok(),
            actual.get("step").map(|step| !step.is_null()),
            "verify agrees with matching_step: {case}"
        );
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn deviation_non_ascii_digits_are_no_match() {
    let fixtures: Value = fixtures();
    let deviations: Vec<&Value> = fixtures["matching"]
        .as_array()
        .expect("cases")
        .iter()
        .filter(|case| is_non_ascii_digit_case(case))
        .collect();
    assert_eq!(deviations.len(), 2);
    let helper: TotpHelper = TotpHelper::new("Tempest").with_clock(|| 1_900_000_015);
    for case in deviations {
        assert_eq!(
            helper.matching_step(
                case["secret"].as_str().expect("secret"),
                case["code"].as_str().expect("code"),
                TotpVerifyOptions::default(),
            ),
            Ok(None)
        );
    }
}

#[test]
fn generated_secrets_are_base32_and_verify() {
    let helper: TotpHelper = TotpHelper::new("Tempest").with_clock(|| 59);
    let first: String = helper.generate_secret();
    assert_eq!(first.len(), TOTP_SECRET_LENGTH);
    assert!(
        first
            .bytes()
            .all(|byte| b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".contains(&byte))
    );
    assert_ne!(first, helper.generate_secret());
    assert_eq!(
        helper.verify(&first, "abcdef", TotpVerifyOptions::default()),
        Ok(false)
    );
}

#[test]
fn opaque_tokens_match_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["opaque"]["hash"].as_array().expect("hash") {
        assert_eq!(
            hash_opaque_token(case["plaintext"].as_str().expect("plaintext")),
            case["expected"].as_str().expect("expected")
        );
    }
    for case in fixtures["opaque"]["verify"].as_array().expect("verify") {
        assert_eq!(
            verify_opaque_token(
                case["plaintext"].as_str().expect("plaintext"),
                case["token_hash"].as_str().expect("hash"),
            ),
            case["expected"].as_bool().expect("expected"),
            "{case}"
        );
    }
}

#[test]
fn generated_opaque_tokens_are_url_safe_and_verify() {
    let (plaintext, token_hash) = generate_opaque_token(DEFAULT_OPAQUE_TOKEN_BYTES);
    assert_eq!(plaintext.len(), 43);
    assert!(
        plaintext
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    );
    assert_eq!(token_hash, hash_opaque_token(&plaintext));
    assert!(verify_opaque_token(&plaintext, &token_hash));
    assert_eq!(generate_opaque_token(0).0, "");
    assert_eq!(generate_opaque_token(1).0.len(), 2);
}
