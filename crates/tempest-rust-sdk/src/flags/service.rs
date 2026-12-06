//! The [`FeatureFlags`] service: Python's
//! `tempest_fastapi_sdk.flags.service`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use super::backends::{FeatureFlagBackend, FeatureFlagError};

/// The keyword arguments of Python's `FeatureFlags`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeatureFlagsOptions {
    /// The answer for a flag the backend has no entry for. Default
    /// `false`: unknown flags are off.
    pub default: bool,
}

/// The keyword arguments of Python's `FeatureFlags.is_enabled`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IsEnabledOptions {
    /// Per-call override of [`FeatureFlagsOptions::default`] for an unset
    /// flag. `None` uses the service default.
    pub default: Option<bool>,
}

/// Read and toggle boolean feature flags over a backend: Python's
/// `FeatureFlags`. Cheap to clone; clones share the backend.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::flags::{FeatureFlags, FeatureFlagsOptions, IsEnabledOptions, MemoryFeatureFlagBackend};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let flags: FeatureFlags = FeatureFlags::new(
///     Arc::new(MemoryFeatureFlagBackend::default()),
///     FeatureFlagsOptions::default(),
/// );
/// assert!(!flags.is_enabled("new_checkout", IsEnabledOptions::default()).await.unwrap());
/// flags.enable("new_checkout").await.unwrap();
/// assert!(flags.is_enabled("new_checkout", IsEnabledOptions::default()).await.unwrap());
/// # });
/// ```
#[derive(Clone)]
pub struct FeatureFlags {
    backend: Arc<dyn FeatureFlagBackend>,
    default: bool,
}

impl fmt::Debug for FeatureFlags {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FeatureFlags")
            .field("default", &self.default)
            .finish_non_exhaustive()
    }
}

impl FeatureFlags {
    /// A service over `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn FeatureFlagBackend>, options: FeatureFlagsOptions) -> Self {
        Self {
            backend,
            default: options.default,
        }
    }

    /// Whether `name` is enabled: the backend value, or the resolved
    /// default when the flag is unset.
    ///
    /// # Errors
    ///
    /// The backend's [`FeatureFlagError`].
    pub async fn is_enabled(
        &self,
        name: &str,
        options: IsEnabledOptions,
    ) -> Result<bool, FeatureFlagError> {
        Ok(self
            .backend
            .get(name)
            .await?
            .unwrap_or(options.default.unwrap_or(self.default)))
    }

    /// Turn `name` on.
    ///
    /// # Errors
    ///
    /// The backend's [`FeatureFlagError`], [`FeatureFlagError::ReadOnly`]
    /// on a read-only backend.
    pub async fn enable(&self, name: &str) -> Result<(), FeatureFlagError> {
        self.backend.set(name, true).await
    }

    /// Turn `name` off.
    ///
    /// # Errors
    ///
    /// As [`enable`](Self::enable).
    pub async fn disable(&self, name: &str) -> Result<(), FeatureFlagError> {
        self.backend.set(name, false).await
    }

    /// Set `name` to `enabled`.
    ///
    /// # Errors
    ///
    /// As [`enable`](Self::enable).
    pub async fn set(&self, name: &str, enabled: bool) -> Result<(), FeatureFlagError> {
        self.backend.set(name, enabled).await
    }

    /// Every known flag, by name.
    ///
    /// # Errors
    ///
    /// The backend's [`FeatureFlagError`].
    pub async fn all(&self) -> Result<BTreeMap<String, bool>, FeatureFlagError> {
        self.backend.all().await
    }
}
