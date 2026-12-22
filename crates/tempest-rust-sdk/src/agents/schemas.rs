//! The shapes of a run: budget, trace, artifacts and why it ended.
//!
//! A good answer reached through a tool that failed is a run worth seeing,
//! so every step is recorded with its arguments, output, time and error.

use std::fmt;
use std::num::NonZeroUsize;

use axum::body::Bytes;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::python::strip;

macro_rules! agent_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            /// Every member, in declaration order.
            pub const MEMBERS: &'static [Self] = &[$(Self::$variant),+];

            /// The member's value, as the JSON and the tables carry it.
            #[must_use]
            pub const fn value(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),+
                }
            }

            /// The member whose value is exactly `value`.
            #[must_use]
            pub fn from_value(value: &str) -> Option<Self> {
                Self::MEMBERS.iter().copied().find(|member| member.value() == value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.value())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.value())
            }
        }
    };
}

agent_enum! {
    /// What produced a step.
    StepKindEnum {
        /// The model was asked to think or answer.
        Model => "model",
        /// A tool the model chose ran.
        Tool => "tool",
        /// The work went to another agent, whose trace is in
        /// [`AgentStep::children`].
        Agent => "agent",
    }
}

agent_enum! {
    /// Why a run ended. Only [`Completed`](Self::Completed) means the model
    /// decided it was done.
    StopReasonEnum {
        /// The model answered without asking for another tool.
        Completed => "completed",
        /// The step budget ran out.
        MaxSteps => "max_steps",
        /// The time budget ran out.
        Timeout => "timeout",
        /// The tool-call budget ran out.
        MaxToolCalls => "max_tool_calls",
        /// The model backend failed.
        Error => "error",
        /// Moderation refused the goal or the answer, or was unavailable.
        Blocked => "blocked",
        /// The model ended its turn with neither text nor a tool call.
        /// [`run_until`](super::run_until) with [`succeeded`](super::succeeded)
        /// runs it again.
        EmptyResponse => "empty_response",
    }
}

/// Bytes a tool produced: an image, an audio clip, a file.
///
/// A later tool asks for it by name, so the bytes never go through a
/// prompt. Cloning shares them. `Debug` shows the size, not the content.
#[derive(Clone, PartialEq, Eq)]
pub struct AgentArtifact {
    /// The name, unique in the run.
    pub name: String,
    /// The media type (`image/png`).
    pub media_type: String,
    /// The content.
    pub data: Bytes,
    /// What it is.
    pub description: Option<String>,
}

impl AgentArtifact {
    /// An artifact without a description. The name and the media type lose
    /// the whitespace around them.
    #[must_use]
    pub fn new(name: &str, media_type: &str, data: impl Into<Bytes>) -> Self {
        Self {
            name: strip(name).to_owned(),
            media_type: strip(media_type).to_owned(),
            data: data.into(),
            description: None,
        }
    }

    /// The same artifact with a `description`.
    #[must_use]
    pub fn with_description(mut self, description: &str) -> Self {
        self.description = Some(strip(description).to_owned());
        self
    }

    /// How many bytes it holds.
    #[must_use]
    pub fn size_bytes(&self) -> usize {
        self.data.len()
    }
}

impl fmt::Debug for AgentArtifact {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentArtifact")
            .field("name", &self.name)
            .field("media_type", &self.media_type)
            .field("size_bytes", &self.size_bytes())
            .finish_non_exhaustive()
    }
}

/// What a tool hands back: text for the model, artifacts for the caller.
///
/// A handler that only has text returns a `String`, which converts into
/// one.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolResult {
    /// What the model reads.
    pub text: String,
    /// What the caller receives.
    pub artifacts: Vec<AgentArtifact>,
    /// The delegated run, when the tool was an agent.
    pub run: Option<Box<AgentRun>>,
    /// End the run with this result: `text` is the answer, the model is
    /// not asked again and the other calls of the turn do not run.
    pub is_final: bool,
}

impl ToolResult {
    /// A result of text, without the whitespace around it.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self {
            text: strip(text).to_owned(),
            ..Self::default()
        }
    }

    /// The same result with `artifact` in it.
    #[must_use]
    pub fn with_artifact(mut self, artifact: AgentArtifact) -> Self {
        self.artifacts.push(artifact);
        self
    }

    /// The same result, ending the run.
    #[must_use]
    pub fn into_final(mut self) -> Self {
        self.is_final = true;
        self
    }
}

impl From<String> for ToolResult {
    fn from(text: String) -> Self {
        Self::new(&text)
    }
}

