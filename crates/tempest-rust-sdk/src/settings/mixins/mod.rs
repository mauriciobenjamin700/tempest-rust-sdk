//! The settings fragments a service composes: the Python mixins.
//!
//! Each fragment derives `Settings` and is embedded in the service's own
//! struct with `#[settings(flatten)]`, the Rust form of listing the mixin
//! as a base class. Names, defaults, constraints, validators and the
//! production rules are the Python ones.

mod alerts;
mod auth;
mod cors;
mod database;
mod email;
mod environment;
mod integrations;
mod jwt;
mod kafka;
mod log;
mod oauth;
mod rabbitmq;
mod redis;
mod server;
mod session;
mod taskiq;
mod token;
mod upload;
mod websocket;

pub use alerts::{AlertKwargs, AlertSettings, EmailAlertKwargs};
#[cfg(all(feature = "webauthn", feature = "api", feature = "db"))]
pub(crate) use auth::split_scheme_host;
pub use auth::{AuthLocale, AuthSettings, CookieSameSite, TokenDelivery, WebAuthnRequirement};
pub use cors::CorsSettings;
pub use database::DatabaseSettings;
pub use email::EmailSettings;
pub use environment::EnvironmentSettings;
pub use integrations::*;
pub use jwt::JwtSettings;
pub use kafka::{KafkaSaslMechanismEnum, KafkaSecurityProtocolEnum, KafkaSettings};
pub use log::{LOG_ROTATE_WHEN_CHOICES, LogSettings, validate_rotate_when};
pub use oauth::{
    DEFAULT_OAUTH_PREFIX, GitHubOAuthKwargs, GoogleOAuthKwargs, OAuthRedirectOptions, OAuthSettings,
};
pub use rabbitmq::RabbitMqSettings;
pub use redis::RedisSettings;
pub use server::{SPOOFABLE_IP_HEADERS, ServerSettings};
pub use session::{
    SessionCookieDeleteKwargs, SessionCookieKwargs, SessionCookieSameSite, SessionSettings,
};
pub use taskiq::TaskIqSettings;
pub use token::TokenSettings;
pub use upload::UploadSettings;
pub use websocket::WebSocketSettings;
