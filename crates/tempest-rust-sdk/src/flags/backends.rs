//! Pluggable backends for feature flags: Python's
//! `tempest_fastapi_sdk.flags.backends`.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use crate::core::{BoxError, BoxFuture};
use crate::exceptions::AppError;
use crate::python;

const TRUTHY: [&str; 6] = ["1", "true", "yes", "on", "t", "y"];

const ENV_READ_ONLY: &str = "EnvFeatureFlagBackend is read-only";

const NO_WRITABLE_BACKEND: &str = "no writable backend in the composite";

/// Interpret a string flag value as a boolean.
///
/// `true` for `"1"`, `"true"`, `"yes"`, `"on"`, `"t"` and `"y"`, after
/// Python's `str.strip()` (every Unicode space, plus `\x1c`..`\x1f`) and
/// `str.lower()`; `false` for anything else.
///
/// ```
/// use tempest_rust_sdk::flags::coerce_flag;
///
/// assert!(coerce_flag(" YES "));
/// assert!(coerce_flag("\u{a0}on"));
/// assert!(!coerce_flag("enabled"));
/// ```
#[must_use]
pub fn coerce_flag(value: &str) -> bool {
    let lowered: String = python::strip(value).to_lowercase();
    TRUTHY.contains(&lowered.as_str())
}

/// Why a feature-flag operation failed.
#[derive(Debug)]
pub enum FeatureFlagError {
    /// The backend does not accept writes: Python's `NotImplementedError`,
    /// with its message. [`CompositeFeatureFlagBackend`] skips a layer that
    /// answers this.
    ReadOnly(String),
    /// The store failed: Redis down, not connected, a value that is not
    /// UTF-8.
    Backend(BoxError),
}

impl fmt::Display for FeatureFlagError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly(message) => formatter.write_str(message),
            Self::Backend(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for FeatureFlagError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ReadOnly(_) => None,
            Self::Backend(error) => Some(error.as_ref()),
        }
    }
}

impl From<FeatureFlagError> for AppError {
    /// A `500`, as the unhandled exception is in Python; the cause goes to
    /// the log, never to the response.
    fn from(error: FeatureFlagError) -> Self {
        tracing::error!(error = %error, "feature flag operation failed");
        Self::default()
    }
}

/// The future every [`FeatureFlagBackend`] method returns.
pub type FlagFuture<'a, T> = BoxFuture<'a, Result<T, FeatureFlagError>>;

/// Storage backend for boolean feature flags: Python's
/// `FeatureFlagBackend` protocol.
///
/// Methods return boxed futures, so a backend lives behind
/// `Arc<dyn FeatureFlagBackend>` and layers compose at runtime.
pub trait FeatureFlagBackend: Send + Sync {
    /// The flag value, or `None` when the backend has no entry for it.
    fn get<'a>(&'a self, name: &'a str) -> FlagFuture<'a, Option<bool>>;

    /// Persist `enabled` for `name`.
    ///
    /// A read-only backend answers [`FeatureFlagError::ReadOnly`].
    fn set<'a>(&'a self, name: &'a str, enabled: bool) -> FlagFuture<'a, ()>;

    /// Every known flag, by name.
    fn all(&self) -> FlagFuture<'_, BTreeMap<String, bool>>;
}

/// In-process feature-flag store, for tests and single-worker dev: Python's
/// `MemoryFeatureFlagBackend`.
///
/// ```
/// use tempest_rust_sdk::flags::{FeatureFlagBackend, MemoryFeatureFlagBackend};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let backend: MemoryFeatureFlagBackend = MemoryFeatureFlagBackend::new([("beta", true)]);
/// assert_eq!(backend.get("beta").await.unwrap(), Some(true));
/// assert_eq!(backend.get("other").await.unwrap(), None);
/// # });
/// ```
#[derive(Debug, Default)]
pub struct MemoryFeatureFlagBackend {
    flags: RwLock<HashMap<String, bool>>,
}

