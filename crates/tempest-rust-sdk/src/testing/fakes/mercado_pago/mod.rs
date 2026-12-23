//! Mercado Pago's Orders API and its webhook, simulated offline: the port of
//! `tempest_fastapi_sdk.testing.fakes.mercado_pago`.
//!
//! - [`build_mercado_pago_delivery`] builds a signed notification the way
//!   Mercado Pago delivers one.
//! - [`FakeMercadoPagoOrdersApi`] answers `/v1/orders` with state, so the
//!   **real** adapters run over it unchanged; its transitions move an order
//!   the way only the provider can, and hand back the signed delivery.
//!
//! The states, the `402` of a declined card, the idempotency rule and the
//! `409` of a refund before payment were copied from the sandbox. The error
//! bodies of a `404`, of a cancel or capture in the wrong state and of a
//! refund above the balance are assumed, and so are the action names other
//! than `order.canceled` and the minted ids.

mod create;
mod orders_api;
#[cfg(feature = "api")]
mod server;
mod state;
mod values;

pub use crate::integrations::payment::mercado_pago::delivery::{
    FAKE_APPLICATION_ID, FAKE_CONTROL_PREFIX, FAKE_USER_ID, FAKE_WEBHOOK_SECRET,
    MercadoPagoDelivery, MercadoPagoDeliveryOptions, build_mercado_pago_delivery, order_action,
};
pub use orders_api::{FakeMercadoPagoOrdersApi, FakeMercadoPagoOrdersApiOptions};
#[cfg(feature = "api")]
pub(crate) use server::amount_cents_query;
#[cfg(feature = "api")]
pub use server::make_fake_orders_app;
pub use state::{STATE_SCHEMA, SqliteOrdersStateStore};
pub use values::{
    DEFAULT_PIX_EXPIRATION, FakeOrderReply, FakeOrdersError, FakeOrdersSnapshot,
    MercadoPagoTransition,
};
