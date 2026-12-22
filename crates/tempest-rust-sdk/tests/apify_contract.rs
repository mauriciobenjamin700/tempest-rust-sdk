//! Contract tests: the Apify integration matches Python v1.0.0.
//!
//! `tests/fixtures/apify.json` is recorded by
//! `scripts/python_apify_fixtures.py` against a scripted transport. Here the
//! same replies come from a local server, and the requests it receives must
//! be the ones Python sent.

#![cfg(all(feature = "http", feature = "api"))]

#[path = "http/fake_http.rs"]
mod fake_http;
mod integrations_support;
mod ports;

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};

use fake_http::FakeHttp;
use integrations_support::{ScriptedServer, envelope, list, text};
use ports::closed_port;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::exceptions::{ApifyRequestException, AppException, default_message_catalog};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientConfigError};
use tempest_rust_sdk::integrations::scraping::apify::{
    APIFY_BASE_URL, ApifyClient, ApifyClientProtocol, ApifyError, ApifyFuture,
    ApifyHttpClientOptions, ApifyItem, DEFAULT_INSTAGRAM_POST_ACTOR_ID,
    DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID, INSTAGRAM_RESERVED_PATHS, InstagramApifyScraper,
    InstagramApifyScraperOptions, ScrapeProfilePostsOptions, apify_http_client,
    extract_instagram_username, instagram_profile_url, normalize_actor_id,
};
use tempest_rust_sdk::retry::RetryPolicy;

const FIXTURES: &str = include_str!("fixtures/apify.json");
const HEADERS: [&str; 3] = ["authorization", "accept", "content-type"];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn policy(max_attempts: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts: NonZeroU32::new(max_attempts).expect("positive"),
        backoff_initial_seconds: 0.0,
        retry_on_read_timeout: false,
        ..RetryPolicy::default()
    }
}

fn client(url: &str, options: ApifyHttpClientOptions) -> ApifyClient {
    let http: HttpClient = apify_http_client(
        &format!(" {} ", text(&fixtures()["token"])),
        ApifyHttpClientOptions {
            base_url: format!(" {url}/v2/ "),
            ..options
        },
    )
    .expect("client");
    ApifyClient::new(http)
}

/// What a call answered, as the recorder writes it.
fn outcome(answered: Result<Value, ApifyError>) -> (&'static str, Value) {
    match answered {
        Ok(value) => ("ok", value),
        Err(ApifyError::Invalid(message)) => ("error", json!(message)),
        Err(error) => ("exception", envelope(&AppError::from(error))),
    }
}

async fn answer(client: ApifyClient, case: &Value) -> Result<Value, ApifyError> {
    let call: &str = text(&case["call"]);
    if call == "run" {
        let input: &Map<String, Value> = case["input"].as_object().expect("input");
        let items: Vec<ApifyItem> = client
            .run_actor_sync_items(text(&case["actor_id"]), input, case["timeout"].as_f64())
            .await?;
        return Ok(json!(items));
    }
    let scraper: InstagramApifyScraper =
        InstagramApifyScraper::new(Arc::new(client), &InstagramApifyScraperOptions::default())?;
    let username: &str = text(&case["username"]);
    if call == "profile" {
        return Ok(json!(scraper.validate_profile(username).await?));
    }
    let options: ScrapeProfilePostsOptions =
        case["max_posts"]
            .as_u64()
            .map_or_else(ScrapeProfilePostsOptions::default, |max_posts| {
                ScrapeProfilePostsOptions {
                    max_posts: u32::try_from(max_posts).expect("u32"),
                }
            });
    Ok(json!(
        scraper.scrape_profile_posts(username, options).await?
    ))
}

#[test]
fn constants_match_python() {
    let constants: Value = fixtures()["constants"].clone();
    let options: ApifyHttpClientOptions = ApifyHttpClientOptions::default();
    assert_eq!(
        constants,
        json!({
            "APIFY_BASE_URL": APIFY_BASE_URL,
            "DEFAULT_INSTAGRAM_POST_ACTOR_ID": DEFAULT_INSTAGRAM_POST_ACTOR_ID,
            "DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID": DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID,
            "INSTAGRAM_RESERVED_PATHS": INSTAGRAM_RESERVED_PATHS.to_vec(),
            "base_url": options.base_url,
            "timeout": options.timeout,
            "max_posts": ScrapeProfilePostsOptions::default().max_posts,
        })
    );
}

