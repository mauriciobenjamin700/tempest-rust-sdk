//! `RevenueCatSettings`: the webhook secrets and the API key.

use indexmap::IndexMap;

use crate::settings::{HttpClientKwargs, SecretStr, Settings};

/// Base URL of the RevenueCat REST API v1.
pub const REVENUECAT_API_BASE_URL: &str = "https://api.revenuecat.com/v1";

/// RevenueCat credentials: the Python `RevenueCatSettings`. Each field
/// reads the variable of the same name in upper case.
///
/// In `ENV=production` both webhook secrets empty is refused: every
/// purchase would be answered `401` and dropped.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(
    production_violations = Self::webhook_refused_in_production,
    disabled_integrations = Self::revenuecat_disabled,
)]
pub struct RevenueCatSettings {
    /// `REVENUECAT_ENABLED`: kill-switch; `false` skips the production
    /// check and lists `"revenuecat"` in `disabled_integrations()`.
    /// Default: `true`.
    #[settings(default = true)]
    pub revenuecat_enabled: bool,
    /// `REVENUECAT_WEBHOOK_SECRET`: the webhook's `Authorization` value;
    /// empty skips the header check. Default: `""`.
    #[settings(default)]
    pub revenuecat_webhook_secret: SecretStr,
    /// `REVENUECAT_WEBHOOK_SIGNING_SECRET`: the HMAC signing secret; empty
    /// skips the signature check. Default: `""`.
    #[settings(default)]
    pub revenuecat_webhook_signing_secret: SecretStr,
    /// `REVENUECAT_API_KEY`: a secret API key (`sk_...`); empty disables
    /// reconciliation. Default: `""`.
    #[settings(default)]
    pub revenuecat_api_key: SecretStr,
}

impl RevenueCatSettings {
    /// The HTTP client's options: the API v1 root, `Authorization: Bearer
    /// <key>` and `Accept: application/json`.
    #[must_use]
    pub fn revenuecat_kwargs(&self) -> HttpClientKwargs {
        HttpClientKwargs {
            base_url: REVENUECAT_API_BASE_URL.to_owned(),
            default_headers: IndexMap::from([
                (
                    "Authorization".to_owned(),
                    format!("Bearer {}", self.revenuecat_api_key.get_secret_value()),
                ),
                ("Accept".to_owned(), "application/json".to_owned()),
            ]),
        }
    }

    /// Refuse a production boot that would reject every webhook.
    fn webhook_refused_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if self.revenuecat_enabled
            && self.revenuecat_webhook_secret.get_secret_value().is_empty()
            && self
                .revenuecat_webhook_signing_secret
                .get_secret_value()
                .is_empty()
        {
            violations.push(
                "REVENUECAT_WEBHOOK_SECRET: empty, so every RevenueCat webhook is refused"
                    .to_owned(),
            );
        }
        violations
    }

    /// List `"revenuecat"` when `REVENUECAT_ENABLED` is off.
    fn revenuecat_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.revenuecat_enabled {
            disabled.push("revenuecat".to_owned());
        }
        disabled
    }
}
