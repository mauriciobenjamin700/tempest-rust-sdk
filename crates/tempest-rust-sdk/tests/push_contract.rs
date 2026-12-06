//! Contract tests: the unified push API answers as the Python SDK.
//!
//! `tests/fixtures/push.json` is recorded by `scripts/python_push_fixtures.py`:
//! the schemas, `FCMTransport` (`firebase-admin` 7.5 over `google-auth`)
//! against an in-process Google whose token endpoint and FCM v1 URL are the
//! server of `tests/push_support`, and `make_push_router` over
//! `DeviceService` with both transports. RS256 is deterministic, so the
//! token request is compared byte for byte; the two client-identification
//! headers name the runtime and are compared by name only.
#![cfg(all(feature = "firebase", feature = "webpush", feature = "sqlite"))]

mod push_support;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder, Schema};
use serde_json::{Value, json};
use tempest_rust_sdk::Schema as _;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::exceptions::UnauthorizedException;
use tempest_rust_sdk::push::{
    DeviceRegistrationSchema, DeviceService, FcmCredentials, FcmTransport, FcmTransportOptions,
    NotifyDevicesOptions, PushDevice, PushDispatcher, PushErrorKind, PushFanoutResult,
    PushPayloadSchema, PushPlatformEnum, PushResult, PushRouterOptions, WebPushTransport,
    device_token_model, make_push_router, mask_push_token,
};
use tempest_rust_sdk::schemas::ValidateError;
use tempest_rust_sdk::settings::FirebaseSettings;
use tempest_rust_sdk::webpush::{
    CurrentUserId, VapidPublicKey, WebPushDispatcher, WebPushDispatcherOptions,
};
use tower::ServiceExt;
use uuid::Uuid;

use push_support::{FakePushServer, ForwardingSession, closed_port, resolver};

const FIXTURES: &str = include_str!("fixtures/push.json");
const WEBPUSH: &str = include_str!("fixtures/webpush.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn text(value: &Value) -> String {
    value.as_str().expect("a string").to_owned()
}

fn platform(value: &Value) -> PushPlatformEnum {
    PushPlatformEnum::parse(value.as_str().expect("platform")).expect("a platform")
}

#[test]
fn masks_and_fanout_dumps_match() {
    let fixture: Value = fixtures();
    for (token, masked) in fixture["masks"].as_object().expect("masks") {
        assert_eq!(mask_push_token(token), text(masked), "{token}");
    }
    for spec in fixture["fanouts"].as_array().expect("fanouts") {
        let results: Vec<PushResult> = spec["results"]
            .as_array()
            .expect("results")
            .iter()
            .map(|result| {
                let device: PushDevice =
                    PushDevice::new(platform(&result["platform"]), text(&result["token"]));
                PushResult {
                    platform: device.platform,
                    masked_token: device.masked_token(),
                    delivered: result["delivered"].as_bool().expect("bool"),
                    pruned: result["pruned"].as_bool().unwrap_or(false),
                    error: result["error"].as_str().map(str::to_owned),
                }
            })
            .collect();
        let fanout: PushFanoutResult = PushFanoutResult {
            results,
            skipped: spec["skipped"]
                .as_array()
                .expect("skipped")
                .iter()
                .map(text)
                .collect(),
        };
        assert_eq!(fanout.as_dict(), spec["as_dict"]);
    }
}

fn validation(result: Result<Value, ValidateError>) -> Value {
    match result {
        Ok(output) => json!({"output": output}),
        Err(ValidateError::Fields(items)) => json!({"errors": items}),
        Err(ValidateError::App(error)) => panic!("unexpected {error:?}"),
    }
}

fn without_input(case: &Value) -> Value {
    let mut expected: Value = case.clone();
    expected.as_object_mut().expect("case").remove("input");
    expected
}

#[test]
fn payload_and_registration_schemas_validate_as_pydantic() {
    let fixture: Value = fixtures();
    for case in fixture["payloads"].as_array().expect("payloads") {
        let result = PushPayloadSchema::model_validate(&case["input"])
            .map(|payload| serde_json::to_value(payload).expect("serializes"));
        assert_eq!(validation(result), without_input(case), "{}", case["input"]);
    }
    for case in fixture["registrations"].as_array().expect("registrations") {
        let result = DeviceRegistrationSchema::model_validate(&case["input"])
            .map(|registration| serde_json::to_value(registration).expect("serializes"));
        assert_eq!(validation(result), without_input(case), "{}", case["input"]);
    }
}

