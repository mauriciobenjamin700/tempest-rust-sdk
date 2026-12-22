//! What an agent can do, and what it knows while doing it.
//!
//! An [`AgentTool`] is a name, a description, a JSON Schema and an async
//! handler taking the arguments and an [`AgentContext`]. The context is
//! what lets tools chain: one registers `chart.png` on the run, and the
//! next reads those bytes back by name.

use std::any::Any;
use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::schemas::{AgentArtifact, ToolResult};
use crate::core::BoxFuture;
use crate::genai::{Tool, ToolError, function_spec};
use crate::python::repr_str;

/// A failure of a tool whose text was written for the model to read.
///
/// The step is marked as failed and the text reaches the model and the
/// trace as it is, so it must be safe to show. Any other error reaches
/// them as its type name only.
///
/// ```
/// use serde_json::{Map, Value, json};
/// use tempest_rust_sdk::agents::{AgentContext, AgentTool, AgentToolError};
///
/// let tool: AgentTool = AgentTool::new(
///     "divide",
///     "Divide ten by a number.",
///     json!({"type": "object", "properties": {"by": {"type": "integer"}}}),
///     |arguments: Map<String, Value>, _context: AgentContext| async move {
///         let by: i64 = arguments.get("by").and_then(Value::as_i64).unwrap_or(0);
///         let result: i64 = 10_i64
///             .checked_div(by)
///             .ok_or_else(|| AgentToolError::new("'by' cannot be zero"))?;
///         Ok(result.to_string())
///     },
/// );
/// assert_eq!(tool.name, "divide");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentToolError(String);

impl AgentToolError {
    /// An error with the text the model reads.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for AgentToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AgentToolError {}

type Answer = Option<Box<dyn Any + Send>>;

/// What belongs to one agent: a delegated child has its own.
#[derive(Default)]
struct OwnState {
    artifacts: Mutex<IndexMap<String, AgentArtifact>>,
    opened_skills: Mutex<BTreeSet<String>>,
    answer: Mutex<Answer>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a tool sees of the run it is part of.
///
/// Cloning gives another handle to the same artifacts, state, skills and
/// answer; the plain fields are copies. Seed one to hand an agent what to
/// start from:
///
/// ```
/// use tempest_rust_sdk::agents::{AgentArtifact, AgentContext};
///
/// let context: AgentContext = AgentContext::for_owner("user-42");
/// context.add_artifact(AgentArtifact::new("photo.png", "image/png", vec![1, 2, 3]));
/// assert_eq!(context.unique_artifact_name("photo.png"), "photo-1.png");
/// ```
#[derive(Clone, Default)]
pub struct AgentContext {
    /// The goal the agent was given.
    pub goal: String,
    /// How many delegations deep the run is; `0` is the top.
    pub depth: usize,
    /// The instant the run must not go past. The agent's own budget can
    /// end it before, never after.
    pub deadline: Option<Instant>,
    /// The agent that delegated here.
    pub parent: Option<String>,
    /// The agent running. The agent sets it on the context it gives its
    /// tools.
    pub agent: Option<String>,
    /// The id of the run, set as [`agent`](Self::agent) is: a context used
    /// for two runs sees two ids.
    pub run_id: Option<String>,
    /// Whose run it is: a user or a tenant. Copied to
    /// [`AgentRun::owner`](super::AgentRun::owner) and inherited by the
    /// delegated runs.
    pub owner: Option<String>,
    own: Arc<OwnState>,
    state: Arc<Mutex<Map<String, Value>>>,
}

impl fmt::Debug for AgentContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentContext")
            .field("depth", &self.depth)
            .field("parent", &self.parent)
            .field("agent", &self.agent)
            .field("run_id", &self.run_id)
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

/// Python's `PurePosixPath(name).suffix`.
fn suffix(name: &str) -> &str {
    let file: &str = name
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    match file.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < file.len() => &file[dot..],
        _ => "",
    }
}

/// The longest file name a tool stores under, in bytes: the limit of the
/// usual file systems.
const MAX_FILE_NAME_BYTES: usize = 255;

fn is_plain_file_name(name: &str) -> bool {
    name.len() <= MAX_FILE_NAME_BYTES
        && !matches!(name, "." | "..")
        && !name
            .chars()
            .any(|character| matches!(character, '/' | '\\') || character.is_control())
}

impl AgentContext {
    /// A context whose run belongs to `owner`.
    #[must_use]
    pub fn for_owner(owner: impl Into<String>) -> Self {
        Self {
            owner: Some(owner.into()),
            ..Self::default()
        }
    }

