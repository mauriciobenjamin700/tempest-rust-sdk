//! [`mercado_pago_provider_for`]: the adapter a service charges with, and
//! the guard that keeps a simulation out of production.

use std::fmt;

use super::MercadoPagoAdapter;
use super::orders::{MercadoPagoProviderOptions, OrdersClient};
use crate::http_client::{HttpClient, HttpClientOptions};
#[cfg(feature = "testing")]
use crate::python::{repr_str, strip};
#[cfg(feature = "testing")]
use crate::settings::{AppEnvironment, EnvironmentSettings};
use crate::settings::{BaseAppSettings, MercadoPagoSettings};
#[cfg(feature = "testing")]
use crate::testing::fakes::{FakeMercadoPagoOrdersApi, FakeMercadoPagoOrdersApiOptions};

/// Why a Mercado Pago provider, router or simulator was not built.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MercadoPagoConfigError {
    /// A simulation outside `ENV=development` and `ENV=test`: Python's
    /// `RuntimeError`.
    NotAllowed(String),
    /// A missing or contradictory argument: Python's `ValueError`.
    Invalid(String),
}

impl fmt::Display for MercadoPagoConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAllowed(message) | Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for MercadoPagoConfigError {}

/// Values of `ENV` under which a simulation may be built.
#[cfg(feature = "testing")]
pub const SIMULATION_ENVIRONMENTS: [&str; 2] = ["development", "test"];

/// The value of `ENV` that refuses the simulation, or `Ok`.
///
/// `named` is what the service's settings say and `process` the variable of
/// this process. Both must agree that this is not production.
#[cfg(feature = "testing")]
fn check_environment(named: Option<&str>, process: Option<&str>) -> Result<(), Option<String>> {
    let allowed = |value: &str| SIMULATION_ENVIRONMENTS.contains(&value);
    match (named, process) {
        (_, Some(process)) if !allowed(process) => Err(Some(process.to_owned())),
        (Some(named), _) if !allowed(named) => Err(Some(named.to_owned())),
        (None, None) => Err(None),
        _ => Ok(()),
    }
}

/// The name of an environment.
#[cfg(feature = "testing")]
const fn environment_name(environment: AppEnvironment) -> &'static str {
    match environment {
        AppEnvironment::Development => "development",
        AppEnvironment::Test => "test",
        AppEnvironment::Production => "production",
    }
}

/// Refuse a simulation outside development and test.
///
/// `environment` is the service's own `ENV`
/// ([`EnvironmentSettings::env`]). Without it, and without `settings`, `ENV`
/// is read from the process and from `.env`; with `settings` alone, from the
/// process. Unset is production: a host that forgot `ENV` must not expose
/// routes that mark orders paid.
///
/// Stricter than Python: an `ENV` in the process that is not `development` or
/// `test` refuses even when `environment` says otherwise.
///
/// # Errors
///
/// [`MercadoPagoConfigError::NotAllowed`], naming `what` was being built.
#[cfg(feature = "testing")]
pub fn ensure_simulation_allowed(
    settings: Option<&MercadoPagoSettings>,
    environment: Option<AppEnvironment>,
    what: &str,
) -> Result<(), MercadoPagoConfigError> {
    let named: Option<AppEnvironment> = environment.or_else(|| {
        if settings.is_some() {
            return None;
        }
        EnvironmentSettings::load()
            .ok()
            .map(|settings| settings.env)
    });
    let process: Option<String> =
        std::env::var_os("ENV").map(|value| value.to_string_lossy().into_owned());
    check_environment(named.map(environment_name), process.as_deref()).map_err(|found| {
        let found: String = found.map_or_else(|| "None".to_owned(), |found| repr_str(&found));
        MercadoPagoConfigError::NotAllowed(format!(
            "{what} needs ENV=development or ENV=test (got {found}); the simulation routes mark \
             orders paid and must never reach production."
        ))
    })
}