impl MemoryFeatureFlagBackend {
    /// A store seeded with `initial`. [`Default`] starts empty, as
    /// Python's `initial=None`.
    pub fn new<K: Into<String>>(initial: impl IntoIterator<Item = (K, bool)>) -> Self {
        Self {
            flags: RwLock::new(
                initial
                    .into_iter()
                    .map(|(name, enabled)| (name.into(), enabled))
                    .collect(),
            ),
        }
    }
}

impl FeatureFlagBackend for MemoryFeatureFlagBackend {
    fn get<'a>(&'a self, name: &'a str) -> FlagFuture<'a, Option<bool>> {
        let value: Option<bool> = self
            .flags
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .copied();
        Box::pin(async move { Ok(value) })
    }

    fn set<'a>(&'a self, name: &'a str, enabled: bool) -> FlagFuture<'a, ()> {
        self.flags
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), enabled);
        Box::pin(async { Ok(()) })
    }

    fn all(&self) -> FlagFuture<'_, BTreeMap<String, bool>> {
        let flags: BTreeMap<String, bool> = self
            .flags
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(name, enabled)| (name.clone(), *enabled))
            .collect();
        Box::pin(async move { Ok(flags) })
    }
}

/// The keyword arguments of Python's `EnvFeatureFlagBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvFeatureFlagBackendOptions {
    /// Prepended to the upper-cased flag name to form the variable.
    /// Default `"FEATURE_"`.
    pub prefix: String,
    /// The environment to read. `None` (the default) reads the process
    /// environment on every call, as Python's `os.environ`.
    pub environ: Option<HashMap<String, String>>,
}

impl Default for EnvFeatureFlagBackendOptions {
    fn default() -> Self {
        Self {
            prefix: "FEATURE_".to_owned(),
            environ: None,
        }
    }
}

/// Read-only feature flags from environment variables: Python's
/// `EnvFeatureFlagBackend`.
///
/// The flag `new_checkout` is the variable `FEATURE_NEW_CHECKOUT` (the
/// prefix plus the name upper-cased with Unicode rules, `straße` reading
/// `FEATURE_STRASSE`). Best used as the static default layer under a
/// [`CompositeFeatureFlagBackend`].
///
/// ```
/// use std::collections::HashMap;
/// use tempest_rust_sdk::flags::{EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions, FeatureFlagBackend};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let backend: EnvFeatureFlagBackend = EnvFeatureFlagBackend::new(EnvFeatureFlagBackendOptions {
///     environ: Some(HashMap::from([("FEATURE_BETA".to_owned(), "yes".to_owned())])),
///     ..EnvFeatureFlagBackendOptions::default()
/// });
/// assert_eq!(backend.get("beta").await.unwrap(), Some(true));
/// assert!(backend.set("beta", false).await.is_err());
/// # });
/// ```
#[derive(Debug, Clone, Default)]
pub struct EnvFeatureFlagBackend {
    prefix: String,
    environ: Option<HashMap<String, String>>,
}

impl EnvFeatureFlagBackend {
    /// A backend over `options.environ`, or the process environment.
    #[must_use]
    pub fn new(options: EnvFeatureFlagBackendOptions) -> Self {
        Self {
            prefix: options.prefix,
            environ: options.environ,
        }
    }

    fn read(&self, name: &str) -> Option<bool> {
        let variable: String = format!("{}{}", self.prefix, name.to_uppercase());
        match &self.environ {
            Some(environ) => environ.get(&variable).map(|raw| coerce_flag(raw)),
            None => std::env::var_os(&variable).map(|raw| raw.to_str().is_some_and(coerce_flag)),
        }
    }

    fn collect<'v>(
        &self,
        variables: impl Iterator<Item = (&'v str, Option<&'v str>)>,
    ) -> BTreeMap<String, bool> {
        variables
            .filter_map(|(key, value)| {
                key.strip_prefix(self.prefix.as_str())
                    .map(|name| (name.to_lowercase(), value.is_some_and(coerce_flag)))
            })
            .collect()
    }
}

impl FeatureFlagBackend for EnvFeatureFlagBackend {
    fn get<'a>(&'a self, name: &'a str) -> FlagFuture<'a, Option<bool>> {
        let value: Option<bool> = self.read(name);
        Box::pin(async move { Ok(value) })
    }

