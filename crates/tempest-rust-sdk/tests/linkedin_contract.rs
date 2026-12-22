//! Contract tests: the LinkedIn integration matches Python v1.0.0.
//!
//! `tests/fixtures/linkedin.json` is recorded by
//! `scripts/python_linkedin_fixtures.py` against a scripted transport. Here
//! the same replies come from a local server, and the requests it receives
//! must be the ones Python sent.

#![cfg(all(feature = "http", feature = "api"))]

#[path = "http/fake_http.rs"]
mod fake_http;
mod integrations_support;
mod ports;

use std::num::NonZeroU32;

use integrations_support::{ScriptedServer, envelope, list, text};
use ports::closed_port;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::exceptions::{
    AppException, LinkedInApiException, LinkedInForbiddenException, LinkedInRateLimitException,
    LinkedInUnauthorizedException, default_message_catalog,
};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientConfigError};
use tempest_rust_sdk::integrations::social::linkedin::{
    AuthorizationUrlOptions, LINKEDIN_API_VERSION, LINKEDIN_AUTH_URL, LINKEDIN_BASE_URL,
    LINKEDIN_ORGANIZATION_SCOPES, LINKEDIN_PERSONAL_SCOPES, LINKEDIN_RESTLI_ID_HEADER,
    LINKEDIN_RESTLI_PROTOCOL_HEADER, LINKEDIN_RESTLI_PROTOCOL_VERSION, LINKEDIN_TOKEN_URL,
    LINKEDIN_USERINFO_PATH, LINKEDIN_VERSION_HEADER, LinkedInArticleContentSchema, LinkedInClient,
    LinkedInClientOptions, LinkedInError, LinkedInFeedDistributionEnum, LinkedInHttpClientOptions,
    LinkedInLifecycleStateEnum, LinkedInMediaUploadSchema, LinkedInOAuthClient,
    LinkedInOAuthClientOptions, LinkedInPostContent, LinkedInPostCreateSchema,
    LinkedInPostResultSchema, LinkedInTokenSchema, LinkedInUserInfoSchema, LinkedInVisibilityEnum,
    PublishPostOptions, UploadImageOptions, linkedin_http_client, validate_linkedin_api_version,
};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::schemas::ValidateError;
use tempest_rust_sdk::schemas::input::{FromInput, parse_input};

const FIXTURES: &str = include_str!("fixtures/linkedin.json");
const HEADERS: [&str; 5] = [
    "authorization",
    "accept",
    "content-type",
    "linkedin-version",
    "x-restli-protocol-version",
];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn owned(case: &Value, name: &str) -> Option<String> {
    case[name].as_str().map(str::to_owned)
}

fn policy(case: &Value) -> RetryPolicy {
    let max_attempts: u64 = case["max_attempts"].as_u64().unwrap_or(3);
    RetryPolicy {
        max_attempts: NonZeroU32::new(u32::try_from(max_attempts).expect("u32")).expect("positive"),
        backoff_initial_seconds: 0.0,
        ..RetryPolicy::default()
    }
}

/// What a call answered, as the recorder writes it.
fn outcome(answered: Result<Value, LinkedInError>) -> (&'static str, Value) {
    match answered {
        Ok(value) => ("ok", value),
        Err(LinkedInError::Invalid(message)) => ("error", json!(message)),
        Err(error) => ("exception", envelope(&AppError::from(error))),
    }
}

fn posts(url: &str, case: &Value) -> LinkedInClient {
    let http: HttpClient = linkedin_http_client(
        &format!(" {} ", text(&fixtures()["token"])),
        LinkedInHttpClientOptions {
            base_url: format!(" {url}/ "),
            retry_policy: Some(policy(case)),
            ..LinkedInHttpClientOptions::default()
        },
    )
    .expect("client");
    LinkedInClient::new(
        http,
        LinkedInClientOptions {
            enabled: case["enabled"].as_bool().unwrap_or(true),
        },
    )
}

fn oauth(url: &str, case: &Value) -> LinkedInOAuthClient {
    LinkedInOAuthClient::new(LinkedInOAuthClientOptions {
        client_id: owned(case, "client_id").unwrap_or_else(|| " id ".to_owned()),
        client_secret: owned(case, "client_secret").unwrap_or_else(|| " s&cret ".to_owned()),
        token_url: format!(" {url}/oauth/v2/accessToken "),
        api_base_url: format!(" {url}/ "),
        retry_policy: Some(policy(case)),
        enabled: case["enabled"].as_bool().unwrap_or(true),
        ..LinkedInOAuthClientOptions::default()
    })
    .expect("client")
}