/// The keyword arguments of [`mercado_pago_provider_for`].
///
/// The simulation fields only exist with the `testing` feature: a service
/// built without it has no way to charge over a simulator.
#[derive(Debug, Clone, Default)]
pub struct MercadoPagoProviderForOptions {
    /// The adapter's own options.
    pub provider: MercadoPagoProviderOptions,
    /// Run the adapter over a simulator in memory instead of the API host.
    /// **Refused** unless `ENV` is `development` or `test`.
    #[cfg(feature = "testing")]
    pub simulate: bool,
    /// The service's `ENV`: see [`ensure_simulation_allowed`].
    #[cfg(feature = "testing")]
    pub environment: Option<AppEnvironment>,
    /// The simulator to run over, to share one between a Pix and a card
    /// provider. `None` builds one signing with `MERCADOPAGO_WEBHOOK_SECRET`,
    /// or with the public default when that is empty. Ignored unless
    /// `simulate`.
    #[cfg(feature = "testing")]
    pub simulation_api: Option<FakeMercadoPagoOrdersApi>,
}

/// Build the Mercado Pago adapter a service charges with: Python's
/// `mercado_pago_provider_for`.
///
/// `P` is [`MercadoPagoPixProvider`](super::MercadoPagoPixProvider) or
/// [`MercadoPagoCardProvider`](super::MercadoPagoCardProvider). `settings`
/// `None` reads `MERCADOPAGO_*` from the environment and `.env`.
///
/// # Errors
///
/// [`MercadoPagoConfigError`] when the settings do not load or do not make a
/// client, or for a simulation outside development and test.
pub fn mercado_pago_provider_for<P: MercadoPagoAdapter>(
    settings: Option<&MercadoPagoSettings>,
    options: MercadoPagoProviderForOptions,
) -> Result<P, MercadoPagoConfigError> {
    #[cfg(feature = "testing")]
    if options.simulate {
        ensure_simulation_allowed(
            settings,
            options.environment,
            "mercado_pago_provider_for with `simulate`",
        )?;
    }
    let loaded: MercadoPagoSettings;
    let settings: &MercadoPagoSettings = if let Some(settings) = settings {
        settings
    } else {
        loaded = MercadoPagoSettings::load()
            .map_err(|error| MercadoPagoConfigError::Invalid(error.to_string()))?;
        &loaded
    };
    #[cfg(feature = "testing")]
    if options.simulate {
        let api: FakeMercadoPagoOrdersApi = options.simulation_api.unwrap_or_else(|| {
            let secret: &str = settings.mercadopago_webhook_secret.get_secret_value();
            let mut options: FakeMercadoPagoOrdersApiOptions =
                FakeMercadoPagoOrdersApiOptions::default();
            if !strip(secret).is_empty() {
                secret.clone_into(&mut options.webhook_secret);
            }
            FakeMercadoPagoOrdersApi::new(options)
        });
        let orders: OrdersClient = OrdersClient::new(api.http_client(), options.provider);
        return Ok(P::from_orders(orders.simulated(api)));
    }
    let http: HttpClient = HttpClient::new(HttpClientOptions::from(settings.mercado_pago_kwargs()))
        .map_err(|error| MercadoPagoConfigError::Invalid(error.to_string()))?;
    Ok(P::from_orders(OrdersClient::new(http, options.provider)))
}

/// The simulator a provider runs over, when it came from
/// [`mercado_pago_provider_for`] with `simulate`.
#[cfg(feature = "testing")]
#[must_use]
pub fn simulation_api_for(provider: &dyn MercadoPagoAdapter) -> Option<FakeMercadoPagoOrdersApi> {
    provider.orders().simulation().cloned()
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;

    #[test]
    fn only_development_and_test_are_let_through() {
        for allowed in SIMULATION_ENVIRONMENTS {
            assert_eq!(check_environment(Some(allowed), None), Ok(()));
            assert_eq!(check_environment(None, Some(allowed)), Ok(()));
        }
        assert_eq!(check_environment(Some("test"), Some("development")), Ok(()));
    }

    #[test]
    fn everything_else_is_production() {
        assert_eq!(check_environment(None, None), Err(None));
        for refused in [
            "production",
            "",
            " ",
            "Development",
            "TEST",
            "test ",
            "staging",
            "dev",
            "testing",
        ] {
            assert_eq!(
                check_environment(Some(refused), None),
                Err(Some(refused.to_owned()))
            );
            assert_eq!(
                check_environment(None, Some(refused)),
                Err(Some(refused.to_owned()))
            );
        }
    }

    #[test]
    fn one_side_saying_production_is_enough() {
        for (named, process) in [("test", "production"), ("production", "test")] {
            assert_eq!(
                check_environment(Some(named), Some(process)),
                Err(Some("production".to_owned()))
            );
        }
    }
}
