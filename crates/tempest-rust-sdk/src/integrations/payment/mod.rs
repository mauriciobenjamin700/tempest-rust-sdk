//! The canonical payment contract every bundled provider is mapped into:
//! the port of `tempest_fastapi_sdk.integrations.payment`.
//!
//! A service that charges over Pix depends on [`PixProvider`] and gets a
//! [`PixCharge`] back, never the shape of a provider. What a provider says
//! beyond the contract survives in [`PixCharge::raw`].
//!
//! - **Charge**: [`PixProvider`], and [`PixWebhookProvider`] for its verified
//!   deliveries.
//! - **Refund**: [`PixRefundProvider`], idempotent on the refund reference.
//! - **Card**: [`CardProvider`], with authorization, capture and partial
//!   refund.
//! - **Payout**: [`PayoutProvider`], what the wallet withdraws through.
//! - **Rollout**: [`PixProviderRouter`] sends a share of the new charges to
//!   another provider and keeps every charge where it was created.
//! - **Settlement**: [`confirm_pix_payment`] re-reads a charge before an
//!   order is released.
//!
//! - **Providers**: `stripe`, behind `http`, and `openpix` and
//!   `mercado_pago`, each behind the feature of its name. `adapters` puts
//!   them behind the traits above, and `testing::fakes` has stand-ins for
//!   tests.
//!
//! Every amount is an integer number of cents (`i64`). Always compiled; a
//! provider lives behind the feature of its Python extra.

#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
pub mod adapters;
#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
mod api;
mod card;
mod charge;
#[cfg(any(feature = "openpix", feature = "settings"))]
pub(crate) mod environment;
mod error;
#[cfg(feature = "mercado-pago")]
pub mod mercado_pago;
#[cfg(feature = "openpix")]
pub mod openpix;
mod payout;
mod refund;
mod routing;
mod settlement;
#[cfg(feature = "http")]
pub mod stripe;

#[cfg(any(feature = "openpix", feature = "mercado-pago"))]
pub use api::PaymentClientError;
pub use card::{CardCharge, CardChargeRequest, CardProvider};
pub use charge::{
    PaymentStatusEnum, PixCharge, PixChargeRequest, PixEventTypeEnum, PixPayer, PixPaymentEvent,
    PixProvider, PixWebhookProvider,
};
pub use error::PaymentError;
pub use payout::{PayoutError, PayoutProvider, PayoutRequest, PayoutResult, PayoutStatusEnum};
#[cfg(any(feature = "openpix", feature = "testing"))]
pub(crate) use refund::check_refund;
pub use refund::{PixRefund, PixRefundProvider, PixRefundStatusEnum};
pub use routing::{
    BUCKETS, PixProviderRouter, PixProviderRouterConfigError, PixProviderRouterOptions,
};
pub use settlement::{PixConfirmationOutcomeEnum, PixPaymentConfirmation, confirm_pix_payment};
