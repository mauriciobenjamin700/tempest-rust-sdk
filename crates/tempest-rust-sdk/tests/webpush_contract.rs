//! Contract tests: Web Push signs, encrypts, refuses and prunes as the
//! Python SDK (`pywebpush` 2 + `py_vapid` 1.9.4 + `http_ece`).
//!
//! `tests/fixtures/webpush.json` is recorded by
//! `scripts/python_webpush_fixtures.py` with the ephemeral key, the salt and
//! the wall clock pinned, so every encrypted body is compared byte for byte.
//! The ECDSA signature is the one thing that differs (`cryptography` draws a
//! random nonce, `p256` uses RFC 6979): both sides verify it and write
//! `SIGNATURE` in its place. Requests go to the in-process push service of
//! `tests/push_support`, the Python `FakePushServer`.
#![cfg(all(feature = "webpush", feature = "sqlite"))]

mod push_support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use indexmap::IndexMap;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder, Schema};
use serde_json::{Value, json};
use tempest_rust_sdk::Schema as _;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::exceptions::UnauthorizedException;
use tempest_rust_sdk::schemas::ValidateError;
use tempest_rust_sdk::webpush::{
    CurrentUserId, Entropy, NotifyAllOptions, NotifyUserOptions, VapidPublicKey, WebPushBody,
    WebPushDispatcher, WebPushDispatcherOptions, WebPushError, WebPushErrorKind,
    WebPushPayloadSchema, WebPushRouterOptions, WebPushSendManyOptions, WebPushSendOptions,
    WebPushSubscriptionSchema, WebPushSubscriptionService, make_web_push_router,
    web_push_subscription_model,
};
use tower::ServiceExt;
use uuid::Uuid;

use push_support::{FakePushServer, ForwardingSession, closed_port, resolver, unb64, unhex};

const FIXTURES: &str = include_str!("fixtures/webpush.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn text(value: &Value) -> String {
    value.as_str().expect("a string").to_owned()
}

/// The fixture's randomness: the ephemeral scalar for a 32-byte draw, the
/// salt for a 16-byte one.
fn entropy(fixture: &Value) -> Entropy {
    let ephemeral: Vec<u8> = unhex(fixture["ephemeral"].as_str().expect("ephemeral"));
    let salt: Vec<u8> = unhex(fixture["salt"].as_str().expect("salt"));
    Arc::new(move |buffer: &mut [u8]| match buffer.len() {
        32 => buffer.copy_from_slice(&ephemeral),
        16 => buffer.copy_from_slice(&salt),
        other => panic!("unexpected draw of {other} bytes"),
    })
}

fn options(fixture: &Value) -> WebPushDispatcherOptions {
    let wall_clock: f64 = fixture["wall_clock"].as_f64().expect("clock");
    WebPushDispatcherOptions {
        resolver: resolver(&fixture["resolved"]),
        entropy: entropy(fixture),
        wall_clock: Arc::new(move || wall_clock),
        ..WebPushDispatcherOptions::default()
    }
}

fn claims(raw: &Value) -> IndexMap<String, String> {
    raw.as_object()
        .into_iter()
        .flatten()
        .map(|(name, value)| (name.clone(), text(value)))
        .collect()
}

fn subscription(endpoint: &str, p256dh: &str, auth: &str) -> WebPushSubscriptionSchema {
    WebPushSubscriptionSchema::model_validate(&json!({
        "endpoint": "https://placeholder.example.com/",
        "keys": {"p256dh": p256dh, "auth": auth},
    }))
    .map(|mut schema| {
        endpoint.clone_into(&mut schema.endpoint);
        schema
    })
    .expect("valid")
}

fn body(raw: &Value) -> WebPushBody {
    if let Some(schema) = raw.get("schema") {
        return WebPushBody::Payload(
            WebPushPayloadSchema::model_validate(schema).expect("payload"),
        );
    }
    if let Some(value) = raw.get("json") {
        return WebPushBody::Json(value.clone());
    }
    if let Some(value) = raw.get("bytes_b64") {
        return WebPushBody::Bytes(unb64(&text(value)));
    }
    WebPushBody::Text(text(&raw["text"]))
}

/// Python's `_error`: the exception class and its attributes.
fn error_json(error: &WebPushError) -> Value {
    let (class, permanent): (&str, Value) = match error.kind {
        WebPushErrorKind::Delivery => ("WebPushError", Value::Null),
        WebPushErrorKind::Gone => ("WebPushGoneError", Value::Null),
        WebPushErrorKind::EndpointRefused { permanent } => {
            ("WebPushEndpointRefusedError", Value::from(permanent))
        }
    };
    json!({
        "class": class,
        "message": error.message,
        "status_code": error.status_code,
        "endpoint": error.endpoint,
        "permanent": permanent,
    })
}

