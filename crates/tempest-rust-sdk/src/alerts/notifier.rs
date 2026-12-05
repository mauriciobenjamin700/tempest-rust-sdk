//! Deduplicates alerts and hands the admitted ones to a channel.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::runtime::{Handle, TryCurrentError};
use tokio::task::JoinSet;

use super::protocols::{AlertChannel, AlertRecipientsProvider};
use super::schemas::AlertSchema;
use crate::core::{BoxError, DEFAULT_ALERT_MAX_PER_WINDOW, DEFAULT_ALERT_WINDOW_SECONDS};
use crate::throttle::{InMemoryThrottleBackend, ThrottleBackend};

/// Floor for how long an undelivered count waits for the next delivery.
pub const SUPPRESSED_COUNT_TTL_SECONDS: u64 = 86_400;

const LOG_TARGET: &str = "tempest.alerts";

/// An invalid [`AlertNotifier`] configuration: Python's `ValueError`, with
/// its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertConfigError(pub String);

impl fmt::Display for AlertConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AlertConfigError {}

/// The keyword arguments of [`AlertNotifier::new`], with the Python
/// defaults.
#[derive(Clone)]
pub struct AlertNotifierOptions {
    /// Master switch (`ALERT_ENABLED`). Default `true`.
    pub enabled: bool,
    /// Silence window per fingerprint (`ALERT_WINDOW_SECONDS`). Must be
    /// `> 0`. Default [`DEFAULT_ALERT_WINDOW_SECONDS`].
    pub window_seconds: u64,
    /// Ceiling per window, per source (`ALERT_MAX_PER_WINDOW`). Must be
    /// `>= 1`. Default [`DEFAULT_ALERT_MAX_PER_WINDOW`].
    pub max_per_window: u64,
    /// Stamped on alerts without one.
    pub environment: Option<String>,
    /// Shared counter store; `None` counts in this process only.
    pub backend: Option<Arc<dyn ThrottleBackend>>,
    /// Key prefix inside `backend`. Default `"alerts"`.
    pub namespace: String,
}

impl Default for AlertNotifierOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            window_seconds: DEFAULT_ALERT_WINDOW_SECONDS,
            max_per_window: DEFAULT_ALERT_MAX_PER_WINDOW,
            environment: None,
            backend: None,
            namespace: "alerts".to_owned(),
        }
    }
}

impl fmt::Debug for AlertNotifierOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AlertNotifierOptions")
            .field("enabled", &self.enabled)
            .field("window_seconds", &self.window_seconds)
            .field("max_per_window", &self.max_per_window)
            .field("environment", &self.environment)
            .field("backend", &self.backend.is_some())
            .field("namespace", &self.namespace)
            .finish()
    }
}

struct Inner {
    enabled: bool,
    window_seconds: u64,
    max_per_window: u64,
    environment: Option<String>,
    channel: Arc<dyn AlertChannel>,
    recipients: AlertRecipientsProvider,
    fallback: Arc<InMemoryThrottleBackend>,
    backend: Option<Arc<dyn ThrottleBackend>>,
    namespace: String,
    pending: Mutex<JoinSet<bool>>,
}

/// Admit, deduplicate and deliver critical-failure alerts.
///
/// Two counters decide whether an alert goes out:
///
/// - **Per fingerprint**: the first occurrence inside `window_seconds` is
///   delivered; the rest are counted and reported as
///   [`AlertSchema::suppressed`] on the next delivery of the same
///   fingerprint.
/// - **Per source**: at most `max_per_window` deliveries per window across
///   every fingerprint of the same [`AlertSourceEnum`](super::AlertSourceEnum),
///   so an incident that fails a hundred different routes sends twenty
///   e-mails, not a hundred. Counted per source on purpose: the app-error
///   endpoint is public, and a shared ceiling would let anyone posting
///   `fatal` reports spend the window and silence the next real API `5xx`.
///
/// The counters live in the backend. The default is in memory, which counts
/// **per process**. Pass a shared [`ThrottleBackend`] (Redis) to share
/// them. When that backend fails, the notifier falls back to its own
/// in-memory counters instead of either dropping the alert or sending one
/// e-mail per error.
///
/// Nothing here fails. A channel or recipient-source failure is logged on
/// the `tempest.alerts` target and the alert is dropped.
///
/// Cloning is cheap and shares the counters.
#[derive(Clone)]
pub struct AlertNotifier {
    inner: Arc<Inner>,
}

impl fmt::Debug for AlertNotifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AlertNotifier")
            .field("enabled", &self.inner.enabled)
            .field("window_seconds", &self.inner.window_seconds)
            .field("max_per_window", &self.inner.max_per_window)
            .field("environment", &self.inner.environment)
            .field("namespace", &self.inner.namespace)
            .finish_non_exhaustive()
    }
}

impl AlertNotifier {
    /// A notifier delivering through `channel` to whoever `recipients`
    /// answers, resolved once per delivery.
    ///
    /// # Errors
    ///
    /// [`AlertConfigError`] when `window_seconds` is `0` or
    /// `max_per_window` is `0`, with Python's message.
    pub fn new(
        channel: Arc<dyn AlertChannel>,
        recipients: AlertRecipientsProvider,
        options: AlertNotifierOptions,
    ) -> Result<Self, AlertConfigError> {
        if options.window_seconds == 0 {
            return Err(AlertConfigError("window_seconds must be > 0".to_owned()));
        }
        if options.max_per_window < 1 {
            return Err(AlertConfigError("max_per_window must be >= 1".to_owned()));
        }
        Ok(Self {
            inner: Arc::new(Inner {
                enabled: options.enabled,
                window_seconds: options.window_seconds,
                max_per_window: options.max_per_window,
                environment: options.environment,
                channel,
                recipients,
                fallback: Arc::new(InMemoryThrottleBackend::new()),
                backend: options.backend,
                namespace: options.namespace,
                pending: Mutex::new(JoinSet::new()),
            }),
        })
    }

