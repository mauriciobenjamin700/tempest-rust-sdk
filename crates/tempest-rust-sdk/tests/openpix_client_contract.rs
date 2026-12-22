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

#[test]
fn every_type_parses_and_dumps_as_python() {
    assert_eq!(
        payment_calls::check_types(&fixtures(), openpix_calls::parser),
        686
    );
}
