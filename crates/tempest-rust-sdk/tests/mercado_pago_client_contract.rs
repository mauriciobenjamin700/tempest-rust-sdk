//! Contract of the generated `MercadoPago` client with the Python SDK: every
//! operation and every type, recorded by
//! `scripts/python_payment_client_fixtures.py`.
#![cfg(feature = "mercado-pago")]

#[path = "http/fake_http.rs"]
mod fake_http;
mod payment_calls;

#[path = "payment_calls/mercado_pago/mod.rs"]
mod mercado_pago_calls;

use serde_json::Value;
use tempest_rust_sdk::integrations::payment::mercado_pago::MercadoPagoClient;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/mercado_pago_client.json")).expect("fixture")
}

#[tokio::test]
async fn every_operation_sends_what_python_sends() {
    let mut collapsed: Vec<String> =
        payment_calls::check_calls(&fixtures(), async |http, name, args| {
            mercado_pago_calls::call(&MercadoPagoClient::new(http), name, args).await
        })
        .await;
    collapsed.sort();
    assert_eq!(
        collapsed,
        [
            "cancel_payout_transaction",
            "cancel_point_payment_intent",
            "cancel_point_refund_intent",
            "create_disbursement_refund",
            "delete_customer_address",
            "delete_order_transaction",
            "download_claim_file",
            "get_claim_file",
            "get_customer_address",
            "update_customer_address",
            "update_order_transaction",
        ]
    );
}

/// Python sends all of these again. The list is written by hand on purpose: it
/// is the decision, checked against the tables of the generator.
#[tokio::test]
async fn what_a_repetition_would_apply_twice_is_sent_once() {
    let once: Vec<String> =
        payment_calls::check_repetitions(&fixtures(), async |http, name, args| {
            mercado_pago_calls::call(&MercadoPagoClient::new(http), name, args).await
        })
        .await;
    assert_eq!(
        once,
        [
            "create_preference",
            "confirm_cashout_qr",
            "create_merchant_order",
            "create_o_auth_token",
            "create_point_payment_intent",
            "create_point_refund_intent",
            "create_pos",
            "upload_shipping_evidence",
            "request_claim_mediation",
            "send_claim_message",
            "attach_claim_file",
            "create_subscription",
            "update_subscription",
            "create_subscription_plan",
            "create_terminal_action",
            "create_store",
            "create_release_report",
            "create_release_report_config",
            "create_settlement_report",
            "create_settlement_report_config",
            "update_advanced_payment",
            "create_disbursement_refund",
            "update_advanced_payment_release_date",
            "create_disbursement_refunds",
            "create_card_token",
            "update_chargeback",
            "create_customer",
            "create_customer_address",
            "save_card",
            "create_payout",
            "process_transaction_intent",
            "create_wallet_agreement",
            "create_wallet_payer_token",
            "create_wallet_discount",
        ]
    );
}

#[test]
fn every_type_parses_and_dumps_as_python() {
    assert_eq!(
        payment_calls::check_types(&fixtures(), mercado_pago_calls::parser),
        305
    );
}

/// A key goes out on every call that takes one, and on no other.
#[test]
fn every_idempotency_key_goes_in_its_header() {
    let fixture: Value = fixtures();
    let mut keyed: Vec<&str> = Vec::new();
    for case in fixture["calls"].as_array().expect("calls") {
        let sent: Option<&Value> = case["request"]["headers"]
            .as_array()
            .expect("headers")
            .iter()
            .find(|header| header[0] == "x-idempotency-key")
            .map(|header| &header[1]);
        assert_eq!(sent, case["args"].get("x_idempotency_key"));
        if sent.is_some() {
            keyed.push(case["method"].as_str().expect("method"));
        }
    }
    keyed.dedup();
    assert_eq!(
        keyed,
        [
            "create_advanced_payment",
            "create_order",
            "cancel_order",
            "capture_order",
            "process_order",
            "refund_order",
            "add_order_transaction",
            "update_order_transaction",
        ]
    );
}
