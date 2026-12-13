//! `JwtSettings`: the JWT signing secret, algorithm and lifetimes.

use crate::settings::{SecretStr, Settings};

/// The public placeholder `JWT_SECRET` defaults to, refused in production.
const JWT_SECRET_PLACEHOLDER: &str = "change-me-change-me-change-me-32";

/// JWT signing and verification configuration: the Python `JWTSettings`.
/// Each field reads the variable of the same name in upper case.
///
/// In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) `JWT_SECRET` must
/// not be the placeholder this fragment declares as its default.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(production_violations = Self::placeholder_secret_in_production)]
pub struct JwtSettings {
    /// `JWT_SECRET`: the shared signing secret, at least 32 characters;
    /// override the default at deploy time. Default:
    /// `change-me-change-me-change-me-32`.
    #[settings(default = SecretStr::new(JWT_SECRET_PLACEHOLDER), min_length = 32)]
    pub jwt_secret: SecretStr,
    /// `JWT_ALGORITHM`: the JOSE algorithm that signs and verifies tokens.
    /// Default: `HS256`.
    #[settings(default = "HS256")]
    pub jwt_algorithm: String,
    /// `JWT_ACCESS_TTL_SECONDS`: lifetime of access tokens. Default: `3600`.
    #[settings(default = 3600, ge = 1)]
    pub jwt_access_ttl_seconds: i64,
    /// `JWT_REFRESH_TTL_SECONDS`: lifetime of refresh tokens. Default:
    /// `604800` (seven days).
    #[settings(default = 604_800, ge = 1)]
    pub jwt_refresh_ttl_seconds: i64,
    /// `JWT_ISSUER`: the `iss` claim; `None` omits it. Default: `None`.
    pub jwt_issuer: Option<String>,
}

impl JwtSettings {
    /// Refuse the placeholder secret.
    fn placeholder_secret_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        if self.jwt_secret.get_secret_value() == JWT_SECRET_PLACEHOLDER {
            violations.push(
                "JWT_SECRET: still the public placeholder declared by JWTSettings".to_owned(),
            );
        }
        violations
    }

    /// These settings as the options of a
    /// [`JwtUtils`](crate::auth::JwtUtils), the Python `jwt_kwargs()`
    /// without the secret, which [`JwtUtils::new`](crate::auth::JwtUtils::new)
    /// takes on its own: `JWT_ACCESS_TTL_SECONDS` becomes `default_ttl`. The
    /// refresh lifetime is not a `JwtUtils` option and stays out, as in
    /// Python.
    ///
    /// ```
    /// use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};
    /// use tempest_rust_sdk::settings::{BaseAppSettings, JwtSettings, SettingsSources};
    ///
    /// let settings: JwtSettings = JwtSettings::load_from(
    ///     SettingsSources::new().with_env("JWT_ACCESS_TTL_SECONDS", "900"),
    /// )
    /// .unwrap();
    /// let options: JwtOptions = settings.jwt_options().unwrap();
    /// assert_eq!(options.default_ttl.num_seconds(), 900);
    /// let tokens: JwtUtils = JwtUtils::new(settings.jwt_secret.get_secret_value(), options);
    /// # let _ = tokens;
    /// ```
    ///
    /// # Errors
    ///
    /// [`UnsupportedAlgorithmError`](crate::auth::UnsupportedAlgorithmError)
    /// when `JWT_ALGORITHM` is not `HS256`, `HS384` or `HS512`, the only
    /// algorithms the Rust `JwtUtils` signs with.
    #[cfg(feature = "auth")]
    pub fn jwt_options(
        &self,
    ) -> Result<crate::auth::JwtOptions, crate::auth::UnsupportedAlgorithmError> {
        Ok(crate::auth::JwtOptions {
            algorithm: self.jwt_algorithm.parse()?,
            default_ttl: chrono::TimeDelta::seconds(self.jwt_access_ttl_seconds),
            issuer: self.jwt_issuer.clone(),
        })
    }
}
