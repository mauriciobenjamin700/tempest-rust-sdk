//! `ApifySettings`: the Apify REST API v2 token, endpoint and timeout.

use std::fmt;

use serde::Serialize;

use crate::settings::{SecretStr, Settings};

/// `ApifyHttpKwargs`: the Apify HTTP client's options.
#[derive(Clone, PartialEq, Serialize)]
pub struct ApifyHttpKwargs {
    /// `APIFY_API_TOKEN`.
    pub api_token: String,
    /// `APIFY_BASE_URL`.
    pub base_url: String,
    /// `APIFY_TIMEOUT`.
    pub timeout: f64,
}

impl fmt::Debug for ApifyHttpKwargs {
    /// The secret masked, as [`SecretStr`] prints it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ApifyHttpKwargs")
            .field("api_token", &SecretStr::from(self.api_token.as_str()))
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Credentials, endpoint and kill-switch of the Apify client: the Python
/// `ApifySettings`. Each field reads the variable of the same name in upper
/// case.
///
/// In `ENV=production`, an enabled Apify without a token is refused.
#[derive(Debug, Clone, PartialEq, Settings)]
#[settings(
    production_violations = Self::token_missing_in_production,
    disabled_integrations = Self::apify_disabled,
)]
pub struct ApifySettings {
    /// `APIFY_ENABLED`: kill-switch; `false` skips the production check
    /// and lists `"apify"` in `disabled_integrations()`. Default: `true`.
    #[settings(default = true)]
    pub apify_enabled: bool,
    /// `APIFY_API_TOKEN`: sent as `Authorization: Bearer <token>`.
    /// Default: `""`.
    #[settings(default)]
    pub apify_api_token: SecretStr,
    /// `APIFY_BASE_URL`. Default: `https://api.apify.com/v2`.
    #[settings(default = "https://api.apify.com/v2")]
    pub apify_base_url: String,
    /// `APIFY_TIMEOUT`: seconds per request, above zero. Default: `120.0`.
    #[settings(default = 120.0, gt = 0)]
    pub apify_timeout: f64,
}

impl ApifySettings {
    /// The HTTP client's options.
    #[must_use]
    pub fn apify_http_kwargs(&self) -> ApifyHttpKwargs {
        ApifyHttpKwargs {
            api_token: self.apify_api_token.get_secret_value().to_owned(),
            base_url: self.apify_base_url.clone(),
            timeout: self.apify_timeout,
        }
    }

    /// Refuse an enabled Apify without a token in production.
    fn token_missing_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if self.apify_enabled && self.apify_api_token.is_empty() {
            violations.push("APIFY_API_TOKEN: empty while APIFY_ENABLED is true".to_owned());
        }
        violations
    }

    /// List `"apify"` when `APIFY_ENABLED` is off.
    fn apify_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.apify_enabled {
            disabled.push("apify".to_owned());
        }
        disabled
    }
}