/// The service account of the fixture with its token endpoint on `port`.
fn credentials(fixture: &Value, port: u16) -> FcmCredentials {
    let mut account: Value = fixture["service_account"].clone();
    account["token_uri"] = Value::from(format!("http://127.0.0.1:{port}/token"));
    FcmCredentials::from_json(&account.to_string()).expect("a service account")
}

fn fcm_options(fixture: &Value, port: u16, dry_run: bool) -> FcmTransportOptions {
    let wall_clock: f64 = fixture["wall_clock"].as_f64().expect("clock");
    FcmTransportOptions {
        dry_run,
        fcm_url: format!("http://127.0.0.1:{port}/v1/projects/{{project_id}}/messages:send"),
        wall_clock: Arc::new(move || wall_clock),
        sleep: Arc::new(|_| Box::pin(async {})),
        ..FcmTransportOptions::default()
    }
}

/// The two client-identification headers name the runtime: keep the name,
/// drop the value.
fn identified(received: &Value) -> Value {
    let mut received: Value = received.clone();
    for requests in received.as_object_mut().expect("paths").values_mut() {
        for request in requests.as_array_mut().expect("requests") {
            for pair in request["headers"].as_array_mut().expect("headers") {
                if pair[0] == "x-goog-api-client" || pair[0] == "x-firebase-client" {
                    pair[1] = Value::from("CLIENT");
                }
            }
        }
    }
    received
}

fn push_error_json(error: &tempest_rust_sdk::push::PushError) -> Value {
    let class: &str = match error.kind {
        PushErrorKind::Failed => "PushError",
        PushErrorKind::Gone => "PushDeviceGoneError",
        PushErrorKind::Disabled => "IntegrationDisabledException",
    };
    json!({
        "class": class,
        "message": error.message,
        "masked_token": error.masked_token,
        "status_code": error.status_code,
    })
}

#[tokio::test]
async fn fcm_transport_talks_to_google_as_firebase_admin() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let closed: u16 = closed_port().await;
    let mut refresh_errors: usize = 0;
    for scenario in fixture["fcm"].as_array().expect("scenarios") {
        let Some(sends) = scenario["sends"].as_array() else {
            continue;
        };
        let fcm_port: u16 = if scenario["closed_fcm"] == true {
            closed
        } else {
            server.port
        };
        let transport: FcmTransport = FcmTransport::new(
            credentials(&fixture, server.port),
            fcm_options(&fixture, fcm_port, scenario["dry_run"] == true),
        )
        .expect("builds");
        assert_eq!(
            transport.platforms(),
            vec![PushPlatformEnum::Ios, PushPlatformEnum::Android]
        );
        for send in sends {
            for (path, replies) in send["replies"].as_object().expect("replies") {
                server.set(path, replies.as_array().expect("replies"));
            }
            let device: PushDevice =
                PushDevice::new(platform(&send["device"][0]), text(&send["device"][1]));
            let payload: PushPayloadSchema =
                PushPayloadSchema::model_validate(&send["payload"]).expect("payload");
            let outcome: Value = match transport.send(&device, &payload).await {
                Ok(()) => Value::Null,
                Err(error) => push_error_json(&error),
            };
            let raw: Value = server.take();
            assert_rust_client(&raw);
            let received: Value = identified(&raw);
            assert_eq!(
                received,
                identified(&send["received"]),
                "{}",
                send["device"]
            );
            if send["error"]["class"] == "RefreshError" {
                refresh_errors += 1;
                assert_eq!(
                    outcome["message"],
                    format!(
                        "FCM delivery failed for {}: RefreshError",
                        device.masked_token()
                    ),
                    "a token failure is a PushError here, where Python lets RefreshError escape (D11)"
                );
                continue;
            }
            assert_eq!(outcome, send["error"], "{}", send["device"]);
        }
    }
    assert_eq!(refresh_errors, 1);
}

/// The headers `identified` drops name this SDK, where Python names
/// `firebase-admin` and its runtime (D11).
fn assert_rust_client(received: &Value) {
    for requests in received.as_object().expect("paths").values() {
        for request in requests.as_array().expect("requests") {
            for pair in request["headers"].as_array().expect("headers") {
                let value: &str = pair[1].as_str().expect("value");
                if pair[0] == "x-firebase-client" {
                    assert!(value.starts_with("tempest-rust-sdk/"), "{value}");
                }
                if pair[0] == "x-goog-api-client" {
                    assert!(value.starts_with("gl-rust tempest-rust-sdk/"), "{value}");
                }
            }
        }
    }
}