fn publish_options(given: &Value) -> PublishPostOptions {
    let defaults: PublishPostOptions = PublishPostOptions::default();
    let article: Option<LinkedInPostContent> = given.get("article").map(|article| {
        LinkedInPostContent::Article(LinkedInArticleContentSchema {
            source: owned(article, "source").expect("source"),
            title: owned(article, "title").expect("title"),
            description: owned(article, "description"),
            thumbnail: owned(article, "thumbnail"),
        })
    });
    let media: Option<LinkedInPostContent> =
        owned(given, "media_urn").map(|media_urn| LinkedInPostContent::Media {
            media_urn,
            alt_text: owned(given, "alt_text"),
        });
    PublishPostOptions {
        visibility: given["visibility"]
            .as_str()
            .and_then(LinkedInVisibilityEnum::from_value)
            .unwrap_or(defaults.visibility),
        distribution: given["distribution"]
            .as_str()
            .and_then(LinkedInFeedDistributionEnum::from_value)
            .unwrap_or(defaults.distribution),
        lifecycle_state: given["lifecycle_state"]
            .as_str()
            .and_then(LinkedInLifecycleStateEnum::from_value)
            .unwrap_or(defaults.lifecycle_state),
        content: article.or(media),
    }
}

async fn answer(url: &str, case: &Value) -> Result<Value, LinkedInError> {
    match text(&case["call"]) {
        "publish" => {
            let post: LinkedInPostResultSchema = posts(url, case)
                .publish_post(
                    text(&case["author"]),
                    text(&case["commentary"]),
                    publish_options(&case["options"]),
                )
                .await?;
            Ok(json!(post))
        }
        "upload" => {
            let defaults: UploadImageOptions = UploadImageOptions::default();
            let options: UploadImageOptions = UploadImageOptions {
                content_type: owned(case, "content_type").unwrap_or(defaults.content_type),
            };
            let data: Vec<u8> = text(&case["data"]).as_bytes().to_vec();
            let urn: String = posts(url, case)
                .upload_image(text(&case["owner"]), data, options)
                .await?;
            Ok(json!(urn))
        }
        "delete" => {
            posts(url, case).delete_post(text(&case["post"])).await?;
            Ok(Value::Null)
        }
        "exchange" => {
            let token: LinkedInTokenSchema = oauth(url, case)
                .exchange_code(text(&case["code"]), text(&case["redirect_uri"]))
                .await?;
            Ok(json!(token))
        }
        _ => {
            let member: LinkedInUserInfoSchema =
                oauth(url, case).get_userinfo(text(&case["token"])).await?;
            Ok(json!(member))
        }
    }
}

fn is_drop(case: &Value) -> bool {
    list(&case["replies"])
        .iter()
        .any(|reply| reply["drop"] == true)
}

#[test]
fn constants_match_python() {
    let fixture: Value = fixtures();
    assert_eq!(
        fixture["constants"],
        json!({
            "LINKEDIN_API_VERSION": LINKEDIN_API_VERSION,
            "LINKEDIN_AUTH_URL": LINKEDIN_AUTH_URL,
            "LINKEDIN_BASE_URL": LINKEDIN_BASE_URL,
            "LINKEDIN_ORGANIZATION_SCOPES": LINKEDIN_ORGANIZATION_SCOPES,
            "LINKEDIN_PERSONAL_SCOPES": LINKEDIN_PERSONAL_SCOPES,
            "LINKEDIN_RESTLI_ID_HEADER": LINKEDIN_RESTLI_ID_HEADER,
            "LINKEDIN_RESTLI_PROTOCOL_HEADER": LINKEDIN_RESTLI_PROTOCOL_HEADER,
            "LINKEDIN_RESTLI_PROTOCOL_VERSION": LINKEDIN_RESTLI_PROTOCOL_VERSION,
            "LINKEDIN_TOKEN_URL": LINKEDIN_TOKEN_URL,
            "LINKEDIN_USERINFO_PATH": LINKEDIN_USERINFO_PATH,
            "LINKEDIN_VERSION_HEADER": LINKEDIN_VERSION_HEADER,
        })
    );
    let http: LinkedInHttpClientOptions = LinkedInHttpClientOptions::default();
    let oauth: LinkedInOAuthClientOptions = LinkedInOAuthClientOptions::default();
    let publish: PublishPostOptions = PublishPostOptions::default();
    assert_eq!(
        fixture["defaults"],
        json!({
            "http": {
                "api_version": http.api_version,
                "base_url": http.base_url,
                "timeout": http.timeout,
            },
            "oauth": {
                "auth_url": oauth.auth_url,
                "token_url": oauth.token_url,
                "api_base_url": oauth.api_base_url,
                "timeout": oauth.timeout,
                "enabled": oauth.enabled,
            },
            "publish": {
                "visibility": publish.visibility,
                "distribution": publish.distribution,
                "lifecycle_state": publish.lifecycle_state,
            },
            "content_type": UploadImageOptions::default().content_type,
        })
    );
    assert_eq!(
        fixture["enums"],
        json!({
            "LinkedInVisibilityEnum": LinkedInVisibilityEnum::MEMBERS,
            "LinkedInFeedDistributionEnum": LinkedInFeedDistributionEnum::MEMBERS,
            "LinkedInLifecycleStateEnum": LinkedInLifecycleStateEnum::MEMBERS,
        })
    );
}

