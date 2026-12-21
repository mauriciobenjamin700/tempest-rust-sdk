# RevenueCat: in-app subscriptions

Receive, authenticate and deduplicate `RevenueCat` webhooks (App Store and
Google Play), normalize all twenty-one documented event types into one
subscription state, and reconcile customers through the REST API v1. Port of
`tempest_fastapi_sdk.integrations.subscriptions.revenuecat`, compared byte for
byte with Python v1.0.0 in `tests/revenuecat_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "api", "sqlite", "settings"] }
```

The `http` feature, the same extra as Python, brings the enums, schemas,
`normalize`, authentication helpers, and `RevenueCatClient`. The
`RevenueCatWebhookDelivery` extractor requires `api`; the inbox-backed router
requires `api` and `db` (`sqlite` or `postgres`).

## Authenticate webhooks

`RevenueCat` supports two authentication layers:

- an `Authorization` value configured in the dashboard (`verify_authorization`,
  accepting or omitting a `Bearer ` prefix on either side);
- optional HMAC-SHA256 signing in `X-RevenueCat-Webhook-Signature: t=<ts>,v1=<hex>`
  computed over `"<timestamp>.<raw_body>"` (`verify_signature`, 300 s default
  window).

Both comparisons run in constant time, and an empty secret fails closed.

```rust
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    VerifySignatureOptions, sign_payload, verify_authorization, verify_signature,
};

assert!(verify_authorization("Bearer secret-val", "secret-val"));
assert!(!verify_authorization("", ""));

let body: &[u8] = br#"{"api_version":"1.0","event":{"id":"evt-1","type":"RENEWAL"}}"#;
let header: String = sign_payload(body, "whsec_rc", 1_700_000_000).unwrap();
assert!(verify_signature(
    body,
    &header,
    "whsec_rc",
    VerifySignatureOptions {
        now: Some(1_700_000_060.0),
        ..VerifySignatureOptions::default()
    },
));
assert!(!verify_signature(
    body,
    &header,
    "whsec_rc",
    VerifySignatureOptions {
        now: Some(1_700_000_400.0),
        ..VerifySignatureOptions::default()
    },
));
```

## Normalize events

`parse_webhook` validates the payload (requires non-empty `event.id` and
`event.type`, preserves unknown fields in `extra`, and excludes
`subscriber_attributes` from serialization) and `normalize` reduces any event
into a `SubscriptionSnapshot`. Unknown event types map to
`SubscriptionStatusEnum::Unknown` instead of failing.

```rust
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    SubscriptionStatusEnum, normalize, parse_webhook,
};

let raw: &[u8] = br#"{
    "api_version": "1.0",
    "event": {
        "id": "evt-42",
        "type": "CANCELLATION",
        "cancel_reason": "CUSTOMER_SUPPORT",
        "app_user_id": "user-7",
        "entitlement_ids": null,
        "subscriber_attributes": {"$email": {"value": "person@example.com"}}
    }
}"#;
let webhook = parse_webhook(raw).unwrap();
assert_eq!(webhook.event.entitlement_ids, Vec::<String>::new());
assert!(webhook.event.subscriber_attributes.contains_key("$email"));
assert!(serde_json::to_value(&webhook).unwrap()["event"].get("subscriber_attributes").is_none());

let snapshot = normalize(&webhook.event);
assert_eq!(snapshot.status, SubscriptionStatusEnum::Refunded);
assert_eq!(snapshot.reason.as_deref(), Some("CUSTOMER_SUPPORT"));
```

## Router with `WebhookInbox`

`make_revenuecat_webhook_router` mounts `POST /webhooks/revenuecat`,
authenticates the delivery, records it once in `WebhookInbox` under
`("revenuecat", event.id)` without persisting `subscriber_attributes`, and
answers `200` with `RevenueCatWebhookAck` before any business logic runs.