    /// Whether the notifier delivers at all.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.inner.enabled
    }

    /// The silence window per fingerprint, in seconds.
    #[must_use]
    pub fn window_seconds(&self) -> u64 {
        self.inner.window_seconds
    }

    /// The delivery ceiling per window, per source.
    #[must_use]
    pub fn max_per_window(&self) -> u64 {
        self.inner.max_per_window
    }

    /// The environment stamped on alerts that carry none.
    #[must_use]
    pub fn environment(&self) -> Option<&str> {
        self.inner.environment.as_deref()
    }

    async fn admit_on(
        &self,
        backend: &dyn ThrottleBackend,
        fingerprint: &str,
        source: &str,
    ) -> Result<(bool, u64), BoxError> {
        let namespace: &str = &self.inner.namespace;
        let window: u64 = self.inner.window_seconds;
        let own_key: String = format!("{namespace}:fp:{fingerprint}");
        let held_key: String = format!("{namespace}:held:{fingerprint}");
        let ceiling_key: String = format!("{namespace}:ceiling:{source}");
        let held_ttl: u64 = window.saturating_mul(2).max(SUPPRESSED_COUNT_TTL_SECONDS);

        let seen: i64 = backend.incr(&own_key).await?;
        if seen != 1 {
            backend.incr(&held_key).await?;
            backend.expire(&held_key, held_ttl).await?;
            return Ok((false, 0));
        }
        backend.expire(&own_key, window).await?;

        let sent: i64 = backend.incr(&ceiling_key).await?;
        if sent == 1 {
            backend.expire(&ceiling_key, window).await?;
        }
        if u64::try_from(sent).is_ok_and(|sent| sent > self.inner.max_per_window) {
            backend.incr(&held_key).await?;
            backend.expire(&held_key, held_ttl).await?;
            return Ok((false, 0));
        }

        let held: i64 = match backend.get(&held_key).await? {
            Some(raw) => crate::python::strip(&raw).parse::<i64>()?,
            None => 0,
        };
        if held != 0 {
            backend.delete(&held_key).await?;
        }
        Ok((true, u64::try_from(held).unwrap_or(0)))
    }

    async fn admit(&self, fingerprint: &str, source: &str) -> Result<(bool, u64), BoxError> {
        let Some(backend) = &self.inner.backend else {
            return self
                .admit_on(self.inner.fallback.as_ref(), fingerprint, source)
                .await;
        };
        match self.admit_on(backend.as_ref(), fingerprint, source).await {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    error = %error,
                    "alert throttle backend failed; counting in memory"
                );
                self.admit_on(self.inner.fallback.as_ref(), fingerprint, source)
                    .await
            }
        }
    }

    async fn deliver(&self, mut alert: AlertSchema) -> Result<bool, BoxError> {
        let (admitted, held) = self.admit(&alert.fingerprint, alert.source.value()).await?;
        if !admitted {
            return Ok(false);
        }
        let recipients: Vec<String> = (self.inner.recipients)().await?;
        if recipients.is_empty() {
            tracing::warn!(
                target: LOG_TARGET,
                "alert {} dropped: no recipients configured",
                alert.fingerprint
            );
            return Ok(false);
        }
        alert.suppressed = held;
        if alert.environment.as_deref().is_none_or(str::is_empty) {
            alert.environment.clone_from(&self.inner.environment);
        }
        self.inner.channel.send(&alert, &recipients).await?;
        Ok(true)
    }

    /// Deliver `alert` if deduplication admits it.
    ///
    /// Returns `true` when the channel accepted it; `false` when the
    /// notifier is disabled, the alert was deduplicated, nobody is
    /// configured, or something failed (logged, never raised).
    pub async fn notify(&self, alert: AlertSchema) -> bool {
        if !self.inner.enabled {
            return false;
        }
        let fingerprint: String = alert.fingerprint.clone();
        match self.deliver(alert).await {
            Ok(delivered) => delivered,
            Err(error) => {
                tracing::error!(
                    target: LOG_TARGET,
                    error = %error,
                    "alert {fingerprint} could not be delivered"
                );
                false
            }
        }
    }

    /// Schedule [`notify`](Self::notify) on the running tokio runtime
    /// without waiting for it.
    ///
    /// For a request path that must answer before the e-mail goes out.
    /// The task is kept until it finishes; [`drain`](Self::drain) waits for
    /// the pending ones (a test, a shutdown hook).
    ///
    /// # Errors
    ///
    /// [`TryCurrentError`] when called outside a tokio runtime: Python's
    /// `RuntimeError` outside a running event loop.
    pub fn dispatch(&self, alert: AlertSchema) -> Result<(), TryCurrentError> {
        let handle: Handle = Handle::try_current()?;
        let notifier: Self = self.clone();
        let mut pending = self
            .inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while pending.try_join_next().is_some() {}
        pending.spawn_on(async move { notifier.notify(alert).await }, &handle);
        Ok(())
    }

    /// Wait for every alert [`dispatch`](Self::dispatch) scheduled,
    /// including the ones scheduled while waiting.
    pub async fn drain(&self) {
        loop {
            let mut batch: JoinSet<bool> = std::mem::take(
                &mut *self
                    .inner
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner),
            );
            if batch.is_empty() {
                return;
            }
            while batch.join_next().await.is_some() {}
        }
    }
}
