//! `LinkedInSettings`: the OAuth credentials, the API version pin and the
//! timeout.

use std::fmt;

use serde::Serialize;

use crate::python::{repr_str, strip};
use crate::settings::{SecretStr, Settings};

/// `LinkedInOAuthKwargs`: the LinkedIn OAuth client's options.
#[derive(Clone, PartialEq, Serialize)]
pub struct LinkedInOAuthKwargs {
    /// `LINKEDIN_CLIENT_ID`.
    pub client_id: String,
    /// `LINKEDIN_CLIENT_SECRET`.
    pub client_secret: String,
    /// `LINKEDIN_TIMEOUT`.
    pub timeout: f64,
    /// `LINKEDIN_ENABLED`.
    pub enabled: bool,
}

impl fmt::Debug for LinkedInOAuthKwargs {
    /// The secret masked, as [`SecretStr`] prints it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkedInOAuthKwargs")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &SecretStr::from(self.client_secret.as_str()),
            )
            .field("timeout", &self.timeout)
            .field("enabled", &self.enabled)
            .finish()
    }
}

/// `LinkedInHTTPKwargs`: the LinkedIn HTTP client's options.
#[derive(Clone, PartialEq, Serialize)]
pub struct LinkedInHttpKwargs {
    /// The member's OAuth 2.0 bearer token.
    pub access_token: String,
    /// `LINKEDIN_API_VERSION`.
    pub api_version: String,
    /// `LINKEDIN_TIMEOUT`.
    pub timeout: f64,
}

impl fmt::Debug for LinkedInHttpKwargs {
    /// The secret masked, as [`SecretStr`] prints it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkedInHttpKwargs")
            .field("access_token", &SecretStr::from(self.access_token.as_str()))
            .field("api_version", &self.api_version)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// LinkedIn OAuth credentials, API version pin and kill-switch: the Python
/// `LinkedInSettings`. Each field reads the variable of the same name in
/// upper case.
///
/// In `ENV=production`, an enabled LinkedIn without the client id or
/// secret is refused.
#[derive(Debug, Clone, PartialEq, Settings)]
#[settings(
    production_violations = Self::credentials_missing_in_production,
    disabled_integrations = Self::linkedin_disabled,
)]
pub struct LinkedInSettings {
    /// `LINKEDIN_ENABLED`: kill-switch; `false` skips the production check,
    /// lists `"linkedin"` in `disabled_integrations()` and is forwarded as
    /// `enabled`. Default: `true`.
    #[settings(default = true)]
    pub linkedin_enabled: bool,
    /// `LINKEDIN_CLIENT_ID`: the OAuth 2.0 client id. Default: `""`.
    #[settings(default)]
    pub linkedin_client_id: String,
    /// `LINKEDIN_CLIENT_SECRET`: the OAuth 2.0 client secret. Default: `""`.
    #[settings(default)]
    pub linkedin_client_secret: SecretStr,
    /// `LINKEDIN_API_VERSION`: `YYYYMM` sent in `LinkedIn-Version`, ASCII
    /// digits, month `01`-`12`. Default: `202505`.
    #[settings(default = "202505", validate = Self::check_api_version)]
    pub linkedin_api_version: String,
    /// `LINKEDIN_TIMEOUT`: seconds per request, above zero. Default: `30.0`.
    #[settings(default = 30.0, gt = 0)]
    pub linkedin_timeout: f64,
}

impl LinkedInSettings {
    /// Refuse a version that is not `YYYYMM` with a real month.
    fn check_api_version(value: String) -> Result<String, String> {
        let normalized: &str = strip(&value);
        if normalized.len() != 6 || !normalized.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!(
                "LINKEDIN_API_VERSION must be in YYYYMM format, got {}",
                repr_str(&value)
            ));
        }
        let month: u8 = normalized[4..].parse().unwrap_or(0);
        if !(1..=12).contains(&month) {
            return Err(format!(
                "LINKEDIN_API_VERSION month must be between 01 and 12, got {}",
                repr_str(&value)
            ));
        }
        if normalized.len() == value.len() {
            return Ok(value);
        }
        Ok(normalized.to_owned())
    }

    /// The OAuth client's options.
    #[must_use]
    pub fn linkedin_oauth_kwargs(&self) -> LinkedInOAuthKwargs {
        LinkedInOAuthKwargs {
            client_id: self.linkedin_client_id.clone(),
            client_secret: self.linkedin_client_secret.get_secret_value().to_owned(),
            timeout: self.linkedin_timeout,
            enabled: self.linkedin_enabled,
        }
    }

    /// The HTTP client's options for one member's `access_token`.
    #[must_use]
    pub fn linkedin_http_kwargs(&self, access_token: &str) -> LinkedInHttpKwargs {
        LinkedInHttpKwargs {
            access_token: access_token.to_owned(),
            api_version: self.linkedin_api_version.clone(),
            timeout: self.linkedin_timeout,
        }
    }

    /// Refuse an enabled LinkedIn without its OAuth credentials.
    fn credentials_missing_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if !self.linkedin_enabled {
            return violations;
        }
        if self.linkedin_client_id.is_empty() {
            violations.push("LINKEDIN_CLIENT_ID: empty, so LinkedIn OAuth cannot run".to_owned());
        }
        if self.linkedin_client_secret.is_empty() {
            violations.push(
                "LINKEDIN_CLIENT_SECRET: empty, so LinkedIn OAuth cannot exchange authorization \
                 codes"
                    .to_owned(),
            );
        }
        violations
    }

    /// List `"linkedin"` when `LINKEDIN_ENABLED` is off.
    fn linkedin_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.linkedin_enabled {
            disabled.push("linkedin".to_owned());
        }
        disabled
    }
}
