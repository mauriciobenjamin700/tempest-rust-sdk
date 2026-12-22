//! Contract tests: the canonical payment contract matches Python v1.0.0.
//!
//! `tests/fixtures/payment.json` is recorded by
//! `scripts/python_payment_fixtures.py`: the vocabularies, the schemas, the
//! refund exceptions, the provider router and `confirm_pix_payment`.

use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::integrations::payment::{
    BUCKETS, CardCharge, CardChargeRequest, PaymentError, PaymentStatusEnum, PayoutRequest,
    PayoutResult, PayoutStatusEnum, PixCharge, PixChargeRequest, PixConfirmationOutcomeEnum,
    PixEventTypeEnum, PixPayer, PixPaymentConfirmation, PixPaymentEvent, PixProvider,
    PixProviderRouter, PixProviderRouterConfigError, PixProviderRouterOptions, PixRefund,
    PixRefundProvider, PixRefundStatusEnum, PixWebhookProvider, confirm_pix_payment,
};
use tempest_rust_sdk::schemas::ValidateError;
use tempest_rust_sdk::{
    AppError, AppException, PixRefundExceedsBalanceException, PixRefundReferenceConflictException,
    Schema,
};

const FIXTURES: &str = include_str!("fixtures/payment.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &Vec<Value> {
    value.as_array().expect("array")
}

fn percent(value: &Value) -> u8 {
    u8::try_from(value.as_u64().expect("integer")).expect("u8")
}

fn dump<T: Schema + Serialize>(body: &Value) -> Value {
    match T::model_validate(body) {
        Ok(parsed) => json!(parsed),
        Err(ValidateError::Fields(items)) => json!({"errors": items}),
        Err(other) => panic!("unexpected {other:?}"),
    }
}

/// A provider that answers fixed charges and keeps its calls.
struct Provider {
    name: &'static str,
    refunds: bool,
    status: PaymentStatusEnum,
    calls: Mutex<Vec<Value>>,
}

impl Provider {
    fn new(name: &'static str, refunds: bool) -> Self {
        Self {
            name,
            refunds,
            status: PaymentStatusEnum::Paid,
            calls: Mutex::default(),
        }
    }

    fn record(&self, call: Value) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call);
    }

    fn received(&self) -> Value {
        json!(*self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn charge(&self, charge_id: &str, status: PaymentStatusEnum) -> PixCharge {
        PixCharge::new(
            self.name,
            charge_id,
            "order-1",
            100,
            status,
            &status.value().to_uppercase(),
        )
    }
}

impl PixProvider for Provider {
    fn provider_name(&self) -> &str {
        self.name
    }

    fn create_pix_charge<'a>(
        &'a self,
        request: &'a PixChargeRequest,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        self.record(json!(["create_pix_charge", request.reference]));
        Box::pin(async { Ok(self.charge("c-1", PaymentStatusEnum::Pending)) })
    }

    fn get_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        self.record(json!(["get_pix_charge", charge_id]));
        Box::pin(async move {
            if charge_id == "down" {
                return Err(PaymentError::Failed("provider down".into()));
            }
            Ok(self.charge(charge_id, self.status))
        })
    }

    fn cancel_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<PixCharge, PaymentError>> {
        self.record(json!(["cancel_pix_charge", charge_id]));
        Box::pin(async move { Ok(self.charge(charge_id, PaymentStatusEnum::Cancelled)) })
    }

    fn refund_provider(&self) -> Option<&dyn PixRefundProvider> {
        self.refunds.then_some(self)
    }
}

