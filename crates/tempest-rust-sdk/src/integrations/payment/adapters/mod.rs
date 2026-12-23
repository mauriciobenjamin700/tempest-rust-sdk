//! The bundled providers behind the canonical contract: the port of
//! `tempest_fastapi_sdk.integrations.payment.adapters`.
//!
//! Each adapter lives behind the feature of its provider.

#[cfg(feature = "mercado-pago")]
pub mod mercado_pago;
#[cfg(feature = "openpix")]
pub mod openpix;

#[cfg(all(feature = "mercado-pago", feature = "testing"))]
pub use crate::testing::fakes::MercadoPagoTransition;
#[cfg(all(feature = "mercado-pago", feature = "api", feature = "testing"))]
pub use mercado_pago::{
    DEFAULT_SIMULATION_PREFIX, MercadoPagoSimulatedDeliverySchema, MercadoPagoSimulatedMove,
    MercadoPagoSimulationBackend, MercadoPagoSimulationError, MercadoPagoSimulationResultSchema,
    MercadoPagoSimulationSource, MercadoPagoSimulator, MercadoPagoSimulatorOptions,
    MercadoPagoWebhookTarget, RemoteMercadoPagoSimulation, make_mercado_pago_simulation_router,
};
#[cfg(all(feature = "mercado-pago", feature = "api"))]
pub use mercado_pago::{
    DEFAULT_WEBHOOK_PATH, MercadoPagoDeliveryHandler, MercadoPagoRouterOptions,
    MercadoPagoWebhookAckSchema, MercadoPagoWebhookDeliveryVerification, make_mercado_pago_router,
};
#[cfg(all(feature = "mercado-pago", feature = "api", feature = "db"))]
pub use mercado_pago::{DEFAULT_WITHDRAW_PATH, MercadoPagoWithdrawConfig};
#[cfg(feature = "mercado-pago")]
pub use mercado_pago::{
    MercadoPagoAdapter, MercadoPagoCardProvider, MercadoPagoConfigError, MercadoPagoOrderDelivery,
    MercadoPagoPixProvider, MercadoPagoProviderForOptions, MercadoPagoProviderOptions,
    mercado_pago_provider_for,
};
#[cfg(all(feature = "mercado-pago", feature = "testing"))]
pub use mercado_pago::{SIMULATION_ENVIRONMENTS, ensure_simulation_allowed, simulation_api_for};
#[cfg(feature = "openpix")]
pub use openpix::{OpenPixPayoutProvider, OpenPixPixProvider};
