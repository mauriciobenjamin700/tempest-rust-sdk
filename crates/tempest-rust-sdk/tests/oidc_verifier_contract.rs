//! Contract tests: `OidcTokenVerifier` refuses and accepts as Python's
//! `OIDCTokenVerifier`, and `OidcProvider` uses it as Python's
//! `OIDCProvider(token_verifier=...)`.
//!
//! `tests/fixtures/oidc_verifier.json` is recorded by
//! `scripts/python_oidc_verifier_fixtures.py`: the JWK Set replies of a
//! fake realm (`FakeHttp`), the tokens, and per verification the claims or
//! the refusal plus how many times the set was fetched, on a fake
//! monotonic clock.

#![cfg(feature = "oidc")]

#[path = "http/fake_http.rs"]
mod fake_http;
mod ports;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use serde_json::{Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::Clock;
use tempest_rust_sdk::api::oauth::{
    OAuthAudienceVerifier, OAuthClient, OAuthClientOptions, OAuthTokens, OAuthUser, OidcProvider,
    OidcProviderOptions, OidcTokenVerifier, OidcTokenVerifierOptions,
};

use fake_http::FakeHttp;
use ports::closed_port;

const FIXTURES: &str = include_str!("fixtures/oidc_verifier.json");

static FIXTURE: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(FIXTURES).expect("valid JSON"));

const START: f64 = 1000.0;

struct FakeClock(AtomicU64);

impl FakeClock {
    fn start() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(START.to_bits())))
    }

    fn advance(&self, seconds: f64) {
        let now: f64 = f64::from_bits(self.0.load(Ordering::SeqCst));
        self.0.store((now + seconds).to_bits(), Ordering::SeqCst);
    }

    fn clock(self: &Arc<Self>) -> Clock {
        let reading: Arc<Self> = Arc::clone(self);
        Arc::new(move || f64::from_bits(reading.0.load(Ordering::SeqCst)))
    }
}

fn issuer() -> &'static str {
    FIXTURE["issuer"].as_str().expect("issuer")
}

fn token(name: &Value) -> &'static str {
    FIXTURE["tokens"][name.as_str().expect("name")]
        .as_str()
        .expect("token")
}

fn options(spec: &Value) -> OidcTokenVerifierOptions {
    let defaults: OidcTokenVerifierOptions = OidcTokenVerifierOptions::default();
    let strings = |name: &str| {
        spec.get(name).and_then(Value::as_array).map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("text").to_owned())
                .collect::<Vec<String>>()
        })
    };
    let number =
        |name: &str, default: f64| spec.get(name).and_then(Value::as_f64).unwrap_or(default);
    OidcTokenVerifierOptions {
        algorithms: strings("algorithms").unwrap_or(defaults.algorithms),
        required_claims: strings("required_claims").unwrap_or(defaults.required_claims),
        leeway: number("leeway", defaults.leeway),
        lifespan: number("lifespan", defaults.lifespan),
        min_refresh_interval: number("min_refresh_interval", defaults.min_refresh_interval),
        http_client: None,
    }
}

fn refusal(error: &AppError) -> Value {
    json!({
        "status": error.status_code,
        "code": error.code,
        "message": error.message,
        "details": Value::Object(error.details.clone().into_iter().collect()),
    })
}

fn outcome<T: Into<Value>>(result: Result<T, AppError>) -> Value {
    match result {
        Ok(value) => json!({"value": value.into()}),
        Err(error) => json!({"error": refusal(&error)}),
    }
}

fn fetches(server: &FakeHttp) -> usize {
    server.requests()["/jwks"].as_array().map_or(0, Vec::len)
}

