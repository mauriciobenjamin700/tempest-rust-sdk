//! System checks: Django-style startup and configuration validation.
//!
//! Port of `tempest_fastapi_sdk.checks`. [`default_registry`] holds the
//! built-in settings checks (secrets, debug, CORS, database, bind host);
//! [`run_system_checks`] fails the boot of a misconfigured deployment.
//!
//! ```
//! use tempest_rust_sdk::checks::{CheckContext, RunChecksOptions, run_checks};
//! use serde_json::json;
//!
//! let settings = json!({"SERVER_HOST": "0.0.0.0"});
//! let messages = run_checks(
//!     Some(settings.as_object().unwrap() as &dyn CheckContext),
//!     RunChecksOptions { tags: Some(&["deployment"]), registry: None },
//! );
//! assert_eq!(messages[0].to_string(), "INFO: (deployment.I002) SERVER_HOST binds to 0.0.0.0 (all interfaces).\n\tHINT: Prefer 127.0.0.1 for internal services; 0.0.0.0 only when a separate origin must reach it.");
//! ```

mod builtins;
mod context;
mod messages;
mod registry;

pub use builtins::{
    MIN_SECRET_LENGTH, check_bind_host, check_cors, check_database, check_debug, check_secrets,
    register_builtin_checks,
};
pub use context::CheckContext;
pub use messages::{
    CheckLevelEnum, CheckMessage, CheckMessageOptions, critical, debug, error, info, warning,
};
pub use registry::{
    CheckFn, CheckRegistry, RunChecksOptions, RunSystemChecksOptions, SystemCheckError,
    default_registry, register_check, run_checks, run_system_checks,
};
