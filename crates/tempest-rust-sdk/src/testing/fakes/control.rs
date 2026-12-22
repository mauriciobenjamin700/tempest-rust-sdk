//! The steering every fake shares: the port of `testing/fakes/_control.py`.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The state of a fake, shared by its clones.
///
/// `Debug` prints nothing of it: a state holds messages, tokens and files.
pub(super) struct Shared<S>(Arc<Mutex<S>>);

impl<S> Shared<S> {
    pub(super) fn new(state: S) -> Self {
        Self(Arc::new(Mutex::new(state)))
    }

    /// The state, also after a test thread panicked while holding it.
    pub(super) fn lock(&self) -> MutexGuard<'_, S> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<S> Clone for Shared<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S: Default> Default for Shared<S> {
    fn default() -> Self {
        Self::new(S::default())
    }
}

impl<S> fmt::Debug for Shared<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("..")
    }
}

/// Queued failures plus the call log: Python's `_Steerable`.
pub(super) struct Steering<E> {
    failures: VecDeque<E>,
    calls: Vec<String>,
}

impl<E> Default for Steering<E> {
    fn default() -> Self {
        Self {
            failures: VecDeque::new(),
            calls: Vec::new(),
        }
    }
}

impl<E> Steering<E> {
    pub(super) fn fail_next(&mut self, error: E) {
        self.failures.push_back(error);
    }

    pub(super) fn calls(&self) -> Vec<String> {
        self.calls.clone()
    }

    /// Log a call, then fail with the oldest queued failure, if any.
    pub(super) fn record(&mut self, method: &str) -> Result<(), E> {
        self.calls.push(method.to_owned());
        self.failures.pop_front().map_or(Ok(()), Err)
    }
}

/// `fail_next` and `calls` of a fake whose `state` holds a `steering`.
macro_rules! steerable {
    ($fake:ty, $error:ty) => {
        impl $fake {
            /// Make the next call fail with `error` instead of answering.
            /// Queue several to fail several calls in a row, in that order.
            pub fn fail_next(&self, error: impl Into<$error>) {
                self.state.lock().steering.fail_next(error.into());
            }

            /// The names of the methods that ran, in order, the ones that
            /// failed included.
            #[must_use]
            pub fn calls(&self) -> Vec<String> {
                self.state.lock().steering.calls()
            }
        }
    };
}

pub(super) use steerable;