#[tokio::test]
async fn every_scenario_answers_as_python() {
    let scenarios: &Vec<Value> = FIXTURE["scenarios"].as_array().expect("scenarios");
    assert_eq!(scenarios.len(), 20);
    for scenario in scenarios {
        let server: FakeHttp = FakeHttp::start(&json!({"/jwks": scenario["jwks"]})).await;
        let port: u16 = if scenario.get("url").is_some() {
            closed_port()
        } else {
            server.port
        };
        let clock: Arc<FakeClock> = FakeClock::start();
        let verifier: OidcTokenVerifier = OidcTokenVerifier::new(
            issuer(),
            format!("http://127.0.0.1:{port}/jwks"),
            options(&scenario["options"]),
        )
        .expect("valid options")
        .with_clock(clock.clock());
        let mut results: Vec<Value> = Vec::new();
        for step in scenario["steps"].as_array().expect("steps") {
            if let Some(seconds) = step.get("advance").and_then(Value::as_f64) {
                clock.advance(seconds);
                continue;
            }
            let audiences: Vec<&str> = step["audiences"]
                .as_array()
                .expect("audiences")
                .iter()
                .map(|audience| audience.as_str().expect("text"))
                .collect();
            let before: usize = fetches(&server);
            let mut result: Value =
                outcome(verifier.verify(token(&step["token"]), &audiences).await);
            result["fetches"] = json!(fetches(&server) - before);
            results.push(result);
        }
        assert_eq!(json!(results), scenario["results"], "{}", scenario["name"]);
    }
}

#[test]
fn every_config_error_matches_python() {
    let errors: &Vec<Value> = FIXTURE["config_errors"].as_array().expect("errors");
    assert_eq!(errors.len(), 5);
    for case in errors {
        let error = OidcTokenVerifier::new(
            issuer(),
            "http://127.0.0.1:1/jwks",
            options(&case["options"]),
        )
        .expect_err("invalid");
        assert_eq!(json!(error.0), case["message"], "{case}");
    }
}

#[test]
fn an_algorithm_this_crate_cannot_verify_is_refused_up_front() {
    let error = OidcTokenVerifier::new(
        issuer(),
        "http://127.0.0.1:1/jwks",
        OidcTokenVerifierOptions {
            algorithms: vec!["RS256".to_owned(), "ES384".to_owned()],
            ..OidcTokenVerifierOptions::default()
        },
    )
    .expect_err("unsupported");
    assert!(
        error.0.starts_with("unsupported algorithm \"ES384\""),
        "{}",
        error.0
    );
}

fn user(user: OAuthUser) -> Value {
    json!({
        "provider": user.provider,
        "subject": user.subject,
        "email": user.email,
        "email_verified": user.email_verified,
        "name": user.name,
        "picture": user.picture,
        "raw": Value::Object(user.raw),
    })
}

#[tokio::test]
async fn the_provider_reads_the_verified_claims() {
    let fixture: &Value = &FIXTURE["provider"];
    let jwks: &Value = &FIXTURE["scenarios"][0]["jwks"][0];
    let server: FakeHttp = FakeHttp::start(&json!({"/jwks": [jwks]})).await;
    let verifier: OidcTokenVerifier = OidcTokenVerifier::new(
        issuer(),
        format!("http://127.0.0.1:{}/jwks", server.port),
        OidcTokenVerifierOptions::default(),
    )
    .expect("valid");
    let provider: OidcProvider = OidcProvider::new(OidcProviderOptions {
        client: OAuthClientOptions {
            client_id: "web".to_owned(),
            client_secret: "s".to_owned(),
            redirect_uri: "https://app.example.com/callback".to_owned(),
            extra_audiences: vec!["mobile".to_owned()],
            ..OAuthClientOptions::default()
        },
        authorize_url: "https://idp.example.com/authorize".to_owned(),
        token_url: "https://idp.example.com/token".to_owned(),
        provider_name: Some("oidc:main".to_owned()),
        token_verifier: Some(Arc::new(verifier)),
        ..OidcProviderOptions::default()
    })
    .expect("valid");
    let mut results: Vec<Value> = Vec::new();
    for step in fixture["steps"].as_array().expect("steps") {
        let tokens: OAuthTokens = OAuthTokens {
            access_token: token(&step["token"]).to_owned(),
            token_type: "Bearer".to_owned(),
            ..OAuthTokens::default()
        };
        results.push(if step["call"] == "verify_token_audience" {
            outcome(
                provider
                    .verify_token_audience(&tokens)
                    .await
                    .map(|()| Value::Null),
            )
        } else {
            outcome(provider.fetch_user(&tokens).await.map(user))
        });
    }
    assert_eq!(json!(results), fixture["results"]);
    assert_eq!(json!(fetches(&server)), fixture["fetches"]);
}
