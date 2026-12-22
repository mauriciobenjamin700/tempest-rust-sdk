//! A run that answers with a struct: Python's `agents.structured`.
//!
//! The model finishes by calling a tool shaped like the answer, which stays
//! in the path the backend already handles, instead of being asked for JSON
//! in prose.

use std::marker::PhantomData;

use serde::Serialize;
use serde_json::Value;
use tokio::time::Instant;

use super::agent::{Agent, AgentOptions};
use super::json_text::loads;
use super::run_loop::RunLoop;
use super::schemas::{AgentBudget, AgentRun, StopReasonEnum, ToolResult};
use super::tools::{AgentContext, AgentTool, AgentToolError};
use super::typed::{explain, schema_of};
use crate::python::strip;
use crate::schemas::ValidateError;
use crate::schemas::input::Schema;

/// The tool the model calls to deliver a structured answer.
pub const FINAL_ANSWER_TOOL: &str = "final_answer";

/// How many steps the extraction pass has.
const EXTRACTION_STEPS: std::num::NonZeroUsize = std::num::NonZeroUsize::MIN.saturating_add(2);

/// A run and its structured answer.
#[derive(Debug, Clone, PartialEq)]
pub struct StructuredRun<T> {
    /// The record of the run.
    pub run: AgentRun,
    /// The answer. Only a completed run has one: what a run recorded before
    /// it was blocked or cut is dropped.
    pub data: Option<T>,
    /// Why there is no answer.
    pub parse_error: Option<String>,
}

impl<T> StructuredRun<T> {
    /// Whether there is an answer.
    #[must_use]
    pub fn has_data(&self) -> bool {
        self.data.is_some()
    }
}

/// Whether the run completed with an answer: the check of a loop that
/// repeats until the model gives the shape asked for.
#[must_use]
pub fn structured_verdict<T>(run: &StructuredRun<T>) -> bool {
    run.run.succeeded() && run.has_data()
}

/// The keyword arguments of [`final_answer_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalAnswerToolOptions {
    /// The name: [`FINAL_ANSWER_TOOL`].
    pub name: String,
    /// The instruction for the model.
    pub description: String,
}

impl Default for FinalAnswerToolOptions {
    fn default() -> Self {
        Self {
            name: FINAL_ANSWER_TOOL.to_owned(),
            description: "Deliver your final answer. Call this exactly once, when you have \
                          everything you need. Do not answer in prose — the values you pass here \
                          are the answer."
                .to_owned(),
        }
    }
}

/// The tool that delivers a `T`.
///
/// A call that fits ends the run: the answer stays in the context
/// ([`AgentContext::take_answer`]) and its JSON is the output, which the
/// moderator checks. One that does not is an error the model reads and
/// corrects.
#[must_use]
pub fn final_answer_tool<T>(options: FinalAnswerToolOptions) -> AgentTool
where
    T: Schema + Serialize + Send + 'static,
{
    let name: String = options.name.clone();
    let answer: PhantomData<fn() -> T> = PhantomData;
    AgentTool::new(
        options.name,
        options.description,
        schema_of::<T>(),
        move |arguments, context: AgentContext| {
            let _: PhantomData<fn() -> T> = answer;
            let delivered: Result<ToolResult, crate::genai::ToolError> =
                deliver::<T>(&name, &Value::Object(arguments), &context);
            std::future::ready(delivered)
        },
    )
}

fn deliver<T>(
    name: &str,
    arguments: &Value,
    context: &AgentContext,
) -> Result<ToolResult, crate::genai::ToolError>
where
    T: Schema + Serialize + Send + 'static,
{
    let parsed: T = T::model_validate(arguments).map_err(|error| {
        AgentToolError::new(format!("invalid answer for {name}: {}", explain(&error)))
    })?;
    let text: String = serde_json::to_string(&parsed)?;
    context.record_answer(parsed);
    Ok(ToolResult::new(&text).into_final())
}

/// The keyword arguments of [`run_structured`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunStructuredOptions {
    /// Read JSON out of a reply in prose when the model did not call the
    /// tool. Default `true`. `false` is stricter: for when a wrong answer
    /// that parses is worse than none.
    pub allow_text_fallback: bool,
    /// When the prose has no JSON either, ask the model once more, with the
    /// answer tool alone, to put what it said in that shape. Default
    /// `true`.
    pub extraction_retry: bool,
}

impl Default for RunStructuredOptions {
    fn default() -> Self {
        Self {
            allow_text_fallback: true,
            extraction_retry: true,
        }
    }
}

async fn run_with_deadline(
    agent: Agent,
    goal: &str,
    context: AgentContext,
) -> (AgentRun, Option<Instant>) {
    let mut run: RunLoop = RunLoop::new(agent, goal, context);
    while run.next().await.is_some() {}
    let deadline: Option<Instant> = run.deadline();
    (run.finish().await, deadline)
}