impl PixRefundProvider for Provider {
    fn refund_pix_charge<'a>(
        &'a self,
        charge_id: &'a str,
        amount_cents: Option<i64>,
        refund_reference: &'a str,
    ) -> BoxFuture<'a, Result<PixRefund, PaymentError>> {
        self.record(json!([
            "refund_pix_charge",
            charge_id,
            amount_cents,
            refund_reference
        ]));
        Box::pin(async move {
            let amount: i64 = amount_cents.unwrap_or(100);
            if amount > 100 {
                return Err(PixRefundExceedsBalanceException {
                    charge_id: charge_id.to_owned(),
                    requested_cents: amount_cents,
                    refundable_cents: 100,
                }
                .into());
            }
            Ok(PixRefund::new(
                self.name,
                charge_id,
                refund_reference,
                amount,
                amount,
                PixRefundStatusEnum::Completed,
                "CONFIRMED",
            ))
        })
    }

    fn get_refunded_cents<'a>(
        &'a self,
        charge_id: &'a str,
    ) -> BoxFuture<'a, Result<i64, PaymentError>> {
        self.record(json!(["get_refunded_cents", charge_id]));
        Box::pin(async { Ok(40) })
    }
}

impl PixWebhookProvider for Provider {
    type Event = Map<String, Value>;

    fn parse_webhook(&self, event: &Self::Event) -> Result<PixPaymentEvent, PaymentError> {
        Ok(PixPaymentEvent {
            provider: self.name.to_owned(),
            event_type: PixEventTypeEnum::Unknown,
            provider_event_name: "legacy.event".to_owned(),
            charge: None,
            raw: event.clone(),
        })
    }
}

fn rollout(
    options: &Value,
) -> (
    Arc<Provider>,
    Arc<Provider>,
    Result<PixProviderRouter, PixProviderRouterConfigError>,
) {
    let openpix: Arc<Provider> = Arc::new(Provider::new("openpix", true));
    let legacy: Arc<Provider> = Arc::new(Provider::new("legacy", false));
    let providers: [Arc<dyn PixProvider>; 2] = [openpix.clone(), legacy.clone()];
    let router = PixProviderRouter::new(
        providers,
        text(&options["primary"]),
        PixProviderRouterOptions {
            candidate: options["candidate"].as_str().map(str::to_owned),
            candidate_percent: options.get("candidate_percent").map_or(0, percent),
        },
    );
    (openpix, legacy, router)
}

fn legacy_rollout(percent: u8) -> (Arc<Provider>, Arc<Provider>, PixProviderRouter) {
    let (openpix, legacy, router) = rollout(
        &json!({"primary": "openpix", "candidate": "legacy", "candidate_percent": percent}),
    );
    (openpix, legacy, router.expect("valid rollout"))
}

fn envelope(error: &AppError, example: &Value) -> Value {
    json!({
        "status": error.status_code,
        "code": error.code,
        "message": error.message,
        "details": error.details,
        "example": example,
    })
}

#[test]
fn vocabularies_match_python() {
    macro_rules! members {
        ($name:ident) => {{
            for member in $name::MEMBERS {
                assert_eq!($name::from_value(member.value()), Some(*member));
                assert_eq!(member.to_string(), member.value());
            }
            json!($name::MEMBERS)
        }};
    }
    assert_eq!(
        json!({
            "PaymentStatusEnum": members!(PaymentStatusEnum),
            "PixEventTypeEnum": members!(PixEventTypeEnum),
            "PixRefundStatusEnum": members!(PixRefundStatusEnum),
            "PayoutStatusEnum": members!(PayoutStatusEnum),
            "PixConfirmationOutcomeEnum": members!(PixConfirmationOutcomeEnum),
        }),
        fixtures()["enums"]
    );
    assert_eq!(fixtures()["bucket_count"], json!(BUCKETS));
}

#[test]
fn refund_exceptions_match_python() {
    let exceeds = |requested_cents: Option<i64>, refundable_cents: i64| {
        envelope(
            &PaymentError::from(PixRefundExceedsBalanceException {
                charge_id: "ch_1".to_owned(),
                requested_cents,
                refundable_cents,
            })
            .into(),
            &json!(PixRefundExceedsBalanceException::details_example()),
        )
    };
    let conflict: PaymentError = PixRefundReferenceConflictException {
        charge_id: "ch_1".to_owned(),
        refund_reference: "r-1".to_owned(),
    }
    .into();
    assert_eq!(
        json!([
            exceeds(None, 0),
            exceeds(Some(20), 10),
            envelope(
                &conflict.into(),
                &json!(PixRefundReferenceConflictException::details_example())
            ),
        ]),
        fixtures()["exceptions"]
    );
}

