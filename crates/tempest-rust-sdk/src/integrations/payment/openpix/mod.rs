//! The OpenPix (Woovi) API: the port of
//! `tempest_fastapi_sdk.integrations.payment.openpix`.
//!
//! The types and the operations are generated from the Python client by
//! `scripts/generate_payment_clients.py`.

mod client;
mod schemas;

pub use client::*;
pub use schemas::*;