    fn set<'a>(&'a self, _name: &'a str, _enabled: bool) -> FlagFuture<'a, ()> {
        Box::pin(async { Err(FeatureFlagError::ReadOnly(ENV_READ_ONLY.to_owned())) })
    }

    fn all(&self) -> FlagFuture<'_, BTreeMap<String, bool>> {
        let flags: BTreeMap<String, bool> = if let Some(environ) = &self.environ {
            self.collect(
                environ
                    .iter()
                    .map(|(key, value)| (key.as_str(), Some(value.as_str()))),
            )
        } else {
            let process: Vec<(OsString, OsString)> = std::env::vars_os().collect();
            self.collect(
                process
                    .iter()
                    .filter_map(|(key, value)| key.to_str().map(|key| (key, value.to_str()))),
            )
        };
        Box::pin(async move { Ok(flags) })
    }
}

/// Layer several backends, the first non-`None` value winning: Python's
/// `CompositeFeatureFlagBackend`.
///
/// The canonical setup is Redis over env: a runtime override wins over the
/// static default. A write goes to the first layer that accepts it,
/// skipping read-only ones; any other error stops the walk.
///
/// ```
/// use std::collections::HashMap;
/// use std::sync::Arc;
/// use tempest_rust_sdk::flags::{
///     CompositeFeatureFlagBackend, EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions,
///     FeatureFlagBackend, MemoryFeatureFlagBackend,
/// };
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let env: EnvFeatureFlagBackend = EnvFeatureFlagBackend::new(EnvFeatureFlagBackendOptions {
///     environ: Some(HashMap::from([("FEATURE_BETA".to_owned(), "1".to_owned())])),
///     ..EnvFeatureFlagBackendOptions::default()
/// });
/// let layered: CompositeFeatureFlagBackend = CompositeFeatureFlagBackend::new([
///     Arc::new(MemoryFeatureFlagBackend::default()) as Arc<dyn FeatureFlagBackend>,
///     Arc::new(env),
/// ]);
/// assert_eq!(layered.get("beta").await.unwrap(), Some(true));
/// layered.set("beta", false).await.unwrap();
/// assert_eq!(layered.get("beta").await.unwrap(), Some(false));
/// # });
/// ```
#[derive(Clone, Default)]
pub struct CompositeFeatureFlagBackend {
    backends: Vec<Arc<dyn FeatureFlagBackend>>,
}

impl fmt::Debug for CompositeFeatureFlagBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompositeFeatureFlagBackend")
            .field("layers", &self.backends.len())
            .finish()
    }
}

impl CompositeFeatureFlagBackend {
    /// Layers in priority order, highest first.
    pub fn new(backends: impl IntoIterator<Item = Arc<dyn FeatureFlagBackend>>) -> Self {
        Self {
            backends: backends.into_iter().collect(),
        }
    }
}

impl FeatureFlagBackend for CompositeFeatureFlagBackend {
    fn get<'a>(&'a self, name: &'a str) -> FlagFuture<'a, Option<bool>> {
        Box::pin(async move {
            for backend in &self.backends {
                if let Some(value) = backend.get(name).await? {
                    return Ok(Some(value));
                }
            }
            Ok(None)
        })
    }

    fn set<'a>(&'a self, name: &'a str, enabled: bool) -> FlagFuture<'a, ()> {
        Box::pin(async move {
            for backend in &self.backends {
                match backend.set(name, enabled).await {
                    Err(FeatureFlagError::ReadOnly(_)) => {}
                    outcome => return outcome,
                }
            }
            Err(FeatureFlagError::ReadOnly(NO_WRITABLE_BACKEND.to_owned()))
        })
    }

    fn all(&self) -> FlagFuture<'_, BTreeMap<String, bool>> {
        Box::pin(async move {
            let mut merged: BTreeMap<String, bool> = BTreeMap::new();
            for backend in self.backends.iter().rev() {
                merged.extend(backend.all().await?);
            }
            Ok(merged)
        })
    }
}
