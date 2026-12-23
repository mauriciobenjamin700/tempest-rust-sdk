# Fakes and test checks

A test that calls the real WhatsApp, LinkedIn or mail server is slow, fails
for no reason and may message a real person. The `testing::fakes` module has
an in-memory stand-in for each third party: you say what it answers, run your
code and check what went out. None of them needs a credential or opens a
connection.

```toml
[dev-dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["testing"] }
```

The `testing` feature turns on no integration. Each fake appears when the
feature of its integration is on too:

| Fake | Features besides `testing` | Stands in for |
| --- | --- | --- |
| `FakeEmailUtils` | `email` | `EmailUtils`, through `mailer()` |
| `FakeObjectStorageClient` | `storage` | `SubjectStorageClient`, `DownloadableStore` |
| `FakePushDispatcher` | `webpush` | `PushDispatcher` |
| `FakeZapClient` | `http` | `ZapClient`, through `client()` |
| `FakeLinkedInClient` | `http` | `LinkedInClient`, through `client()` |
| `FakeRevenueCatClient` | `http` | `RevenueCatClient`, through `client()` |
| `FakeApifyClient` | `http` | `ApifyClientProtocol` |
| `FakeGeocodingBackend` | `geo` | `GeocodingBackend` |
| `FakeRoutingBackend` | `geo` | `RoutingBackend` |
| `FakePlacesBackend` | `geo` | `PlacesBackend`, `BoundingBoxPlacesBackend` |
| `FakeGmapsScraperClient` | `geo`, `http` | `PlacesBackend`, or `GmapsScraperClient` through `client()` |
| `FakeTextBackend` | none | `TextBackend`, `ChatBackend` |
| `FakeToolStreamingBackend` | none | `ToolCallingBackend`, `ToolStreamingBackend` |
| `FakeStructuredBackend` | none | `StructuredTextBackend` |
| `FakeModerationBackend` | none | `ModerationBackend` |
| `FakeWebSearchBackend` | `http` | `WebSearchBackend` |
| `FakePixProvider` | none | `PixProvider`, `PixRefundProvider` |
| `FakeCardProvider` | none | `CardProvider` |
| `FakePayoutProvider` | none | `PayoutProvider` |

## When the application takes a trait

The fake implements the trait, so it goes where the backend goes. A clone
shares the state of the original: give one to the service and keep the other.

```rust
use std::sync::Arc;

use tempest_rust_sdk::geo::{Coordinate, GeocodingBackend};
use tempest_rust_sdk::testing::fakes::{FakeGeocodingBackend, FakePlaceOptions};

struct StoreService {
    geocoder: Arc<dyn GeocodingBackend>,
}

impl StoreService {
    async fn locate(&self, address: &str) -> Option<Coordinate> {
        let place = self.geocoder.geocode(address).await.ok()??;
        Some(place.coordinate)
    }
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeGeocodingBackend::default();
let paulista = Coordinate::new(-23.5614, -46.6559);
fake.add_place("Avenida Paulista", paulista, FakePlaceOptions::default());
let service = StoreService { geocoder: Arc::new(fake.clone()) };

assert_eq!(service.locate("avenida paulista").await, Some(paulista));
assert_eq!(fake.queries(), ["avenida paulista"]);
# });
```

## When the application takes a concrete client

`ZapInbox`, for one, asks for a `ZapClient`. There the fake hands out the
**real** client, through `client()`. Its requests are answered inside the
process, with no network. The validation, the URL building and the response
parsing your test runs are the production ones.

```rust
use tempest_rust_sdk::integrations::messaging::zap::{SendTextRequest, ZapClient, ZapClientError};
use tempest_rust_sdk::testing::fakes::FakeZapClient;

async fn notify(zap: &ZapClient, phone: &str, order: &str) -> Result<(), ZapClientError> {
    let text = SendTextRequest {
        to: phone.to_owned(),
        text: format!("Order {order} left"),
        ..SendTextRequest::default()
    };
    zap.send_text(&text, Some(order)).await.map(|_| ())
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeZapClient::default();
notify(&fake.client(), "5511999999999", "42").await.expect("accepted");
notify(&fake.client(), "5511999999999", "42").await.expect("deduplicated");

let sent = fake.sent_to("5511999999999");
assert_eq!(sent.len(), 1);
assert_eq!(sent[0].body.text, "Order 42 left");
# });
```

The second send used the same idempotency key, so the fake answered `deduped`
and kept no second message, as the gateway does.

!!! note "What the client refuses never reaches the fake"
    An invalid phone is refused by `ZapClient` before sending. That call is
    not in `calls()` and does not use up a queued failure.

## Making the next call fail

`fail_next` queues a failure; each call uses one. On the fakes with
`client()`, the failure is a `FakeHttpFailure`: a status, a read timeout or a
refused connection. The client turns it into the error production would give.

