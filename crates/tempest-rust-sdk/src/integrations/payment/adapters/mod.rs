//! The bundled providers behind the canonical contract: the port of
//! `tempest_fastapi_sdk.integrations.payment.adapters`.
//!
//! Each adapter lives behind the feature of its provider.

#[cfg(feature = "openpix")]
pub mod openpix;

#[cfg(feature = "openpix")]
pub use openpix::{OpenPixPayoutProvider, OpenPixPixProvider};
