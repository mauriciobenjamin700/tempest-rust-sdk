//! The system-check registry and the run / startup entry points.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

use super::context::CheckContext;
use super::messages::{CheckLevelEnum, CheckMessage};

/// A check: called with the context (usually the settings, or `None`) and
/// returning any number of messages. Synchronous, as in Python.
pub type CheckFn = Arc<dyn Fn(Option<&dyn CheckContext>) -> Vec<CheckMessage> + Send + Sync>;

/// A run produced a message at or above the threshold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemCheckError {
    /// The serious messages that failed the run.
    pub messages: Vec<CheckMessage>,
}

impl fmt::Display for SystemCheckError {
    /// `System checks failed:` and one rendered message per line.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("System checks failed:\n")?;
        let rendered: Vec<String> = self.messages.iter().map(ToString::to_string).collect();
        formatter.write_str(&rendered.join("\n"))
    }
}

impl std::error::Error for SystemCheckError {}

/// A registry of system-check functions, filterable by tag.
///
/// Register a check with [`register`](Self::register), optionally tagged
/// (`"security"`, `"database"`) so a run can target a subset. Use an
/// instance of your own for an isolated set, or the process-wide
/// [`default_registry`], which holds the built-in settings checks.
///
/// ```
/// use tempest_rust_sdk::checks::{CheckMessageOptions, CheckRegistry, warning};
///
/// let registry = CheckRegistry::new();
/// registry.register(
///     |_context| vec![warning("Cache is cold.", CheckMessageOptions::default())],
///     &["cache"],
/// );
/// assert_eq!(registry.run(None, Some(&["cache"])).len(), 1);
/// assert!(registry.run(None, Some(&["security"])).is_empty());
/// ```
#[derive(Default)]
pub struct CheckRegistry {
    checks: RwLock<Vec<(CheckFn, BTreeSet<String>)>>,
}

impl fmt::Debug for CheckRegistry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CheckRegistry")
            .field("checks", &self.snapshot().len())
            .finish()
    }
}

impl CheckRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `func` under zero or more `tags`.
    pub fn register<F>(&self, func: F, tags: &[&str])
    where
        F: Fn(Option<&dyn CheckContext>) -> Vec<CheckMessage> + Send + Sync + 'static,
    {
        let tags: BTreeSet<String> = tags.iter().map(|tag| (*tag).to_owned()).collect();
        self.checks
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push((Arc::new(func), tags));
    }

    fn snapshot(&self) -> Vec<(CheckFn, BTreeSet<String>)> {
        self.checks
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Run the registered checks and collect their messages, in
    /// registration order.
    ///
    /// With `tags`, only the checks carrying at least one of them run: an
    /// empty slice runs none, as Python's empty `frozenset` intersection.
    /// The checks run on a snapshot, so a check may register another.
    #[must_use]
    pub fn run(
        &self,
        context: Option<&dyn CheckContext>,
        tags: Option<&[&str]>,
    ) -> Vec<CheckMessage> {
        let mut messages: Vec<CheckMessage> = Vec::new();
        for (func, func_tags) in self.snapshot() {
            if let Some(wanted) = tags
                && !wanted.iter().any(|tag| func_tags.contains(*tag))
            {
                continue;
            }
            messages.extend(func(context));
        }
        messages
    }

    /// Drop every registered check (test isolation).
    pub fn clear(&self) {
        self.checks
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

static DEFAULT_REGISTRY: LazyLock<CheckRegistry> = LazyLock::new(|| {
    let registry: CheckRegistry = CheckRegistry::new();
    super::builtins::register_builtin_checks(&registry);
    registry
});

/// The process-wide registry: the built-in settings checks are registered
/// on it the first time it is used, as importing the Python package does.
#[must_use]
pub fn default_registry() -> &'static CheckRegistry {
    &DEFAULT_REGISTRY
}

/// Register a check on [`default_registry`].
pub fn register_check<F>(func: F, tags: &[&str])
where
    F: Fn(Option<&dyn CheckContext>) -> Vec<CheckMessage> + Send + Sync + 'static,
{
    default_registry().register(func, tags);
}

/// The keyword arguments of Python's `run_checks`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunChecksOptions<'a> {
    /// Only the checks carrying one of these tags run. `None` runs all.
    pub tags: Option<&'a [&'a str]>,
    /// The registry to run; `None` is [`default_registry`].
    pub registry: Option<&'a CheckRegistry>,
}

/// Run checks and return every message, without failing.
#[must_use]
pub fn run_checks(
    context: Option<&dyn CheckContext>,
    options: RunChecksOptions<'_>,
) -> Vec<CheckMessage> {
    let registry: &CheckRegistry = match options.registry {
        Some(registry) => registry,
        None => default_registry(),
    };
    registry.run(context, options.tags)
}

/// The keyword arguments of Python's `run_system_checks`.
#[derive(Debug, Clone, Copy)]
pub struct RunSystemChecksOptions<'a> {
    /// Only the checks carrying one of these tags run. `None` runs all.
    pub tags: Option<&'a [&'a str]>,
    /// The level that fails the run. Default `Error`.
    pub fail_level: CheckLevelEnum,
    /// The registry to run; `None` is [`default_registry`].
    pub registry: Option<&'a CheckRegistry>,
}

impl Default for RunSystemChecksOptions<'_> {
    fn default() -> Self {
        Self {
            tags: None,
            fail_level: CheckLevelEnum::Error,
            registry: None,
        }
    }
}

/// Run checks and fail when a message reaches `fail_level`: call it at
/// boot, before serving, to stop a misconfigured deployment.
///
/// ```
/// use tempest_rust_sdk::checks::{CheckContext, RunSystemChecksOptions, run_system_checks};
/// use serde_json::json;
///
/// let settings = json!({"SERVER_DEBUG": true, "JWT_SECRET": "short"});
/// let context = settings.as_object().unwrap();
/// let messages = run_system_checks(Some(context as &dyn CheckContext), RunSystemChecksOptions::default())
///     .expect("warnings do not fail the run");
/// assert_eq!(messages.len(), 2);
/// ```
///
/// # Errors
///
/// [`SystemCheckError`] with the messages at or above `fail_level`.
pub fn run_system_checks(
    context: Option<&dyn CheckContext>,
    options: RunSystemChecksOptions<'_>,
) -> Result<Vec<CheckMessage>, SystemCheckError> {
    let messages: Vec<CheckMessage> = run_checks(
        context,
        RunChecksOptions {
            tags: options.tags,
            registry: options.registry,
        },
    );
    let serious: Vec<CheckMessage> = messages
        .iter()
        .filter(|message| message.is_serious(options.fail_level))
        .cloned()
        .collect();
    if serious.is_empty() {
        Ok(messages)
    } else {
        Err(SystemCheckError { messages: serious })
    }
}
