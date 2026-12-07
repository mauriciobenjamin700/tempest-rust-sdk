//! Contract tests: `make_sse_router` answers as Python's `make_sse_router`.
//!
//! `tests/fixtures/sse.json` (`router`) is recorded by
//! `scripts/python_sse_fixtures.py` from a FastAPI app whose current user
//! comes from `X-User` and whose fallback user from `X-Fallback`. Python
//! signs tickets on a frozen clock; here the ticket is compared by its
//! claims and lifetime. A stream answered `200` is checked by publishing on
//! the channel Python subscribed to and reading the frame back.

#![cfg(all(feature = "sse", feature = "auth"))]

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::http::request::Parts;
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
use tempest_rust_sdk::authz::{UserGetter, user_getter};
use tempest_rust_sdk::exceptions::{AppError, UnauthorizedException};
use tempest_rust_sdk::sse::{
    ChannelFor, DEFAULT_SSE_TICKET_TTL, PublishOptions, SSE_CHANNEL_CLAIM, SSE_TICKET_ERROR,
    SseBroker, SseBrokerOptions, SseRouterOptions, make_sse_router,
};
use tower::ServiceExt;

const FIXTURES: &str = include_str!("fixtures/sse.json");

fn header_user(parts: &Parts, name: &str) -> Option<String> {
    parts
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

fn current_user() -> UserGetter<String> {
    user_getter(|parts: &mut Parts| {
        let user: Option<String> = header_user(parts, "x-user");
        Box::pin(async move {
            user.map(Some)
                .ok_or_else(|| AppError::from(UnauthorizedException::default()))
        })
    })
}

fn fallback_user() -> UserGetter<String> {
    user_getter(|parts: &mut Parts| {
        let user: Option<String> = header_user(parts, "x-fallback");
        Box::pin(async move { Ok(user) })
    })
}

fn app(configuration: &Value, broker: SseBroker, secret: &str) -> Router {
    let channel_prefix: String = configuration
        .get("channel_prefix")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let channel_for: ChannelFor<String> =
        Arc::new(move |user: &String| format!("{channel_prefix}{user}"));
    let defaults: SseRouterOptions<String> = SseRouterOptions::default();
    let options: SseRouterOptions<String> = SseRouterOptions {
        fallback_user: configuration
            .get("fallback")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            .then(fallback_user),
        prefix: configuration
            .get("prefix")
            .and_then(Value::as_str)
            .map_or(defaults.prefix, ToOwned::to_owned),
        ticket_ttl: configuration
            .get("ticket_ttl_seconds")
            .and_then(Value::as_u64)
            .map(Duration::from_secs),
        ticket_param: configuration
            .get("ticket_param")
            .and_then(Value::as_str)
            .map_or(defaults.ticket_param, ToOwned::to_owned),
    };
    let tokens: Arc<JwtUtils> = Arc::new(JwtUtils::new(secret, JwtOptions::default()));
    let router: Router = make_sse_router(broker, tokens, current_user(), channel_for, options)
        .expect("valid options");
    register_exception_handlers(router, ExceptionHandlerOptions::default())
}

fn decode_unverified(ticket: &str) -> Map<String, Value> {
    let segment: &str = ticket.split('.').nth(1).expect("payload segment");
    let mut padded: String = segment.replace('-', "+").replace('_', "/");
    while !padded.len().is_multiple_of(4) {
        padded.push('=');
    }
    let bytes: Vec<u8> = base64_decode(&padded);
    serde_json::from_slice(&bytes).expect("claims")
}

fn base64_decode(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits: u32 = 0;
    let mut count: u32 = 0;
    let mut decoded: Vec<u8> = Vec::new();
    for byte in text.bytes().filter(|byte| *byte != b'=') {
        let index: u32 = u32::try_from(
            ALPHABET
                .iter()
                .position(|item| *item == byte)
                .expect("base64"),
        )
        .expect("index");
        bits = (bits << 6) | index;
        count += 6;
        if count >= 8 {
            count -= 8;
            decoded.push(u8::try_from((bits >> count) & 0xff).expect("byte"));
        }
    }
    decoded
}

/// What is compared of a ticket: its type, channel, lifetime and claim
/// names, since `iat` / `exp` come from the clock.
fn ticket_summary(claims: &Map<String, Value>, expires_in: &Value) -> Value {
    let lifetime: i64 = claims["exp"].as_i64().expect("exp") - claims["iat"].as_i64().expect("iat");
    json!({
        "typ": claims["typ"],
        "ch": claims[SSE_CHANNEL_CLAIM],
        "lifetime": lifetime,
        "expires_in": expires_in,
        "keys": claims.keys().collect::<Vec<&String>>(),
    })
}

/// The whole body as text, or `None` when it is still open after one second:
/// a stream where Python answered with a finite body must fail the case, not
/// hang the test.
async fn finite_body(body: Body) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(1), to_bytes(body, usize::MAX))
        .await
        .ok()
        .map(|bytes| String::from_utf8(bytes.expect("body").to_vec()).expect("utf-8"))
}

