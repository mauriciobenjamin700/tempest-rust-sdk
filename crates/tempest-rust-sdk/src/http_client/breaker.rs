//! The per-host circuit breaker of [`HttpClient`](super::HttpClient).

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use crate::core::Clock;
use crate::python::repr_str;

/// The circuit breaker refused the call: Python's `CircuitOpenError`.
///
/// Carries the host that tripped, so a caller can fall back (a cache, a
/// queue) for that host only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CircuitOpenError {
    /// The host whose breaker is open.
    pub host: String,
}

impl fmt::Display for CircuitOpenError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "circuit open for host {}", repr_str(&self.host))
    }
}

impl Error for CircuitOpenError {}

/// One host's state: the failures in a row, and when the circuit opened
/// (`0.0` is closed).
#[derive(Debug, Default, Clone, Copy)]
struct BreakerState {
    consecutive_failures: u32,
    opened_at: f64,
}

/// Every host's breaker.
///
/// It trips after `failure_threshold` failed calls in a row and refuses
/// calls for `recovery_seconds`; the first call after that goes through
/// (half-open). A success closes the circuit and resets the count; a
/// failure while the count is still at the threshold trips it again at
/// once. A threshold of zero turns the breaker off.
pub(crate) struct Breakers {
    failure_threshold: u32,
    recovery_seconds: f64,
    clock: Clock,
    states: Mutex<HashMap<String, BreakerState>>,
}

impl Breakers {
    pub(crate) fn new(failure_threshold: u32, recovery_seconds: f64, clock: Clock) -> Self {
        Self {
            failure_threshold,
            recovery_seconds,
            clock,
            states: Mutex::new(HashMap::new()),
        }
    }

    /// The gate consulted before a call.
    pub(crate) fn check(&self, host: &str) -> Result<(), CircuitOpenError> {
        if self.failure_threshold == 0 {
            return Ok(());
        }
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state: &mut BreakerState = states.entry(host.to_owned()).or_default();
        if state.opened_at == 0.0 {
            return Ok(());
        }
        if (self.clock)() - state.opened_at < self.recovery_seconds {
            return Err(CircuitOpenError {
                host: host.to_owned(),
            });
        }
        state.opened_at = 0.0;
        Ok(())
    }

    /// Record how a call ended.
    pub(crate) fn record(&self, host: &str, failed: bool) {
        if self.failure_threshold == 0 {
            return;
        }
        let mut states = self
            .states
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state: &mut BreakerState = states.entry(host.to_owned()).or_default();
        if failed {
            state.consecutive_failures = state.consecutive_failures.saturating_add(1);
            if state.consecutive_failures >= self.failure_threshold {
                state.opened_at = (self.clock)();
            }
        } else {
            *state = BreakerState::default();
        }
    }
}