/// Verify the VAPID signature of every `authorization` header with the key
/// it names, then write `SIGNATURE` in its place, as the recorder does.
fn redacted(received: &Value) -> Value {
    let mut out: serde_json::Map<String, Value> = serde_json::Map::new();
    for (path, requests) in received.as_object().expect("paths") {
        let mut list: Vec<Value> = Vec::new();
        for request in requests.as_array().expect("requests") {
            let mut request: Value = request.clone();
            for pair in request["headers"].as_array_mut().expect("headers") {
                if pair[0] != "authorization" {
                    continue;
                }
                let header: String = text(&pair[1]);
                let (token, key) = header
                    .strip_prefix("vapid t=")
                    .and_then(|rest| rest.split_once(",k="))
                    .expect("vapid header");
                let (input, signature) = token.rsplit_once('.').expect("a JWT");
                let verifying: VerifyingKey =
                    VerifyingKey::from_sec1_bytes(&unb64(key)).expect("key");
                let signature: Signature =
                    Signature::from_slice(&unb64(signature)).expect("r || s");
                verifying
                    .verify(input.as_bytes(), &signature)
                    .expect("the VAPID signature verifies");
                pair[1] = Value::from(format!("vapid t={input}.SIGNATURE,k={key}"));
            }
            list.push(request);
        }
        out.insert(path.clone(), Value::Array(list));
    }
    Value::Object(out)
}