/// Run `agent` and get a `T` back.
///
/// The agent is not changed: the answer tool goes in a copy that keeps the
/// rest of its configuration.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
/// use std::sync::Arc;
///
/// use serde::Serialize;
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::agents::{
///     Agent, AgentContext, AgentOptions, RunStructuredOptions, StructuredRun, run_structured,
/// };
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
///         Box::pin(async { Ok(r#"Here it is: {"total_cents": 124050}"#.to_owned()) })
///     }
/// }
///
/// #[derive(Schema, Serialize)]
/// struct Invoice {
///     total_cents: i64,
/// }
///
/// let agent: Agent = Agent::new(Arc::new(Model), AgentOptions::default());
/// let answer: StructuredRun<Invoice> = run_structured(
///     &agent,
///     "Read the invoice.",
///     AgentContext::default(),
///     RunStructuredOptions::default(),
/// )
/// .await;
/// assert_eq!(answer.data.unwrap().total_cents, 124050);
/// # });
/// ```
pub async fn run_structured<T>(
    agent: &Agent,
    goal: &str,
    context: AgentContext,
    options: RunStructuredOptions,
) -> StructuredRun<T>
where
    T: Schema + Serialize + Send + 'static,
{
    let tool: AgentTool = final_answer_tool::<T>(FinalAnswerToolOptions::default());
    let scoped: Agent = agent.extended(
        tool.clone(),
        &format!(
            "\n\nWhen you have the answer, call the '{FINAL_ANSWER_TOOL}' tool with it. That call \
             is how you finish — do not write the answer as prose."
        ),
    );
    context.clear_answer();
    let (run, deadline) = run_with_deadline(scoped, goal, context.clone()).await;
    let recorded: Option<T> = context.take_answer::<T>();
    let answer: Result<T, String> = match run.stop_reason {
        StopReasonEnum::EmptyResponse => Err("the run produced no answer".to_owned()),
        StopReasonEnum::Completed => match recorded {
            Some(data) => Ok(data),
            None if !options.allow_text_fallback => Err(format!(
                "the model did not call '{FINAL_ANSWER_TOOL}' and the text fallback is disabled"
            )),
            None => match from_text::<T>(&run.output) {
                Err(_) if options.extraction_retry && !strip(&run.output).is_empty() => {
                    extract::<T>(agent, &run, tool, deadline).await
                }
                parsed => parsed,
            },
        },
        stopped => Err(format!(
            "the run stopped before finishing ({stopped}); a structured answer is only returned \
             from a completed run"
        )),
    };
    let (data, parse_error) = match answer {
        Ok(data) => (Some(data), None),
        Err(problem) => (None, Some(problem)),
    };
    StructuredRun {
        run,
        data,
        parse_error,
    }
}

/// Ask the model to put a prose answer in the shape, with nothing else to
/// call, under the deadline of the run it rescues and the agent's moderator.
async fn extract<T>(
    agent: &Agent,
    run: &AgentRun,
    tool: AgentTool,
    deadline: Option<Instant>,
) -> Result<T, String>
where
    T: Schema + Serialize + Send + 'static,
{
    let extractor: Agent = Agent::new(
        std::sync::Arc::clone(&agent.generator),
        AgentOptions {
            system_prompt: format!(
                "You convert an answer into structured fields. Call the '{}' tool with the values \
                 found in the text below. Do not add information that is not there; if a field is \
                 genuinely absent, use the most reasonable empty value.",
                tool.name
            ),
            tools: vec![tool],
            budget: AgentBudget {
                max_steps: EXTRACTION_STEPS,
                max_seconds: agent.options.budget.max_seconds,
                max_tool_calls: None,
            },
            moderator: agent.options.moderator.clone(),
            name: format!("{}-extractor", agent.name()),
            expose_tool_errors: agent.options.expose_tool_errors,
            ..AgentOptions::default()
        },
    );
    let mut context: AgentContext = AgentContext::default();
    context.deadline = deadline;
    context.owner.clone_from(&run.owner);
    let extraction: AgentRun = extractor
        .run(
            &format!("TEXT TO CONVERT:\n\n{}", run.output),
            context.clone(),
        )
        .await;
    if !extraction.succeeded() {
        return Err(format!(
            "the extraction pass stopped before finishing ({})",
            extraction.stop_reason
        ));
    }
    context
        .take_answer::<T>()
        .ok_or_else(|| "the answer was prose and could not be converted to the schema".to_owned())
}

/// The `T` in the JSON between the first `{` and the last `}` of `text`.
fn from_text<T: Schema>(text: &str) -> Result<T, String> {
    if strip(text).is_empty() {
        return Err("the run produced no answer".to_owned());
    }
    let span: &str = text
        .find('{')
        .zip(text.rfind('}'))
        .and_then(|(start, end)| text.get(start..=end))
        .filter(|span| !span.is_empty())
        .ok_or("no JSON object found in the answer")?;
    let payload: Value =
        loads(span).map_err(|error| format!("the answer is not valid JSON: {error}"))?;
    T::model_validate(&payload).map_err(|error| {
        let count: usize = match error {
            ValidateError::Fields(items) => items.len(),
            ValidateError::App(_) => 1,
        };
        format!("the answer does not match the schema: {count} error(s)")
    })
}