#[tokio::test]
async fn a_success_without_a_message_name_is_delivered() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let transport: FcmTransport = FcmTransport::new(
        credentials(&fixture, server.port),
        fcm_options(&fixture, server.port, false),
    )
    .expect("builds");
    server.set(
        "/token",
        &[json!({"status": 200, "body": "{\"access_token\": \"t\", \"expires_in\": 3600}"})],
    );
    server.set(
        "/v1/projects/tempest-push/messages:send",
        &[json!({"status": 200, "body": "{}"})],
    );
    let outcome = transport
        .send(
            &PushDevice::new(PushPlatformEnum::Android, "t"),
            &PushPayloadSchema::default(),
        )
        .await;
    assert_eq!(
        outcome,
        Ok(()),
        "Python raises KeyError on the missing name (D11)"
    );
}

/// `google-auth` refreshes a token 225 s before it expires
/// (`_helpers.REFRESH_THRESHOLD`): with the clock still, a token issued
/// for 225 s is never reused and one for 226 s always is.
#[tokio::test]
async fn a_token_close_to_expiry_is_refreshed() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let transport: FcmTransport = FcmTransport::new(
        credentials(&fixture, server.port),
        fcm_options(&fixture, server.port, false),
    )
    .expect("builds");
    let token = |seconds: u32| json!({"status": 200, "body": format!("{{\"access_token\": \"t{seconds}\", \"expires_in\": {seconds}}}")});
    server.set("/token", &[token(225), token(226), token(3600)]);
    let device: PushDevice = PushDevice::new(PushPlatformEnum::Android, "t");
    for _ in 0..4 {
        transport
            .send(&device, &PushPayloadSchema::default())
            .await
            .expect("delivers");
    }
    let received: Value = server.take();
    assert_eq!(received["/token"].as_array().expect("tokens").len(), 2);
    let bearers: Vec<String> = received["/v1/projects/tempest-push/messages:send"]
        .as_array()
        .expect("sends")
        .iter()
        .map(|request| {
            request["headers"]
                .as_array()
                .expect("headers")
                .iter()
                .find(|pair| pair[0] == "authorization")
                .map(|pair| text(&pair[1]))
                .expect("authorization")
        })
        .collect();
    assert_eq!(
        bearers,
        ["Bearer t225", "Bearer t226", "Bearer t226", "Bearer t226"].map(str::to_owned)
    );
}

/// A web endpoint the egress check refuses for good is pruned, as
/// Python's `WebPushTransport` raises `PushDeviceGoneError`.
#[tokio::test]
async fn a_permanently_refused_web_endpoint_is_gone() {
    let webpush: Value = serde_json::from_str(WEBPUSH).expect("valid JSON");
    let dispatcher: WebPushDispatcher = WebPushDispatcher::new(
        &text(&webpush["vapid_private_key"]),
        &text(&webpush["subject"]),
        WebPushDispatcherOptions::default(),
    )
    .expect("builds");
    let transport: WebPushTransport = WebPushTransport::new(dispatcher);
    let device: PushDevice = PushDevice {
        p256dh: Some(text(&webpush["p256dh"])),
        auth: Some(text(&webpush["auth"])),
        ..PushDevice::new(PushPlatformEnum::Web, "https://10.0.0.7/p")
    };
    let error = transport
        .send(&device, &PushPayloadSchema::default())
        .await
        .expect_err("refused");
    assert!(error.is_gone(), "{error:?}");
    assert_eq!(
        error.message,
        format!("Endpoint refused for {}", device.masked_token())
    );
}

#[test]
fn from_settings_has_no_application_default_credential() {
    let settings: FirebaseSettings = FirebaseSettings {
        firebase_enabled: true,
        firebase_project_id: "p".to_owned(),
        firebase_credentials_path: String::new(),
        firebase_credentials_json: String::new(),
    };
    let error = FcmTransport::from_settings(&settings, FcmTransportOptions::default())
        .expect_err("Python falls back to the environment's credential (D11)");
    assert!(
        error.0.starts_with("No Firebase credential configured"),
        "{}",
        error.0
    );
    let disabled: FcmTransport = FcmTransport::from_settings(
        &FirebaseSettings {
            firebase_enabled: false,
            ..settings
        },
        FcmTransportOptions::default(),
    )
    .expect("disabled");
    assert!(!disabled.enabled());
}

