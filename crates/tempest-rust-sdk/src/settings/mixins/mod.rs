//! The settings fragments a service composes: the Python mixins.
//!
//! Each fragment derives `Settings` and is embedded in the service's own
//! struct with `#[settings(flatten)]`, the Rust form of listing the mixin
//! as a base class. Names, defaults, constraints, validators and the
//! production rules are the Python ones.

mod auth;
mod cors;
mod database;
mod environment;
mod log;
mod oauth;
mod server;

pub use auth::{AuthLocale, AuthSettings, CookieSameSite, TokenDelivery, WebAuthnRequirement};
pub use cors::CorsSettings;
pub use database::DatabaseSettings;
pub use environment::EnvironmentSettings;
pub use log::{LOG_ROTATE_WHEN_CHOICES, LogSettings, validate_rotate_when};
pub use oauth::{
    DEFAULT_OAUTH_PREFIX, GitHubOAuthKwargs, GoogleOAuthKwargs, OAuthRedirectOptions, OAuthSettings,
};
pub use server::{SPOOFABLE_IP_HEADERS, ServerSettings};
