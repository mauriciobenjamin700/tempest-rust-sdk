//! Contract tests: `integrations::subscriptions::revenuecat` matches
//! `tempest-fastapi-sdk` v1.0.0 byte for byte.
//!
//! `tests/fixtures/revenuecat.json` is recorded by
//! `scripts/python_revenuecat_fixtures.py`: enum vocabularies and constants,
//! `verify_authorization`, `parse_signature_header`, `sign_payload` and
//! `verify_signature`, `parse_webhook` (including `subscriber_attributes`
//! redaction), `normalize` across all 21 event types and unknown types,
//! `RevenueCatWebhookVerification` / `RevenueCatWebhookDelivery` extractor
//! responses, `make_revenuecat_webhook_router` with SQLite `WebhookInbox`
//! deduplication, and `RevenueCatClient::get_subscriber` against `FakeHttp`.
#![cfg(feature = "http")]

#[path = "http/fake_http.rs"]
mod fake_http;

use serde_json::{Value, json};
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    DEFAULT_SIGNATURE_TOLERANCE_SECONDS, REVENUECAT_API_BASE_URL, REVENUECAT_AUTHORIZATION_HEADER,
    REVENUECAT_PROVIDER, REVENUECAT_SIGNATURE_HEADER, RevenueCatClient, RevenueCatClientError,
    RevenueCatEnvironmentEnum, RevenueCatEvent, RevenueCatEventTypeEnum,
    RevenueCatHttpClientOptions, RevenueCatPeriodTypeEnum, RevenueCatReasonEnum,
    RevenueCatStoreEnum, SubscriptionStatusEnum, VerifySignatureOptions, normalize,
    parse_signature_header, parse_webhook, revenuecat_http_client, sign_payload,
    verify_authorization, verify_signature,
};

use fake_http::FakeHttp;

