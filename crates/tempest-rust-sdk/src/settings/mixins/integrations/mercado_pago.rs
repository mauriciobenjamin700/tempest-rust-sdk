//! `MercadoPagoSettings`: the access token, the webhook secret and the
//! host.

use indexmap::IndexMap;

use crate::settings::{HttpClientKwargs, SecretStr, Settings};

/// The Mercado Pago API host, its single documented server.
pub const MERCADO_PAGO_DEFAULT_BASE_URL: &str = "https://api.mercadopago.com";

/// Mercado Pago credentials: the Python `MercadoPagoSettings`. Each field
/// reads the variable of the same name in upper case.
///
/// No environment field: a test charge and a real one differ only in the
/// token. In `ENV=production` a `MERCADOPAGO_BASE_URL` other than the
/// provider's is refused, because the token travels to that host.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(production_violations = Self::foreign_host_in_production)]
pub struct MercadoPagoSettings {
    /// `MERCADOPAGO_ACCESS_TOKEN`: sent as `Authorization: Bearer
    /// <token>`. Default: `""`.
    #[settings(default)]
    pub mercadopago_access_token: SecretStr,
    /// `MERCADOPAGO_WEBHOOK_SECRET`: verifies incoming notifications;
    /// empty rejects every delivery. Default: `""`.
    #[settings(default)]
    pub mercadopago_webhook_secret: SecretStr,
    /// `MERCADOPAGO_BASE_URL`: the host the client calls. Default:
    /// [`MERCADO_PAGO_DEFAULT_BASE_URL`].
    #[settings(default = MERCADO_PAGO_DEFAULT_BASE_URL)]
    pub mercadopago_base_url: String,
}

impl MercadoPagoSettings {
    /// Refuse a host other than the provider's in production.
    fn foreign_host_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        let configured: &str = if self.mercadopago_base_url.is_empty() {
            MERCADO_PAGO_DEFAULT_BASE_URL
        } else {
            &self.mercadopago_base_url
        };
        if configured.trim_end_matches('/') != MERCADO_PAGO_DEFAULT_BASE_URL.trim_end_matches('/') {
            violations.push(
                "MERCADOPAGO_BASE_URL: not the Mercado Pago API host (the access token is sent \
                 there)"
                    .to_owned(),
            );
        }
        violations
    }

    /// The HTTP client's options: the base URL (the default when empty)
    /// and `Authorization: Bearer <token>`, left out when the token is
    /// empty.
    #[must_use]
    pub fn mercado_pago_kwargs(&self) -> HttpClientKwargs {
        let base_url: &str = if self.mercadopago_base_url.is_empty() {
            MERCADO_PAGO_DEFAULT_BASE_URL
        } else {
            &self.mercadopago_base_url
        };
        let mut default_headers: IndexMap<String, String> = IndexMap::new();
        let token: &str = self.mercadopago_access_token.get_secret_value();
        if !token.is_empty() {
            default_headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
        }
        HttpClientKwargs {
            base_url: base_url.to_owned(),
            default_headers,
        }
    }
}