#[test]
fn exceptions_match_python() {
    let fixture: Value = fixtures()["exceptions"].clone();
    assert_eq!(
        fixture["example"],
        Value::Object(ApifyRequestException::details_example())
    );
    for case in list(&fixture["shapes"]) {
        let owned = |name: &str| case[0][name].as_str().map(str::to_owned);
        let error: ApifyRequestException = ApifyRequestException {
            upstream_status: case[0]["upstream_status"]
                .as_u64()
                .map(|status| u16::try_from(status).expect("status")),
            actor_id: owned("actor_id"),
            upstream_detail: owned("detail"),
            message: owned("message"),
        };
        assert_eq!(envelope(&error.into()), case[1]);
    }
    for (locale, message) in fixture["translations"].as_object().expect("locales") {
        let translated: Option<String> =
            default_message_catalog().resolve(ApifyRequestException::CODE, locale, None);
        assert_eq!(translated.as_deref(), message.as_str());
    }
}

#[test]
fn actor_ids_match_python() {
    for case in list(&fixtures()["actors"]) {
        let (key, value): (&str, Value) =
            outcome(normalize_actor_id(text(&case[0])).map(Value::from));
        assert_eq!(json!({ key: value }), case[1], "{}", case[0]);
    }
}

#[test]
fn factory_refusals_match_python() {
    let fixture: Value = fixtures()["factory"].clone();
    for case in list(&fixture["refused"]) {
        let defaults: ApifyHttpClientOptions = ApifyHttpClientOptions::default();
        let refused: HttpClientConfigError = apify_http_client(
            text(&case[0]["api_token"]),
            ApifyHttpClientOptions {
                base_url: case[0]["base_url"]
                    .as_str()
                    .map_or(defaults.base_url, str::to_owned),
                timeout: case[0]["timeout"].as_f64().unwrap_or(defaults.timeout),
                retry_policy: None,
            },
        )
        .expect_err("refused");
        assert_eq!(refused.0, text(&case[1]));
    }
    let refused: HttpClientConfigError =
        apify_http_client("secret\nvalue", ApifyHttpClientOptions::default()).expect_err("header");
    assert!(!refused.0.contains("secret"));
}

#[test]
fn usernames_match_python() {
    let fixture: Value = fixtures();
    for case in list(&fixture["usernames"]) {
        let given: &str = text(&case["text"]);
        let found: Option<String> = extract_instagram_username(given);
        if case.get("raises").is_some() {
            assert_eq!(found, None, "{given:?}");
            continue;
        }
        assert_eq!(json!(found), case["username"], "{given:?}");
        let (key, value): (&str, Value) = outcome(instagram_profile_url(given).map(Value::from));
        assert_eq!(json!({ key: value }), case["url"], "{given:?}");
    }
}

#[test]
fn a_host_that_only_ends_like_instagram_is_another_site() {
    let fixture: Value = fixtures();
    assert_eq!(list(&fixture["lookalikes"]).len(), 5);
    for case in list(&fixture["lookalikes"]) {
        assert_eq!(case["username"], "loja");
        assert_eq!(extract_instagram_username(text(&case["text"])), None);
    }
}

#[tokio::test]
async fn calls_match_python() {
    for (index, case) in list(&fixtures()["calls"]).iter().enumerate() {
        if case["replies"][0]["drop"] == true {
            continue;
        }
        let server: ScriptedServer = ScriptedServer::start(list(&case["replies"]), &HEADERS).await;
        let client: ApifyClient = client(
            &server.url,
            ApifyHttpClientOptions {
                retry_policy: Some(policy(3)),
                ..ApifyHttpClientOptions::default()
            },
        );
        let (key, value): (&str, Value) = outcome(answer(client, case).await);
        assert_eq!(server.sent(), case["sent"], "{index}: {}", case["call"]);
        assert_eq!(Some(&value), case.get(key), "{index}: {}", case["call"]);
    }
}

