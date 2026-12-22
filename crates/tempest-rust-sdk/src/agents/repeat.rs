//! Loops over a whole agent: Python's `agents.loop`.
//!
//! Costs multiply here: `max_rounds` runs of an agent with N steps is up to
//! `max_rounds * N` model calls.

use std::fmt;
use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::Arc;

use tokio::time::Instant;

use super::agent::Agent;
use super::run_loop::{deadline_after, earliest};
use super::schemas::{AgentArtifact, AgentRun};
use super::tools::AgentContext;
use crate::core::BoxFuture;
use crate::python::strip;

/// The instruction of the critic in [`refine`]. One reserved word approves,
/// so the decision is readable by code while the rejection stays free text.
pub const DEFAULT_CRITIC_PROMPT: &str = "You are reviewing another agent's work against the goal \
    below. If it fully satisfies the goal, reply with exactly APPROVED and nothing else. \
    Otherwise list what is wrong and what to change, in specific terms the author can act on. Do \
    not rewrite it yourself.";

/// The whole reply of a critic that approves, in any case. A reply that
/// only starts with it is not an approval.
pub const APPROVAL_TOKEN: &str = "APPROVED";

/// [`RunUntilOptions::max_rounds`] by default.
const DEFAULT_MAX_ROUNDS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(2);

type Judge = dyn for<'a> Fn(&'a AgentRun) -> BoxFuture<'a, bool> + Send + Sync;

/// Decides whether a run is good enough.
///
/// A function taking `&AgentRun` and returning `bool` converts into one;
/// [`from_async`](Self::from_async) takes one that waits, to run the output
/// against something real.
#[derive(Clone)]
pub struct Verdict(Arc<Judge>);

impl fmt::Debug for Verdict {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Verdict").finish_non_exhaustive()
    }
}

impl<F: Fn(&AgentRun) -> bool + Send + Sync + 'static> From<F> for Verdict {
    fn from(judge: F) -> Self {
        Self(Arc::new(move |run| {
            Box::pin(std::future::ready(judge(run)))
        }))
    }
}

impl Verdict {
    /// A verdict that waits.
    #[must_use]
    pub fn from_async<F, Fut>(judge: F) -> Self
    where
        F: Fn(AgentRun) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        Self(Arc::new(move |run| Box::pin(judge(run.clone()))))
    }

    /// Whether `run` is good enough.
    pub async fn accepts(&self, run: &AgentRun) -> bool {
        (self.0)(run).await
    }
}

/// Accept a run that the model finished on its own terms: the simplest
/// [`Verdict`].
#[must_use]
pub fn succeeded(run: &AgentRun) -> bool {
    run.succeeded()
}

/// One round of a loop.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopIteration {
    /// The round, from `0`.
    pub index: usize,
    /// What the agent produced.
    pub run: AgentRun,
    /// Whether it was accepted.
    pub accepted: bool,
    /// What the critic of [`refine`] said against it.
    pub critique: Option<String>,
}

/// Every round of a loop.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopResult {
    /// The goal of the loop.
    pub goal: String,
    /// The accepted answer, or the last attempt.
    pub output: String,
    /// The rounds, in order.
    pub iterations: Vec<LoopIteration>,
    /// Whether a round was accepted. When not, `output` is an attempt
    /// nobody approved.
    pub accepted: bool,
    /// How long all of it took.
    pub seconds: f64,
}

impl LoopResult {
    fn new(goal: &str, output: &str, iterations: Vec<LoopIteration>, started: Instant) -> Self {
        Self {
            goal: strip(goal).to_owned(),
            output: output.to_owned(),
            accepted: iterations.iter().any(|round| round.accepted),
            iterations,
            seconds: started.elapsed().as_secs_f64(),
        }
    }

    /// How many rounds ran.
    #[must_use]
    pub fn rounds(&self) -> usize {
        self.iterations.len()
    }

    /// The last run; `None` when the deadline had passed before the first.
    #[must_use]
    pub fn final_run(&self) -> Option<&AgentRun> {
        self.iterations.last().map(|round| &round.run)
    }

    /// The artifacts of the accepted round, or of the last one. The
    /// rejected drafts are in [`iterations`](Self::iterations).
    #[must_use]
    pub fn artifacts(&self) -> &[AgentArtifact] {
        self.iterations
            .iter()
            .rev()
            .find(|round| round.accepted)
            .or(self.iterations.last())
            .map_or(&[], |round| &round.run.artifacts)
    }
}

/// Builds the goal of the next round from the rejected run and the number of
/// that next round.
pub type LoopFeedback = Arc<dyn Fn(&AgentRun, usize) -> String + Send + Sync>;

/// The keyword arguments of [`run_until`].
#[derive(Clone)]
pub struct RunUntilOptions {
    /// The most attempts. Default 3.
    pub max_rounds: NonZeroUsize,
    /// The seconds of all the rounds together. A deadline already in
    /// `context` holds when it is earlier.
    pub max_seconds: Option<f64>,
    /// The goal of the next round. The default repeats the goal with the
    /// rejected attempt, which a model that cannot see it tends to repeat.
    pub feedback: Option<LoopFeedback>,
    /// The context of the first round. The next ones have its owner, its
    /// depth and its parent, and none of its artifacts.
    pub context: AgentContext,
}

impl Default for RunUntilOptions {
    fn default() -> Self {
        Self {
            max_rounds: DEFAULT_MAX_ROUNDS,
            max_seconds: None,
            feedback: None,
            context: AgentContext::default(),
        }
    }
}

impl fmt::Debug for RunUntilOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RunUntilOptions")
            .field("max_rounds", &self.max_rounds)
            .field("max_seconds", &self.max_seconds)
            .field("feedback", &self.feedback.is_some())
            .field("context", &self.context)
            .finish()
    }
}