#[test]
fn bodies_match_python() {
    for case in list(&fixtures()["bodies"]) {
        let body: &Value = &case[1];
        let answer: Value = match text(&case[0]) {
            "PixPayer" => dump::<PixPayer>(body),
            "PixChargeRequest" => dump::<PixChargeRequest>(body),
            "PixCharge" => dump::<PixCharge>(body),
            "PixRefund" => dump::<PixRefund>(body),
            "CardChargeRequest" => dump::<CardChargeRequest>(body),
            "CardCharge" => dump::<CardCharge>(body),
            "PayoutRequest" => dump::<PayoutRequest>(body),
            "PayoutResult" => dump::<PayoutResult>(body),
            other => panic!("unknown schema {other}"),
        };
        assert_eq!(answer, case[2], "{} {body}", case[0]);
    }
}

#[test]
fn constructors_agree_with_the_schemas() {
    assert_eq!(
        json!(PixChargeRequest::new(1_990, " order-1042 ").expect("valid")),
        dump::<PixChargeRequest>(&json!({"amount_cents": 1_990, "reference": "order-1042"}))
    );
    assert!(PixChargeRequest::new(0, "order-1").is_err());
    assert!(PixChargeRequest::new(1, " \u{a0}").is_err());
    let card: CardChargeRequest =
        CardChargeRequest::new(1_990, "order-1", "tok_secret", "visa").expect("valid");
    assert!(card.capture);
    assert_eq!(card.installments, 1);
    assert!(!format!("{card:?}").contains("tok_secret"));
    assert!(CardChargeRequest::new(1_990, "order-1", "", "visa").is_err());
    let required: Value = json!({
        "provider": "openpix", "provider_charge_id": "c", "reference": "r",
        "amount_cents": 1, "status": "paid", "provider_status": "PAID",
    });
    let paid: PaymentStatusEnum = PaymentStatusEnum::Paid;
    assert_eq!(
        json!(PixCharge::new(" openpix ", "c ", " r", 1, paid, "PAID")),
        dump::<PixCharge>(&required)
    );
    assert_eq!(
        json!(CardCharge::new(" openpix ", "c ", " r", 1, paid, "PAID")),
        dump::<CardCharge>(&required)
    );
}

#[test]
fn an_offset_is_kept_as_the_same_instant_in_utc() {
    let charge: PixCharge = PixCharge::model_validate(&json!({
        "provider": "openpix", "provider_charge_id": "c", "reference": "r",
        "amount_cents": 1, "status": "paid", "provider_status": "PAID",
        "expires_at": "2026-01-02T03:04:05-03:00",
    }))
    .expect("valid");
    assert_eq!(json!(charge)["expires_at"], "2026-01-02T06:04:05Z");
}

#[test]
fn a_delivery_becomes_the_same_event() {
    let provider: Provider = Provider::new("legacy", false);
    let raw: Map<String, Value> = Map::from_iter([("a".to_owned(), json!(1))]);
    assert_eq!(
        json!(provider.parse_webhook(&raw).expect("event")),
        fixtures()["event"]
    );
}

#[test]
fn rollouts_match_python() {
    for case in list(&fixtures()["rollouts"]) {
        let (_, _, router) = rollout(&case[0]);
        assert_eq!(
            json!(router.err().map(|error| error.to_string())),
            case[1],
            "{}",
            case[0]
        );
    }
}

#[test]
fn slices_match_python() {
    let fixture: Value = fixtures();
    for case in list(&fixture["buckets"]) {
        assert_eq!(json!(PixProviderRouter::bucket(text(&case[0]))), case[1]);
    }
    let references: Vec<&str> = list(&fixture["buckets"])
        .iter()
        .map(|case| text(&case[0]))
        .filter(|reference| !reference.is_empty())
        .collect();
    for (share, picked) in fixture["routes"].as_object().expect("object") {
        let (_, _, router) = legacy_rollout(share.parse().expect("percent"));
        let ours: Vec<&str> = references
            .iter()
            .map(|reference| {
                let request: PixChargeRequest = PixChargeRequest::new(1, reference).expect("valid");
                router.select(&request).provider_name()
            })
            .map(|name| {
                if name == "legacy" {
                    "legacy"
                } else {
                    "openpix"
                }
            })
            .collect();
        assert_eq!(json!(ours), *picked, "{share}%");
    }
}

