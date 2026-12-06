//! Built-in checks for common settings misconfigurations.
//!
//! Each one reads the context defensively and returns nothing when the
//! attribute is absent, so it works against any settings shape. Every read
//! goes through [`first_present`]: the name the SDK fragments declare
//! first, then the hand-declared alias.

use serde_json::Value;

use super::context::CheckContext;
use super::messages::{CheckMessage, CheckMessageOptions, info, warning};
use super::registry::CheckRegistry;
use crate::python;

/// Minimum acceptable length of a signing secret, in characters.
pub const MIN_SECRET_LENGTH: usize = 32;

/// Attributes read as signing secrets.
const SECRET_ATTRS: [&str; 4] = ["JWT_SECRET", "JWT_SECRET_KEY", "SECRET_KEY", "TOKEN_SECRET"];

/// Attributes carrying the debug flag, in precedence order.
const DEBUG_ATTRS: [&str; 2] = ["SERVER_DEBUG", "DEBUG"];

fn first_present(
    context: &dyn CheckContext,
    names: &[&'static str],
) -> Option<(&'static str, Value)> {
    names
        .iter()
        .find_map(|name| context.attribute(name).map(|value| (*name, value)))
}

fn debug_enabled(context: &dyn CheckContext) -> bool {
    first_present(context, &DEBUG_ATTRS).is_some_and(|(_, value)| python::is_truthy(&value))
}

fn options(hint: impl Into<String>, id: &str) -> CheckMessageOptions {
    CheckMessageOptions {
        hint: Some(hint.into()),
        id: Some(id.to_owned()),
    }
}

/// Flag empty, still-default or short signing secrets: one message per
/// secret at most, the most specific first.
#[must_use]
pub fn check_secrets(context: Option<&dyn CheckContext>) -> Vec<CheckMessage> {
    let Some(context) = context else {
        return Vec::new();
    };
    let mut messages: Vec<CheckMessage> = Vec::new();
    for name in SECRET_ATTRS {
        let Some(value) = context.attribute(name) else {
            continue;
        };
        let text: String = python::str_value(&value);
        let length: usize = text.chars().count();
        if text.is_empty() {
            messages.push(warning(
                format!("{name} is empty — token verification is effectively disabled."),
                options(
                    "Set a random secret in production (dev-only when empty).",
                    "security.W001",
                ),
            ));
        } else if context
            .declared_default(name)
            .is_some_and(|default| default == value)
        {
            messages.push(warning(
                format!(
                    "{name} still holds the default declared by its settings field — a \
                     deployment that never set it signs tokens with a value that lives in \
                     source control."
                ),
                options(
                    "Generate one with `tempest secrets rotate`.",
                    "security.W004",
                ),
            ));
        } else if length < MIN_SECRET_LENGTH {
            messages.push(warning(
                format!("{name} is only {length} chars; use at least {MIN_SECRET_LENGTH}."),
                options(
                    "Generate one with `tempest secrets rotate`.",
                    "security.W002",
                ),
            ));
        }
    }
    messages
}

/// Note when debug mode is on, naming `SERVER_DEBUG` or `DEBUG`.
#[must_use]
pub fn check_debug(context: Option<&dyn CheckContext>) -> Vec<CheckMessage> {
    let Some((name, value)) = context.and_then(|context| first_present(context, &DEBUG_ATTRS))
    else {
        return Vec::new();
    };
    if !python::is_truthy(&value) {
        return Vec::new();
    }
    vec![info(
        format!("{name} is enabled."),
        options(
            format!("Ensure {name} is off in production (it leaks internals)."),
            "deployment.I001",
        ),
    )]
}

/// Flag wildcard CORS origins combined with credentials: the CORS layer
/// then echoes every request `Origin` with credentials allowed.
#[must_use]
pub fn check_cors(context: Option<&dyn CheckContext>) -> Vec<CheckMessage> {
    let Some(context) = context else {
        return Vec::new();
    };
    let Some((_, origins)) = first_present(context, &["CORS_ORIGINS", "ALLOW_ORIGINS"]) else {
        return Vec::new();
    };
    let wildcard: bool = match &origins {
        Value::String(text) => text == "*",
        Value::Array(items) => items.iter().any(|item| item.as_str() == Some("*")),
        _ => false,
    };
    let credentials: bool =
        first_present(context, &["CORS_ALLOW_CREDENTIALS", "ALLOW_CREDENTIALS"])
            .is_some_and(|(_, value)| python::is_truthy(&value));
    if wildcard && credentials {
        return vec![warning(
            "CORS allows all origins ('*') with credentials enabled.",
            options(
                "List explicit origins; with credentials, '*' echoes every request Origin back.",
                "security.W003",
            ),
        )];
    }
    Vec::new()
}

/// Warn when SQLite is configured while debug is off.
#[must_use]
pub fn check_database(context: Option<&dyn CheckContext>) -> Vec<CheckMessage> {
    let Some(context) = context else {
        return Vec::new();
    };
    let Some((_, url)) = first_present(context, &["DATABASE_URL", "DB_URL", "database_url"]) else {
        return Vec::new();
    };
    if python::str_value(&url).starts_with("sqlite") && !debug_enabled(context) {
        return vec![warning(
            "DATABASE_URL points at SQLite while debug is off.",
            options(
                "Use PostgreSQL in production; SQLite is for development.",
                "database.W001",
            ),
        )];
    }
    Vec::new()
}

/// Note when the server binds to every interface (`0.0.0.0`).
#[must_use]
pub fn check_bind_host(context: Option<&dyn CheckContext>) -> Vec<CheckMessage> {
    let Some((name, host)) =
        context.and_then(|context| first_present(context, &["SERVER_HOST", "HOST"]))
    else {
        return Vec::new();
    };
    if python::str_value(&host) != "0.0.0.0" {
        return Vec::new();
    }
    vec![info(
        format!("{name} binds to 0.0.0.0 (all interfaces)."),
        options(
            "Prefer 127.0.0.1 for internal services; 0.0.0.0 only when a separate origin must \
             reach it.",
            "deployment.I002",
        ),
    )]
}

/// Register every built-in check on `registry`, with Python's tags.
///
/// [`default_registry`](super::default_registry) calls it once, the first
/// time it is used; calling it again duplicates the messages.
pub fn register_builtin_checks(registry: &CheckRegistry) {
    registry.register(check_secrets, &["settings", "security"]);
    registry.register(check_debug, &["settings", "deployment"]);
    registry.register(check_cors, &["settings", "security"]);
    registry.register(check_database, &["settings", "database"]);
    registry.register(check_bind_host, &["settings", "deployment"]);
}
