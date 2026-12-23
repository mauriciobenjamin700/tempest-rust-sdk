//! What a create puts in the order: the checks on the body, the payment
//! and the order's fields.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use super::values::{ApiError, iso};
use super::{FAKE_APPLICATION_ID, FAKE_USER_ID};
use crate::integrations::payment::mercado_pago::{from_cents, value_cents};
use crate::python::{is_truthy, repr_str};

/// A one-pixel PNG standing in for the QR image.
const FAKE_QR_PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// An order as stored.
pub(super) type Order = Map<String, Value>;

pub(super) fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(400, "invalid_request", message)
}

/// Read a sent or stored amount.
pub(super) fn read_cents(amount: Option<&Value>, key: &str) -> Result<i64, ApiError> {
    amount
        .ok_or_else(|| repr_str(key))
        .and_then(value_cents)
        .map_err(|error| invalid(format!("Unreadable amount: {error}")))
}

pub(super) fn decimal(cents: i64) -> Result<String, ApiError> {
    from_cents(cents)
        .map(|amount| amount.to_string())
        .map_err(|error| invalid(format!("Unreadable amount: {error}")))
}

/// The body's first payment and its `payment_method`.
pub(super) fn sent_payment(body: &Order) -> Result<(&Value, &Order), ApiError> {
    if body
        .get("payer")
        .and_then(Value::as_object)
        .is_none_or(Map::is_empty)
    {
        return Err(ApiError::new(
            400,
            "required_properties",
            "'$.payer' - minimum 1 properties allowed, but found 0 properties",
        ));
    }
    let sent: &Value = body
        .get("transactions")
        .and_then(|transactions| transactions.get("payments"))
        .and_then(|payments| payments.get(0))
        .ok_or_else(|| invalid("No transactions.payments[0]."))?;
    let method: &Map<String, Value> = sent
        .get("payment_method")
        .and_then(Value::as_object)
        .filter(|method| method.get("id").is_some_and(is_truthy))
        .ok_or_else(|| invalid("No payment_method.id."))?;
    Ok((sent, method))
}

/// Fill a Pix payment, which waits for the payer.
pub(super) fn pix_payment(paid: &mut Order, sent: &Value, order_id: &str, expires: DateTime<Utc>) {
    if let Some(expiration) = sent.get("expiration_time").filter(|sent| !sent.is_null()) {
        paid.insert("expiration_time".to_owned(), expiration.clone());
    }
    paid.insert(
        "date_of_expiration".to_owned(),
        expires
            .format("%Y-%m-%dT%H:%M:%S%.3f+00:00")
            .to_string()
            .into(),
    );
    paid.insert(
        "payment_method".to_owned(),
        json!({
            "id": "pix",
            "type": "bank_transfer",
            "ticket_url": format!("https://fake.mercadopago.invalid/ticket/{order_id}"),
            "qr_code": format!("00020126580014br.gov.bcb.pix0136{order_id}6304FAKE"),
            "qr_code_base64": FAKE_QR_PNG_BASE64,
        }),
    );
}

/// Fill a card payment.
pub(super) fn card_payment(
    paid: &mut Order,
    method: &Order,
    amount_cents: i64,
) -> Result<(), ApiError> {
    let count: i64 = method
        .get("installments")
        .and_then(Value::as_i64)
        .filter(|count| *count > 0)
        .unwrap_or(1);
    paid.insert("paid_amount".to_owned(), decimal(amount_cents)?.into());
    paid.insert(
        "payment_method".to_owned(),
        json!({
            "id": method["id"],
            "type": method.get("type").cloned().unwrap_or_else(|| "credit_card".into()),
            "token": method.get("token").cloned().unwrap_or_else(|| "".into()),
            "installments": count,
            "installment_amount": decimal(amount_cents.div_euclid(count))?,
        }),
    );
    Ok(())
}

/// The order around `paid`, still without a status.
pub(super) fn new_order(
    body: &Order,
    order_id: &str,
    total: &str,
    now: DateTime<Utc>,
    paid: &Order,
) -> Order {
    let given = |key: &str, default: &str| -> Value {
        body.get(key).cloned().unwrap_or_else(|| default.into())
    };
    let mut order: Order = Map::from_iter([
        ("id".to_owned(), order_id.into()),
        ("type".to_owned(), given("type", "online")),
        (
            "processing_mode".to_owned(),
            given("processing_mode", "automatic"),
        ),
        (
            "external_reference".to_owned(),
            given("external_reference", ""),
        ),
        ("total_amount".to_owned(), total.into()),
        ("total_paid_amount".to_owned(), total.into()),
        ("country_code".to_owned(), "BRA".into()),
        ("user_id".to_owned(), FAKE_USER_ID.into()),
        (
            "capture_mode".to_owned(),
            given("capture_mode", "automatic_async"),
        ),
        ("currency".to_owned(), "BRL".into()),
        ("created_date".to_owned(), iso(now).into()),
        ("last_updated_date".to_owned(), iso(now).into()),
        (
            "integration_data".to_owned(),
            json!({"application_id": FAKE_APPLICATION_ID}),
        ),
        ("transactions".to_owned(), json!({"payments": [paid]})),
    ]);
    if let Some(description) = body.get("description") {
        order.insert("description".to_owned(), description.clone());
    }
    order
}
