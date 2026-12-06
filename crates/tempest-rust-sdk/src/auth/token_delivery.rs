//! Tokens as cookies: the port of
//! `tempest_fastapi_sdk.auth.token_delivery`.

use axum::http::HeaderMap;

use crate::api::{ClearCookieOptions, SameSite, SetCookieOptions, clear_cookie, set_cookie};
use crate::exceptions::AppError;

/// Where and how the auth cookies are written: Python's
/// `AuthCookieConfig`.
///
/// The access cookie always lives at `/`; the refresh cookie at
/// `refresh_path`, the auth base path, so it reaches only the refresh and
/// logout routes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthCookieConfig {
    /// Name of the access cookie.
    pub access_name: String,
    /// Name of the refresh cookie.
    pub refresh_name: String,
    /// `Max-Age` of the access cookie, in seconds.
    pub access_max_age: i64,
    /// `Max-Age` of the refresh cookie, in seconds.
    pub refresh_max_age: i64,
    /// `Path` of the refresh cookie.
    pub refresh_path: String,
    /// `Secure` flag.
    pub secure: bool,
    /// `SameSite` attribute.
    pub samesite: SameSite,
    /// `Domain` attribute.
    pub domain: Option<String>,
    /// `HttpOnly` flag.
    pub http_only: bool,
}

impl Default for AuthCookieConfig {
    fn default() -> Self {
        Self {
            access_name: "access_token".to_owned(),
            refresh_name: "refresh_token".to_owned(),
            access_max_age: 3600,
            refresh_max_age: 1_209_600,
            refresh_path: "/".to_owned(),
            secure: true,
            samesite: SameSite::Lax,
            domain: None,
            http_only: true,
        }
    }
}

fn cookie_failure(error: &impl std::fmt::Display) -> AppError {
    tracing::error!(error = %error, "auth cookie could not be written");
    AppError::default()
}

/// Write the access cookie, and the refresh cookie when given: Python's
/// `apply_auth_cookies`.
///
/// # Errors
///
/// A `500` when a configured cookie name is not a valid cookie name.
pub fn apply_auth_cookies(
    headers: &mut HeaderMap,
    access_token: &str,
    refresh_token: Option<&str>,
    config: &AuthCookieConfig,
) -> Result<(), AppError> {
    let options = |max_age: i64, path: &str| SetCookieOptions {
        max_age: Some(max_age),
        path: path.to_owned(),
        domain: config.domain.clone(),
        http_only: config.http_only,
        secure: config.secure,
        samesite: config.samesite,
    };
    set_cookie(
        headers,
        &config.access_name,
        access_token,
        &options(config.access_max_age, "/"),
    )
    .map_err(|error| cookie_failure(&error))?;
    if let Some(refresh_token) = refresh_token {
        set_cookie(
            headers,
            &config.refresh_name,
            refresh_token,
            &options(config.refresh_max_age, &config.refresh_path),
        )
        .map_err(|error| cookie_failure(&error))?;
    }
    Ok(())
}

/// Expire both auth cookies: Python's `clear_auth_cookies`.
///
/// # Errors
///
/// A `500` when a configured cookie name is not a valid cookie name.
pub fn clear_auth_cookies(
    headers: &mut HeaderMap,
    config: &AuthCookieConfig,
) -> Result<(), AppError> {
    let options = |path: &str| ClearCookieOptions {
        path: path.to_owned(),
        domain: config.domain.clone(),
        http_only: config.http_only,
        secure: config.secure,
        samesite: config.samesite,
    };
    clear_cookie(headers, &config.access_name, &options("/"))
        .map_err(|error| cookie_failure(&error))?;
    clear_cookie(
        headers,
        &config.refresh_name,
        &options(&config.refresh_path),
    )
    .map_err(|error| cookie_failure(&error))
}
