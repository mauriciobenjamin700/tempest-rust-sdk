//! [`make_mercado_pago_router`]: the routes of a service that charges with
//! Mercado Pago.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Router};
use serde::Serialize;

#[cfg(feature = "testing")]
use super::provider_for::ensure_simulation_allowed;
#[cfg(feature = "testing")]
use super::simulator::{
    DEFAULT_SIMULATION_PREFIX, MercadoPagoSimulationSource, MercadoPagoSimulator,
    MercadoPagoSimulatorOptions, MercadoPagoWebhookTarget, simulation_routes,
};
#[cfg(feature = "db")]
use super::withdraw::MercadoPagoWithdrawConfig;
use super::{
    MercadoPagoAdapter, MercadoPagoConfigError, MercadoPagoOrderDelivery,
    MercadoPagoWebhookDeliveryVerification,
};
use crate::core::BoxFuture;
use crate::exceptions::AppError;
use crate::integrations::payment::mercado_pago::{
    DEFAULT_TOLERANCE_SECONDS, MercadoPagoWebhookVerificationOptions,
};
use crate::python::strip;
#[cfg(feature = "testing")]
use crate::settings::AppEnvironment;
use crate::settings::{BaseAppSettings, MercadoPagoSettings, SecretStr};

/// Where the webhook route is mounted by default.
pub const DEFAULT_WEBHOOK_PATH: &str = "/webhooks/mercado-pago";

/// Receives one verified delivery with its order. An `Err` is answered as
/// is, and any status but `2xx` makes Mercado Pago deliver again.
///
/// The same delivery may arrive more than once: make it idempotent.
pub type MercadoPagoDeliveryHandler =
    Arc<dyn Fn(MercadoPagoOrderDelivery) -> BoxFuture<'static, Result<(), AppError>> + Send + Sync>;

/// What the webhook route answers once the handler returned. Mercado Pago
/// reads only the status; the body is for a log or a test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct MercadoPagoWebhookAckSchema {
    /// Always `true`.
    pub ok: bool,
    /// The `data.id` the signature covered.
    pub data_id: String,
    /// The order's `status`, or `None` when the delivery is not about a
    /// known order.
    pub order_status: Option<String>,
}

/// The keyword arguments of [`make_mercado_pago_router`].
///
/// Python's `tags`, `include_in_schema` and `docs_locale` document the
/// routes in OpenAPI; the Rust router is not documented there yet.
#[derive(Debug, Clone)]
pub struct MercadoPagoRouterOptions {
    /// The webhook secret. `None` reads the one of
    /// [`settings`](Self::settings).
    pub secret: Option<SecretStr>,
    /// The service's settings. `None` reads `MERCADOPAGO_*` from the
    /// environment and `.env`.
    pub settings: Option<MercadoPagoSettings>,
    /// Path of the webhook route, the one registered in the Mercado Pago
    /// dashboard. Default: [`DEFAULT_WEBHOOK_PATH`].
    pub webhook_path: String,
    /// Clock drift allowed in the signature, in seconds; only `None` skips
    /// the check.
    pub tolerance_seconds: Option<f64>,
    /// Mounts the withdrawal route.
    #[cfg(feature = "db")]
    pub withdraw: Option<MercadoPagoWithdrawConfig>,
    /// The service's `ENV`, for the simulation guard: see
    /// [`ensure_simulation_allowed`].
    #[cfg(feature = "testing")]
    pub environment: Option<AppEnvironment>,
    /// Mounts the development routes that move simulated orders: Python's
    /// `simulate=True`. **Refused** unless `ENV` is `development` or `test`.
    #[cfg(feature = "testing")]
    pub simulation: Option<MercadoPagoSimulationSource>,
    /// Path prefix of the simulation routes. Default:
    /// [`DEFAULT_SIMULATION_PREFIX`].
    #[cfg(feature = "testing")]
    pub simulation_prefix: String,
}

impl Default for MercadoPagoRouterOptions {
    fn default() -> Self {
        Self {
            secret: None,
            settings: None,
            webhook_path: DEFAULT_WEBHOOK_PATH.to_owned(),
            tolerance_seconds: Some(DEFAULT_TOLERANCE_SECONDS),
            #[cfg(feature = "db")]
            withdraw: None,
            #[cfg(feature = "testing")]
            environment: None,
            #[cfg(feature = "testing")]
            simulation: None,
            #[cfg(feature = "testing")]
            simulation_prefix: DEFAULT_SIMULATION_PREFIX.to_owned(),
        }
    }
}

