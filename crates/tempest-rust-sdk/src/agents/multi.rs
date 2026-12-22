//! Agents that delegate to other agents: Python's `agents.multi`.
//!
//! There is no team object. An agent already picks a tool by name and reads
//! what it returns, so a specialist is a tool. Delegation adds three
//! guards: the child runs under the parent's clock, the depth is bounded,
//! and the child's trace and artifacts come back.

use serde_json::json;

use super::agent::Agent;
use super::schemas::{AgentArtifact, AgentRun, ToolResult};
use super::tools::{AgentContext, AgentTool, AgentToolError};
use crate::python::{str_value, strip};

/// How deep a chain of delegations goes before it is refused.
pub const DEFAULT_MAX_DEPTH: usize = 3;

/// The keyword arguments of [`agent_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentToolOptions {
    /// The name the model calls; `None` is `ask_<agent name>`.
    pub name: Option<String>,
    /// What the specialist is for. The model chooses between specialists by
    /// this text alone, so the default, which only names it, is worth
    /// replacing.
    pub description: Option<String>,
    /// Refuse to delegate past this depth: [`DEFAULT_MAX_DEPTH`].
    pub max_depth: usize,
    /// Bring the child's artifacts to the parent, as `<agent>/<name>`.
    /// Default `true`.
    pub share_artifacts: bool,
}

impl Default for AgentToolOptions {
    fn default() -> Self {
        Self {
            name: None,
            description: None,
            max_depth: DEFAULT_MAX_DEPTH,
            share_artifacts: true,
        }
    }
}

/// An agent as a tool another agent calls.
///
/// The text that comes back says why the child stopped when it did not
/// finish, so the parent does not present partial work as complete. The
/// parent's step has the child's trace in
/// [`children`](super::AgentStep::children).
#[must_use]
pub fn agent_tool(agent: Agent, options: AgentToolOptions) -> AgentTool {
    let name: String = options
        .name
        .unwrap_or_else(|| format!("ask_{}", agent.name()));
    let description: String = options.description.unwrap_or_else(|| {
        format!(
            "Delegate a self-contained sub-task to the '{}' agent and get its answer back. Give \
             it one clear goal.",
            agent.name()
        )
    });
    let max_depth: usize = options.max_depth;
    let share_artifacts: bool = options.share_artifacts;
    AgentTool::new(
        name,
        description,
        json!({
            "type": "object",
            "properties": {
                "goal": {
                    "type": "string",
                    "description": "The self-contained sub-task to delegate. The specialist \
                                    cannot see this conversation, so state everything it needs.",
                },
            },
            "required": ["goal"],
        }),
        move |arguments, context| {
            let agent: Agent = agent.clone();
            async move {
                let goal: String = arguments.get("goal").map(str_value).unwrap_or_default();
                let goal: &str = strip(&goal);
                if goal.is_empty() {
                    return Err(AgentToolError::new("'goal' is required").into());
                }
                if context.depth >= max_depth {
                    return Err(AgentToolError::new(format!(
                        "delegation refused: already {} levels deep (max {max_depth}). Answer \
                         with what you have.",
                        context.depth
                    ))
                    .into());
                }
                let parent: &str = context.agent.as_deref().unwrap_or("agent");
                let child: AgentContext = context.child(goal, parent);
                let run: AgentRun = agent.run(goal, child).await;
                Ok(delegated(agent.name(), run, share_artifacts))
            }
        },
    )
}

fn delegated(agent: &str, run: AgentRun, share_artifacts: bool) -> ToolResult {
    let artifacts: Vec<AgentArtifact> = if share_artifacts {
        run.artifacts
            .iter()
            .map(|artifact| AgentArtifact {
                name: format!("{agent}/{}", artifact.name),
                ..artifact.clone()
            })
            .collect()
    } else {
        Vec::new()
    };
    let answer: &str = if run.output.is_empty() {
        "(the sub-agent produced no answer)"
    } else {
        &run.output
    };
    let mut text: String = if run.succeeded() {
        answer.to_owned()
    } else {
        format!("[stopped: {}] {answer}", run.stop_reason)
    };
    if !artifacts.is_empty() {
        let names: Vec<&str> = artifacts
            .iter()
            .map(|artifact| artifact.name.as_str())
            .collect();
        text.push_str("\n\nProduced: ");
        text.push_str(&names.join(", "));
    }
    ToolResult {
        artifacts,
        run: Some(Box::new(run)),
        ..ToolResult::new(&text)
    }
}

/// One delegation tool per specialist, each with what it is for: the tools
/// of a coordinator.
#[must_use]
pub fn team_tools(agents: &[(Agent, &str)], max_depth: usize) -> Vec<AgentTool> {
    agents
        .iter()
        .map(|(agent, description)| {
            agent_tool(
                agent.clone(),
                AgentToolOptions {
                    description: Some((*description).to_owned()),
                    max_depth,
                    ..AgentToolOptions::default()
                },
            )
        })
        .collect()
}
