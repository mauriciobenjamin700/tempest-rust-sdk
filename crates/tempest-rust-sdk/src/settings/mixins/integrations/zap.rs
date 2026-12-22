//! `ZapSettings`: the zap-api WhatsApp gateway.

use std::fmt;

use serde::Serialize;

use crate::settings::{SecretStr, Settings};

/// `ZapHttpKwargs`: the zap-api HTTP client's options. `Debug` hides the key.
#[derive(Clone, PartialEq, Serialize)]
pub struct ZapHttpKwargs {
    /// `ZAP_BASE_URL`.
    pub base_url: String,
    /// `ZAP_API_KEY`, sent in `x-api-key`.
    pub api_key: String,
    /// `ZAP_TIMEOUT`.
    pub timeout: f64,
}

impl fmt::Debug for ZapHttpKwargs {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ZapHttpKwargs")
            .field("base_url", &self.base_url)
            .field("api_key", &"***")
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// The zap-api gateway: the Python `ZapSettings`. Each field reads the
/// variable of the same name in upper case.
///
/// In `ENV=production`, an enabled gateway without its URL or API key is
/// refused.
#[derive(Debug, Clone, PartialEq, Settings)]
#[settings(
    production_violations = Self::gateway_missing_in_production,
    disabled_integrations = Self::zap_disabled,
)]
pub struct ZapSettings {
    /// `ZAP_ENABLED`: kill-switch; `false` skips the production checks and
    /// lists `"zap"` in `disabled_integrations()`. Default: `true`.
    #[settings(default = true)]
    pub zap_enabled: bool,
    /// `ZAP_BASE_URL`: root URL of the gateway. Default: `""`.
    #[settings(default)]
    pub zap_base_url: String,
    /// `ZAP_API_KEY`: sent in `x-api-key`. Default: `""`.
    #[settings(default)]
    pub zap_api_key: SecretStr,
    /// `ZAP_WEBHOOK_SECRET`: HMAC-SHA256 secret of `x-zap-signature`.
    /// Default: `""`.
    #[settings(default)]
    pub zap_webhook_secret: SecretStr,
    /// `ZAP_TIMEOUT`: seconds per request, finite and above zero. Default:
    /// `10.0`.
    #[settings(default = 10.0, gt = 0, allow_inf_nan = false)]
    pub zap_timeout: f64,
}

impl ZapSettings {
    /// `ZAP_WEBHOOK_SECRET`, or `None` when empty.
    #[must_use]
    pub fn zap_webhook_secret(&self) -> Option<&str> {
        Some(self.zap_webhook_secret.get_secret_value()).filter(|secret| !secret.is_empty())
    }

    /// The HTTP client's options.
    #[must_use]
    pub fn zap_http_kwargs(&self) -> ZapHttpKwargs {
        ZapHttpKwargs {
            base_url: self.zap_base_url.clone(),
            api_key: self.zap_api_key.get_secret_value().to_owned(),
            timeout: self.zap_timeout,
        }
    }

    /// Refuse an enabled gateway without its URL or key.
    fn gateway_missing_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if !self.zap_enabled {
            return violations;
        }
        if self.zap_base_url.is_empty() {
            violations
                .push("ZAP_BASE_URL: empty, so zap-api calls cannot target a gateway".to_owned());
        }
        if self.zap_api_key.is_empty() {
            violations
                .push("ZAP_API_KEY: empty, so every zap-api call would be rejected".to_owned());
        }
        violations
    }

    /// List `"zap"` when `ZAP_ENABLED` is off.
    fn zap_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.zap_enabled {
            disabled.push("zap".to_owned());
        }
        disabled
    }
}
