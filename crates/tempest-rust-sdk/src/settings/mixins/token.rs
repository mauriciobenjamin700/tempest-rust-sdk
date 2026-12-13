//! `TokenSettings`: the shared `X-Token` secret.

use crate::python::strip;
use crate::settings::{SecretStr, Settings};

/// Shared-secret `X-Token` configuration for service-to-service calls,
/// read by [`TokenAuth`](crate::api::TokenAuth). Each field reads the
/// variable of the same name in upper case.
///
/// In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) the secret must
/// not be empty: with `allow_unauthenticated` an empty secret lets every
/// request through.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(production_violations = Self::empty_secret_in_production)]
pub struct TokenSettings {
    /// `TOKEN_SECRET`: the expected `X-Token` value. Empty is refused by
    /// `TokenAuth` unless `allow_unauthenticated` is set (local runs
    /// only). Default: `""`.
    #[settings(default)]
    pub token_secret: SecretStr,
}

impl TokenSettings {
    /// Refuse an empty shared secret.
    fn empty_secret_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if strip(self.token_secret.get_secret_value()).is_empty() {
            violations.push("TOKEN_SECRET: empty, which disables the X-Token check".to_owned());
        }
        violations
    }
}
