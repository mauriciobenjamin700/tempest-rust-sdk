//! Third-party integrations: the port of `tempest_fastapi_sdk.integrations`.
//!
//! Each provider arrives behind the feature of its Python extra; the
//! canonical payment contract, whose payout half the wallet withdraws
//! through, is always compiled.

#[cfg(feature = "http")]
pub mod messaging;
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
#[cfg(feature = "http")]
mod timestamped;
#[cfg(feature = "http")]
mod wire;