    /// The context of an agent `parent` delegates `goal` to.
    ///
    /// It shares the [state](Self::with_state), the owner and the
    /// deadline, and has artifacts, skills and an answer of its own.
    #[must_use]
    pub fn child(&self, goal: &str, parent: &str) -> Self {
        Self {
            goal: goal.to_owned(),
            depth: self.depth + 1,
            deadline: self.deadline,
            parent: Some(parent.to_owned()),
            agent: None,
            run_id: None,
            owner: self.owner.clone(),
            own: Arc::default(),
            state: Arc::clone(&self.state),
        }
    }

    /// Read or change the scratch space the tools of a run share, its
    /// delegations included. `change` runs under a lock.
    pub fn with_state<T>(&self, change: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
        change(&mut locked(&self.state))
    }

    /// Every artifact, in the order they were added.
    #[must_use]
    pub fn artifacts(&self) -> Vec<AgentArtifact> {
        locked(&self.own.artifacts).values().cloned().collect()
    }

    /// How many artifacts there are.
    #[must_use]
    pub fn artifact_count(&self) -> usize {
        locked(&self.own.artifacts).len()
    }

    /// How many bytes the artifacts hold together.
    #[must_use]
    pub fn artifact_bytes(&self) -> usize {
        locked(&self.own.artifacts)
            .values()
            .map(AgentArtifact::size_bytes)
            .sum()
    }

    /// The artifact called `name`.
    #[must_use]
    pub fn artifact(&self, name: &str) -> Option<AgentArtifact> {
        locked(&self.own.artifacts).get(name).cloned()
    }

    /// Register an artifact under its name, replacing the one that had it.
    pub fn add_artifact(&self, artifact: AgentArtifact) {
        locked(&self.own.artifacts).insert(artifact.name.clone(), artifact);
    }

    /// `name`, or its first free variant: `chart.png`, `chart-1.png`,
    /// `chart-2.png`.
    #[must_use]
    pub fn unique_artifact_name(&self, name: &str) -> String {
        let artifacts: MutexGuard<'_, IndexMap<String, AgentArtifact>> =
            locked(&self.own.artifacts);
        if !artifacts.contains_key(name) {
            return name.to_owned();
        }
        let suffix: &str = suffix(name);
        let stem: &str = &name[..name.len() - suffix.len()];
        let mut counter: usize = 1;
        loop {
            let candidate: String = format!("{stem}-{counter}{suffix}");
            if !artifacts.contains_key(&candidate) {
                return candidate;
            }
            counter += 1;
        }
    }

    /// The name to store a new artifact under: the one the model asked
    /// for, or a free variant of `default` when it asked for none.
    ///
    /// # Errors
    ///
    /// When the name the model asked for is taken, since saving over it
    /// would destroy what the run started from, or is not a plain file
    /// name: a caller that writes the artifact to disk must not be led out
    /// of its directory.
    pub fn claim_artifact_name(
        &self,
        requested: Option<&str>,
        default: &str,
    ) -> Result<String, AgentToolError> {
        let Some(requested) = requested.filter(|name| !name.is_empty()) else {
            return Ok(self.unique_artifact_name(default));
        };
        if !is_plain_file_name(requested) {
            return Err(AgentToolError::new(format!(
                "{} is not a plain file name; choose another filename",
                repr_str(requested)
            )));
        }
        if self.artifact(requested).is_some() {
            return Err(AgentToolError::new(format!(
                "an artifact named {} already exists; choose another filename",
                repr_str(requested)
            )));
        }
        Ok(requested.to_owned())
    }

    /// The artifact called `name`.
    ///
    /// # Errors
    ///
    /// When there is none. The message lists what there is, because the
    /// usual cause is a file name the model invented.
    pub fn require_artifact(&self, name: &str) -> Result<AgentArtifact, AgentToolError> {
        let artifacts: MutexGuard<'_, IndexMap<String, AgentArtifact>> =
            locked(&self.own.artifacts);
        artifacts.get(name).cloned().ok_or_else(|| {
            AgentToolError::new(format!(
                "no artifact named {}; available: {}",
                repr_str(name),
                sorted_names(artifacts.keys().map(String::as_str))
            ))
        })
    }

    /// The skills this agent loaded. A delegated child has its own.
    #[must_use]
    pub fn opened_skills(&self) -> BTreeSet<String> {
        locked(&self.own.opened_skills).clone()
    }

    /// Mark a skill as loaded. `false` when it already was.
    #[must_use]
    pub fn open_skill(&self, name: &str) -> bool {
        locked(&self.own.opened_skills).insert(name.to_owned())
    }

    /// Record the structured answer of the run, replacing the last one.
    pub fn record_answer<T: Send + 'static>(&self, answer: T) {
        *locked(&self.own.answer) = Some(Box::new(answer));
    }

