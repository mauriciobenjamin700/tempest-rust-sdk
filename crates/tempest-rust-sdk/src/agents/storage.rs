//! Where finished runs go: Python's `agents.storage`.

use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::schemas::AgentRun;
use crate::core::{BoxError, BoxFuture};

/// Receives every finished run of an [`Agent`](super::Agent).
///
/// A failure is logged and never fails the run: the work is done and the
/// caller is waiting for the answer.
pub trait AgentRunSink: Send + Sync {
    /// Keep `run`.
    fn record<'a>(&'a self, run: &'a AgentRun) -> BoxFuture<'a, Result<(), BoxError>>;
}

/// How many runs an [`InMemoryAgentRunSink`] keeps by default.
const DEFAULT_MAX_RUNS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(99);

/// Keeps the last runs in memory, artifacts included: for a test, or for
/// the history of a development server.
pub struct InMemoryAgentRunSink {
    max_runs: NonZeroUsize,
    runs: Mutex<VecDeque<AgentRun>>,
}

impl Default for InMemoryAgentRunSink {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_RUNS)
    }
}

impl fmt::Debug for InMemoryAgentRunSink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InMemoryAgentRunSink")
            .field("max_runs", &self.max_runs)
            .field("runs", &self.locked().len())
            .finish()
    }
}

impl InMemoryAgentRunSink {
    /// A sink dropping the oldest run past `max_runs`. The default keeps
    /// 100.
    #[must_use]
    pub fn new(max_runs: NonZeroUsize) -> Self {
        Self {
            max_runs,
            runs: Mutex::new(VecDeque::new()),
        }
    }

    fn locked(&self) -> MutexGuard<'_, VecDeque<AgentRun>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runs, newest first; at most `limit` when given.
    #[must_use]
    pub fn recent(&self, limit: Option<usize>) -> Vec<AgentRun> {
        self.locked()
            .iter()
            .rev()
            .take(limit.unwrap_or(usize::MAX))
            .cloned()
            .collect()
    }

    /// The runs of `owner`, newest first; at most `limit` when given.
    /// `None` is the runs without an owner.
    #[must_use]
    pub fn recent_of(&self, owner: Option<&str>, limit: Option<usize>) -> Vec<AgentRun> {
        self.locked()
            .iter()
            .rev()
            .filter(|run| run.owner.as_deref() == owner)
            .take(limit.unwrap_or(usize::MAX))
            .cloned()
            .collect()
    }

    /// The run with this id, when it is still kept.
    #[must_use]
    pub fn get(&self, run_id: &str) -> Option<AgentRun> {
        self.locked()
            .iter()
            .find(|run| run.run_id == run_id)
            .cloned()
    }

    /// How many runs are kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.locked().len()
    }

    /// Whether no run is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.locked().is_empty()
    }

    /// Forget every run.
    pub fn clear(&self) {
        self.locked().clear();
    }
}

impl AgentRunSink for InMemoryAgentRunSink {
    fn record<'a>(&'a self, run: &'a AgentRun) -> BoxFuture<'a, Result<(), BoxError>> {
        let mut runs: MutexGuard<'_, VecDeque<AgentRun>> = self.locked();
        runs.push_back(run.clone());
        while runs.len() > self.max_runs.get() {
            runs.pop_front();
        }
        drop(runs);
        Box::pin(std::future::ready(Ok(())))
    }
}