```rust
use serde_json::json;
use tempest_rust_sdk::integrations::subscriptions::revenuecat::RevenueCatClientError;
use tempest_rust_sdk::testing::fakes::{FakeHttpFailure, FakeRevenueCatClient};

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeRevenueCatClient::default();
fake.set_subscriber("user-1", Default::default());
fake.fail_next(FakeHttpFailure::status(503, json!({"message": "down"})));
fake.fail_next(FakeHttpFailure::ReadTimeout);

let client = fake.client();
assert!(matches!(
    client.get_subscriber("user-1").await,
    Err(RevenueCatClientError::Status(response)) if response.status == 503
));
assert!(client.get_subscriber("user-1").await.is_err());
assert!(client.get_subscriber("user-1").await.is_ok());
assert_eq!(fake.calls().len(), 3);
# });
```

On the fakes that implement a trait, the failure is the trait's own error
(`GeocodingError`, `PushError`, `StorageError`...). To see the push service
drop a dead device, use `PushError::gone`.

`calls()` lists the methods called, the failed ones included. The fake's
client neither retries nor opens the circuit: one queued failure is one failed
call.

## E-mail and files

```rust
use tempest_rust_sdk::email::SendOptions;
use tempest_rust_sdk::storage::PutObjectOptions;
use tempest_rust_sdk::testing::fakes::{FakeEmailUtils, FakeObjectStorageClient};

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let email = FakeEmailUtils::default();
email
    .mailer()
    .send(["ana@example.test"], "Activation", "Your link", SendOptions::default())
    .await
    .expect("sent");
assert_eq!(email.sent_to("ana@example.test")[0].subject, "Activation");

let storage = FakeObjectStorageClient::default();
storage.put_object("a.txt", "hello", PutObjectOptions::default()).await.expect("stored");
storage.fail_delete(["a.txt"]);
assert!(storage.remove_object("a.txt", None).await.is_err());
assert_eq!(storage.objects()["a.txt"], "hello");
# });
```

`FakeEmailUtilsOptions::template_dir` points to your templates:
`render_template` renders the same HTML as production.

## Payments

`FakePixProvider`, `FakeCardProvider` and `FakePayoutProvider` keep everything in memory.
`advance` takes a charge to any state, the ones no sandbox reaches included, and answers the
event the provider would send. `fail_after_next_refund` refunds and **loses the answer**, so
you can see whether your retry refunds twice:

```rust
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PaymentStatusEnum, PixChargeRequest, PixProvider, PixRefund, PixRefundProvider,
};
use tempest_rust_sdk::testing::fakes::FakePixProvider;

async fn refund_ticket(
    provider: &dyn PixRefundProvider,
    charge_id: &str,
) -> Result<PixRefund, PaymentError> {
    let mut last: Result<PixRefund, PaymentError> =
        Err(PaymentError::Failed("never tried".into()));
    for _ in 0..3 {
        last = provider
            .refund_pix_charge(charge_id, Some(4_500), "ticket-42-refund")
            .await;
        if !matches!(last, Err(PaymentError::Failed(_))) {
            break;
        }
    }
    last
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakePixProvider::default();
let request = PixChargeRequest::new(12_000, "order-42").unwrap();
let charge = fake.create_pix_charge(&request).await.unwrap();
let id = &charge.provider_charge_id;
fake.advance(id, PaymentStatusEnum::Paid).unwrap();

fake.fail_after_next_refund(PaymentError::Failed("the answer was lost".into()));
let refund = refund_ticket(&fake, id).await.unwrap();

assert_eq!(refund.refunded_cents, 4_500);
assert_eq!(fake.refunds()[id].len(), 1);
# });
```

- `FakeCardProvider::decline_next` declines the next card. A decline is an answer, not an
  error.
- On `FakePayoutProvider`, queue `PayoutError::Rejected` to see the balance given back and
  `PayoutError::Failed` to see the debit kept.
- The webhook of `FakePixProvider` is a `FakePixWebhookEvent`, with the charge id and the
  state.

!!! warning "What changes from one provider to another"
    A charge refunded in full is `Refunded` in the fake and stays `Paid` at OpenPix: check the
    refund with `get_refunded_cents`, not with the status. Cancelling answers the whole charge
    in the fake and only the id at OpenPix.

## Language models

`FakeTextBackend` answers from the queue of `queue` and, once empty, echoes the
prompt (`"[fake] ..."`). The stream comes out word by word.
`FakeToolStreamingBackend` can ask for tools too:

```rust
use serde_json::json;
use tempest_rust_sdk::genai::{ChatMessage, GenAiError, GenerationOptions, TextBackend, ToolCall};
use tempest_rust_sdk::testing::fakes::FakeToolStreamingBackend;

async fn asks_for_a_tool(backend: &dyn TextBackend, question: &str) -> Result<bool, GenAiError> {
    let Some(caller) = backend.tool_calling() else {
        return Ok(false);
    };
    let reply = caller
        .chat_with_tools(&[ChatMessage::user(question)], &[], GenerationOptions::default())
        .await?;
    Ok(!reply.tool_calls.is_empty())
}

# tokio::runtime::Runtime::new().unwrap().block_on(async {
let fake = FakeToolStreamingBackend::default();
let call = ToolCall::from_value(&json!({"function": {"name": "clock", "arguments": {}}}));
fake.queue_tool_calls([call], "");
fake.queue(["It is 10am."]);

assert!(asks_for_a_tool(&fake, "What time is it?").await.unwrap());
assert!(!asks_for_a_tool(&fake, "Thanks").await.unwrap());
assert_eq!(fake.prompts(), ["What time is it?", "Thanks"]);
# });
```