#[test]
fn private_keys_load_as_py_vapid_reads_them() {
    let fixture: Value = fixtures();
    let directory: std::path::PathBuf =
        std::env::temp_dir().join(format!("webpush-keys-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&directory).expect("directory");
    for (index, case) in fixture["keys"].as_array().expect("keys").iter().enumerate() {
        let key: String = if case["kind"] == "file" {
            let path: std::path::PathBuf = directory.join(format!("key{index}.pem"));
            std::fs::write(&path, text(&case["key"])).expect("writes");
            path.to_string_lossy().into_owned()
        } else {
            text(&case["key"])
        };
        let built = WebPushDispatcher::new(&key, &text(&fixture["subject"]), options(&fixture));
        match case.get("public") {
            Some(public) => assert_eq!(
                built.expect("loads").vapid_public_key(),
                text(public),
                "{case}"
            ),
            None => assert!(built.is_err(), "{case}"),
        }
    }
    std::fs::remove_dir_all(&directory).expect("cleans");
}

#[test]
fn construction_refuses_what_python_refuses() {
    let fixture: Value = fixtures();
    for case in fixture["construction"].as_array().expect("cases") {
        let kwargs: &Value = &case["kwargs"];
        let mut built: WebPushDispatcherOptions = options(&fixture);
        if let Some(count) = kwargs.get("prune_after_dns_refusals") {
            built.prune_after_dns_refusals = count
                .as_u64()
                .map(|count| u32::try_from(count).expect("u32"));
        }
        if let Some(window) = kwargs.get("dns_refusal_window_seconds") {
            built.dns_refusal_window_seconds = window.as_f64().expect("seconds");
        }
        built.extra_vapid_claims = claims(&kwargs["extra_vapid_claims"]);
        let outcome = WebPushDispatcher::new(
            &text(&fixture["vapid_private_key"]),
            &text(&kwargs["vapid_subject"]),
            built,
        );
        let error: Value = outcome
            .err()
            .map_or(Value::Null, |error| Value::from(error.0));
        assert_eq!(error, case["error"], "{kwargs}");
    }
}

/// Python only fails on the first push for a bad key or a non-integer
/// `exp`; Rust refuses both at construction (D11).
#[test]
fn a_bad_key_or_exp_fails_at_construction() {
    let fixture: Value = fixtures();
    let mut built: WebPushDispatcherOptions = options(&fixture);
    built.extra_vapid_claims = claims(&json!({"exp": "soon"}));
    let error = WebPushDispatcher::new(
        &text(&fixture["vapid_private_key"]),
        &text(&fixture["subject"]),
        built,
    )
    .expect_err("exp");
    assert_eq!(error.0, "the exp claim must be an integer (got 'soon')");
    let error = WebPushDispatcher::new(
        "bm90IGEga2V5",
        &text(&fixture["subject"]),
        options(&fixture),
    )
    .expect_err("key");
    assert!(
        error
            .0
            .starts_with("vapid_private_key is not a P-256 private key"),
        "{}",
        error.0
    );
}

fn validation(result: Result<Value, ValidateError>) -> Value {
    match result {
        Ok(output) => json!({"output": output}),
        Err(ValidateError::Fields(items)) => json!({"errors": items}),
        Err(ValidateError::App(error)) => panic!("unexpected {error:?}"),
    }
}

#[test]
fn payload_and_subscription_schemas_validate_as_pydantic() {
    let fixture: Value = fixtures();
    for case in fixture["payloads"].as_array().expect("payloads") {
        let result = WebPushPayloadSchema::model_validate(&case["input"])
            .map(|payload| Value::from(payload.to_json()));
        let mut expected: Value = case.clone();
        expected.as_object_mut().expect("case").remove("input");
        assert_eq!(validation(result), expected, "{}", case["input"]);
    }
    for case in fixture["subscriptions"].as_array().expect("subscriptions") {
        let result = WebPushSubscriptionSchema::model_validate(&case["input"])
            .map(|schema| serde_json::to_value(schema).expect("serializes"));
        let mut expected: Value = case.clone();
        expected.as_object_mut().expect("case").remove("input");
        assert_eq!(validation(result), expected, "{}", case["input"]);
    }
}

#[tokio::test]
async fn check_endpoint_applies_the_egress_policy() {
    let fixture: Value = fixtures();
    for case in fixture["checks"].as_array().expect("checks") {
        let dispatcher: WebPushDispatcher = WebPushDispatcher::new(
            &text(&fixture["vapid_private_key"]),
            &text(&fixture["subject"]),
            WebPushDispatcherOptions {
                allow_private_networks: case["allow_private_networks"].as_bool().expect("bool"),
                ..options(&fixture)
            },
        )
        .expect("builds");
        let outcome: Value = match dispatcher.check_endpoint(&text(&case["endpoint"])).await {
            Ok(()) => Value::Null,
            Err(error) => error_json(&error),
        };
        assert_eq!(outcome, case["error"], "{}", case["endpoint"]);
    }
}

/// Cases where Python raises something other than a `WebPushError`, or a
/// configuration error, and Rust answers differently (D11): the index of
/// the case in `sends` and the reason.
const SEND_DEVIATIONS: [(&str, &str); 3] = [
    (
        "/s/32",
        "invalid p256dh point: Python ValueError escapes, Rust a Delivery error (HTTP None)",
    ),
    (
        "/s/33",
        "auth not base64: Python binascii.Error escapes, Rust a Delivery error (HTTP None)",
    ),
    (
        "/s/34",
        "IPv6 literal aud: Python cannot sign (WebPushConfigurationError), Rust signs and sends",
    ),
];

async fn send_case(
    fixture: &Value,
    server: &FakePushServer,
    closed: u16,
    case: &Value,
) -> (Value, Value, Value) {
    let port: u16 = if case["closed"] == true {
        closed
    } else {
        server.port
    };
    let timeout: f64 = case["timeout"].as_f64().unwrap_or(10.0);
    let session: Arc<ForwardingSession> = Arc::new(ForwardingSession::new(
        port,
        timeout,
        resolver(&fixture["resolved"]),
    ));
    let dispatcher: WebPushDispatcher = WebPushDispatcher::new(
        &text(&fixture["vapid_private_key"]),
        &text(&fixture["subject"]),
        WebPushDispatcherOptions {
            timeout,
            extra_vapid_claims: claims(&case["extra_vapid_claims"]),
            session: Some(
                Arc::clone(&session) as Arc<dyn tempest_rust_sdk::webpush::WebPushSession>
            ),
            ..options(fixture)
        },
    )
    .expect("builds");
    let endpoint: String = text(&case["endpoint"]);
    if let Some(reply) = case.get("reply") {
        server.push(
            &push_support::path_of(&endpoint),
            std::slice::from_ref(reply),
        );
    }
    let schema: WebPushSubscriptionSchema = subscription(
        &endpoint,
        case["p256dh"]
            .as_str()
            .unwrap_or(fixture["p256dh"].as_str().expect("p256dh")),
        case["auth"]
            .as_str()
            .unwrap_or(fixture["auth"].as_str().expect("auth")),
    );
    let send_options: WebPushSendOptions = WebPushSendOptions {
        ttl_seconds: case["ttl_seconds"].as_i64(),
        headers: case["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| (name.clone(), text(value)))
            .collect(),
    };
    let outcome: Value = match dispatcher
        .send(&schema, &body(&case["payload"]), &send_options)
        .await
    {
        Ok(()) => Value::Null,
        Err(error) => error_json(&error),
    };
    if let Some(delay) = case["reply"]["delay"].as_f64() {
        tokio::time::sleep(std::time::Duration::from_secs_f64(delay)).await;
    }
    (outcome, redacted(&server.take()), session.pinned())
}

#[tokio::test]
async fn send_matches_pywebpush_byte_for_byte() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let closed: u16 = closed_port().await;
    let mut compared: usize = 0;
    for case in fixture["sends"].as_array().expect("sends") {
        let endpoint: String = text(&case["endpoint"]);
        if SEND_DEVIATIONS
            .iter()
            .any(|(suffix, _)| endpoint.ends_with(suffix))
        {
            continue;
        }
        let (outcome, received, pinned) = send_case(&fixture, &server, closed, case).await;
        assert_eq!(outcome, case["error"], "{endpoint}");
        assert_eq!(received, case["received"], "{endpoint}");
        if pinned != json!([]) {
            assert_eq!(pinned, case["pinned"], "{endpoint}");
        }
        compared += 1;
    }
    assert_eq!(
        compared,
        fixture["sends"].as_array().expect("sends").len() - SEND_DEVIATIONS.len()
    );
}

#[tokio::test]
async fn unusable_subscription_keys_are_a_delivery_error_not_a_crash() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let closed: u16 = closed_port().await;
    for case in fixture["sends"].as_array().expect("sends") {
        let endpoint: String = text(&case["endpoint"]);
        if !(endpoint.ends_with("/s/32") || endpoint.ends_with("/s/33")) {
            continue;
        }
        assert!(
            !case["error"]["class"]
                .as_str()
                .expect("class")
                .starts_with("WebPush"),
            "{case}"
        );
        let (outcome, received, _) = send_case(&fixture, &server, closed, case).await;
        assert_eq!(outcome["class"], "WebPushError", "{endpoint}");
        assert!(
            outcome["message"]
                .as_str()
                .expect("message")
                .ends_with("(HTTP None)"),
            "{outcome}"
        );
        assert_eq!(received, json!({}));
    }
}

#[tokio::test]
async fn an_ipv6_literal_endpoint_is_signed_with_its_bracketed_origin() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let case: &Value = fixture["sends"]
        .as_array()
        .expect("sends")
        .iter()
        .find(|case| text(&case["endpoint"]).ends_with("/s/34"))
        .expect("the IPv6 case");
    assert_eq!(case["error"]["class"], "WebPushConfigurationError");
    let (outcome, received, pinned) = send_case(&fixture, &server, 0, case).await;
    assert_eq!(outcome, Value::Null);
    assert_eq!(pinned, json!([null]));
    let header: String = text(&received["/s/34"][0]["headers"][0][1]);
    let claims_b64: &str = header.split('.').nth(1).expect("claims");
    let claims: Value = serde_json::from_slice(&unb64(claims_b64)).expect("claims JSON");
    assert_eq!(claims["aud"], "https://[2606:4700::6810:84e5]");
}

