//! The agent: a goal in, a traced run out.

use std::fmt;
use std::sync::Arc;

use serde::Serialize;

use super::run_loop::RunLoop;
use super::schemas::{AgentBudget, AgentRun, AgentStep};
use super::skills::{LOAD_SKILL_TOOL, Skill, load_skill_tool, skills_prompt};
use super::storage::AgentRunSink;
use super::structured::{RunStructuredOptions, StructuredRun, run_structured};
use super::tools::{AgentContext, AgentTool};
use crate::genai::{ChatBackend, ModerationBackend};
use crate::schemas::input::Schema;

/// The instruction an agent gets by default. It counters what small models
/// do most: call a tool when they could answer, and repeat a call that
/// failed until the budget ends.
pub const DEFAULT_SYSTEM_PROMPT: &str = "You are a capable assistant working towards the user's \
    goal. Use the available tools when they help and answer directly when they do not. When a \
    tool fails, read the error and try a different approach rather than repeating the same call. \
    When you have the answer, reply with it and stop calling tools.";

/// The most characters of one tool result the model reads, by default.
pub const MAX_TOOL_OUTPUT_CHARS: usize = 100_000;

/// The most bytes the tools of one run may produce as artifacts, by
/// default: 64 MiB.
pub const MAX_ARTIFACT_BYTES: usize = 64 * 1024 * 1024;

/// The keyword arguments of [`Agent::new`].
#[derive(Clone)]
pub struct AgentOptions {
    /// What the model may call. None makes the agent answer in one shot.
    pub tools: Vec<AgentTool>,
    /// Capabilities loaded on demand. See [`Skill`].
    pub skills: Vec<Skill>,
    /// The instruction before every goal: [`DEFAULT_SYSTEM_PROMPT`].
    pub system_prompt: String,
    /// The ceilings of a run.
    pub budget: AgentBudget,
    /// Checks the goal, everything the model writes and the result of a
    /// final tool, before any of it leaves the agent. A refusal ends the
    /// run as [`Blocked`](super::StopReasonEnum::Blocked), and so does a
    /// moderator that fails or takes longer than the budget.
    pub moderator: Option<Arc<dyn ModerationBackend>>,
    /// Where finished runs go. A sink that fails never fails the run.
    pub run_sink: Option<Arc<dyn AgentRunSink>>,
    /// The name on each run: `agent`.
    pub name: String,
    /// Show the model and the trace the text of an unexpected error of a
    /// tool or of the backend, the obvious credentials masked. Default
    /// `false`: they get the type name. For development: the text of an
    /// arbitrary error can carry a key, and the trace is served to clients.
    pub expose_tool_errors: bool,
    /// Read a reply that is only the JSON of a call as that call, for the
    /// models that write it in the text. Default `true`. Turn it off when
    /// an answer can be a JSON object whose `name` is a tool.
    pub parse_text_tool_calls: bool,
    /// The most characters of one tool result the model reads and the
    /// trace keeps; the rest is cut, and the text says so. Default
    /// [`MAX_TOOL_OUTPUT_CHARS`].
    pub max_tool_output_chars: usize,
    /// The most bytes of artifacts the tools of one run may produce; the
    /// call that goes past it fails. Default [`MAX_ARTIFACT_BYTES`].
    pub max_artifact_bytes: usize,
}

impl Default for AgentOptions {
    fn default() -> Self {
        Self {
            tools: Vec::new(),
            skills: Vec::new(),
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_owned(),
            budget: AgentBudget::default(),
            moderator: None,
            run_sink: None,
            name: "agent".to_owned(),
            expose_tool_errors: false,
            parse_text_tool_calls: true,
            max_tool_output_chars: MAX_TOOL_OUTPUT_CHARS,
            max_artifact_bytes: MAX_ARTIFACT_BYTES,
        }
    }
}

impl fmt::Debug for AgentOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentOptions")
            .field("name", &self.name)
            .field("tools", &self.tools)
            .field("skills", &self.skills)
            .field("budget", &self.budget)
            .field("moderator", &self.moderator.is_some())
            .field("run_sink", &self.run_sink.is_some())
            .finish_non_exhaustive()
    }
}

/// A loop over a chat backend: ask the model, run the tools it picks, feed
/// the results back, until it answers or a budget ends.
///
/// - A tool that fails does not end the run: the model reads the failure
///   and usually corrects it.
/// - Every ceiling holds before each call, and a model or tool call that
///   hangs is cut at the deadline. [`AgentRun::stop_reason`] says which
///   ceiling it was.
/// - Bytes never go through the prompt: a tool returns text for the model
///   and artifacts for the caller.
///
/// An agent holds no run, so one serves every request at the same time.
/// Cloning is cheap.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
/// use std::sync::Arc;
///
/// use tempest_rust_sdk::agents::{Agent, AgentContext, AgentOptions, AgentRun};
/// use tempest_rust_sdk::genai::{ChatBackend, ChatMessage, GenAiFuture, GenerationOptions};
///
/// struct Model;
///
/// impl ChatBackend for Model {
///     fn chat<'a>(
///         &'a self,
///         _messages: &'a [ChatMessage],
///         _options: GenerationOptions,
///     ) -> GenAiFuture<'a, String> {
///         Box::pin(async { Ok("Pix is instant.".to_owned()) })
///     }
/// }
///
/// let agent: Agent = Agent::new(Arc::new(Model), AgentOptions::default());
/// let run: AgentRun = agent.run("What is Pix?", AgentContext::default()).await;
/// assert!(run.succeeded());
/// assert_eq!(run.output, "Pix is instant.");
/// # });
/// ```
#[derive(Clone)]
pub struct Agent {
    pub(super) generator: Arc<dyn ChatBackend>,
    pub(super) options: Arc<AgentOptions>,
}

