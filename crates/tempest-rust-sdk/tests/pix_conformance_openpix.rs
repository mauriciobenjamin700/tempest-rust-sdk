//! The Pix fake and the `OpenPix` adapter under the same suite.
#![cfg(all(feature = "openpix", feature = "testing"))]

mod pix_conformance;

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use pix_conformance::{Stage, conforms};
use serde_json::{Value, json};
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions};
use tempest_rust_sdk::integrations::payment::adapters::OpenPixPixProvider;
use tempest_rust_sdk::integrations::payment::openpix::{OpenPixClient, parse_event};
use tempest_rust_sdk::integrations::payment::{
    PaymentError, PaymentStatusEnum, PixPaymentEvent, PixRefundProvider, PixWebhookProvider,
};
use tempest_rust_sdk::retry::RetryPolicy;
use tempest_rust_sdk::testing::fakes::FakePixProvider;

type Answer = (StatusCode, Json<Value>);

struct FakeStage(FakePixProvider);

impl Stage for FakeStage {
    fn provider(&self) -> Arc<dyn PixRefundProvider> {
        Arc::new(self.0.clone())
    }

    fn reach(&self, charge_id: &str, status: PaymentStatusEnum) -> PixPaymentEvent {
        self.0.advance(charge_id, status).expect("a charge")
    }

    fn applied(&self, charge_id: &str) -> usize {
        self.0.refunds().get(charge_id).map_or(0, Vec::len)
    }

    fn lose_next_refund_answer(&self) {
        self.0
            .fail_after_next_refund(PaymentError::Failed("the answer was lost".into()));
    }
}

/// `OpenPix` as its document describes it. What it answers to a refund id
/// used twice, to a refund above the balance, to a refund of an open charge
/// and to the cancellation of a paid one is not documented: here they are the
/// `400` the document gives to every refusal, and the adapter relies on none.
#[derive(Default)]
struct Account {
    charges: Vec<Value>,
    refunds: Vec<(String, Value)>,
    lose_next_refund: bool,
    lists_down: usize,
}

type Shared = Arc<Mutex<Account>>;

fn lock(account: &Shared) -> MutexGuard<'_, Account> {
    account.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refuse(message: &str) -> Answer {
    (StatusCode::BAD_REQUEST, Json(json!({"error": message})))
}

fn accept(body: Value) -> Answer {
    (StatusCode::OK, Json(body))
}

impl Account {
    fn charge(&mut self, id: &str) -> Option<&mut Value> {
        self.charges
            .iter_mut()
            .find(|charge| charge["globalID"] == id || charge["correlationID"] == id)
    }
}

async fn create(State(account): State<Shared>, Json(sent): Json<Value>) -> Answer {
    let mut account = lock(&account);
    let reference: String = sent["correlationID"].as_str().expect("an id").to_owned();
    if let Some(charge) = account.charge(&reference) {
        return accept(json!({"charge": charge}));
    }
    let number: usize = account.charges.len() + 1;
    let charge: Value = json!({
        "value": sent["value"],
        "globalID": format!("Q2hhcmdl/{number}=="),
        "identifier": format!("charge{number:04}"),
        "correlationID": reference,
        "status": "ACTIVE",
        "brCode": "00020101021226980014br.gov.bcb.pix",
    });
    account.charges.push(charge.clone());
    accept(json!({"charge": charge}))
}

async fn read(State(account): State<Shared>, Path(id): Path<String>) -> Answer {
    match lock(&account).charge(&id) {
        Some(charge) => accept(json!({"charge": charge})),
        None => refuse("charge not found"),
    }
}

async fn delete(State(account): State<Shared>, Path(id): Path<String>) -> Answer {
    let mut account = lock(&account);
    match account.charge(&id) {
        Some(charge) if charge["status"] == "ACTIVE" => {}
        _ => return refuse("charge cannot be deleted"),
    }
    account.charges.retain(|charge| charge["globalID"] != id);
    accept(json!({"status": "OK", "id": id}))
}

async fn list(State(account): State<Shared>, Path(id): Path<String>) -> Answer {
    let mut account = lock(&account);
    if account.lists_down > 0 {
        account.lists_down -= 1;
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
    }
    let refunds: Vec<&Value> = account
        .refunds
        .iter()
        .filter(|(charge, _)| *charge == id)
        .map(|(_, refund)| refund)
        .collect();
    accept(json!({"refunds": refunds}))
}