fn check_exception<E: AppException>(name: &str, build: impl Fn(&Value) -> E) {
    let fixture: Value = fixtures()["exceptions"][name].clone();
    assert_eq!(fixture["example"], Value::Object(E::details_example()));
    for case in list(&fixture["shapes"]) {
        assert_eq!(envelope(&build(&case[0]).into()), case[1], "{name}");
    }
    for (locale, message) in fixture["translations"].as_object().expect("locales") {
        let translated: Option<String> = default_message_catalog().resolve(E::CODE, locale, None);
        assert_eq!(translated.as_deref(), message.as_str());
    }
}

#[test]
fn exceptions_match_python() {
    check_exception("api", |case| LinkedInApiException {
        upstream_status: case["upstream_status"]
            .as_u64()
            .map(|status| u16::try_from(status).expect("status")),
        reason: owned(case, "reason"),
        service_error_code: case["service_error_code"].as_i64(),
        retry_after: case["retry_after"].as_f64(),
        message: owned(case, "message"),
    });
    check_exception("unauthorized", |case| LinkedInUnauthorizedException {
        reason: owned(case, "reason"),
        service_error_code: case["service_error_code"].as_i64(),
        message: owned(case, "message"),
    });
    check_exception("forbidden", |case| LinkedInForbiddenException {
        reason: owned(case, "reason"),
        service_error_code: case["service_error_code"].as_i64(),
        message: owned(case, "message"),
    });
    check_exception("rate_limit", |case| LinkedInRateLimitException {
        reason: owned(case, "reason"),
        service_error_code: case["service_error_code"].as_i64(),
        retry_after: case["retry_after"].as_f64(),
        message: owned(case, "message"),
    });
}

#[test]
fn api_versions_match_python() {
    for case in list(&fixtures()["versions"]) {
        let found: Value = match validate_linkedin_api_version(text(&case[0])) {
            Ok(version) => json!({ "ok": version }),
            Err(refused) => json!({ "error": refused.0 }),
        };
        assert_eq!(found, case[1], "{}", case[0]);
    }
    assert!(validate_linkedin_api_version("２０２５０５").is_err());
}

#[test]
fn factory_refusals_match_python() {
    for case in list(&fixtures()["factory"]) {
        let defaults: LinkedInHttpClientOptions = LinkedInHttpClientOptions::default();
        let refused: HttpClientConfigError = linkedin_http_client(
            text(&case[0]["access_token"]),
            LinkedInHttpClientOptions {
                api_version: owned(&case[0], "api_version").unwrap_or(defaults.api_version),
                base_url: owned(&case[0], "base_url").unwrap_or(defaults.base_url),
                timeout: case[0]["timeout"].as_f64().unwrap_or(defaults.timeout),
                retry_policy: None,
            },
        )
        .expect_err("refused");
        assert_eq!(refused.0, text(&case[1]));
    }
    for case in list(&fixtures()["oauth_factory"]) {
        let defaults: LinkedInOAuthClientOptions = LinkedInOAuthClientOptions::default();
        let refused: HttpClientConfigError = LinkedInOAuthClient::new(LinkedInOAuthClientOptions {
            auth_url: owned(&case[0], "auth_url").unwrap_or(defaults.auth_url),
            token_url: owned(&case[0], "token_url").unwrap_or(defaults.token_url),
            api_base_url: owned(&case[0], "api_base_url").unwrap_or(defaults.api_base_url),
            timeout: case[0]["timeout"].as_f64().unwrap_or(defaults.timeout),
            ..LinkedInOAuthClientOptions::default()
        })
        .expect_err("refused");
        assert_eq!(refused.0, text(&case[1]));
    }
    let refused: HttpClientConfigError =
        linkedin_http_client("secret\nvalue", LinkedInHttpClientOptions::default())
            .expect_err("header");
    assert!(!refused.0.contains("secret"));
}