async fn failure(client: ApifyClient, timeout: Option<f64>) -> ApifyRequestException {
    match client
        .run_actor_sync_items("apify/x", &Map::new(), timeout)
        .await
        .expect_err("refused")
    {
        ApifyError::Request(error) => error,
        other @ ApifyError::Invalid(_) => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn transport_failures_are_named_as_in_python() {
    let path: &str = "/v2/acts/apify~x/run-sync-get-dataset-items";
    let server: FakeHttp =
        FakeHttp::start(&json!({path: [{"close": true}, {"status": 200, "delay": 2.0}]})).await;
    let url: String = format!("http://127.0.0.1:{}", server.port);
    let dropped: ApifyRequestException =
        failure(client(&url, ApifyHttpClientOptions::default()), None).await;
    let fixture: Value = fixtures();
    let recorded: &Value = list(&fixture["calls"])
        .iter()
        .find(|case| case["replies"][0]["drop"] == true)
        .expect("the dropped connection");
    assert_eq!(envelope(&dropped.into()), recorded["exception"]);

    let late: ApifyRequestException =
        failure(client(&url, ApifyHttpClientOptions::default()), Some(0.05)).await;
    assert_eq!(late.upstream_detail.as_deref(), Some("ReadTimeout"));
    assert_eq!(
        server.requests()[path].as_array().map(Vec::len),
        Some(2),
        "a read timeout starts no second run"
    );

    let refused: ApifyRequestException = failure(
        client(
            &format!("http://127.0.0.1:{}", closed_port()),
            ApifyHttpClientOptions {
                retry_policy: Some(policy(1)),
                ..ApifyHttpClientOptions::default()
            },
        ),
        None,
    )
    .await;
    assert_eq!(refused.upstream_detail.as_deref(), Some("ConnectError"));
    assert_eq!(refused.upstream_status, None);
}

/// Answers one fixed dataset and keeps the calls.
#[derive(Default)]
struct Scripted {
    calls: Mutex<Vec<(String, Value)>>,
}

impl ApifyClientProtocol for Scripted {
    fn run_actor_sync_items<'a>(
        &'a self,
        actor_id: &'a str,
        run_input: &'a Map<String, Value>,
        _timeout: Option<f64>,
    ) -> ApifyFuture<'a> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((actor_id.to_owned(), json!(run_input)));
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[tokio::test]
async fn the_scraper_runs_the_chosen_actors_on_any_client() {
    let double: Arc<Scripted> = Arc::default();
    let scraper: InstagramApifyScraper = InstagramApifyScraper::new(
        Arc::clone(&double) as Arc<dyn ApifyClientProtocol>,
        &InstagramApifyScraperOptions {
            post_actor_id: "me/posts".to_owned(),
            profile_actor_id: "me~profiles".to_owned(),
        },
    )
    .expect("actors");
    assert_eq!(
        (scraper.post_actor_id(), scraper.profile_actor_id()),
        ("me~posts", "me~profiles")
    );
    assert!(!scraper.validate_profile("@Loja").await.expect("ok").exists);
    let calls = double.calls.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(
        *calls,
        [("me~profiles".to_owned(), json!({"usernames": ["loja"]}))]
    );
    drop(calls);

    let refused: ApifyError = InstagramApifyScraper::new(
        double,
        &InstagramApifyScraperOptions {
            post_actor_id: "a b".to_owned(),
            ..InstagramApifyScraperOptions::default()
        },
    )
    .expect_err("malformed actor");
    assert_eq!(
        AppError::from(refused),
        AppError::default(),
        "a refused argument is a 500 that says nothing"
    );
}

#[cfg(feature = "settings")]
#[test]
fn settings_feed_the_client() {
    use tempest_rust_sdk::settings::{ApifySettings, BaseAppSettings, SettingsSources};

    let settings: ApifySettings = ApifySettings::load_from(
        SettingsSources::new()
            .with_env("APIFY_API_TOKEN", "t")
            .with_env("APIFY_BASE_URL", "http://proxy.local/v2")
            .with_env("APIFY_TIMEOUT", "7"),
    )
    .expect("settings");
    let kwargs = settings.apify_http_kwargs();
    let options: ApifyHttpClientOptions = (&kwargs).into();
    assert_eq!(options.base_url, "http://proxy.local/v2");
    assert!((options.timeout - 7.0).abs() < f64::EPSILON);
    apify_http_client(&kwargs.api_token, options).expect("client");
}