    /// Take the structured answer, when one was recorded and it is a `T`.
    #[must_use]
    pub fn take_answer<T: Send + 'static>(&self) -> Option<T> {
        locked(&self.own.answer)
            .take()?
            .downcast::<T>()
            .ok()
            .map(|answer| *answer)
    }

    /// Drop the structured answer of whatever type.
    pub(super) fn clear_answer(&self) {
        *locked(&self.own.answer) = None;
    }
}

/// `b, a` as `a, b`, and nothing as `none`: how the messages for the model
/// list what is available.
pub(super) fn sorted_names<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names: BTreeSet<&str> = names.collect();
    if names.is_empty() {
        return "none".to_owned();
    }
    names.into_iter().collect::<Vec<&str>>().join(", ")
}

/// The handler of an [`AgentTool`].
pub type ToolHandler = Arc<
    dyn Fn(Map<String, Value>, AgentContext) -> BoxFuture<'static, Result<ToolResult, ToolError>>
        + Send
        + Sync,
>;

/// One thing the model can do, called by name.
///
/// [`typed_tool`](super::typed_tool) builds one from a struct of arguments
/// and is what most tools want; this is the form where the schema is
/// written by hand.
#[derive(Clone)]
pub struct AgentTool {
    /// The name the model calls.
    pub name: String,
    /// What it does. The model chooses by this text alone.
    pub description: String,
    /// The JSON Schema of the arguments.
    pub parameters: Value,
    /// What runs.
    pub handler: ToolHandler,
}

impl fmt::Debug for AgentTool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentTool")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("parameters", &self.parameters)
            .finish_non_exhaustive()
    }
}

impl AgentTool {
    /// A tool running `handler`, which returns a `String` or a
    /// [`ToolResult`]. The arguments arrive as the model wrote them,
    /// checked against nothing.
    #[must_use]
    pub fn new<F, Fut, R>(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        handler: F,
    ) -> Self
    where
        F: Fn(Map<String, Value>, AgentContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, ToolError>> + Send + 'static,
        R: Into<ToolResult>,
    {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            handler: Arc::new(move |arguments, context| {
                let running: Fut = handler(arguments, context);
                Box::pin(async move { running.await.map(Into::into) })
            }),
        }
    }

    /// A tool of a chat pipeline as a tool of an agent.
    #[must_use]
    pub fn from_tool(tool: Tool) -> Self {
        Self {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.parameters.clone(),
            handler: Arc::new(move |arguments, _context| {
                let tool: Tool = tool.clone();
                Box::pin(async move { tool.invoke(arguments).await.map(ToolResult::from) })
            }),
        }
    }

    /// The tool as `{"type": "function", "function": {...}}`, what a
    /// backend takes.
    #[must_use]
    pub fn to_spec(&self) -> Value {
        function_spec(&self.name, &self.description, &self.parameters)
    }

    /// Run the tool, as the agent does but without its limits.
    ///
    /// # Errors
    ///
    /// What the handler failed with.
    pub async fn invoke(
        &self,
        arguments: Map<String, Value>,
        context: AgentContext,
    ) -> Result<ToolResult, ToolError> {
        (self.handler)(arguments, context).await
    }
}

/// A tool with one `text` argument.
///
/// ```
/// use serde_json::{Map, Value};
/// use tempest_rust_sdk::agents::{AgentContext, AgentTool, text_tool};
///
/// let tool: AgentTool = text_tool(
///     "shout",
///     "Return the text in upper case.",
///     |text: String, _context: AgentContext| async move { Ok(text.to_uppercase()) },
/// );
/// assert_eq!(tool.parameters["required"][0], "text");
/// ```
#[must_use]
pub fn text_tool<F, Fut, R>(
    name: impl Into<String>,
    description: impl Into<String>,
    handler: F,
) -> AgentTool
where
    F: Fn(String, AgentContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R, ToolError>> + Send + 'static,
    R: Into<ToolResult> + 'static,
{
    let handler: Arc<F> = Arc::new(handler);
    AgentTool::new(
        name,
        description,
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "description": "The input text."},
            },
            "required": ["text"],
        }),
        move |mut arguments, context| {
            let handler: Arc<F> = Arc::clone(&handler);
            async move {
                match arguments.shift_remove("text") {
                    Some(Value::String(text)) => handler(text, context).await,
                    _ => Err(AgentToolError::new("'text' is required").into()),
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::suffix;

    #[test]
    fn suffix_is_the_one_of_a_posix_path() {
        let cases: [(&str, &str); 7] = [
            ("chart.png", ".png"),
            ("a/b.tar.gz", ".gz"),
            ("v1.2/report", ""),
            (".env", ""),
            ("dot.", ""),
            ("plain", ""),
            ("", ""),
        ];
        for (name, expected) in cases {
            assert_eq!(suffix(name), expected, "{name}");
        }
    }
}
