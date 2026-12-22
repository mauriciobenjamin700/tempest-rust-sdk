//! One run of an [`Agent`]: its steps, its clock and its messages.

use std::collections::VecDeque;
use std::future::Future;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::time::{Instant, timeout_at};

use super::agent::Agent;
use super::failure::{Failure, model_failure};
use super::schemas::{
    AgentArtifact, AgentRun, AgentStep, StepKindEnum, StopReasonEnum, ToolResult, new_run_id,
};
use super::tool_calls::{parse_arguments, parse_text_tool_calls};
use super::tools::{AgentContext, AgentTool, sorted_names};
use crate::genai::{ChatMessage, GenAiError, GenerationOptions, ToolCall, ToolError};
use crate::python::{repr_str, strip};

/// How long past the deadline a tool may run before it is cut, divided by
/// one plus the depth. A delegated agent watches the same deadline and
/// stops by itself with a partial trace; the grace lets that trace arrive.
const TOOL_GRACE: Duration = Duration::from_millis(250);

/// What a step does next.
enum Phase {
    Start,
    Ask,
    Tools {
        calls: VecDeque<ToolCall>,
        tools: Vec<AgentTool>,
        from_text: bool,
    },
    Done,
}

/// The deadline came first.
struct Elapsed;

async fn before<T>(
    deadline: Option<Instant>,
    work: impl Future<Output = T> + Send,
) -> Result<T, Elapsed> {
    match deadline {
        None => Ok(work.await),
        Some(deadline) => timeout_at(deadline, work).await.map_err(|_| Elapsed),
    }
}

/// `seconds` from `started`; `None` when it is too far to count.
pub(super) fn deadline_after(started: Instant, seconds: f64) -> Option<Instant> {
    let limit: Duration = if seconds > 0.0 {
        Duration::try_from_secs_f64(seconds).ok()?
    } else {
        Duration::ZERO
    };
    started.checked_add(limit)
}

/// The earlier of two deadlines.
pub(super) fn earliest(left: Option<Instant>, right: Option<Instant>) -> Option<Instant> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

/// What running one call produced besides the step.
struct ToolOutcome {
    step: AgentStep,
    observation: String,
    is_final: bool,
    timed_out: bool,
}

impl ToolOutcome {
    fn failed(mut step: AgentStep, failure: Failure) -> Self {
        step.error = Some(failure.error);
        Self {
            step,
            observation: failure.observation,
            is_final: false,
            timed_out: false,
        }
    }
}

/// The state of one run, owned by the call and never by the agent.
pub(super) struct RunLoop {
    agent: Agent,
    context: AgentContext,
    run_id: String,
    goal: String,
    messages: Vec<ChatMessage>,
    steps: Vec<AgentStep>,
    phase: Phase,
    started: Instant,
    tool_calls: usize,
    produced_bytes: usize,
    ended: bool,
    outcome: StopReasonEnum,
    output: String,
}

impl RunLoop {
    pub(super) fn new(agent: Agent, goal: &str, mut context: AgentContext) -> Self {
        let run_id: String = new_run_id();
        goal.clone_into(&mut context.goal);
        context.agent = Some(agent.name().to_owned());
        context.run_id = Some(run_id.clone());
        Self {
            agent,
            context,
            run_id,
            goal: goal.to_owned(),
            messages: Vec::new(),
            steps: Vec::new(),
            phase: Phase::Start,
            started: Instant::now(),
            tool_calls: 0,
            produced_bytes: 0,
            ended: false,
            outcome: StopReasonEnum::Completed,
            output: String::new(),
        }
    }