#[tokio::test]
async fn a_disabled_fcm_transport_serves_nothing() {
    let fixture: Value = fixtures();
    let case: &Value = fixture["fcm"]
        .as_array()
        .expect("scenarios")
        .iter()
        .find(|scenario| scenario["name"] == "disabled")
        .expect("disabled");
    let transport: FcmTransport = FcmTransport::disabled();
    assert_eq!(json!(transport.platforms()), case["platforms"]);
    let error = transport
        .send(
            &PushDevice::new(PushPlatformEnum::Ios, "t"),
            &PushPayloadSchema::default(),
        )
        .await
        .expect_err("disabled");
    assert_eq!(error.kind, PushErrorKind::Disabled);
    assert_eq!(error.message, case["error"]["message"]);
}

struct Rig {
    db: DatabaseConnection,
    transports: BTreeMap<&'static str, Vec<Arc<dyn PushDispatcher>>>,
    apps: BTreeMap<&'static str, Router>,
    users: BTreeMap<String, Uuid>,
    seen: DateTime<Utc>,
}

async fn rig(fixture: &Value, server: &FakePushServer) -> Rig {
    let webpush: Value = serde_json::from_str(WEBPUSH).expect("valid JSON");
    let manager: AsyncDatabaseManager =
        AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected").clone();
    let statement =
        Schema::new(DbBackend::Sqlite).create_table_from_entity(device_token_model::Entity);
    db.execute(&statement).await.expect("creates");
    let dispatcher: WebPushDispatcher = WebPushDispatcher::new(
        &text(&webpush["vapid_private_key"]),
        &text(&webpush["subject"]),
        WebPushDispatcherOptions {
            resolver: resolver(&webpush["resolved"]),
            session: Some(Arc::new(ForwardingSession::new(
                server.port,
                10.0,
                resolver(&webpush["resolved"]),
            ))),
            ..WebPushDispatcherOptions::default()
        },
    )
    .expect("builds");
    let web: Arc<dyn PushDispatcher> = Arc::new(WebPushTransport::new(dispatcher));
    let fcm: Arc<dyn PushDispatcher> = Arc::new(
        FcmTransport::new(
            credentials(fixture, server.port),
            fcm_options(fixture, server.port, false),
        )
        .expect("builds"),
    );
    let mut transports: BTreeMap<&'static str, Vec<Arc<dyn PushDispatcher>>> = BTreeMap::new();
    transports.insert("main", vec![Arc::clone(&web), fcm]);
    transports.insert("webonly", vec![web]);
    let users: BTreeMap<String, Uuid> = webpush["service"]["users"]
        .as_object()
        .expect("users")
        .iter()
        .map(|(name, id)| (name.clone(), text(id).parse().expect("uuid")))
        .collect();
    let table: Arc<BTreeMap<String, Uuid>> = Arc::new(users.clone());
    let current_user_id: CurrentUserId = Arc::new(move |parts| {
        let user: Option<Uuid> = parts
            .headers
            .get("x-user")
            .and_then(|value| value.to_str().ok())
            .and_then(|name| table.get(name).copied());
        Box::pin(async move { user.ok_or_else(|| UnauthorizedException::default().into()) })
    });
    let wall_clock: i64 = fixture["wall_clock"].as_i64().expect("clock");
    let seen: DateTime<Utc> = DateTime::from_timestamp(wall_clock, 0).expect("a time");
    let mut apps: BTreeMap<&'static str, Router> = BTreeMap::new();
    for (name, options) in [
        (
            "main",
            PushRouterOptions {
                vapid_public_key: Some(VapidPublicKey::Static("BPUBLIC".to_owned())),
                ..PushRouterOptions::default()
            },
        ),
        (
            "other",
            PushRouterOptions {
                prefix: "/other".to_owned(),
                transfer_ownership: true,
                ..PushRouterOptions::default()
            },
        ),
    ] {
        let router: Router = make_push_router(
            db.clone(),
            transports["main"].clone(),
            Arc::clone(&current_user_id),
            PushRouterOptions {
                clock: Arc::new(move || seen),
                ..options
            },
        );
        apps.insert(
            name,
            register_exception_handlers(router, ExceptionHandlerOptions::default()),
        );
    }
    Rig {
        db,
        transports,
        apps,
        users,
        seen,
    }
}

