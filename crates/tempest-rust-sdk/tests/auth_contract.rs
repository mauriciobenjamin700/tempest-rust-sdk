//! Contract tests: password policy, bcrypt and JWTs behave as the Python SDK.
//!
//! `tests/fixtures/auth.json` is recorded by `scripts/python_auth_fixtures.py`.
#![cfg(feature = "auth")]

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::auth::{
    JwtAlgorithm, JwtOptions, JwtUtils, PasswordPolicy, PasswordUtils, TokenError,
    check_password_policy, generate_password,
};
use tempest_rust_sdk::{AppError, exceptions::AppException};

const FIXTURES: &str = include_str!("fixtures/auth.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn policy_of(value: &Value) -> PasswordPolicy {
    PasswordPolicy {
        min_length: usize::try_from(value["min_length"].as_u64().expect("min")).expect("fits"),
        max_bytes: usize::try_from(value["max_bytes"].as_u64().expect("max")).expect("fits"),
        require_complexity: value["require_complexity"].as_bool().expect("flag"),
    }
}

/// Passwords where Rust's Unicode classes differ from Python's: `½` is
/// numeric for Rust (`char::is_numeric`) but not a digit for Python
/// (`str.isdigit`).
const CLASS_DEVIATIONS: [&str; 1] = ["Abcdefg½!"];