/// Pick the secret a delivery is signed or verified with: the explicit one,
/// else the settings', else `fallback`.
pub(super) fn resolve_webhook_secret(
    secret: Option<&SecretStr>,
    settings: Option<&MercadoPagoSettings>,
    fallback: Option<String>,
    what: &str,
) -> Result<String, MercadoPagoConfigError> {
    let given: String = match (secret, settings) {
        (Some(secret), _) => secret.get_secret_value().to_owned(),
        (None, Some(settings)) => settings
            .mercadopago_webhook_secret
            .get_secret_value()
            .to_owned(),
        (None, None) => MercadoPagoSettings::load()
            .map_err(|error| MercadoPagoConfigError::Invalid(error.to_string()))?
            .mercadopago_webhook_secret
            .get_secret_value()
            .to_owned(),
    };
    Some(given)
        .into_iter()
        .chain(fallback)
        .find(|secret| !strip(secret).is_empty())
        .ok_or_else(|| {
            MercadoPagoConfigError::Invalid(format!(
                "{what} needs a non-empty webhook secret: pass `secret` or set \
                 MERCADOPAGO_WEBHOOK_SECRET. An empty secret rejects every delivery."
            ))
        })
}

/// `POST {webhook_path}`.
async fn receive_mercado_pago_webhook(
    State(on_delivery): State<MercadoPagoDeliveryHandler>,
    delivery: MercadoPagoOrderDelivery,
) -> Response {
    let ack: MercadoPagoWebhookAckSchema = MercadoPagoWebhookAckSchema {
        ok: true,
        data_id: delivery.notification.data_id.clone(),
        order_status: delivery.order_status().map(str::to_owned),
    };
    match on_delivery(delivery).await {
        Ok(()) => axum::Json(ack).into_response(),
        Err(error) => error.into_response(),
    }
}

/// Build the Mercado Pago routes of a service: Python's
/// `make_mercado_pago_router`.
///
/// - `POST {webhook_path}` verifies the signature, reads the order again and
///   awaits `on_delivery`.
/// - With `MercadoPagoRouterOptions::withdraw` (`db`), `POST {path}` pays
///   the user's whole available balance out.
/// - With `MercadoPagoRouterOptions::simulation` (`testing`), the
///   development routes of `make_mercado_pago_simulation_router`, delivering
///   to the webhook route above.
///
/// # Errors
///
/// [`MercadoPagoConfigError`] when no webhook secret is configured, or when a
/// simulation is asked for outside development and test or without the
/// simulator the provider runs over.
pub fn make_mercado_pago_router<S>(
    provider: Arc<dyn MercadoPagoAdapter>,
    on_delivery: MercadoPagoDeliveryHandler,
    options: MercadoPagoRouterOptions,
) -> Result<Router<S>, MercadoPagoConfigError>
where
    S: Clone + Send + Sync + 'static,
{
    #[cfg(feature = "testing")]
    let backend = match &options.simulation {
        None => None,
        Some(source) => {
            ensure_simulation_allowed(
                options.settings.as_ref(),
                options.environment,
                "make_mercado_pago_router with a simulation",
            )?;
            Some(source.backend(provider.as_ref())?)
        }
    };
    #[cfg(feature = "testing")]
    let fallback: Option<String> = backend
        .as_ref()
        .and_then(|backend| backend.webhook_secret());
    #[cfg(not(feature = "testing"))]
    let fallback: Option<String> = None;
    let secret: String = resolve_webhook_secret(
        options.secret.as_ref(),
        options.settings.as_ref(),
        fallback,
        "make_mercado_pago_router",
    )?;
    let verification: MercadoPagoWebhookDeliveryVerification =
        MercadoPagoWebhookDeliveryVerification::new(
            &secret,
            provider,
            MercadoPagoWebhookVerificationOptions {
                tolerance_seconds: options.tolerance_seconds,
                ..MercadoPagoWebhookVerificationOptions::default()
            },
        );
    let webhook: Router = Router::new()
        .route(&options.webhook_path, post(receive_mercado_pago_webhook))
        .layer(Extension(verification))
        .with_state(on_delivery);
    let router: Router = webhook.clone();
    #[cfg(feature = "db")]
    let router: Router = match options.withdraw {
        None => router,
        Some(config) => {
            let path: String = config.path.clone();
            router.route(&path, post(move |request| config.respond(request)))
        }
    };
    #[cfg(feature = "testing")]
    let router: Router = match backend {
        None => router,
        Some(backend) => {
            let simulator: MercadoPagoSimulator = MercadoPagoSimulator::new(
                backend,
                MercadoPagoSimulatorOptions {
                    secret: Some(SecretStr::new(secret)),
                    settings: options.settings,
                    environment: options.environment,
                    target: Some(MercadoPagoWebhookTarget::App {
                        app: webhook,
                        webhook_url: options.webhook_path,
                    }),
                },
            )?;
            router.merge(simulation_routes(simulator, &options.simulation_prefix))
        }
    };
    Ok(router.with_state(()))
}