async fn refund(
    State(account): State<Shared>,
    Path(id): Path<String>,
    Json(sent): Json<Value>,
) -> Answer {
    let mut account = lock(&account);
    let total: i64 = match account.charge(&id) {
        Some(charge) if charge["status"] == "COMPLETED" => charge["value"].as_i64().unwrap_or(0),
        _ => return refuse("charge was not paid"),
    };
    let made: i64 = account
        .refunds
        .iter()
        .filter(|(charge, _)| *charge == id)
        .filter_map(|(_, refund)| refund["value"].as_i64())
        .sum();
    let repeated: bool = account
        .refunds
        .iter()
        .any(|(_, refund)| refund["correlationID"] == sent["correlationID"]);
    if repeated || sent["value"].as_i64().unwrap_or(i64::MAX) > total - made {
        return refuse("refund refused");
    }
    let number: usize = account.refunds.len() + 1;
    let refund: Value = json!({
        "value": sent["value"],
        "status": "CONFIRMED",
        "correlationID": sent["correlationID"],
        "refundId": format!("refund-{number}"),
        "endToEndId": format!("D{number:031}"),
    });
    account.refunds.push((id, refund.clone()));
    if std::mem::take(&mut account.lose_next_refund) {
        account.lists_down = 1;
        return (StatusCode::GATEWAY_TIMEOUT, Json(json!({})));
    }
    accept(json!({"refund": refund}))
}

struct OpenPixStage {
    account: Shared,
    provider: OpenPixPixProvider,
}

impl OpenPixStage {
    async fn start() -> Self {
        let account: Shared = Shared::default();
        let app: Router = Router::new()
            .route("/api/v1/charge", post(create))
            .route("/api/v1/charge/{id}", get(read).delete(delete))
            .route("/api/v1/charge/{id}/refund", get(list).post(refund))
            .with_state(Arc::clone(&account));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move { axum::serve(listener, app).await });
        let http: HttpClient = HttpClient::new(HttpClientOptions {
            base_url: format!("http://{address}"),
            retry_policy: RetryPolicy {
                max_attempts: NonZeroU32::MIN,
                ..RetryPolicy::default()
            },
            ..HttpClientOptions::default()
        })
        .expect("a client");
        Self {
            account,
            provider: OpenPixPixProvider::new(OpenPixClient::new(http)),
        }
    }
}

impl Stage for OpenPixStage {
    fn provider(&self) -> Arc<dyn PixRefundProvider> {
        Arc::new(self.provider.clone())
    }

    fn reach(&self, charge_id: &str, status: PaymentStatusEnum) -> PixPaymentEvent {
        let (word, event): (&str, &str) = match status {
            PaymentStatusEnum::Paid => ("COMPLETED", "OPENPIX:CHARGE_COMPLETED"),
            PaymentStatusEnum::Expired => ("EXPIRED", "OPENPIX:CHARGE_EXPIRED"),
            _ => ("UNDER_REVIEW", "OPENPIX:CHARGE_UNDER_REVIEW"),
        };
        let mut account = lock(&self.account);
        let charge: &mut Value = account.charge(charge_id).expect("a charge");
        charge["status"] = json!(word);
        let body: Value = json!({
            "event": event,
            "charge": charge,
            "pix": {"value": charge["value"]},
        });
        self.provider
            .parse_webhook(&parse_event(body.to_string().as_bytes()))
            .expect("an event")
    }

    fn applied(&self, charge_id: &str) -> usize {
        let mut account = lock(&self.account);
        let reference: Value =
            account.charge(charge_id).expect("a charge")["correlationID"].clone();
        account
            .refunds
            .iter()
            .filter(|(charge, _)| reference == charge.as_str())
            .count()
    }

    fn lose_next_refund_answer(&self) {
        lock(&self.account).lose_next_refund = true;
    }
}

#[tokio::test]
async fn the_fake_conforms() {
    conforms(async || FakeStage(FakePixProvider::default())).await;
}

#[tokio::test]
async fn the_openpix_adapter_conforms() {
    conforms(OpenPixStage::start).await;
}