#[test]
fn consent_urls_match_python() {
    for case in list(&fixtures()["authorization"]) {
        let given: &Value = &case[0];
        let client: LinkedInOAuthClient = LinkedInOAuthClient::new(LinkedInOAuthClientOptions {
            client_id: owned(given, "client_id").unwrap_or_else(|| " app id ".to_owned()),
            auth_url: owned(given, "auth_url").unwrap_or_else(|| LINKEDIN_AUTH_URL.to_owned()),
            enabled: given["enabled"].as_bool().unwrap_or(true),
            ..LinkedInOAuthClientOptions::default()
        })
        .expect("client");
        let mut options: AuthorizationUrlOptions = AuthorizationUrlOptions {
            redirect_uri: owned(given, "redirect_uri").expect("redirect_uri"),
            state: owned(given, "state").expect("state"),
            ..AuthorizationUrlOptions::default()
        };
        if let Some(scopes) = given.get("scopes") {
            options.scopes = list(scopes)
                .iter()
                .map(|scope| text(scope).to_owned())
                .collect();
        }
        let (key, value): (&str, Value) =
            outcome(client.authorization_url(&options).map(Value::from));
        assert_eq!(json!({ key: value }), case[1], "{given}");
    }
}

fn check_schema<T: FromInput>(name: &str, dump: impl Fn(&T) -> Value) {
    let fixture: Value = fixtures()["schemas"][name].clone();
    assert!(!list(&fixture).is_empty(), "{name}");
    for case in list(&fixture) {
        let found: Value = match parse_input::<T>(&case[0], &[]) {
            Ok(value) => dump(&value),
            Err(ValidateError::Fields(items)) => json!({
                "errors": items
                    .iter()
                    .map(|item| json!([item.error_type, item.loc, item.msg]))
                    .collect::<Vec<Value>>(),
            }),
            Err(ValidateError::App(error)) => panic!("{error}"),
        };
        assert_eq!(found, case[1], "{name}: {}", case[0]);
    }
}

#[test]
fn schemas_match_python() {
    check_schema(
        "article",
        |value: &LinkedInArticleContentSchema| json!({"dump": value, "payload": value.to_linkedin_payload()}),
    );
    check_schema(
        "post_create",
        |value: &LinkedInPostCreateSchema| json!({"dump": value, "payload": value.to_linkedin_payload()}),
    );
    check_schema(
        "media_upload",
        |value: &LinkedInMediaUploadSchema| json!({ "dump": value }),
    );
    check_schema(
        "post_result",
        |value: &LinkedInPostResultSchema| json!({ "dump": value }),
    );
    check_schema(
        "token",
        |value: &LinkedInTokenSchema| json!({ "dump": value }),
    );
    check_schema(
        "userinfo",
        |value: &LinkedInUserInfoSchema| json!({"dump": value, "person_urn": value.person_urn()}),
    );
}

#[tokio::test]
async fn calls_match_python() {
    for (index, case) in list(&fixtures()["calls"]).iter().enumerate() {
        if is_drop(case) || case["redirect"] == true {
            continue;
        }
        let server: ScriptedServer = ScriptedServer::start(list(&case["replies"]), &HEADERS).await;
        let (key, value): (&str, Value) = outcome(answer(&server.url, case).await);
        assert_eq!(server.sent(), case["sent"], "{index}: {}", case["call"]);
        assert_eq!(Some(&value), case.get(key), "{index}: {}", case["call"]);
    }
}

#[tokio::test]
async fn a_redirect_is_a_refusal_and_python_takes_it_as_done() {
    let fixture: Value = fixtures();
    let cases: Vec<&Value> = list(&fixture["calls"])
        .iter()
        .filter(|case| case["redirect"] == true)
        .collect();
    assert_eq!(cases.len(), 3);
    for case in cases {
        let call: &str = text(&case["call"]);
        assert_eq!(case.get("ok").is_some(), call != "publish", "{call}");
        let server: ScriptedServer = ScriptedServer::start(list(&case["replies"]), &HEADERS).await;
        let refused: LinkedInError = answer(&server.url, case).await.expect_err(call);
        assert_eq!(server.sent(), case["sent"], "{call}");
        let LinkedInError::Api(error) = refused else {
            panic!("{refused:?}");
        };
        assert!(matches!(error.upstream_status, Some(302 | 307)), "{call}");
        assert_eq!(error.reason.as_deref(), Some("upstream_error"));
    }
}

