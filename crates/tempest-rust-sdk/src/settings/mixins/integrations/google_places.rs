//! `GooglePlacesSettings`: the Google Places API (New) v1 key, endpoint
//! and timeout.

use std::fmt;

use serde::Serialize;

use crate::settings::{SecretStr, Settings};

/// Default base URL of the Google Places API (New) v1.
pub const DEFAULT_GOOGLE_PLACES_BASE_URL: &str = "https://places.googleapis.com";

/// `GooglePlacesHTTPKwargs`: the Google Places HTTP client's options.
#[derive(Clone, PartialEq, Serialize)]
pub struct GooglePlacesHttpKwargs {
    /// `GOOGLE_PLACES_API_KEY`, sent in `X-Goog-Api-Key`.
    pub api_key: String,
    /// `GOOGLE_PLACES_BASE_URL`.
    pub base_url: String,
    /// `GOOGLE_PLACES_TIMEOUT`.
    pub timeout: f64,
}

impl fmt::Debug for GooglePlacesHttpKwargs {
    /// The key masked, as [`SecretStr`] prints it.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GooglePlacesHttpKwargs")
            .field("api_key", &SecretStr::from(self.api_key.as_str()))
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Credentials, endpoint and kill-switch of Google Places: the Python
/// `GooglePlacesSettings`. Each field reads the variable of the same name
/// in upper case.
///
/// In `ENV=production`, an enabled Places without its key or base URL is
/// refused.
#[derive(Debug, Clone, PartialEq, Settings)]
#[settings(
    production_violations = Self::key_missing_in_production,
    disabled_integrations = Self::google_places_disabled,
)]
pub struct GooglePlacesSettings {
    /// `GOOGLE_PLACES_ENABLED`: kill-switch; `false` skips the production
    /// checks and lists `"google_places"` in `disabled_integrations()`.
    /// Default: `true`.
    #[settings(default = true)]
    pub google_places_enabled: bool,
    /// `GOOGLE_PLACES_API_KEY`: sent in `X-Goog-Api-Key`. Default: `""`.
    #[settings(default)]
    pub google_places_api_key: SecretStr,
    /// `GOOGLE_PLACES_BASE_URL`. Default:
    /// [`DEFAULT_GOOGLE_PLACES_BASE_URL`].
    #[settings(default = DEFAULT_GOOGLE_PLACES_BASE_URL)]
    pub google_places_base_url: String,
    /// `GOOGLE_PLACES_TIMEOUT`: seconds per request, finite and above
    /// zero. Default: `10.0`.
    #[settings(default = 10.0, gt = 0, allow_inf_nan = false)]
    pub google_places_timeout: f64,
}

impl GooglePlacesSettings {
    /// The HTTP client's options.
    #[must_use]
    pub fn google_places_http_kwargs(&self) -> GooglePlacesHttpKwargs {
        GooglePlacesHttpKwargs {
            api_key: self.google_places_api_key.get_secret_value().to_owned(),
            base_url: self.google_places_base_url.clone(),
            timeout: self.google_places_timeout,
        }
    }

    /// Refuse an enabled Places without its key or base URL.
    fn key_missing_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if !self.google_places_enabled {
            return violations;
        }
        if self.google_places_api_key.is_empty() {
            violations.push(
                "GOOGLE_PLACES_API_KEY: empty while GOOGLE_PLACES_ENABLED is true".to_owned(),
            );
        }
        if self.google_places_base_url.is_empty() {
            violations.push(
                "GOOGLE_PLACES_BASE_URL: empty while GOOGLE_PLACES_ENABLED is true".to_owned(),
            );
        }
        violations
    }

    /// List `"google_places"` when `GOOGLE_PLACES_ENABLED` is off.
    fn google_places_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.google_places_enabled {
            disabled.push("google_places".to_owned());
        }
        disabled
    }
}