impl From<&str> for ToolResult {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

/// One entry of the trace. It serializes to the JSON Python writes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentStep {
    /// The position in the run, from `0`.
    pub index: usize,
    /// What produced it.
    pub kind: StepKindEnum,
    /// The tool's name, or `chat` for a turn of the model.
    pub name: String,
    /// What the model passed to the tool.
    pub arguments: Map<String, Value>,
    /// What the step produced.
    pub output: String,
    /// The names of the artifacts it created.
    pub artifacts: Vec<String>,
    /// Why it failed. The model reads the failure and goes on.
    pub error: Option<String>,
    /// How long it took.
    pub seconds: f64,
    /// The model wrote the call as JSON in its reply, and the agent read
    /// it. See
    /// [`AgentOptions::parse_text_tool_calls`](super::AgentOptions::parse_text_tool_calls).
    pub from_text: bool,
    /// The agent that ran, in a delegation.
    pub agent: Option<String>,
    /// The trace of the delegated agent.
    pub children: Vec<AgentStep>,
}

impl AgentStep {
    pub(super) fn new(index: usize, kind: StepKindEnum, name: &str) -> Self {
        Self {
            index,
            kind,
            name: strip(name).to_owned(),
            arguments: Map::new(),
            output: String::new(),
            artifacts: Vec::new(),
            error: None,
            seconds: 0.0,
            from_text: false,
            agent: None,
            children: Vec::new(),
        }
    }

    /// This step and every step under it: the real cost of a delegation.
    #[must_use]
    pub fn total_steps(&self) -> usize {
        1 + self.children.iter().map(Self::total_steps).sum::<usize>()
    }
}

/// The ceilings of a run. Default: 12 steps, 120 seconds, no ceiling of its
/// own on tool calls.
///
/// ```
/// use std::num::NonZeroUsize;
///
/// use tempest_rust_sdk::agents::AgentBudget;
///
/// let budget: AgentBudget = AgentBudget {
///     max_tool_calls: NonZeroUsize::new(4),
///     ..AgentBudget::default()
/// };
/// assert_eq!(budget.max_steps.get(), 12);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentBudget {
    /// Turns of the model plus tool calls.
    pub max_steps: NonZeroUsize,
    /// Seconds from start to end; `None` has no time limit. A value that is
    /// not positive ends the run before the first model call.
    pub max_seconds: Option<f64>,
    /// Tool calls; `None` leaves them to `max_steps`.
    pub max_tool_calls: Option<NonZeroUsize>,
}

/// [`AgentBudget::max_steps`] by default.
const DEFAULT_MAX_STEPS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(11);

/// [`AgentBudget::max_seconds`] by default.
const DEFAULT_MAX_SECONDS: f64 = 120.0;

impl Default for AgentBudget {
    fn default() -> Self {
        Self {
            max_steps: DEFAULT_MAX_STEPS,
            max_seconds: Some(DEFAULT_MAX_SECONDS),
            max_tool_calls: None,
        }
    }
}

/// The record of one run.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRun {
    /// The id of the run, which the router finds it by.
    pub run_id: String,
    /// Whose run it is, from [`AgentContext::owner`](super::AgentContext::owner).
    pub owner: Option<String>,
    /// What the agent was asked to do.
    pub goal: String,
    /// The answer. Check [`stop_reason`](Self::stop_reason) before trusting
    /// it: a run cut by a budget still carries text.
    pub output: String,
    /// The trace, in order.
    pub steps: Vec<AgentStep>,
    /// What the run holds: what it started from and what it produced.
    pub artifacts: Vec<AgentArtifact>,
    /// Why it ended.
    pub stop_reason: StopReasonEnum,
    /// How long it took.
    pub seconds: f64,
    /// The agent's name.
    pub agent: String,
}

/// A new run id: Python's `uuid4().hex`.
pub(super) fn new_run_id() -> String {
    Uuid::new_v4().simple().to_string()
}

impl AgentRun {
    /// A completed run with this answer, for a test or a sink of your own.
    #[must_use]
    pub fn new(goal: &str, output: &str) -> Self {
        Self {
            run_id: new_run_id(),
            owner: None,
            goal: strip(goal).to_owned(),
            output: strip(output).to_owned(),
            steps: Vec::new(),
            artifacts: Vec::new(),
            stop_reason: StopReasonEnum::Completed,
            seconds: 0.0,
            agent: "agent".to_owned(),
        }
    }

    /// Whether the model finished on its own terms.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.stop_reason == StopReasonEnum::Completed
    }

    /// The tools called, in order, the failed calls and the delegations
    /// too.
    #[must_use]
    pub fn tool_calls(&self) -> Vec<&str> {
        self.steps
            .iter()
            .filter(|step| step.kind != StepKindEnum::Model)
            .map(|step| step.name.as_str())
            .collect()
    }

    /// The artifact called `name`.
    #[must_use]
    pub fn artifact(&self, name: &str) -> Option<&AgentArtifact> {
        self.artifacts.iter().find(|artifact| artifact.name == name)
    }
}