#[tokio::test]
async fn send_many_prunes_as_python() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    for scenario in fixture["send_many"].as_array().expect("scenarios") {
        let now: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
        let clock_now: Arc<AtomicU64> = Arc::clone(&now);
        let scenario_options: &Value = &scenario["options"];
        let dispatcher: WebPushDispatcher = WebPushDispatcher::new(
            &text(&fixture["vapid_private_key"]),
            &text(&fixture["subject"]),
            WebPushDispatcherOptions {
                prune_after_dns_refusals: scenario_options["prune_after_dns_refusals"]
                    .as_u64()
                    .map(|count| u32::try_from(count).expect("u32")),
                dns_refusal_window_seconds: scenario_options["dns_refusal_window_seconds"]
                    .as_f64()
                    .unwrap_or(3600.0),
                clock: Arc::new(move || f64::from_bits(clock_now.load(Ordering::SeqCst))),
                session: Some(Arc::new(ForwardingSession::new(
                    server.port,
                    10.0,
                    resolver(&fixture["resolved"]),
                ))),
                ..options(&fixture)
            },
        )
        .expect("builds");
        for (path, replies) in scenario["replies"].as_object().expect("replies") {
            server.set(path, replies.as_array().expect("replies"));
        }
        for call in scenario["calls"].as_array().expect("calls") {
            now.store(call["at"].as_f64().expect("at").to_bits(), Ordering::SeqCst);
            let subscriptions: Vec<WebPushSubscriptionSchema> = call["endpoints"]
                .as_array()
                .expect("endpoints")
                .iter()
                .map(|endpoint| {
                    subscription(
                        &text(endpoint),
                        &text(&fixture["p256dh"]),
                        &text(&fixture["auth"]),
                    )
                })
                .collect();
            let mut gone: Vec<String> = dispatcher
                .send_many(
                    &subscriptions,
                    &WebPushBody::from("hello"),
                    &WebPushSendManyOptions {
                        max_concurrency: scenario["max_concurrency"]
                            .as_u64()
                            .map(|bound| usize::try_from(bound).expect("usize")),
                        ..WebPushSendManyOptions::default()
                    },
                )
                .await;
            gone.sort();
            let delivered: Vec<String> = server
                .take()
                .as_object()
                .expect("paths")
                .keys()
                .cloned()
                .collect();
            assert_eq!(json!(gone), call["gone"], "{call}");
            assert_eq!(json!(delivered), call["delivered_to"], "{call}");
        }
    }
}