fn loop_deadline(
    started: Instant,
    max_seconds: Option<f64>,
    context: &AgentContext,
) -> Option<Instant> {
    earliest(
        max_seconds.and_then(|seconds| deadline_after(started, seconds)),
        context.deadline,
    )
}

/// The context of a round after the first: same place and owner, nothing
/// of what the first one produced.
fn fresh_round(context: &AgentContext, deadline: Option<Instant>) -> AgentContext {
    let mut fresh: AgentContext = AgentContext::default();
    fresh.depth = context.depth;
    fresh.parent.clone_from(&context.parent);
    fresh.owner.clone_from(&context.owner);
    fresh.deadline = deadline;
    fresh
}

/// Run `agent` until `until` accepts a run.
///
/// The value is in the check: one that parses the output or calls what it
/// describes is a harder gate than asking the model whether it is happy.
///
/// ```no_run
/// use tempest_rust_sdk::agents::{Agent, AgentRun, LoopResult, RunUntilOptions, run_until};
///
/// # async fn example(agent: Agent) {
/// let result: LoopResult = run_until(
///     &agent,
///     "Write a haiku about Pix.",
///     |run: &AgentRun| run.succeeded() && run.output.lines().count() == 3,
///     RunUntilOptions::default(),
/// )
/// .await;
/// println!("{} rounds, accepted: {}", result.rounds(), result.accepted);
/// # }
/// ```
pub async fn run_until(
    agent: &Agent,
    goal: &str,
    until: impl Into<Verdict>,
    options: RunUntilOptions,
) -> LoopResult {
    let until: Verdict = until.into();
    let started: Instant = Instant::now();
    let deadline: Option<Instant> = loop_deadline(started, options.max_seconds, &options.context);
    let mut iterations: Vec<LoopIteration> = Vec::new();
    let mut output: String = String::new();
    for index in 0..options.max_rounds.get() {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }
        let (prompt, context): (String, AgentContext) = match iterations.last() {
            None => {
                let mut context: AgentContext = options.context.clone();
                context.deadline = deadline;
                (goal.to_owned(), context)
            }
            Some(previous) => (
                options.feedback.as_ref().map_or_else(
                    || {
                        format!(
                            "{goal}\n\nYour previous attempt was rejected. It was:\n\n{}\n\n\
                             Produce a different and better answer.",
                            previous.run.output
                        )
                    },
                    |feedback| feedback(&previous.run, index),
                ),
                fresh_round(&options.context, deadline),
            ),
        };
        let run: AgentRun = agent.run(&prompt, context).await;
        let accepted: bool = until.accepts(&run).await;
        output.clone_from(&run.output);
        iterations.push(LoopIteration {
            index,
            run,
            accepted,
            critique: None,
        });
        if accepted {
            break;
        }
    }
    LoopResult::new(goal, &output, iterations, started)
}

/// The keyword arguments of [`refine`].
#[derive(Debug, Clone)]
pub struct RefineOptions {
    /// The most attempts of the worker. Default 3.
    pub max_rounds: NonZeroUsize,
    /// The seconds of all the rounds together, both agents counted.
    pub max_seconds: Option<f64>,
    /// The instruction of the critic, which must ask for the exact word
    /// [`APPROVAL_TOKEN`]: [`DEFAULT_CRITIC_PROMPT`].
    pub critic_prompt: String,
    /// Whose runs these are, and the deadline and the depth they inherit.
    pub context: AgentContext,
}

impl Default for RefineOptions {
    fn default() -> Self {
        Self {
            max_rounds: DEFAULT_MAX_ROUNDS,
            max_seconds: None,
            critic_prompt: DEFAULT_CRITIC_PROMPT.to_owned(),
            context: AgentContext::default(),
        }
    }
}

/// Write, review and correct until `critic` approves.
///
/// The critic describes what is wrong and does not rewrite. A review cut by
/// a budget never approves, and an attempt cut by one is not reviewed.
pub async fn refine(
    worker: &Agent,
    critic: &Agent,
    goal: &str,
    options: RefineOptions,
) -> LoopResult {
    let started: Instant = Instant::now();
    let deadline: Option<Instant> = loop_deadline(started, options.max_seconds, &options.context);
    let mut iterations: Vec<LoopIteration> = Vec::new();
    let mut output: String = String::new();
    let mut critique: Option<String> = None;
    for index in 0..options.max_rounds.get() {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }
        let prompt: String = critique.as_ref().map_or_else(
            || goal.to_owned(),
            |critique| {
                format!(
                    "{goal}\n\nA reviewer rejected your previous attempt:\n\n{output}\n\nTheir \
                     feedback:\n\n{critique}\n\nProduce a corrected version."
                )
            },
        );
        let run: AgentRun = worker
            .run(&prompt, fresh_round(&options.context, deadline))
            .await;
        output.clone_from(&run.output);
        critique = if run.succeeded() {
            let review: AgentRun = critic
                .run(
                    &format!(
                        "{}\n\nGOAL:\n{goal}\n\nWORK TO REVIEW:\n{output}",
                        options.critic_prompt
                    ),
                    fresh_round(&options.context, deadline),
                )
                .await;
            let approved: bool =
                review.succeeded() && review.output.eq_ignore_ascii_case(APPROVAL_TOKEN);
            (!approved).then_some(review.output)
        } else {
            Some(format!(
                "The attempt stopped before finishing ({}); produce a complete answer.",
                run.stop_reason
            ))
        };
        let accepted: bool = critique.is_none();
        iterations.push(LoopIteration {
            index,
            run,
            accepted,
            critique: critique.clone(),
        });
        if accepted {
            break;
        }
    }
    LoopResult::new(goal, &output, iterations, started)
}