```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ConnectionTrait, DbBackend, Schema};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, DatabaseOptions, WebhookInbox, WebhookInboxOptions,
    webhook_event_indexes,
};
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    RevenueCatWebhookRouterOptions, make_revenuecat_webhook_router,
};
use tower::ServiceExt;

mod rc_inbox {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RcInboxModel", webhook_event)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rc_inbox_events")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db = manager.connection().unwrap();
let schema = Schema::new(DbBackend::Sqlite);
db.execute(&schema.create_table_from_entity(rc_inbox::Entity)).await.unwrap();
for index in webhook_event_indexes::<rc_inbox::Entity>() {
    db.execute(&index).await.unwrap();
}

let inbox = WebhookInbox::<rc_inbox::Entity>::new(db, WebhookInboxOptions::default());
let app = register_exception_handlers(
    make_revenuecat_webhook_router(
        inbox,
        Some("whk-secret".into()),
        RevenueCatWebhookRouterOptions::default(),
    )
    .unwrap(),
    ExceptionHandlerOptions::default(),
);

let body = r#"{"api_version":"1.0","event":{"id":"evt-1","type":"RENEWAL"}}"#;
let req = Request::post("/webhooks/revenuecat")
    .header("Authorization", "whk-secret")
    .body(Body::from(body))
    .unwrap();
assert_eq!(app.oneshot(req).await.unwrap().status(), StatusCode::OK);
# });
```

When you write your own route without `WebhookInbox`, layer
`Extension(RevenueCatWebhookVerification)` and extract
`RevenueCatWebhookDelivery` directly in the handler (D15).

## Reconciliation: `RevenueCatClient`

`RevenueCatClient::get_subscriber` calls `GET /v1/subscribers/{app_user_id}`
with full percent-encoding (handling `$RCAnonymousID:...`), without sending
`X-Platform`, using an `HttpClient` from `revenuecat_http_client` or directly
from `RevenueCatSettings::revenuecat_kwargs()`.

```rust
use tempest_rust_sdk::http_client::HttpClient;
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    RevenueCatClient, RevenueCatHttpClientOptions, revenuecat_http_client,
};
use tempest_rust_sdk::settings::{BaseAppSettings, RevenueCatSettings, SettingsSources};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let http = revenuecat_http_client("sk_test", RevenueCatHttpClientOptions::default())?;
let client = RevenueCatClient::new(http);
let info = client.get_subscriber("user-1456").await?;
let _ = info.subscriber.entitlements.len();

let settings = RevenueCatSettings::load_from(
    SettingsSources::new().with_env("REVENUECAT_API_KEY", "sk_test"),
)?;
let from_settings = RevenueCatClient::new(HttpClient::new(settings.revenuecat_kwargs().into())?);
let _ = from_settings;
# Ok(())
# }
```

!!! warning "The endpoint is *Get or Create*"
    `RevenueCat` creates the customer and answers `201` when it has never seen
    the `app_user_id`. Reconcile only ids that came from a webhook or from your
    own users table.

## Different from Python

- `make_revenuecat_webhook_dependency` becomes the `RevenueCatWebhookDelivery`
  extractor with `Extension(RevenueCatWebhookVerification)` (D15).
  `SecretSource` is an enum (`Static` / `Dynamic(&Parts)`).
- On `RevenueCatEvent`, the JSON `type` field is named `event_type`
  (`#[serde(rename = "type")]`), since `type` is a reserved keyword in Rust.
- `RevenueCatSubscription::store_transaction_id` uses the closed
  `StoreTransactionId` enum (`String` or `Int`), preserving both wire shapes.
- `RevenueCatWebhookRouterOptions` omits FastAPI OpenAPI metadata (`tags`,
  `include_in_schema`, `docs_locale`).

## Recap

- `verify_authorization` and `verify_signature` authenticate deliveries in
  constant time and fail closed without a secret.
- `parse_webhook` keeps unknown fields and never serializes
  `subscriber_attributes`; `normalize` maps all 21 event types into
  `SubscriptionSnapshot`.
- `make_revenuecat_webhook_router` deduplicates in `WebhookInbox` and answers
  `200` with `RevenueCatWebhookAck`.
- `RevenueCatClient::get_subscriber` reconciles customers on the REST API v1.