    /// The instant the run stops at: the earlier of its own budget and the
    /// deadline it was given.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.context.deadline
    }

    fn stop(&mut self, outcome: StopReasonEnum, output: impl Into<String>) {
        self.outcome = outcome;
        self.output = output.into();
        self.phase = Phase::Done;
        self.ended = true;
    }

    /// The next completed step, or `None` when the run is over.
    pub(super) async fn next(&mut self) -> Option<AgentStep> {
        loop {
            match std::mem::replace(&mut self.phase, Phase::Done) {
                Phase::Done => return None,
                Phase::Start => self.start().await,
                Phase::Ask => {
                    if let Some(reason) = self.crossed_budget() {
                        self.stop(reason, "");
                        return None;
                    }
                    let step: AgentStep = self.ask_model().await;
                    self.steps.push(step.clone());
                    return Some(step);
                }
                Phase::Tools {
                    mut calls,
                    tools,
                    from_text,
                } => {
                    let Some(call) = calls.pop_front() else {
                        self.phase = Phase::Ask;
                        continue;
                    };
                    if let Some(reason) = self.crossed_budget() {
                        self.stop(reason, "");
                        return None;
                    }
                    let step: AgentStep = self.answer_call(&call, &tools, from_text).await;
                    self.steps.push(step.clone());
                    if !self.ended {
                        self.phase = Phase::Tools {
                            calls,
                            tools,
                            from_text,
                        };
                    }
                    return Some(step);
                }
            }
        }
    }

    async fn start(&mut self) {
        self.started = Instant::now();
        let own: Option<Instant> = self
            .agent
            .options
            .budget
            .max_seconds
            .and_then(|seconds| deadline_after(self.started, seconds));
        self.context.deadline = earliest(own, self.context.deadline);
        if let Some(reason) = self.blocked(&self.goal).await {
            self.stop(StopReasonEnum::Blocked, reason);
            return;
        }
        self.messages = vec![
            ChatMessage::system(self.agent.options.system_prompt.as_str()),
            ChatMessage::user(self.goal.as_str()),
        ];
        self.phase = Phase::Ask;
    }

    fn crossed_budget(&self) -> Option<StopReasonEnum> {
        let budget = &self.agent.options.budget;
        if self.steps.len() >= budget.max_steps.get() {
            Some(StopReasonEnum::MaxSteps)
        } else if budget
            .max_tool_calls
            .is_some_and(|ceiling| self.tool_calls >= ceiling.get())
        {
            Some(StopReasonEnum::MaxToolCalls)
        } else if self
            .context
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            Some(StopReasonEnum::Timeout)
        } else {
            None
        }
    }

    /// Why moderation refuses `text`, or `None` when it goes. A moderator
    /// that fails, or is not done by the deadline, refuses it.
    async fn blocked(&self, text: &str) -> Option<String> {
        let moderator = self.agent.options.moderator.as_ref()?;
        if text.is_empty() {
            return None;
        }
        let failure: &str = match before(self.context.deadline, moderator.check(text)).await {
            Ok(Ok(verdict)) if !verdict.flagged => return None,
            Ok(Ok(verdict)) => {
                let categories: String = if verdict.categories.is_empty() {
                    "policy".to_owned()
                } else {
                    verdict.categories.join(", ")
                };
                return Some(format!("blocked by moderation ({categories})"));
            }
            Ok(Err(_)) => "GenAiError",
            Err(Elapsed) => "TimeoutError",
        };
        tracing::warn!(
            agent = self.agent.name(),
            failure,
            "the moderator failed; the text is blocked"
        );
        Some(format!("blocked: moderation unavailable ({failure})"))
    }

    async fn ask_backend(&self, tools: &[AgentTool]) -> Result<ChatMessage, GenAiError> {
        let options: GenerationOptions = GenerationOptions::default();
        if !tools.is_empty()
            && let Some(backend) = self.agent.generator.tool_calling()
        {
            let specs: Vec<Value> = tools.iter().map(AgentTool::to_spec).collect();
            return backend
                .chat_with_tools(&self.messages, &specs, options)
                .await;
        }
        self.agent
            .generator
            .chat(&self.messages, options)
            .await
            .map(ChatMessage::assistant)
    }

    /// One turn of the model. Sets the phase, and the outcome when the run
    /// ends with it.
    async fn ask_model(&mut self) -> AgentStep {
        let tools: Vec<AgentTool> = self.agent.available(&self.context);
        let started: Instant = Instant::now();
        let mut step: AgentStep = AgentStep::new(self.steps.len(), StepKindEnum::Model, "chat");
        let reply: Result<Result<ChatMessage, GenAiError>, Elapsed> =
            before(self.context.deadline, self.ask_backend(&tools)).await;
        step.seconds = started.elapsed().as_secs_f64();
        let message: ChatMessage = match reply {
            Ok(Ok(message)) => message,
            Ok(Err(error)) => {
                let failure: String = model_failure(
                    self.agent.name(),
                    &error,
                    self.agent.options.expose_tool_errors,
                );
                step.error = Some(failure.clone());
                self.stop(StopReasonEnum::Error, failure);
                return step;
            }
            Err(Elapsed) => {
                step.error = Some("model call interrupted: the time budget ran out".to_owned());
                self.stop(StopReasonEnum::Timeout, "");
                return step;
            }
        };
        let content: String = message.text();
        if !strip(&content).is_empty()
            && let Some(reason) = self.blocked(&content).await
        {
            step.output.clone_from(&reason);
            self.stop(StopReasonEnum::Blocked, reason);
            return step;
        }
        strip(&content).clone_into(&mut step.output);

        let mut calls: Vec<ToolCall> = message.tool_calls;
        let mut from_text: bool = false;
        if calls.is_empty() && self.agent.options.parse_text_tool_calls {
            let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
            calls = parse_text_tool_calls(&content, &names);
            from_text = !calls.is_empty();
        }
        if calls.is_empty() {
            let outcome: StopReasonEnum = if step.output.is_empty() {
                StopReasonEnum::EmptyResponse
            } else {
                StopReasonEnum::Completed
            };
            self.stop(outcome, content);
            return step;
        }
        let mut turn: ChatMessage =
            ChatMessage::assistant(if from_text { String::new() } else { content });
        turn.tool_calls.clone_from(&calls);
        self.messages.push(turn);
        self.phase = Phase::Tools {
            calls: calls.into(),
            tools,
            from_text,
        };
        step
    }

    /// Run one call, tell the model, and end the run when the result does.
    async fn answer_call(
        &mut self,
        call: &ToolCall,
        tools: &[AgentTool],
        from_text: bool,
    ) -> AgentStep {
        self.tool_calls += 1;
        let started: Instant = Instant::now();
        let mut outcome: ToolOutcome = self.run_tool(call, tools).await;
        outcome.step.seconds = started.elapsed().as_secs_f64();
        outcome.step.from_text = from_text;
        let mut message: ChatMessage =
            ChatMessage::tool(outcome.observation.as_str(), call.id.clone());
        if call.id.is_some() {
            message
                .extra
                .insert("name".to_owned(), Value::from(outcome.step.name.as_str()));
        }
        self.messages.push(message);
        if outcome.timed_out {
            self.stop(StopReasonEnum::Timeout, "");
        } else if outcome.is_final {
            if let Some(reason) = self.blocked(&outcome.observation).await {
                outcome.step.arguments = Map::new();
                outcome.step.output.clone_from(&reason);
                self.context.clear_answer();
                self.stop(StopReasonEnum::Blocked, reason);
            } else {
                self.stop(StopReasonEnum::Completed, outcome.observation);
            }
        }
        outcome.step
    }

    async fn run_tool(&mut self, call: &ToolCall, tools: &[AgentTool]) -> ToolOutcome {
        let name: &str = &call.name;
        let mut step: AgentStep = AgentStep::new(
            self.steps.len(),
            StepKindEnum::Tool,
            if name.is_empty() { "unknown" } else { name },
        );
        let arguments: Result<Map<String, Value>, String> = parse_arguments(&call.arguments);
        if let Ok(arguments) = &arguments {
            step.arguments.clone_from(arguments);
        }
        let Some(tool) = tools.iter().rev().find(|tool| tool.name == name) else {
            let known: String = sorted_names(tools.iter().map(|tool| tool.name.as_str()));
            let problem: String = format!("unknown tool {}; available: {known}", repr_str(name));
            return ToolOutcome::failed(step, Failure::shown(problem));
        };
        let arguments: Map<String, Value> = match arguments {
            Ok(arguments) => arguments,
            Err(problem) => {
                let problem: String = format!("invalid call to {}: {problem}", repr_str(name));
                return ToolOutcome::failed(step, Failure::shown(problem));
            }
        };
        let grace: Duration =
            TOOL_GRACE / u32::try_from(self.context.depth + 1).unwrap_or(u32::MAX);
        let deadline: Option<Instant> = self
            .context
            .deadline
            .and_then(|deadline| deadline.checked_add(grace));
        let result: Result<Result<ToolResult, ToolError>, Elapsed> =
            before(deadline, tool.invoke(arguments, self.context.clone())).await;
        match result {
            Err(Elapsed) => {
                let problem: String = format!(
                    "tool {} interrupted: the time budget ran out",
                    repr_str(name)
                );
                ToolOutcome {
                    timed_out: true,
                    ..ToolOutcome::failed(step, Failure::shown(problem))
                }
            }
            Ok(Err(error)) => {
                let expose: bool = self.agent.options.expose_tool_errors;
                let failure: Failure = Failure::of_tool(self.agent.name(), name, &error, expose);
                ToolOutcome::failed(step, failure)
            }
            Ok(Ok(result)) => self.keep_result(step, result),
        }
    }

    fn keep_result(&mut self, mut step: AgentStep, result: ToolResult) -> ToolOutcome {
        let produced: usize = result.artifacts.iter().map(AgentArtifact::size_bytes).sum();
        let ceiling: usize = self.agent.options.max_artifact_bytes;
        let total: usize = self.produced_bytes.saturating_add(produced);
        if total > ceiling {
            return ToolOutcome::failed(
                step,
                Failure::shown(format!(
                    "AgentToolError: the artifacts of this run cannot go past {ceiling} bytes, \
                     and this result would take them to {total}"
                )),
            );
        }
        self.produced_bytes = total;
        let ceiling: usize = self.agent.options.max_tool_output_chars;
        let mut text: String = if result.is_final {
            strip(&result.text).to_owned()
        } else {
            truncated(strip(&result.text), ceiling)
        };
        for mut artifact in result.artifacts {
            if self.context.artifact(&artifact.name).is_some() {
                let name: String = self.context.unique_artifact_name(&artifact.name);
                let note: String = format!(
                    "\nNote: '{}' already existed, so this result was saved as '{name}'.",
                    artifact.name
                );
                text.push_str(&note);
                artifact.name = name;
            }
            step.artifacts.push(artifact.name.clone());
            self.context.add_artifact(artifact);
        }
        if let Some(run) = result.run {
            step.kind = StepKindEnum::Agent;
            step.agent = Some(run.agent);
            step.children = run.steps;
        }
        strip(&text).clone_into(&mut step.output);
        ToolOutcome {
            step,
            observation: text,
            is_final: result.is_final,
            timed_out: false,
        }
    }

    /// The record of the run, sent to the sink.
    ///
    /// A run cut short has no answer, so the last text of the model is the
    /// output: partial work, and the stop reason says so.
    pub(super) async fn finish(self) -> AgentRun {
        let mut output: String = strip(&self.output).to_owned();
        if output.is_empty() {
            output = self
                .steps
                .iter()
                .rev()
                .find(|step| step.kind == StepKindEnum::Model && !step.output.is_empty())
                .map(|step| step.output.clone())
                .unwrap_or_default();
        }
        let run: AgentRun = AgentRun {
            run_id: self.run_id,
            owner: self.context.owner.clone(),
            goal: strip(&self.goal).to_owned(),
            output,
            steps: self.steps,
            artifacts: self.context.artifacts(),
            stop_reason: self.outcome,
            seconds: self.started.elapsed().as_secs_f64(),
            agent: self.agent.name().to_owned(),
        };
        if let Some(sink) = &self.agent.options.run_sink
            && sink.record(&run).await.is_err()
        {
            tracing::warn!(
                agent = run.agent,
                run_id = run.run_id,
                "the run sink failed; the run was not kept"
            );
        }
        run
    }
}

/// `text` cut at `ceiling` characters, saying how many were left out.
fn truncated(text: &str, ceiling: usize) -> String {
    match text.char_indices().nth(ceiling) {
        None => text.to_owned(),
        Some((end, _)) => format!(
            "{}\n[truncated: {} more characters]",
            &text[..end],
            text[end..].chars().count()
        ),
    }
}