fn channel_of(body: &str) -> Option<String> {
    body.strip_prefix("event: channel\ndata: ")
        .and_then(|rest| rest.strip_suffix("\n\n"))
        .map(ToOwned::to_owned)
}

#[tokio::test]
async fn every_router_request_matches_python() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    let router_fixture: &Value = &fixtures["router"];
    assert_eq!(router_fixture["ticket_error"], json!(SSE_TICKET_ERROR));
    assert_eq!(router_fixture["channel_claim"], json!(SSE_CHANNEL_CLAIM));
    assert_eq!(
        router_fixture["default_ticket_ttl"],
        json!(DEFAULT_SSE_TICKET_TTL.as_secs())
    );
    let secret: &str = router_fixture["secret"].as_str().expect("secret");
    let mut failures: Vec<String> = Vec::new();
    for case in router_fixture["cases"].as_array().expect("cases") {
        let name: &str = case["configuration"].as_str().expect("name");
        let configuration: &Value = &router_fixture["configurations"][name];
        let broker: SseBroker = SseBroker::new(SseBrokerOptions {
            heartbeat_seconds: None,
            ..SseBrokerOptions::default()
        });
        let request: &Value = &case["request"];
        let mut builder = Request::builder()
            .method(request["method"].as_str().expect("method"))
            .uri(request["path"].as_str().expect("path"));
        for (key, value) in request["headers"].as_object().expect("headers") {
            builder = builder.header(key, value.as_str().expect("value"));
        }
        let response: Response = app(configuration, broker.clone(), secret)
            .oneshot(builder.body(Body::empty()).expect("request"))
            .await
            .expect("infallible");
        let status: u16 = response.status().as_u16();
        let mut headers: Map<String, Value> = Map::new();
        for key in [
            "content-type",
            "www-authenticate",
            "cache-control",
            "x-accel-buffering",
        ] {
            if let Some(value) = response.headers().get(key) {
                headers.insert(key.to_owned(), json!(value.to_str().expect("ascii")));
            }
        }
        let expected_body: &str = case["body"].as_str().expect("body");
        let mut actual: Value = json!({"status": status, "headers": headers});
        let mut wanted: Value = json!({"status": case["status"], "headers": case["headers"]});
        if let Some(channel) = (status == 200).then(|| channel_of(expected_body)).flatten() {
            broker
                .publish(
                    &channel,
                    channel.as_str(),
                    PublishOptions {
                        event: Some("channel".to_owned()),
                        ..PublishOptions::default()
                    },
                )
                .await
                .expect("publish");
            let mut frames = response.into_body().into_data_stream();
            let frame = tokio::time::timeout(Duration::from_secs(1), frames.next())
                .await
                .ok()
                .flatten()
                .map(|frame| String::from_utf8(frame.expect("frame").to_vec()).expect("utf-8"));
            actual["body"] = json!(frame);
            wanted["body"] = json!(expected_body);
        } else if let Some(claims) = case.get("claims") {
            let body: Value = serde_json::from_slice(
                &to_bytes(response.into_body(), usize::MAX)
                    .await
                    .expect("body"),
            )
            .expect("JSON");
            let decoded: Map<String, Value> =
                decode_unverified(body["ticket"].as_str().expect("ticket"));
            let python: Value = serde_json::from_str(expected_body).expect("JSON");
            actual["body"] = ticket_summary(&decoded, &body["expires_in"]);
            wanted["body"] =
                ticket_summary(claims.as_object().expect("claims"), &python["expires_in"]);
        } else {
            actual["body"] = json!(finite_body(response.into_body()).await);
            wanted["body"] = json!(expected_body);
        }
        if actual != wanted {
            failures.push(format!(
                "{name} {request}\n  rust:   {actual}\n  python: {wanted}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_ticket_ttl_under_one_second_is_refused() {
    let fixtures: Value = serde_json::from_str(FIXTURES).expect("valid JSON");
    for case in fixtures["router"]["ttl_errors"]
        .as_array()
        .expect("ttl_errors")
    {
        let seconds: f64 = case["seconds"].as_f64().expect("seconds");
        if seconds < 0.0 {
            continue;
        }
        let channel_for: ChannelFor<String> = Arc::new(Clone::clone);
        let result = make_sse_router(
            SseBroker::new(SseBrokerOptions::default()),
            Arc::new(JwtUtils::new("s3cret", JwtOptions::default())),
            current_user(),
            channel_for,
            SseRouterOptions {
                ticket_ttl: Some(Duration::from_secs_f64(seconds)),
                ..SseRouterOptions::default()
            },
        );
        let error: Value = result
            .err()
            .map_or(Value::Null, |error| json!(error.to_string()));
        assert_eq!(error, case["error"], "{seconds}");
    }
}