struct ServiceRig {
    db: DatabaseConnection,
    dispatcher: WebPushDispatcher,
    apps: BTreeMap<&'static str, Router>,
    users: BTreeMap<String, Uuid>,
}

async fn service_rig(fixture: &Value, server: &FakePushServer) -> ServiceRig {
    let manager: AsyncDatabaseManager =
        AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected").clone();
    let statement = Schema::new(DbBackend::Sqlite)
        .create_table_from_entity(web_push_subscription_model::Entity);
    db.execute(&statement).await.expect("creates");
    let users: BTreeMap<String, Uuid> = fixture["service"]["users"]
        .as_object()
        .expect("users")
        .iter()
        .map(|(name, id)| (name.clone(), text(id).parse().expect("uuid")))
        .collect();
    let dispatcher: WebPushDispatcher = WebPushDispatcher::new(
        &text(&fixture["vapid_private_key"]),
        &text(&fixture["subject"]),
        WebPushDispatcherOptions {
            session: Some(Arc::new(ForwardingSession::new(
                server.port,
                10.0,
                resolver(&fixture["resolved"]),
            ))),
            ..options(fixture)
        },
    )
    .expect("builds");
    let table: Arc<BTreeMap<String, Uuid>> = Arc::new(users.clone());
    let current_user_id: CurrentUserId = Arc::new(move |parts| {
        let user: Option<Uuid> = parts
            .headers
            .get("x-user")
            .and_then(|value| value.to_str().ok())
            .and_then(|name| table.get(name).copied());
        Box::pin(async move { user.ok_or_else(|| UnauthorizedException::default().into()) })
    });
    let main: Router = make_web_push_router(
        db.clone(),
        dispatcher.clone(),
        Arc::clone(&current_user_id),
        WebPushRouterOptions {
            vapid_public_key: Some(VapidPublicKey::Dynamic(Arc::new(|| "BPUBLIC".to_owned()))),
            ..WebPushRouterOptions::default()
        },
    );
    let other: Router = make_web_push_router(
        db.clone(),
        dispatcher.clone(),
        current_user_id,
        WebPushRouterOptions {
            prefix: "/other".to_owned(),
            store_user_agent: false,
            transfer_ownership: true,
            ..WebPushRouterOptions::default()
        },
    );
    let mut apps: BTreeMap<&'static str, Router> = BTreeMap::new();
    apps.insert(
        "main",
        register_exception_handlers(main, ExceptionHandlerOptions::default()),
    );
    apps.insert(
        "other",
        register_exception_handlers(other, ExceptionHandlerOptions::default()),
    );
    ServiceRig {
        db,
        dispatcher,
        apps,
        users,
    }
}

async fn rows(rig: &ServiceRig) -> Value {
    let stored = web_push_subscription_model::Entity::find()
        .order_by_asc(web_push_subscription_model::Column::Endpoint)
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
                    "endpoint": row.endpoint,
                    "p256dh": row.p256dh,
                    "auth": row.auth,
                    "expiration_time": row.expiration_time,
                    "user_agent": row.user_agent,
                })
            })
            .collect(),
    )
}

