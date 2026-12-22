//! Agents: a model that works towards a goal with the tools you give it.
//!
//! An [`Agent`] asks a [`ChatBackend`](crate::genai::ChatBackend) what to
//! do, runs the tools it picks, feeds the results back and repeats until it
//! answers or a budget ends. Every run is an [`AgentRun`] with its trace.
//!
//! - Tools: [`typed_tool`] from a struct of arguments, [`AgentTool`] by
//!   hand, and the ready ones ([`save_artifact_tool`], [`retrieve_tool`],
//!   [`web_search_tool`], [`generate_image_tool`], [`describe_image_tool`],
//!   [`transcribe_audio_tool`], [`speak_tool`], [`name_search_tool`] and,
//!   with `geo`, `municipality_search_tool`).
//! - Answers with a shape: [`run_structured`].
//! - Loops over a whole agent: [`run_until`] and [`refine`].
//! - Delegation: [`agent_tool`] and [`team_tools`].
//! - Capabilities loaded on demand: [`Skill`].
//! - Memory: [`scratchpad_tools`] for one run, [`fact_tools`] over a
//!   [`FactStore`] for good, [`recall_prompt`] over past conversations.
//! - What stays: an [`AgentRunSink`] receives every run.
//!
//! The core needs no optional crate, so it is always compiled. The tables
//! (`DbFactStore`, `DbAgentRunSink`) need `db`, `RedisFactStore` needs
//! `cache` and `make_agent_router` needs `api` and `sse`.
//!
//! The arguments of a tool are written by a model that reads what users,
//! documents and web pages say: treat them as input from a stranger.

mod agent;
mod builtin;
#[cfg(any(feature = "db", feature = "cache"))]
mod fact_stores;
mod failure;
mod json_text;
mod memory;
mod multi;
#[cfg(feature = "geo")]
mod municipality_tool;
mod path_root;
mod repeat;
#[cfg(all(feature = "api", feature = "sse"))]
mod router;
mod run_loop;
#[cfg(feature = "db")]
mod run_table;
mod schemas;
mod search_tools;
mod skills;
mod storage;
mod structured;
pub(crate) mod tool_calls;
mod tools;
mod typed;

pub use crate::genai::ToolError;
pub use agent::{
    Agent, AgentEvent, AgentOptions, AgentStream, DEFAULT_SYSTEM_PROMPT, MAX_ARTIFACT_BYTES,
    MAX_TOOL_OUTPUT_CHARS,
};
pub use builtin::{
    DescribeImageToolOptions, GenerateImageToolOptions, RetrieveToolOptions,
    SaveArtifactToolOptions, SpeakToolOptions, TranscribeAudioToolOptions, WebSearchToolOptions,
    describe_image_tool, generate_image_tool, retrieve_tool, save_artifact_tool, speak_tool,
    transcribe_audio_tool, web_search_tool,
};
#[cfg(feature = "db")]
pub use fact_stores::{BaseFactModel, DbFactStore, fact_indexes};
#[cfg(feature = "cache")]
pub use fact_stores::{DEFAULT_FACT_PREFIX, RedisFactStore};
pub use memory::{
    Fact, FactFuture, FactStore, FactStoreError, FactToolsOptions, InMemoryFactStore,
    RecallPromptOptions, SupportsMemorySearch, fact_tools, facts_prompt, recall_prompt, scratchpad,
    scratchpad_tools,
};
pub use multi::{AgentToolOptions, DEFAULT_MAX_DEPTH, agent_tool, team_tools};
#[cfg(feature = "geo")]
pub use municipality_tool::{MunicipalitySearchToolOptions, municipality_search_tool};
pub use path_root::{MAX_PATH_FILE_BYTES, PathRoot};
pub use repeat::{
    APPROVAL_TOKEN, DEFAULT_CRITIC_PROMPT, LoopFeedback, LoopIteration, LoopResult, RefineOptions,
    RunUntilOptions, Verdict, refine, run_until, succeeded,
};
#[cfg(all(feature = "api", feature = "sse"))]
pub use router::{
    AgentArtifactSchema, AgentFactory, AgentOwner, AgentRouterOptions, AgentRunRequestSchema,
    AgentRunResponseSchema, AgentSource, make_agent_router,
};
#[cfg(feature = "db")]
pub use run_table::{AgentTable, BaseAgentRunModel, DbAgentRunSink};
pub use schemas::{
    AgentArtifact, AgentBudget, AgentRun, AgentStep, StepKindEnum, StopReasonEnum, ToolResult,
};
pub use search_tools::{NameIndex, NameSearchToolOptions, name_search_tool};
pub use skills::{
    LOAD_SKILL_TOOL, Skill, SkillFileError, discover_skills, load_skill_tool, loaded_skills,
    skill_from_markdown, skills_prompt,
};
pub use storage::{AgentRunSink, InMemoryAgentRunSink};
pub use structured::{
    FINAL_ANSWER_TOOL, FinalAnswerToolOptions, RunStructuredOptions, StructuredRun,
    final_answer_tool, run_structured, structured_verdict,
};
pub use tools::{AgentContext, AgentTool, AgentToolError, ToolHandler, text_tool};
pub use typed::{schema_of, typed_tool};
