//! The settings fragments a service composes: the Python mixins.
//!
//! Each fragment derives `Settings` and is embedded in the service's own
//! struct with `#[settings(flatten)]`, the Rust form of listing the mixin
//! as a base class. Names, defaults, constraints, validators and the
//! production rules are the Python ones.

mod alerts;
mod cors;
mod database;
mod environment;
mod log;
mod server;

pub use alerts::{AlertKwargs, AlertSettings, EmailAlertKwargs};
pub use cors::CorsSettings;
pub use database::DatabaseSettings;
pub use environment::EnvironmentSettings;
pub use log::{LOG_ROTATE_WHEN_CHOICES, LogSettings, validate_rotate_when};
pub use server::{SPOOFABLE_IP_HEADERS, ServerSettings};
