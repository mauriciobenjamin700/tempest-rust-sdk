//! Mercado Pago mapped into the canonical Pix and card contracts, over the
//! **Orders API** (`/v1/orders`).
//!
//! - **Money** is a decimal string there and integer cents here, converted
//!   exactly at the boundary.
//! - **One order, one payment**: the order id is the charge id. The payment
//!   id, which a partial refund addresses, stays in `raw`.
//! - **A declined card is HTTP `402`** with the order in it, read as a
//!   [`Failed`](crate::integrations::payment::PaymentStatusEnum::Failed)
//!   charge and not as an error.
//! - **A notification carries no state.** It names the order by the one value
//!   the signature covers, and the order is read again before anything is
//!   decided (`MercadoPagoWebhookDeliveryVerification`, behind `api`).
//! - **A refusal is not an unknown outcome.** What the provider refused is
//!   [`PaymentError::Status`]; a timeout, a `2xx` that cannot be read and an
//!   order that changed but could not be read back are
//!   [`PaymentError::Failed`].
//!
//! `make_mercado_pago_router` mounts the webhook route (`api`). The
//! development simulation (`MercadoPagoSimulator`) only exists with the
//! `testing` feature, and is still refused unless `ENV` is `development` or
//! `test`.

mod card;
#[cfg(feature = "api")]
mod delivery;
mod mapping;
mod orders;
mod pix;
mod provider_for;
#[cfg(feature = "api")]
mod router;
#[cfg(all(feature = "api", feature = "testing"))]
mod simulation;
#[cfg(all(feature = "api", feature = "testing"))]
mod simulator;
#[cfg(all(feature = "api", feature = "db"))]
mod withdraw;

pub use card::MercadoPagoCardProvider;
#[cfg(feature = "api")]
pub use delivery::MercadoPagoWebhookDeliveryVerification;
pub use mapping::{
    AUTHORIZED_STATUS_DETAIL, DEFAULT_ACTION_RETRY_DELAYS, EXPIRED_STATUS_DETAIL,
    IDEMPOTENCY_KEY_REUSED_CODE, ORDER_TOPIC, ORDERS_PATH, PIX_IDEMPOTENCY_NAMESPACE,
    PROVIDER_NAME, REFUND_IDEMPOTENCY_NAMESPACE, REFUND_RETRYABLE_ERRORS, REFUND_STATUS_MAP,
    REFUSED_CONFLICT_CODES, RETRYABLE_ACTION_ERRORS, STATUS_EVENT_MAP, STATUS_MAP, is_order_id,
    reference_idempotency_key,
};
pub use orders::{MercadoPagoIdempotencyKey, MercadoPagoOrderDelivery, MercadoPagoProviderOptions};
pub use pix::MercadoPagoPixProvider;
pub use provider_for::{
    MercadoPagoConfigError, MercadoPagoProviderForOptions, mercado_pago_provider_for,
};
#[cfg(feature = "testing")]
pub use provider_for::{SIMULATION_ENVIRONMENTS, ensure_simulation_allowed, simulation_api_for};
#[cfg(feature = "api")]
pub use router::{
    DEFAULT_WEBHOOK_PATH, MercadoPagoDeliveryHandler, MercadoPagoRouterOptions,
    MercadoPagoWebhookAckSchema, make_mercado_pago_router,
};
#[cfg(all(feature = "api", feature = "testing"))]
pub use simulation::{
    MercadoPagoSimulatedDeliverySchema, MercadoPagoSimulatedMove, MercadoPagoSimulationBackend,
    MercadoPagoSimulationError, MercadoPagoSimulationResultSchema, RemoteMercadoPagoSimulation,
};
#[cfg(all(feature = "api", feature = "testing"))]
pub use simulator::{
    DEFAULT_SIMULATION_PREFIX, MercadoPagoSimulationSource, MercadoPagoSimulator,
    MercadoPagoSimulatorOptions, MercadoPagoWebhookTarget, make_mercado_pago_simulation_router,
};
#[cfg(all(feature = "api", feature = "db"))]
pub use withdraw::{DEFAULT_WITHDRAW_PATH, MercadoPagoWithdrawConfig};

use crate::core::BoxFuture;
use crate::integrations::payment::PaymentError;
use crate::integrations::payment::mercado_pago::MercadoPagoWebhookEvent;

/// What an adapter keeps to itself.
mod sealed {
    use super::orders::OrdersClient;

    /// The Orders client inside an adapter.
    pub trait Sealed {
        /// The client.
        fn orders(&self) -> &OrdersClient;

        /// The adapter over `orders`.
        fn from_orders(orders: OrdersClient) -> Self
        where
            Self: Sized;
    }
}

/// [`MercadoPagoPixProvider`] or [`MercadoPagoCardProvider`]: either one
/// reads the order behind a notification.
pub trait MercadoPagoAdapter: sealed::Sealed + Send + Sync {
    /// Read the order a **verified** notification points at, by its signed
    /// `data_id`.
    ///
    /// # Errors
    ///
    /// Any answer but `404`, so that the route does not acknowledge a
    /// question nobody answered and the provider sends it again.
    fn read_delivery(
        &self,
        notification: MercadoPagoWebhookEvent,
    ) -> BoxFuture<'_, Result<MercadoPagoOrderDelivery, PaymentError>> {
        Box::pin(self.orders().read_delivery(notification))
    }
}
