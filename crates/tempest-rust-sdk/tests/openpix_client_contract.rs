//! Contract of the generated `OpenPix` client with the Python SDK: every
//! operation and every type, recorded by
//! `scripts/python_payment_client_fixtures.py`.
#![cfg(feature = "openpix")]

#[path = "http/fake_http.rs"]
mod fake_http;
mod payment_calls;

#[path = "payment_calls/openpix/mod.rs"]
mod openpix_calls;

use serde_json::Value;
use tempest_rust_sdk::integrations::payment::openpix::OpenPixClient;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/openpix_client.json")).expect("fixture")
}

#[tokio::test]
async fn every_operation_sends_what_python_sends() {
    let collapsed: Vec<String> =
        payment_calls::check_calls(&fixtures(), async |http, name, args| {
            openpix_calls::call(&OpenPixClient::new(http), name, args).await
        })
        .await;
    assert_eq!(collapsed, ["get_receipt"]);
}

/// Python sends all of these again. The list is written by hand on purpose: it
/// is the decision, checked against the tables of the generator.
#[tokio::test]
async fn what_a_repetition_would_apply_twice_is_sent_once() {
    let once: Vec<String> =
        payment_calls::check_repetitions(&fixtures(), async |http, name, args| {
            openpix_calls::call(&OpenPixClient::new(http), name, args).await
        })
        .await;
    assert_eq!(
        once,
        [
            "duplicate_account",
            "withdraw_from_account",
            "create_application",
            "refund_charge",
            "create_customer",
            "upload_dispute_evidence",
            "create_funds_recovery",
            "create_installment_cobr",
            "retry_installment_cobr",
            "create_invoice",
            "test_invoice_integration",
            "create_partner_application",
            "create_partner_company",
            "create_payment",
            "approve_payment",
            "create_pix_key",
            "create_static_qr_code",
            "create_refund",
            "approve_stablecoin_deposit",
            "create_subaccount",
            "transfer_between_subaccounts",
            "credit_subaccount",
            "debit_subaccount",
            "withdraw_from_subaccount",
            "create_subscription",
            "create_transfer",
            "create_webhook",
        ]
    );
}

#[test]
fn every_type_parses_and_dumps_as_python() {
    assert_eq!(
        payment_calls::check_types(&fixtures(), openpix_calls::parser),
        686
    );
}