#[tokio::test]
async fn routed_calls_match_python() {
    for case in list(&fixtures()["calls"]) {
        let (openpix, legacy, router) = legacy_rollout(50);
        let call: &Value = &case[0];
        let argument = |index: usize| text(&call[index]);
        let answered: Result<Value, PaymentError> = match argument(0) {
            "create_pix_charge" => {
                let request: PixChargeRequest =
                    PixChargeRequest::new(100, argument(1)).expect("valid");
                router
                    .create_pix_charge(&request)
                    .await
                    .map(|charge| json!(charge))
            }
            "get_pix_charge" => router
                .get_pix_charge(argument(1), argument(2))
                .await
                .map(|charge| json!(charge)),
            "cancel_pix_charge" => router
                .cancel_pix_charge(argument(1), argument(2))
                .await
                .map(|charge| json!(charge)),
            "refund_pix_charge" => router
                .refund_pix_charge(argument(1), argument(2), call[3].as_i64(), argument(4))
                .await
                .map(|refund| json!(refund)),
            "get_refunded_cents" => router
                .get_refunded_cents(argument(1), argument(2))
                .await
                .map(|total| json!(total)),
            other => panic!("unknown call {other}"),
        };
        let outcome: Value = match answered {
            Ok(answer) => json!({"ok": answer}),
            Err(PaymentError::UnknownProvider(message)) => json!({"KeyError": message}),
            Err(PaymentError::CannotRefund(message)) => json!({"TypeError": message}),
            Err(refused @ PaymentError::RefundExceedsBalance(_)) => json!({
                "app": envelope(
                    &refused.into(),
                    &json!(PixRefundExceedsBalanceException::details_example()),
                )
            }),
            Err(other) => panic!("{call}: {other:?}"),
        };
        assert_eq!(outcome, case[1], "{call}");
        assert_eq!(
            json!({"openpix": openpix.received(), "legacy": legacy.received()}),
            case[2],
            "{call}"
        );
    }
}

#[tokio::test]
async fn confirmations_match_python() {
    for case in list(&fixtures()["confirmations"]) {
        let provider: Provider = Provider {
            status: PaymentStatusEnum::from_value(text(&case[0])).expect("status"),
            ..Provider::new("openpix", false)
        };
        let mut result: PixPaymentConfirmation = confirm_pix_payment(
            &provider,
            "c-1",
            text(&case[1]),
            case[2].as_i64().expect("integer"),
        )
        .await
        .expect("answered");
        result.charge.paid_at = Some("2026-01-02T00:00:00Z".parse().expect("datetime"));
        assert_eq!(json!(result), case[3], "{case}");
        assert_eq!(json!(result.paid()), case[4], "{case}");
    }
}

#[tokio::test]
async fn an_unanswered_read_is_not_a_no() {
    let provider: Provider = Provider::new("openpix", false);
    let error: PaymentError = confirm_pix_payment(&provider, "down", "order-1", 100)
        .await
        .expect_err("the provider is down");
    assert!(matches!(error, PaymentError::Failed(_)));
    let answer: AppError = error.into();
    assert_eq!(answer.status_code, 500);
    assert!(!answer.envelope().contains("provider down"));
}

#[test]
fn a_provider_status_error_hides_its_body() {
    let error: PaymentError = PaymentError::Status {
        status: 409,
        url: "https://api.example.com/v1/orders".to_owned(),
        body: r#"{"payer":"ana@example.com"}"#.to_owned(),
    };
    assert_eq!(
        error.to_string(),
        "HTTP 409 from https://api.example.com/v1/orders"
    );
    assert!(!format!("{error:?}").contains("ana@example.com"));
}