async fn request(rig: &ServiceRig, spec: &Value) -> Value {
    let app: &Router = &rig.apps[spec["app"].as_str().unwrap_or("main")];
    let mut builder = Request::builder()
        .method(spec["method"].as_str().expect("method"))
        .uri(spec["path"].as_str().expect("path"));
    for (name, value) in spec["headers"].as_object().into_iter().flatten() {
        builder = builder.header(name.as_str(), text(value));
    }
    let payload: Body = if let Some(json) = spec.get("json") {
        builder = builder.header("content-type", "application/json");
        Body::from(serde_json::to_vec(json).expect("json"))
    } else if let Some(content) = spec.get("content") {
        Body::from(text(content))
    } else {
        Body::empty()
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

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().map(text).collect()
}

async fn call(rig: &ServiceRig, step: &Value) -> Value {
    let service =
        WebPushSubscriptionService::new(BaseRepository::new(&rig.db), rig.dispatcher.clone());
    let args: &Value = &step["args"];
    let user = || rig.users[&text(&args["user"])];
    let result: Value = match step["call"].as_str().expect("call") {
        "notify_user" => json!(
            service
                .notify_user(
                    user(),
                    &body(&args["payload"]),
                    &NotifyUserOptions {
                        ttl_seconds: args["ttl_seconds"].as_i64(),
                        exclude_endpoints: strings(&args["exclude_endpoints"]),
                    },
                )
                .await
                .expect("notifies")
        ),
        "notify_all" => {
            let mut options: NotifyAllOptions = NotifyAllOptions {
                exclude_endpoints: strings(&args["exclude_endpoints"]),
                ..NotifyAllOptions::default()
            };
            if let Some(size) = args["page_size"].as_u64() {
                options.page_size = std::num::NonZeroU64::new(size).expect("positive");
            }
            if let Some(bound) = args.get("max_concurrency") {
                options.max_concurrency = bound
                    .as_u64()
                    .map(|bound| usize::try_from(bound).expect("usize"));
            }
            json!(
                service
                    .notify_all(&body(&args["payload"]), &options)
                    .await
                    .expect("broadcasts")
            )
        }
        "prune" => json!(
            service
                .prune(&strings(&args["endpoints"]))
                .await
                .expect("prunes")
        ),
        "list_all" => {
            let mut endpoints: Vec<String> = service
                .list_all()
                .await
                .expect("lists")
                .into_iter()
                .map(|row| row.endpoint)
                .collect();
            endpoints.sort();
            json!(endpoints)
        }
        _ => {
            let mut endpoints: Vec<String> = service
                .list_for_user(user())
                .await
                .expect("lists")
                .into_iter()
                .map(|row| row.endpoint)
                .collect();
            endpoints.sort();
            json!(endpoints)
        }
    };
    json!({"result": result})
}

/// A `json_invalid` item without the decoder's own words: its position and
/// message come from `serde_json`, not from CPython's `json` (D11).
fn without_decoder_detail(answer: &Value) -> Value {
    let mut answer: Value = answer.clone();
    for item in answer["body"]["detail"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        if item["type"] == "json_invalid" {
            item["loc"] = json!(["body"]);
            item["ctx"] = json!({});
        }
    }
    answer
}

#[tokio::test]
async fn router_and_service_replay_the_python_steps() {
    let fixture: Value = fixtures();
    let server: FakePushServer = FakePushServer::start().await;
    let rig: ServiceRig = service_rig(&fixture, &server).await;
    for step in fixture["service"]["steps"].as_array().expect("steps") {
        for (path, replies) in step["replies"].as_object().into_iter().flatten() {
            server.set(path, replies.as_array().expect("replies"));
        }
        let outcome: Value = if let Some(spec) = step.get("request") {
            let answered: Value = request(&rig, spec).await;
            let expected: Value = json!({
                "status": step["status"],
                "body": serde_json::from_str::<Value>(&text(&step["body"])).expect("JSON body"),
            });
            assert_eq!(
                without_decoder_detail(&answered),
                without_decoder_detail(&expected),
                "{spec}"
            );
            answered
        } else {
            let answered: Value = call(&rig, step).await;
            assert_eq!(answered["result"], step["result"], "{step}");
            answered
        };
        let received: Value = server.take();
        let delivered: Vec<&String> = received.as_object().expect("paths").keys().collect();
        let deliveries: usize = received
            .as_object()
            .expect("paths")
            .values()
            .map(|list| list.as_array().expect("list").len())
            .sum();
        assert_eq!(
            json!(delivered),
            step["delivered_to"],
            "{step} -> {outcome}"
        );
        assert_eq!(json!(deliveries), step["deliveries"], "{step}");
        assert_eq!(rows(&rig).await, step["rows"], "{step}");
    }
}