const FIXTURES: &str = include_str!("fixtures/revenuecat.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

#[test]
fn enums_and_constants_match_python() {
    let data: Value = fixtures();
    let enums: &Value = &data["enums"];
    assert_eq!(enums["constants"]["provider"], REVENUECAT_PROVIDER);
    assert_eq!(
        enums["constants"]["authorization_header"],
        REVENUECAT_AUTHORIZATION_HEADER
    );
    assert_eq!(
        enums["constants"]["signature_header"],
        REVENUECAT_SIGNATURE_HEADER
    );
    assert_eq!(
        enums["constants"]["default_tolerance_seconds"],
        DEFAULT_SIGNATURE_TOLERANCE_SECONDS
    );
    assert_eq!(enums["constants"]["api_base_url"], REVENUECAT_API_BASE_URL);

    let event_types: Vec<&str> = RevenueCatEventTypeEnum::MEMBERS
        .iter()
        .map(|member| member.as_str())
        .collect();
    assert_eq!(json!(event_types), enums["event_types"]);

    let period_types: Vec<&str> = RevenueCatPeriodTypeEnum::MEMBERS
        .iter()
        .map(|member| member.as_str())
        .collect();
    assert_eq!(json!(period_types), enums["period_types"]);

    let environments: Vec<&str> = RevenueCatEnvironmentEnum::MEMBERS
        .iter()
        .map(|member| member.as_str())
        .collect();
    assert_eq!(json!(environments), enums["environments"]);

    let stores: Vec<&str> = RevenueCatStoreEnum::MEMBERS
        .iter()
        .map(|member| member.as_str())
        .collect();
    assert_eq!(json!(stores), enums["stores"]);

    let reasons: Vec<&str> = RevenueCatReasonEnum::MEMBERS
        .iter()
        .map(|member| member.as_str())
        .collect();
    assert_eq!(json!(reasons), enums["reasons"]);

    let statuses: Vec<&str> = SubscriptionStatusEnum::MEMBERS
        .iter()
        .map(|member| member.as_str())
        .collect();
    assert_eq!(json!(statuses), enums["statuses"]);
}

#[test]
fn verify_authorization_matches_python() {
    let data: Value = fixtures();
    let cases = data["verify_authorization"]
        .as_array()
        .expect("verify_authorization");
    assert_eq!(cases.len(), 22);
    for case in cases {
        let header: &str = case["header"].as_str().expect("header");
        let secret: &str = case["secret"].as_str().expect("secret");
        let expected: bool = case["expected"].as_bool().expect("expected");
        assert_eq!(verify_authorization(header, secret), expected, "{case}");
    }
}

#[test]
fn parse_signature_header_matches_python() {
    let data: Value = fixtures();
    let cases = data["parse_signature_header"]
        .as_array()
        .expect("parse_signature_header");
    assert_eq!(cases.len(), 16);
    for case in cases {
        let header: &str = case["header"].as_str().expect("header");
        let (timestamp, signatures) = parse_signature_header(header);
        assert_eq!(timestamp, case["timestamp"].as_i64(), "{case}");
        assert_eq!(json!(signatures), case["signatures"], "{case}");
    }
}

#[test]
fn sign_and_verify_signature_match_python() {
    let data: Value = fixtures();
    let sign_cases = data["signatures"]["sign"].as_array().expect("sign");
    assert_eq!(sign_cases.len(), 5);
    for case in sign_cases {
        let body: &[u8] = case["body"].as_str().expect("body").as_bytes();
        let secret: &str = case["secret"].as_str().expect("secret");
        let timestamp: i64 = case["timestamp"].as_i64().expect("timestamp");
        match sign_payload(body, secret, timestamp) {
            Ok(header) => {
                assert_eq!(Some(header.as_str()), case["header"].as_str(), "{case}");
                assert!(case["error"].is_null(), "{case}");
            }
            Err(error) => {
                assert!(case["header"].is_null(), "{case}");
                assert_eq!(
                    Some(error.to_string().as_str()),
                    case["error"].as_str(),
                    "{case}"
                );
            }
        }
    }

    let verify_cases = data["signatures"]["verify"].as_array().expect("verify");
    assert_eq!(verify_cases.len(), 17);
    for case in verify_cases {
        let body: &[u8] = case["body"].as_str().expect("body").as_bytes();
        let header: &str = case["header"].as_str().expect("header");
        let secret: &str = case["secret"].as_str().expect("secret");
        let tolerance_seconds: u64 = case["tolerance_seconds"].as_u64().expect("tolerance");
        let now: Option<f64> = case["now"].as_f64();
        let expected: bool = case["expected"].as_bool().expect("expected");
        let actual: bool = verify_signature(
            body,
            header,
            secret,
            VerifySignatureOptions {
                tolerance_seconds,
                now,
            },
        );
        assert_eq!(actual, expected, "{case}");
    }
}

#[test]
fn parse_webhook_and_pii_redaction_match_python() {
    let data: Value = fixtures();
    let cases = data["parse_webhook"].as_array().expect("parse_webhook");
    assert_eq!(cases.len(), 11);
    for case in cases {
        let name: &str = case["name"].as_str().expect("name");
        let body: &[u8] = case["body"].as_str().expect("body").as_bytes();
        let expected_ok: bool = case["ok"].as_bool().expect("ok");
        match parse_webhook(body) {
            Ok(webhook) => {
                assert!(expected_ok, "{name} should have failed");
                let dumped: Value = serde_json::to_value(&webhook).expect("serializes");
                assert_eq!(dumped, case["dump"], "{name}");
                assert!(
                    dumped["event"].get("subscriber_attributes").is_none(),
                    "{name} leaked subscriber_attributes"
                );
                assert_eq!(
                    Value::Object(webhook.event.subscriber_attributes.clone()),
                    case["subscriber_attributes"],
                    "{name}"
                );
            }
            Err(error) => {
                assert!(!expected_ok, "{name} should have succeeded: {error}");
                let app_error: tempest_rust_sdk::AppError = error.into();
                assert_eq!(
                    u64::from(app_error.status_code),
                    case["status"].as_u64().expect("status"),
                    "{name}"
                );
                assert_eq!(
                    app_error.code,
                    case["code"].as_str().expect("code"),
                    "{name}"
                );
                assert_eq!(
                    app_error.message,
                    case["detail"].as_str().expect("detail"),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn normalize_matches_python_across_all_event_types() {
    let data: Value = fixtures();
    let cases = data["normalize"].as_array().expect("normalize");
    assert_eq!(cases.len(), 36);
    for case in cases {
        let event: RevenueCatEvent =
            serde_json::from_value(case["event"].clone()).expect("valid event");
        let snapshot = normalize(&event);
        let serialized: Value = serde_json::to_value(&snapshot).expect("serializes");
        assert_eq!(serialized, case["expected"], "{case}");
    }
}

#[tokio::test]
async fn client_get_subscriber_matches_python() {
    let data: Value = fixtures();
    let scenario: &Value = &data["client_scenarios"];
    let doc: &Value = &scenario["documented_response"];
    let script: Value = json!({
        "/v1/subscribers/user-1456": [
            {
                "status": 200,
                "headers": [["content-type", "application/json"]],
                "body": serde_json::to_string(doc).expect("json"),
            }
        ],
        "/v1/subscribers/%24RCAnonymousID%3A87c6049c%2Fx": [
            {
                "status": 201,
                "headers": [["content-type", "application/json"]],
                "body": serde_json::to_string(doc).expect("json"),
            }
        ],
        "/v1/subscribers/user-unauth": [
            {
                "status": 401,
                "headers": [["content-type", "application/json"]],
                "body": r#"{"code":7225,"message":"Invalid API key."}"#,
            }
        ],
    });
    let server: FakeHttp = FakeHttp::start(&script).await;
    let base_url: String = format!("http://127.0.0.1:{}/v1", server.port);
    let http = revenuecat_http_client(
        "sk_test",
        RevenueCatHttpClientOptions {
            base_url,
            ..RevenueCatHttpClientOptions::default()
        },
    )
    .expect("http client");
    let client: RevenueCatClient = RevenueCatClient::new(http);

    let info_200 = client
        .get_subscriber("user-1456")
        .await
        .expect("200 customer info");
    let dumped_200: Value = serde_json::to_value(&info_200).expect("dump 200");
    assert_eq!(dumped_200, scenario["info_200_dump"]);
    assert!(
        dumped_200["subscriber"]
            .get("subscriber_attributes")
            .is_none()
    );
    assert_eq!(
        Value::Object(info_200.subscriber.subscriber_attributes.clone()),
        scenario["info_200_attributes"]
    );

    let info_201 = client
        .get_subscriber("$RCAnonymousID:87c6049c/x")
        .await
        .expect("201 customer info");
    assert_eq!(
        serde_json::to_value(&info_201).expect("dump 201"),
        scenario["info_201_dump"]
    );

    let unauth = client
        .get_subscriber("user-unauth")
        .await
        .expect_err("401 fails");
    match unauth {
        RevenueCatClientError::Status(response) => {
            assert_eq!(
                u64::from(response.status),
                scenario["status_401"].as_u64().expect("401")
            );
        }
        other => panic!("expected Status(401), got {other:?}"),
    }

    for invalid in scenario["invalid_ids"].as_array().expect("invalid_ids") {
        let bad_id: &str = invalid["app_user_id"].as_str().expect("id");
        let expected_err: &str = invalid["error"].as_str().expect("error");
        let error = client
            .get_subscriber(bad_id)
            .await
            .expect_err("invalid id refused");
        assert!(matches!(error, RevenueCatClientError::InvalidAppUserId(_)));
        assert_eq!(error.to_string(), expected_err);
    }

    assert_eq!(server.requests(), scenario["requests"]);
    assert!(server.unused().is_empty());
}

#[cfg(feature = "settings")]
#[test]
fn settings_kwargs_builds_revenuecat_client() {
    use tempest_rust_sdk::http_client::HttpClient;
    use tempest_rust_sdk::settings::{BaseAppSettings, RevenueCatSettings, SettingsSources};

    let settings: RevenueCatSettings = RevenueCatSettings::load_from(
        SettingsSources::new().with_env("REVENUECAT_API_KEY", "sk_live_test"),
    )
    .expect("settings");
    let http: HttpClient = HttpClient::new(settings.revenuecat_kwargs().into()).expect("http");
    let _client: RevenueCatClient = RevenueCatClient::new(http);
}

#[cfg(feature = "api")]
mod extractor_contract {
    use std::sync::Arc;

    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use axum::http::request::Parts;
    use axum::routing::post;
    use axum::{Extension, Json, Router};
    use serde_json::{Value, json};
    use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
    use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
        RevenueCatWebhookDelivery, RevenueCatWebhookVerification,
        RevenueCatWebhookVerificationOptions, SecretSource,
    };
    use tower::ServiceExt;

    use super::fixtures;

    async fn echo(delivery: RevenueCatWebhookDelivery) -> Json<Value> {
        Json(json!({
            "id": delivery.webhook.event.id,
            "known": delivery.event_type.is_some(),
            "len": delivery.body.len(),
        }))
    }

    #[tokio::test]
    async fn webhook_extractor_matches_python_dependency() {
        let data: Value = fixtures();
        let now: f64 = data["now"].as_f64().expect("now");
        let secret: String = data["secret"].as_str().expect("secret").to_owned();
        let signing: String = data["signing_secret"].as_str().expect("signing").to_owned();
        let dep: &Value = &data["dependency_requests"];

        let config_error = RevenueCatWebhookVerification::new(
            None,
            RevenueCatWebhookVerificationOptions::default(),
        )
        .expect_err("must refuse neither secret");
        assert_eq!(
            Some(config_error.to_string().as_str()),
            dep["constructor_error"].as_str()
        );

        let clock: tempest_rust_sdk::core::Clock = Arc::new(move || now);
        let app: Router = extractor_app(&secret, &signing, &clock);
        let requests = dep["requests"].as_array().expect("requests");
        assert_eq!(requests.len(), 23);
        for case in requests {
            replay_extractor_case(&app, case).await;
        }
    }

    fn extractor_app(secret: &str, signing: &str, clock: &tempest_rust_sdk::core::Clock) -> Router {
        let secret: String = secret.to_owned();
        let signing: String = signing.to_owned();
        let tenant_secret = secret.clone();
        let per_tenant = SecretSource::dynamic(move |parts: &Parts| {
            let is_hmac = parts
                .headers
                .get("X-Tenant")
                .and_then(|value| value.to_str().ok())
                == Some("hmac");
            if is_hmac {
                String::new()
            } else {
                tenant_secret.clone()
            }
        });

        let route = |path: &str, verification: RevenueCatWebhookVerification| -> Router {
            Router::new()
                .route(path, post(echo))
                .layer(Extension(verification))
        };

        let opts = |signing_secret: Option<SecretSource>| RevenueCatWebhookVerificationOptions {
            signing_secret,
            clock: Arc::clone(clock),
            ..RevenueCatWebhookVerificationOptions::default()
        };

        register_exception_handlers(
            Router::new()
                .merge(route(
                    "/auth-only",
                    RevenueCatWebhookVerification::new(Some(secret.clone().into()), opts(None))
                        .unwrap(),
                ))
                .merge(route(
                    "/hmac-only",
                    RevenueCatWebhookVerification::new(None, opts(Some(signing.clone().into())))
                        .unwrap(),
                ))
                .merge(route(
                    "/hmac-empty-auth",
                    RevenueCatWebhookVerification::new(
                        Some("".into()),
                        opts(Some(signing.clone().into())),
                    )
                    .unwrap(),
                ))
                .merge(route(
                    "/auth-empty-hmac",
                    RevenueCatWebhookVerification::new(
                        Some(secret.clone().into()),
                        opts(Some("".into())),
                    )
                    .unwrap(),
                ))
                .merge(route(
                    "/both",
                    RevenueCatWebhookVerification::new(
                        Some(secret.clone().into()),
                        opts(Some(signing.clone().into())),
                    )
                    .unwrap(),
                ))
                .merge(route(
                    "/both-empty",
                    RevenueCatWebhookVerification::new(
                        Some("".into()),
                        opts(Some("Bearer ".into())),
                    )
                    .unwrap(),
                ))
                .merge(route(
                    "/per-tenant",
                    RevenueCatWebhookVerification::new(
                        Some(per_tenant),
                        opts(Some(signing.clone().into())),
                    )
                    .unwrap(),
                ))
                .merge(route(
                    "/custom-msg",
                    RevenueCatWebhookVerification::new(
                        Some(secret.clone().into()),
                        RevenueCatWebhookVerificationOptions {
                            error_message: "Credenciais inválidas".to_owned(),
                            clock: Arc::clone(clock),
                            ..RevenueCatWebhookVerificationOptions::default()
                        },
                    )
                    .unwrap(),
                )),
            ExceptionHandlerOptions::default(),
        )
    }

    async fn replay_extractor_case(app: &Router, case: &Value) {
        let mut builder = Request::post(case["path"].as_str().expect("path"));
        for pair in case["headers"].as_array().expect("headers") {
            let name: &str = pair[0].as_str().expect("name");
            let value: &str = pair[1].as_str().expect("value");
            builder = builder.header(name, value);
        }
        let request = builder
            .body(Body::from(case["body"].as_str().expect("body").to_owned()))
            .expect("request");
        let response = app.clone().oneshot(request).await.expect("response");
        assert_eq!(
            u64::from(response.status().as_u16()),
            case["status"].as_u64().expect("status"),
            "{case}"
        );
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
            case["content_type"].as_str(),
            "{case}"
        );
        let bytes = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(
            String::from_utf8_lossy(&bytes),
            case["response"].as_str().expect("response"),
            "{case}"
        );
    }
}

#[cfg(all(feature = "api", feature = "sqlite"))]
mod router_contract {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use sea_orm::{
        ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder, Schema,
    };
    use serde_json::{Value, json};
    use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
    use tempest_rust_sdk::core::BoxError;
    use tempest_rust_sdk::db::{
        AsyncDatabaseManager, DatabaseOptions, WebhookInbox, WebhookInboxOptions,
        webhook_event_indexes,
    };
    use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
        OnRecordedCallback, RevenueCatWebhookRouterOptions, make_revenuecat_webhook_router,
    };
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::fixtures;

    mod inbox_event {
        use sea_orm::entity::prelude::*;

        #[tempest_rust_sdk::db::model(name = "RevenueCatInboxModel", webhook_event)]
        #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
        #[sea_orm(table_name = "contract_revenuecat_inbox")]
        pub struct Model {}

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}
    }

    async fn setup_db() -> DatabaseConnection {
        let dir = std::env::temp_dir().join(format!("tempest-rc-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("rc.db");
        let url: String = format!("sqlite+aiosqlite:///{}", path.to_string_lossy());
        let ddl: DatabaseConnection = connect(&url).await;
        let schema: Schema = Schema::new(DbBackend::Sqlite);
        ddl.execute(&schema.create_table_from_entity(inbox_event::Entity))
            .await
            .expect("create table");
        for index in webhook_event_indexes::<inbox_event::Entity>() {
            ddl.execute(&index).await.expect("create unique index");
        }
        ddl.close().await.expect("closed");
        connect(&url).await
    }

    async fn connect(url: &str) -> DatabaseConnection {
        let manager = AsyncDatabaseManager::new(url, DatabaseOptions::default());
        manager.connect().await.expect("connects");
        manager.connection().expect("connection")
    }

    #[tokio::test]
    async fn webhook_router_and_inbox_dedup_match_python() {
        let data: Value = fixtures();
        let now: f64 = data["now"].as_f64().expect("now");
        let secret: String = data["secret"].as_str().expect("secret").to_owned();
        let signing: String = data["signing_secret"].as_str().expect("signing").to_owned();
        let clock: tempest_rust_sdk::core::Clock = Arc::new(move || now);
        let db: DatabaseConnection = setup_db().await;
        let recorded_calls: Arc<AtomicUsize> = Arc::new(AtomicUsize::new(0));
        let counter: Arc<AtomicUsize> = Arc::clone(&recorded_calls);
        let on_recorded: OnRecordedCallback = Arc::new(move |_id: Uuid| {
            let counter: Arc<AtomicUsize> = Arc::clone(&counter);
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        let broken_hook: OnRecordedCallback =
            Arc::new(|_id: Uuid| Box::pin(async move { Err(BoxError::from("broker down")) }));

        let router_default = make_revenuecat_webhook_router(
            WebhookInbox::<inbox_event::Entity>::new(db.clone(), WebhookInboxOptions::default()),
            Some(secret.clone().into()),
            RevenueCatWebhookRouterOptions {
                on_recorded: Some(on_recorded),
                clock: Arc::clone(&clock),
                ..RevenueCatWebhookRouterOptions::default()
            },
        )
        .expect("default router");
        let router_hmac = make_revenuecat_webhook_router(
            WebhookInbox::<inbox_event::Entity>::new(db.clone(), WebhookInboxOptions::default()),
            Some("".into()),
            RevenueCatWebhookRouterOptions {
                signing_secret: Some(signing.into()),
                path: "/webhooks/revenuecat-hmac".to_owned(),
                clock: Arc::clone(&clock),
                ..RevenueCatWebhookRouterOptions::default()
            },
        )
        .expect("hmac router");
        let router_broken = make_revenuecat_webhook_router(
            WebhookInbox::<inbox_event::Entity>::new(db.clone(), WebhookInboxOptions::default()),
            Some(secret.into()),
            RevenueCatWebhookRouterOptions {
                on_recorded: Some(broken_hook),
                path: "/webhooks/revenuecat-broken".to_owned(),
                clock: Arc::clone(&clock),
                ..RevenueCatWebhookRouterOptions::default()
            },
        )
        .expect("broken router");

        let app: Router = register_exception_handlers(
            Router::new()
                .merge(router_default)
                .merge(router_hmac)
                .merge(router_broken),
            ExceptionHandlerOptions::default(),
        );

        let steps = data["router_scenarios"]
            .as_array()
            .expect("router_scenarios");
        assert_eq!(steps.len(), 8);
        for step in steps {
            let name: &str = step["name"].as_str().expect("name");
            let mut builder = Request::post(step["path"].as_str().expect("path"));
            for pair in step["headers"].as_array().expect("headers") {
                let header_name: &str = pair[0].as_str().expect("header name");
                let header_value: &str = pair[1].as_str().expect("header value");
                builder = builder.header(header_name, header_value);
            }
            let request = builder
                .body(Body::from(step["body"].as_str().expect("body").to_owned()))
                .expect("request");
            let response = app.clone().oneshot(request).await.expect("response");
            assert_eq!(
                u64::from(response.status().as_u16()),
                step["status"].as_u64().expect("status"),
                "{name}"
            );
            let bytes = to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body");
            assert_eq!(
                String::from_utf8_lossy(&bytes),
                step["response"].as_str().expect("response"),
                "{name}"
            );
            assert_eq!(
                recorded_calls.load(Ordering::SeqCst) as u64,
                step["on_recorded_calls"].as_u64().expect("calls"),
                "{name}"
            );

            assert_eq!(inbox_rows(&db).await, step["rows"], "{name}");
        }
    }

    async fn inbox_rows(db: &DatabaseConnection) -> Value {
        let rows: Vec<inbox_event::Model> = inbox_event::Entity::find()
            .order_by_asc(inbox_event::Column::CreatedAt)
            .all(db)
            .await
            .expect("rows");
        Value::Array(
            rows.iter()
                .map(|row| {
                    json!({
                        "provider": row.provider,
                        "external_id": row.external_id,
                        "event_type": row.event_type,
                        "payload": row.payload,
                    })
                })
                .collect(),
        )
    }
}