#[test]
fn the_policy_matches_python() {
    let fixtures: Value = fixtures();
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["policy"].as_array().expect("cases") {
        let password: &str = case["password"].as_str().expect("password");
        let actual: Value = check_password_policy(password, &policy_of(&case["policy"]))
            .map_or(Value::Null, |violation| {
                json!({"message": violation.message, "details": violation.details, "code": violation.code.as_str()})
            });
        if CLASS_DEVIATIONS.contains(&password) {
            assert!(actual.is_null(), "D11: Rust counts ½ as a digit");
            assert!(!case["violation"].is_null());
            continue;
        }
        if actual != case["violation"] {
            failures.push(format!(
                "{password:?}: rust {actual} python {}",
                case["violation"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn rust_verifies_python_hashes_as_python() {
    let fixtures: Value = fixtures();
    for case in fixtures["bcrypt"]["verify"].as_array().expect("cases") {
        let utils = PasswordUtils::new(4, case["truncate"].as_bool().expect("truncate"));
        let candidate: &str = case["candidate"].as_str().expect("candidate");
        assert_eq!(
            utils.verify(candidate, case["hash"].as_str().expect("hash")),
            case["expected"].as_bool().expect("expected"),
            "{case}"
        );
    }
}

#[test]
fn rust_hashes_with_the_2b_prefix_and_refuses_past_72_bytes() {
    let utils = PasswordUtils::new(4, true);
    let hashed: String = utils.hash(&"é".repeat(36)).expect("72 bytes is allowed");
    assert!(hashed.starts_with("$2b$04$"));
    assert!(utils.verify(&"é".repeat(36), &hashed));
    let violation = utils
        .hash(&"a".repeat(73))
        .expect_err("D11: Python raises ValueError");
    assert_eq!(violation.code.as_str(), "PASSWORD_TOO_LONG");
    let error: AppError = violation.into();
    assert_eq!(
        (error.status_code, error.code.as_str()),
        (422, "VALIDATION_ERROR")
    );
    assert_eq!(error.message_key.as_deref(), Some("PASSWORD_TOO_LONG"));
    assert!(!utils.dummy_verify("anything"));
}

#[test]
fn generated_passwords_pass_their_policy() {
    for policy in [
        PasswordPolicy {
            require_complexity: true,
            ..PasswordPolicy::default()
        },
        PasswordPolicy {
            min_length: 40,
            require_complexity: true,
            ..PasswordPolicy::default()
        },
        PasswordPolicy {
            min_length: 2,
            max_bytes: 3,
            require_complexity: false,
        },
        PasswordPolicy {
            min_length: 8,
            max_bytes: 10,
            require_complexity: true,
        },
    ] {
        let password: String = generate_password(&policy).expect("satisfiable");
        let expected: usize = policy
            .min_length
            .max(if policy.require_complexity { 8 } else { 0 })
            .max(24)
            .min(policy.max_bytes);
        assert_eq!(password.len(), expected);
        assert!(
            check_password_policy(&password, &policy).is_none(),
            "{password}"
        );
    }
    let error = generate_password(&PasswordPolicy {
        max_bytes: 7,
        require_complexity: true,
        ..PasswordPolicy::default()
    })
    .expect_err("unsatisfiable");
    assert_eq!(
        error.to_string(),
        "password policy is unsatisfiable: max_bytes=7 is below the effective minimum length of 8"
    );
}

fn tokens(secret: &str, algorithm: &str, issuer: Option<&str>) -> JwtUtils {
    JwtUtils::new(
        secret,
        JwtOptions {
            algorithm: algorithm.parse::<JwtAlgorithm>().expect("algorithm"),
            issuer: issuer.map(str::to_owned),
            ..JwtOptions::default()
        },
    )
}

#[test]
fn tokens_are_the_python_bytes() {
    let fixtures: Value = fixtures();
    let secret: &str = fixtures["secret"].as_str().expect("secret");
    let now: DateTime<Utc> =
        DateTime::from_timestamp(fixtures["now"].as_i64().expect("now"), 0).expect("instant");
    for case in fixtures["encode"].as_array().expect("cases") {
        let utils = tokens(
            secret,
            case["algorithm"].as_str().expect("algorithm"),
            case["issuer"].as_str(),
        );
        let ttl: Option<TimeDelta> = case["ttl_seconds"].as_i64().map(TimeDelta::seconds);
        let payload: &Map<String, Value> = case["payload"].as_object().expect("payload");
        let token: String = utils.encode_at(payload, ttl, now);
        if ttl == Some(TimeDelta::zero()) {
            assert_ne!(
                token, case["token"],
                "D11: Python's `ttl or default` turns 0 into 1 h"
            );
            assert_eq!(utils.decode_at(&token, now), Err(TokenError::Expired));
            assert_eq!(
                utils.decode_at(&token, now - TimeDelta::seconds(1)),
                Err(TokenError::Invalid),
                "iat is in the future a second earlier"
            );
            continue;
        }
        assert_eq!(token, case["token"], "{case}");
    }
}

#[test]
fn decoding_follows_pyjwt() {
    let fixtures: Value = fixtures();
    let secret: &str = fixtures["secret"].as_str().expect("secret");
    let mut failures: Vec<String> = Vec::new();
    for case in fixtures["decode"].as_array().expect("cases") {
        let utils = tokens(
            secret,
            case["algorithm"].as_str().expect("algorithm"),
            case["issuer"].as_str(),
        );
        let actual: Value = match utils.decode(case["token"].as_str().expect("token")) {
            Ok(claims) => json!({"ok": claims}),
            Err(TokenError::Expired) => json!({"error": "TOKEN_EXPIRED"}),
            Err(TokenError::Invalid) => json!({"error": "INVALID_TOKEN"}),
        };
        let expected: Value = case
            .get("ok")
            .map_or_else(|| json!({"error": case["error"]}), |ok| json!({"ok": ok}));
        if actual != expected {
            failures.push(format!("{}: rust {actual} python {expected}", case["name"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn token_errors_are_the_401_envelopes() {
    let expired: AppError = TokenError::Expired.into();
    let invalid: AppError = TokenError::Invalid.into();
    assert_eq!(
        expired.envelope(),
        r#"{"detail":"Token expired","code":"TOKEN_EXPIRED","details":{}}"#
    );
    assert_eq!(
        (invalid.status_code, invalid.code.as_str()),
        (401, "INVALID_TOKEN")
    );
    assert_eq!(
        <tempest_rust_sdk::InvalidTokenException as AppException>::SUMMARY,
        "Raised when a JWT fails signature or claim validation."
    );
}

#[test]
fn exp_equal_to_now_is_expired() {
    let utils = tokens("k", "HS256", None);
    let now: DateTime<Utc> = DateTime::from_timestamp(2_000_000_000, 0).expect("instant");
    let token: String = utils.encode_at(&Map::new(), Some(TimeDelta::seconds(10)), now);
    let at = |seconds: i64| utils.decode_at(&token, now + TimeDelta::seconds(seconds));
    assert!(at(9).is_ok());
    assert_eq!(at(10), Err(TokenError::Expired));
}