`FakeStructuredBackend` returns the structs you queued, validated by their
`Schema`. There is no default reply: with an empty queue the call fails and names
the struct that was missing. It also has the `generate_structured` of
`OllamaGenerator`. `FakeModerationBackend` flags the texts with what you gave to
`flag` or `flag_as`, and lets the others through. `FakeWebSearchBackend` returns what `add_results`
kept for that query, and nothing for any other.

## WhatsApp webhooks

`make_zap_inbound` and `make_zap_status` build the body the gateway would
send, and `sign_zap_webhook` signs it:

```rust
use tempest_rust_sdk::integrations::messaging::zap::webhook_verifier;
use tempest_rust_sdk::testing::fakes::{ZapInboundOptions, make_zap_inbound, sign_zap_webhook};

let message = make_zap_inbound(ZapInboundOptions {
    text: Some("Where is my order?".to_owned()),
    ..ZapInboundOptions::default()
});
let body = serde_json::to_vec(&message).unwrap();
let signature = sign_zap_webhook(&body, "webhook-secret").unwrap();
assert!(webhook_verifier("webhook-secret").unwrap().verify(&body, &signature));
```

## Signing in to the admin panel

The panel's login requires the CSRF token of the form. `admin_login` does what
a browser does: opens the page, keeps the cookie, reads the hidden field and
submits. Send the `cookie` of the answer on the next requests. It needs the
`admin` feature.

```rust
use axum::Router;
use axum::http::StatusCode;
use tempest_rust_sdk::testing::{AdminLoginOptions, admin_login};

async fn sign_in(app: &Router) -> String {
    let login = admin_login(app, "root@example.test", "secret", AdminLoginOptions::default())
        .await
        .expect("the login form");
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    login.cookie
}
```

A wrong password is not an error: look at `status`. `admin_csrf_token` reads
only the token, from any panel page with a form.

## Documented schemas

`assert_schema_metadata` fails when a field of the OpenAPI document has no
description or example. A field that holds another schema only needs the
description. It needs the `openapi` feature.

```rust
use tempest_rust_sdk::testing::{assert_schema_metadata, schema_metadata_findings};
use utoipa::{OpenApi, ToSchema};

#[derive(ToSchema)]
struct ProductSchema {
    /// Name shown in the catalog.
    #[schema(examples("Coffee"))]
    name: String,
}

#[derive(ToSchema)]
struct DraftSchema {
    price: i64,
}

#[derive(OpenApi)]
#[openapi(components(schemas(ProductSchema)))]
struct ApiDoc;

#[derive(OpenApi)]
#[openapi(components(schemas(DraftSchema)))]
struct DraftDoc;

assert_schema_metadata(&ApiDoc::openapi());
let findings = schema_metadata_findings(&DraftDoc::openapi());
assert_eq!(findings[0].render(), "DraftSchema.price: missing description, examples");
```

!!! note "Different from Python"
    Python walks the classes of a module and also asks for a `title`. Rust
    cannot list the types of a module, so the check reads the document, and
    `derive(ToSchema)` takes no `title` on a field. A schema outside the
    document is not checked.

## Erasing a data subject

`assert_subject_graph_valid` fails when a new foreign key would block the
erasure of a data subject. In a service, build the tables with
`TableMetadata::of::<user::Entity>()`; see [Privacy](privacy.md).

```rust
use sea_orm::ColumnType;
use tempest_rust_sdk::privacy::{
    ColumnMetadata, ForeignKeyMetadata, OnDeleteAction, SubjectGraph, SubjectGraphOptions,
    TableMetadata,
};
use tempest_rust_sdk::testing::assert_subject_graph_valid;

let id = ColumnMetadata {
    name: "id".to_owned(),
    column_type: ColumnType::Uuid,
    nullable: false,
    primary_key: true,
    secret: false,
};
let users = TableMetadata {
    name: "users".to_owned(),
    columns: vec![id.clone()],
    foreign_keys: Vec::new(),
};
let owner = ColumnMetadata { name: "user_id".to_owned(), primary_key: false, ..id.clone() };
let orders = TableMetadata {
    name: "orders".to_owned(),
    columns: vec![id, owner],
    foreign_keys: vec![ForeignKeyMetadata::new(
        "user_id",
        "users",
        "id",
        Some(OnDeleteAction::Cascade),
    )],
};
let graph = SubjectGraph::new([users, orders], "users", SubjectGraphOptions::default()).unwrap();
assert_subject_graph_valid(&graph);
```

## Recap

- Trait: pass the fake. Concrete client: pass `fake.client()` or
  `fake.mailer()`.
- `fail_next` makes the next call fail; `calls()` shows what ran.
- `admin_login`, `assert_schema_metadata` and `assert_subject_graph_valid`
  cover the panel, the API documentation and data erasure.