impl fmt::Debug for Agent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Agent")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Agent {
    /// An agent over `generator`. A backend whose
    /// [`tool_calling`](ChatBackend::tool_calling) is `None` answers
    /// without tools.
    ///
    /// With [`skills`](AgentOptions::skills), the agent also gets the
    /// `load_skill` tool and a line per skill in the prompt.
    #[must_use]
    pub fn new(generator: Arc<dyn ChatBackend>, mut options: AgentOptions) -> Self {
        if !options.skills.is_empty() {
            options
                .tools
                .push(load_skill_tool(&options.skills, LOAD_SKILL_TOOL));
            let block: String = skills_prompt(&options.skills, LOAD_SKILL_TOOL);
            options.system_prompt.push_str(&block);
        }
        Self {
            generator,
            options: Arc::new(options),
        }
    }

    /// The same agent with one more tool and more text at the end of the
    /// instruction.
    pub(super) fn extended(&self, tool: AgentTool, instruction: &str) -> Self {
        let mut options: AgentOptions = AgentOptions::clone(&self.options);
        options.tools.push(tool);
        options.system_prompt.push_str(instruction);
        Self {
            generator: Arc::clone(&self.generator),
            options: Arc::new(options),
        }
    }

    /// The agent's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.options.name
    }

    /// The configuration, the skill loader and the skill lines included.
    #[must_use]
    pub fn options(&self) -> &AgentOptions {
        &self.options
    }

    /// The tools the model can call before it loads a skill.
    #[must_use]
    pub fn tool_names(&self) -> Vec<&str> {
        self.options
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect()
    }

    /// The tools callable now: the agent's and the ones of the loaded
    /// skills.
    pub(super) fn available(&self, context: &AgentContext) -> Vec<AgentTool> {
        let mut tools: Vec<AgentTool> = self.options.tools.clone();
        if !self.options.skills.is_empty() {
            let opened = context.opened_skills();
            for skill in &self.options.skills {
                if opened.contains(&skill.name) {
                    tools.extend(skill.tools.iter().cloned());
                }
            }
        }
        tools
    }

    /// Work towards `goal`. The run always comes back, whatever failed:
    /// check [`AgentRun::succeeded`] before trusting its output.
    ///
    /// `context` seeds the run: the owner, the artifacts to start from.
    pub async fn run(&self, goal: &str, context: AgentContext) -> AgentRun {
        let mut run: RunLoop = RunLoop::new(self.clone(), goal, context);
        while run.next().await.is_some() {}
        run.finish().await
    }

    /// Work towards `goal`, one [`AgentEvent`] at a time.
    ///
    /// Nothing starts before the first [`next`](AgentStream::next).
    /// Dropping the stream cancels the call in progress and leaves no
    /// record in the sink.
    #[must_use]
    pub fn stream(&self, goal: &str, context: AgentContext) -> AgentStream {
        AgentStream {
            run: Some(Box::new(RunLoop::new(self.clone(), goal, context))),
        }
    }

    /// Work towards `goal` and get a `T` back. The same as the free
    /// function [`run_structured`] with its default options.
    pub async fn run_structured<T>(&self, goal: &str, context: AgentContext) -> StructuredRun<T>
    where
        T: Schema + Serialize + Send + 'static,
    {
        run_structured(self, goal, context, RunStructuredOptions::default()).await
    }
}

/// What an [`AgentStream`] yields.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// A step ended: Python's stream yields only these.
    Step(Box<AgentStep>),
    /// The run ended, and the sink has it. Always the last event.
    Finished(Box<AgentRun>),
}

/// A run in progress, from [`Agent::stream`].
pub struct AgentStream {
    run: Option<Box<RunLoop>>,
}

impl fmt::Debug for AgentStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentStream")
            .field("done", &self.run.is_none())
            .finish()
    }
}

impl AgentStream {
    /// The next event, or `None` after [`AgentEvent::Finished`].
    pub async fn next(&mut self) -> Option<AgentEvent> {
        let run: &mut Box<RunLoop> = self.run.as_mut()?;
        if let Some(step) = run.next().await {
            return Some(AgentEvent::Step(Box::new(step)));
        }
        let run: Box<RunLoop> = self.run.take()?;
        Some(AgentEvent::Finished(Box::new(run.finish().await)))
    }
}