async fn rows(rig: &Rig) -> Value {
    let stored = device_token_model::Entity::find()
        .order_by_asc(device_token_model::Column::Token)
        .all(&rig.db)
        .await
        .expect("rows");
    Value::Array(
        stored
            .into_iter()
            .map(|row| {
                let user: &String = rig
                    .users
                    .iter()
                    .find(|(_, id)| **id == row.user_id)
                    .map(|(name, _)| name)
                    .expect("a known user");
                json!({
                    "user": user,
                    "token": row.token,
                    "platform": row.platform,
                    "p256dh": row.p256dh,
                    "auth": row.auth,
                    "expiration_time": row.expiration_time,
                    "app_version": row.app_version,
                    "last_seen_at": row.last_seen_at.map(|seen| seen.format("%Y-%m-%dT%H:%M:%S").to_string()),
                })
            })
            .collect(),
    )
}

async fn request(rig: &Rig, spec: &Value) -> Value {
    let app: &Router = &rig.apps[spec["app"].as_str().unwrap_or("main")];
    let mut builder = Request::builder()
        .method(spec["method"].as_str().expect("method"))
        .uri(spec["path"].as_str().expect("path"));
    for (name, value) in spec["headers"].as_object().into_iter().flatten() {
        builder = builder.header(name.as_str(), text(value));
    }
    let payload: Body = match spec.get("json") {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(json).expect("json"))
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("infallible");
    let status: u16 = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    json!({"status": status, "body": serde_json::from_slice::<Value>(&bytes).expect("JSON body")})
}

fn sorted_lists(result: &Value) -> Value {
    let mut result: Value = result.clone();
    if !result.is_object() {
        return result;
    }
    for key in ["pruned", "failed", "skipped"] {
        if let Some(list) = result[key].as_array_mut() {
            list.sort_by_key(ToString::to_string);
        }
    }
    result
}

async fn call(rig: &Rig, step: &Value) -> Value {
    let args: &Value = &step["args"];
    let service = DeviceService::new(
        BaseRepository::new(&rig.db),
        &rig.transports[args["service"].as_str().unwrap_or("main")],
    );
    let user: Uuid = rig.users[&text(&args["user"])];
    if step["call"] == "notify_user" {
        let options: NotifyDevicesOptions = NotifyDevicesOptions {
            exclude_tokens: args["exclude_tokens"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect(),
            platforms: args["platforms"]
                .as_array()
                .into_iter()
                .flatten()
                .map(platform)
                .collect(),
        };
        let payload: PushPayloadSchema =
            PushPayloadSchema::model_validate(&args["payload"]).expect("payload");
        let result: PushFanoutResult = service
            .notify_user(user, &payload, &options)
            .await
            .expect("notifies");
        return result.as_dict();
    }
    let mut tokens: Vec<String> = service
        .list_for_user(user)
        .await
        .expect("lists")
        .into_iter()
        .map(|row| row.token)
        .collect();
    tokens.sort();
    json!(tokens)
}

#[tokio::test]
async fn router_and_device_service_replay_the_python_steps() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let rig: Rig = rig(&fixture, &server).await;
    assert_eq!(
        rig.seen.format("%Y-%m-%dT%H:%M:%S%:z").to_string(),
        text(&fixture["service"]["last_seen_at"])
    );
    for step in fixture["service"]["steps"].as_array().expect("steps") {
        for (path, replies) in step["replies"].as_object().into_iter().flatten() {
            server.set(path, replies.as_array().expect("replies"));
        }
        if let Some(spec) = step.get("request") {
            let expected: Value = json!({
                "status": step["status"],
                "body": serde_json::from_str::<Value>(&text(&step["body"])).expect("JSON body"),
            });
            assert_eq!(request(&rig, spec).await, expected, "{spec}");
        } else {
            assert_eq!(
                sorted_lists(&call(&rig, step).await),
                sorted_lists(&step["result"]),
                "{step}"
            );
        }
        let received: Value = server.take();
        let delivered: Vec<&String> = received.as_object().expect("paths").keys().collect();
        let deliveries: usize = received
            .as_object()
            .expect("paths")
            .values()
            .map(|list| list.as_array().expect("list").len())
            .sum();
        assert_eq!(json!(delivered), step["delivered_to"], "{step}");
        assert_eq!(json!(deliveries), step["deliveries"], "{step}");
        assert_eq!(rows(&rig).await, step["rows"], "{step}");
    }
}