#[tokio::test]
async fn an_unreachable_linkedin_matches_python() {
    let fixture: Value = fixtures();
    let mut seen: usize = 0;
    for case in list(&fixture["calls"]).iter().filter(|case| is_drop(case)) {
        let gone: String = format!("http://127.0.0.1:{}", closed_port());
        let replies: &[Value] = list(&case["replies"]);
        let (_, value): (&str, Value) = if replies.len() == 1 {
            outcome(answer(&gone, case).await)
        } else {
            let mut upload: Value = replies[0].clone();
            upload["body"] = json!(text(&upload["body"]).replace("{server}", &gone));
            let server: ScriptedServer = ScriptedServer::start(&[upload], &HEADERS).await;
            outcome(answer(&server.url, case).await)
        };
        assert_eq!(Some(&value), case.get("exception"), "{}", case["call"]);
        seen += 1;
    }
    assert_eq!(seen, 6);
}

#[tokio::test]
async fn a_retry_after_json_cannot_hold_is_left_out() {
    for value in ["nan", "inf"] {
        let reply: Value = json!({"status": 429, "headers": [["retry-after", value]]});
        let server: ScriptedServer = ScriptedServer::start(&[reply], &HEADERS).await;
        let refused: LinkedInError = posts(&server.url, &json!({"max_attempts": 1}))
            .delete_post("urn:li:share:1")
            .await
            .expect_err("429");
        let LinkedInError::RateLimit(error) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(error.retry_after, None);
    }
}

#[test]
fn debug_shows_no_secret() {
    let options: LinkedInOAuthClientOptions = LinkedInOAuthClientOptions {
        client_id: "app".to_owned(),
        client_secret: "hidden".to_owned(),
        ..LinkedInOAuthClientOptions::default()
    };
    let client: LinkedInOAuthClient = LinkedInOAuthClient::new(options.clone()).expect("client");
    let token: LinkedInTokenSchema = parse_input(
        &json!({"access_token": "hidden", "expires_in": 1, "refresh_token": "hidden"}),
        &[],
    )
    .expect("token");
    let upload: LinkedInMediaUploadSchema = parse_input(
        &json!({"uploadUrl": "https://up.local/hidden", "image": "urn:li:image:1"}),
        &[],
    )
    .expect("upload");
    let http: HttpClient =
        linkedin_http_client("hidden", LinkedInHttpClientOptions::default()).expect("client");
    let posts: LinkedInClient = LinkedInClient::new(http, LinkedInClientOptions::default());
    let shown: String = format!("{options:?} {client:?} {token:?} {upload:?} {posts:?}");
    assert!(!shown.contains("hidden"), "{shown}");
    assert!(shown.contains("app"));
}

#[test]
fn a_refused_argument_is_a_500_that_says_nothing() {
    let refused: LinkedInError = LinkedInError::Invalid("why".to_owned());
    assert_eq!(refused.to_string(), "why");
    assert_eq!(AppError::from(refused), AppError::default());
    assert_eq!(Map::new(), AppError::default().details);
}

#[cfg(feature = "settings")]
#[test]
fn settings_feed_the_clients() {
    use tempest_rust_sdk::settings::{BaseAppSettings, LinkedInSettings, SettingsSources};

    let settings: LinkedInSettings = LinkedInSettings::load_from(
        SettingsSources::new()
            .with_env("LINKEDIN_CLIENT_ID", "id")
            .with_env("LINKEDIN_CLIENT_SECRET", "secret")
            .with_env("LINKEDIN_API_VERSION", "202510")
            .with_env("LINKEDIN_TIMEOUT", "7")
            .with_env("LINKEDIN_ENABLED", "false"),
    )
    .expect("settings");
    let options: LinkedInOAuthClientOptions = settings.linkedin_oauth_kwargs().into();
    assert_eq!(
        (options.client_id.as_str(), options.client_secret.as_str()),
        ("id", "secret")
    );
    assert!(!options.enabled);
    let options: LinkedInHttpClientOptions = (&settings.linkedin_http_kwargs("t")).into();
    assert_eq!(options.api_version, "202510");
    assert!((options.timeout - 7.0).abs() < f64::EPSILON);
}
