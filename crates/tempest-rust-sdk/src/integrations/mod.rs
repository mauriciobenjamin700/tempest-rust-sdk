//! Third-party integrations: the port of `tempest_fastapi_sdk.integrations`.
//!
//! Each provider arrives behind the feature of its Python extra; the
//! contracts the SDK's own modules call (the payout half of
//! `integrations.payment.base`, which the wallet withdraws through) are
//! always compiled.

pub mod payment;
#[cfg(all(feature = "geo", feature = "http"))]
pub mod places;
#[cfg(feature = "http")]
pub mod scraping;
#[cfg(feature = "http")]
pub mod social;
#[cfg(feature = "google-drive")]
pub mod storage;
#[cfg(feature = "http")]
pub mod subscriptions;
