//! Contract tests: the agent loop, its tools and the wrappers over it match
//! Python v1.0.0.
//!
//! `tests/fixtures/agents.json` is recorded by
//! `scripts/python_agents_fixtures.py`. Where the port is stricter on
//! purpose, the test says what it answers instead. Clocks, limits and
//! escapes have tests of their own in `agents_limits.rs`.

mod agents_support;

use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agents_support::{Script, artifact_values, list, object, run_value, says, text, tool};
use axum::body::Bytes;
use serde::Serialize;
use serde_json::{Value, json};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::agents::{
    APPROVAL_TOKEN, Agent, AgentArtifact, AgentBudget, AgentContext, AgentOptions, AgentRun,
    AgentTool, AgentToolError, AgentToolOptions, DEFAULT_CRITIC_PROMPT, DEFAULT_MAX_DEPTH,
    DEFAULT_SYSTEM_PROMPT, DescribeImageToolOptions, FINAL_ANSWER_TOOL, FinalAnswerToolOptions,
    GenerateImageToolOptions, LOAD_SKILL_TOOL, LoopResult, PathRoot, RefineOptions,
    RetrieveToolOptions, RunStructuredOptions, RunUntilOptions, SaveArtifactToolOptions, Skill,
    SpeakToolOptions, StepKindEnum, StopReasonEnum, StructuredRun, ToolError, ToolResult,
    TranscribeAudioToolOptions, WebSearchToolOptions, agent_tool, describe_image_tool,
    discover_skills, final_answer_tool, generate_image_tool, load_skill_tool, refine,
    retrieve_tool, run_structured, run_until, save_artifact_tool, schema_of, skill_from_markdown,
    skills_prompt, speak_tool, structured_verdict, transcribe_audio_tool, web_search_tool,
};
use tempest_rust_sdk::genai::{
    ChatBackend, GenAiFuture, GeneratedImage, ImageGenerationConfig, ModerationBackend,
    RuleModerator, SpeechSynthesizer, SpeechTranscriber, SupportsImageGeneration, SupportsRetrieve,
    SupportsVisionGenerate, SupportsWebRetrieve, SynthesizeOptions, TranscribeOptions,
    Transcription,
};
use tempest_rust_sdk::testing::FailingBackend;

const FIXTURES: &str = include_str!("fixtures/agents.json");

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// One leg.
#[derive(Debug, Clone, Schema)]
#[allow(dead_code)]
struct Leg {
    city: String,
    #[schema(default = 1)]
    nights: i64,
}

/// A trip.
#[derive(Debug, Clone, Schema)]
#[allow(dead_code)]
struct Trip {
    #[schema(description = "Who goes.")]
    owner: String,
    first: Leg,
    #[schema(default)]
    legs: Vec<Leg>,
}

/// A tree.
#[derive(Debug, Clone, Schema)]
#[allow(dead_code)]
struct Tree {
    label: String,
    #[schema(default)]
    children: Vec<Tree>,
}

/// Trees and one leg.
#[derive(Debug, Clone, Schema)]
#[allow(dead_code)]
struct Forest {
    trees: Vec<Tree>,
    leg: Option<Leg>,
}

/// An invoice.
#[derive(Debug, Clone, PartialEq, Schema, Serialize)]
struct Invoice {
    #[schema(min_length = 2)]
    number: String,
    #[schema(default = 0)]
    total_cents: i64,
}

fn budget(value: &Value) -> AgentBudget {
    let whole = |name: &str| -> Option<NonZeroUsize> {
        value
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|number| usize::try_from(number).ok())
            .and_then(NonZeroUsize::new)
    };
    let default: AgentBudget = AgentBudget::default();
    AgentBudget {
        max_steps: whole("max_steps").unwrap_or(default.max_steps),
        max_tool_calls: whole("max_tool_calls"),
        ..default
    }
}

fn helper(script: Arc<Script>) -> Agent {
    Agent::new(
        script,
        AgentOptions {
            name: "helper".to_owned(),
            ..AgentOptions::default()
        },
    )
}

#[test]
fn defaults_match_python() {
    let defaults: Value = fixtures()["defaults"].take();
    assert_eq!(DEFAULT_SYSTEM_PROMPT, text(&defaults["system_prompt"]));
    assert_eq!(DEFAULT_CRITIC_PROMPT, text(&defaults["critic_prompt"]));
    assert_eq!(APPROVAL_TOKEN, text(&defaults["approval_token"]));
    assert_eq!(LOAD_SKILL_TOOL, text(&defaults["load_skill_tool"]));
    assert_eq!(FINAL_ANSWER_TOOL, text(&defaults["final_answer_tool"]));
    assert_eq!(json!(DEFAULT_MAX_DEPTH), defaults["max_depth"]);
    let budget: AgentBudget = AgentBudget::default();
    assert_eq!(
        json!({
            "max_steps": budget.max_steps.get(),
            "max_seconds": budget.max_seconds,
            "max_tool_calls": budget.max_tool_calls.map(NonZeroUsize::get),
        }),
        defaults["budget"]
    );
    assert_eq!(json!(StepKindEnum::MEMBERS), defaults["step_kinds"]);
    assert_eq!(json!(StopReasonEnum::MEMBERS), defaults["stop_reasons"]);
    assert_eq!(tool("echo").to_spec(), defaults["text_tool"]);
    assert_eq!(
        final_answer_tool::<Invoice>(FinalAnswerToolOptions::default()).to_spec(),
        defaults["answer_tool"]
    );
    assert_eq!(
        agent_tool(helper(Script::new(&json!([]))), AgentToolOptions::default()).to_spec(),
        defaults["agent_tool"]
    );
}

#[test]
fn schemas_match_python() {
    let schemas: Value = fixtures()["schemas"].take();
    let compare = |name: &str, schema: Value| {
        let expected: Value = serde_json::from_str(text(&schemas[name])).expect("JSON");
        assert_eq!(schema.to_string(), expected.to_string(), "{name}");
    };
    compare("Add", schema_of::<agents_support::Add>());
    compare("Trip", schema_of::<Trip>());
    compare("Tree", schema_of::<Tree>());
    compare("Forest", schema_of::<Forest>());
    compare("Invoice", schema_of::<Invoice>());
}

async fn scenario_run(scenario: &Value, script: &Arc<Script>, helper: &Arc<Script>) -> AgentRun {
    let flag = |name: &str, default: bool| -> bool {
        scenario["options"][name].as_bool().unwrap_or(default)
    };
    let mut tools: Vec<AgentTool> = list(&scenario["tools"])
        .iter()
        .map(|name| tool(text(name)))
        .collect();
    if scenario.get("helper").is_some() {
        tools.push(agent_tool(
            Agent::new(
                Arc::<Script>::clone(helper),
                AgentOptions {
                    tools: vec![tool("draw"), tool("echo")],
                    system_prompt: "You help.".to_owned(),
                    budget: budget(&scenario["helper_budget"]),
                    name: "helper".to_owned(),
                    ..AgentOptions::default()
                },
            ),
            AgentToolOptions::default(),
        ));
    }
    let backend: Arc<dyn ChatBackend> = if scenario.get("failing").is_some() {
        Arc::new(FailingBackend::default())
    } else {
        Arc::<Script>::clone(script)
    };
    let blocklist: Option<Vec<&str>> = scenario
        .get("blocklist")
        .map(|terms| list(terms).iter().map(text).collect());
    let agent: Agent = Agent::new(
        backend,
        AgentOptions {
            tools,
            skills: if scenario.get("skills").is_some() {
                vec![skill()]
            } else {
                Vec::new()
            },
            budget: budget(&scenario["budget"]),
            moderator: blocklist.map(|terms| {
                Arc::new(RuleModerator::new(&terms).expect("a block list"))
                    as Arc<dyn ModerationBackend>
            }),
            expose_tool_errors: flag("expose_tool_errors", false),
            parse_text_tool_calls: flag("parse_text_tool_calls", true),
            ..AgentOptions::default()
        },
    );
    let mut context: AgentContext = AgentContext::for_owner("user-42");
    context.depth = scenario["depth"]
        .as_u64()
        .and_then(|depth| usize::try_from(depth).ok())
        .unwrap_or(0);
    for name in scenario["seeds"].as_array().into_iter().flatten() {
        context.add_artifact(AgentArtifact::new(text(name), "image/png", "seed"));
    }
    let goal: &str = scenario["goal"].as_str().unwrap_or(" What is it? ");
    agent.run(goal, context).await
}

#[tokio::test]
async fn runs_match_python() {
    for scenario in list(&fixtures()["runs"]) {
        let name: &str = text(&scenario["name"]);
        let script: Arc<Script> = Script::new(&scenario["script"]);
        let helper: Arc<Script> = Script::new(scenario.get("helper").unwrap_or(&json!([])));
        let run: AgentRun = scenario_run(scenario, &script, &helper).await;
        let mut expected: Value = scenario["run"].clone();
        match name {
            "backend_down" => {
                let withheld: &str = "GenAiError: the model call failed (details withheld)";
                assert_eq!(expected["output"], "RuntimeError: backend is down");
                expected["output"] = json!(withheld);
                expected["steps"][0]["error"] = json!(withheld);
            }
            "blocked_answer" => {
                assert_eq!(expected["steps"][0]["output"], "A bike it is.");
                expected["steps"][0]["output"] = expected["output"].clone();
            }
            _ => {}
        }
        assert_eq!(run_value(&run), expected, "{name}");
        assert_eq!(script.seen(), scenario["seen"], "{name}");
        assert_eq!(helper.seen(), scenario["helper_seen"], "{name}");
    }
}

/// `parse_arguments` is private: what it answers is what the step of a call
/// with these arguments says.
#[tokio::test]
async fn arguments_match_python() {
    for case in list(&fixtures()["arguments"]) {
        let script: Arc<Script> = Script::new(&json!([
            says("", &[("save_text", case[0].clone())]),
            says("ok", &[])
        ]));
        let agent: Agent = Agent::new(
            script,
            AgentOptions {
                tools: vec![tool("save_text")],
                ..AgentOptions::default()
            },
        );
        let run: AgentRun = agent.run("Go.", AgentContext::default()).await;
        let step = &run.steps[1];
        let parsed: &Value = &case[1];
        assert_eq!(json!(step.arguments), parsed[0], "{}", case[0]);
        let error: &str = step.error.as_deref().unwrap_or_default();
        match parsed[1].as_str() {
            Some(problem) => assert_eq!(error, format!("invalid call to 'save_text': {problem}")),
            None => assert_eq!(error, "AgentToolError: 'content' is required"),
        }
    }
}

#[tokio::test]
async fn text_calls_match_python() {
    for case in list(&fixtures()["text_calls"]) {
        let script: Arc<Script> = Script::new(&json!([says(text(&case[0]), &[]), says("ok", &[])]));
        let agent: Agent = Agent::new(
            Arc::<Script>::clone(&script),
            AgentOptions {
                tools: vec![tool("echo"), tool("add")],
                ..AgentOptions::default()
            },
        );
        let run: AgentRun = agent.run("Go.", AgentContext::default()).await;
        let echoed: Value = script.seen()["messages"][1][2]["tool_calls"].clone();
        let calls: &Vec<Value> = list(&case[1]);
        if calls.is_empty() {
            assert_eq!(echoed, Value::Null, "{}", case[0]);
        } else {
            assert_eq!(echoed, case[1], "{}", case[0]);
            assert!(run.steps[1..=calls.len()].iter().all(|step| step.from_text));
        }
    }
}

struct Painter;

impl SupportsImageGeneration for Painter {
    fn generate<'a>(
        &'a self,
        _prompt: &'a str,
        _config: ImageGenerationConfig,
    ) -> GenAiFuture<'a, Vec<GeneratedImage>> {
        Box::pin(async {
            Ok(vec![GeneratedImage {
                data: Bytes::from_static(b"img"),
                image_format: "png".to_owned(),
                seed: 7,
                width: 512,
                height: 256,
            }])
        })
    }
}

fn utf8(data: &Bytes) -> String {
    String::from_utf8(data.to_vec()).expect("UTF-8")
}

struct Eyes;

impl SupportsVisionGenerate for Eyes {
    fn generate<'a>(&'a self, prompt: &'a str, images: Vec<Bytes>) -> GenAiFuture<'a, String> {
        Box::pin(async move { Ok(format!("{prompt} -> {}", utf8(&images[0]))) })
    }
}

struct Ears;

impl SpeechTranscriber for Ears {
    fn transcribe(
        &self,
        audio: Bytes,
        options: TranscribeOptions,
    ) -> GenAiFuture<'_, Transcription> {
        Box::pin(async move {
            Ok(Transcription {
                text: utf8(&audio),
                language: options.language.unwrap_or_default(),
                ..Transcription::default()
            })
        })
    }
}

struct Voice;

impl SpeechSynthesizer for Voice {
    fn synthesize<'a>(
        &'a self,
        text: &'a str,
        options: SynthesizeOptions,
    ) -> GenAiFuture<'a, Bytes> {
        let shown = |value: Option<String>| value.unwrap_or_else(|| "None".to_owned());
        Box::pin(async move {
            Ok(Bytes::from(format!(
                "{}:{}:{text}",
                shown(options.language),
                shown(options.speaker)
            )))
        })
    }
}

struct Corpus;

fn found(query: &str, count: usize) -> String {
    if query == "nothing" {
        String::new()
    } else {
        format!("{query} [{count}]")
    }
}

impl SupportsRetrieve for Corpus {
    fn retrieve<'a>(&'a self, query: &'a str, top_k: Option<usize>) -> GenAiFuture<'a, String> {
        Box::pin(async move { Ok(found(query, top_k.expect("the tool always says"))) })
    }
}

impl SupportsWebRetrieve for Corpus {
    fn retrieve<'a>(&'a self, query: &'a str, max_results: usize) -> GenAiFuture<'a, String> {
        Box::pin(async move { Ok(found(query, max_results)) })
    }
}

fn scratch(name: &str) -> PathBuf {
    let directory: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    if directory.exists() {
        std::fs::remove_dir_all(&directory).expect("cleared");
    }
    std::fs::create_dir_all(&directory).expect("created");
    directory
}

fn media_tools(root: &PathRoot) -> Vec<AgentTool> {
    vec![
        generate_image_tool(Arc::new(Painter), GenerateImageToolOptions::default()),
        describe_image_tool(Arc::new(Eyes), DescribeImageToolOptions::default()),
        describe_image_tool(
            Arc::new(Eyes),
            DescribeImageToolOptions {
                name: "describe_rooted".to_owned(),
                path_root: Some(root.clone()),
                ..DescribeImageToolOptions::default()
            },
        ),
        transcribe_audio_tool(Arc::new(Ears), TranscribeAudioToolOptions::default()),
        transcribe_audio_tool(
            Arc::new(Ears),
            TranscribeAudioToolOptions {
                name: "transcribe_rooted".to_owned(),
                path_root: Some(root.clone()),
                ..TranscribeAudioToolOptions::default()
            },
        ),
        speak_tool(Arc::new(Voice), SpeakToolOptions::default()),
        retrieve_tool(Arc::new(Corpus), RetrieveToolOptions::default()),
        web_search_tool(Arc::new(Corpus), WebSearchToolOptions::default()),
        save_artifact_tool(SaveArtifactToolOptions::default()),
    ]
}

#[tokio::test]
async fn ready_tools_match_python() {
    let media: Value = fixtures()["media"].take();
    let directory: PathBuf = scratch("agents_media");
    std::fs::create_dir(directory.join("root")).expect("root");
    std::fs::write(directory.join("root/clip.txt"), "inside").expect("inside");
    std::fs::write(directory.join("clip.txt"), "outside").expect("outside");
    let root: PathRoot = PathRoot::new(directory.join("root")).expect("a directory");
    let tools: Vec<AgentTool> = media_tools(&root);
    let specs: Vec<Value> = tools.iter().map(AgentTool::to_spec).collect();
    assert_eq!(json!(specs), media["specs"]);
    for call in list(&media["calls"]) {
        let tool: &AgentTool = tools
            .iter()
            .find(|tool| tool.name == text(&call[0]))
            .expect("a known tool");
        let context: AgentContext = AgentContext::default();
        context.add_artifact(AgentArtifact::new("photo.png", "image/png", "photo"));
        let result: Result<ToolResult, ToolError> = tool.invoke(object(&call[1]), context).await;
        let outcome: Value = match result {
            Ok(result) => json!({
                "text": result.text,
                "artifacts": artifact_values(&result.artifacts),
            }),
            Err(error) => json!({"error": [error.kind(), error.message()]}),
        };
        assert_eq!(outcome, call[2], "{} {}", call[0], call[1]);
    }
}

#[tokio::test]
async fn structured_runs_match_python() {
    for case in list(&fixtures()["structured"]) {
        let name: &str = text(&case["name"]);
        let script: Arc<Script> = Script::new(&case["script"]);
        let agent: Agent = Agent::new(
            Arc::<Script>::clone(&script),
            AgentOptions {
                budget: budget(&case["budget"]),
                ..AgentOptions::default()
            },
        );
        let answer: StructuredRun<Invoice> = run_structured(
            &agent,
            "Read it.",
            AgentContext::default(),
            RunStructuredOptions {
                allow_text_fallback: case["fallback"].as_bool().unwrap_or(true),
                extraction_retry: case["retry"].as_bool().unwrap_or(true),
            },
        )
        .await;
        assert_eq!(run_value(&answer.run), case["run"], "{name}");
        assert_eq!(json!(answer.data), case["data"], "{name}");
        assert_eq!(json!(answer.parse_error), case["parse_error"], "{name}");
        assert_eq!(
            json!(structured_verdict(&answer)),
            case["verdict"],
            "{name}"
        );
        assert_eq!(script.seen(), case["seen"], "{name}");
        assert_eq!(agent.tool_names(), Vec::<&str>::new());
    }
}

fn loop_value(result: &LoopResult) -> Value {
    json!({
        "goal": result.goal,
        "output": result.output,
        "accepted": result.accepted,
        "rounds": result.rounds(),
        "iterations": result
            .iterations
            .iter()
            .map(|round| json!([
                round.index,
                round.run.goal,
                round.run.output,
                round.accepted,
                round.critique,
            ]))
            .collect::<Vec<Value>>(),
    })
}

fn saying(answers: &[&str]) -> Agent {
    let script: Vec<Value> = answers.iter().map(|answer| says(answer, &[])).collect();
    Agent::new(Script::new(&json!(script)), AgentOptions::default())
}

#[tokio::test]
async fn loops_match_python() {
    let loops: Value = fixtures()["loops"].take();
    let accepted: LoopResult = run_until(
        &saying(&["no", "yes", "never"]),
        "Say yes.",
        |run: &AgentRun| run.output == "yes",
        RunUntilOptions::default(),
    )
    .await;
    assert_eq!(loop_value(&accepted), loops["accepted"]);
    let never: LoopResult = run_until(
        &saying(&["a", "b"]),
        "Say yes.",
        |_run: &AgentRun| false,
        RunUntilOptions {
            max_rounds: NonZeroUsize::new(2).expect("two"),
            feedback: Some(Arc::new(|run, index| {
                format!("{index}: not {}", run.output)
            })),
            ..RunUntilOptions::default()
        },
    )
    .await;
    assert_eq!(loop_value(&never), loops["never"]);
    let refined: LoopResult = refine(
        &saying(&["draft", "final"]),
        &saying(&["Too long.", " approved "]),
        "Write.",
        RefineOptions::default(),
    )
    .await;
    assert_eq!(loop_value(&refined), loops["refined"]);
    let once = || RefineOptions {
        max_rounds: NonZeroUsize::MIN,
        ..RefineOptions::default()
    };
    let hedged: LoopResult = refine(
        &saying(&["draft"]),
        &saying(&["APPROVED? No."]),
        "Write.",
        once(),
    )
    .await;
    assert_eq!(loop_value(&hedged), loops["hedged"]);
    let worker: Agent = Agent::new(
        Script::new(&json!([says("half", &[("echo", json!({"text": "a"}))])])),
        AgentOptions {
            tools: vec![tool("echo")],
            budget: AgentBudget {
                max_steps: NonZeroUsize::MIN,
                ..AgentBudget::default()
            },
            ..AgentOptions::default()
        },
    );
    let cut: LoopResult = refine(&worker, &saying(&["APPROVED"]), "Write.", once()).await;
    assert_eq!(loop_value(&cut), loops["cut"]);
}

fn skill() -> Skill {
    Skill {
        name: "invoicing".to_owned(),
        description: "Read invoices.".to_owned(),
        instructions: "Check the total.".to_owned(),
        tools: vec![tool("add")],
    }
}

#[test]
fn skills_match_python() {
    let skills: Value = fixtures()["skills"].take();
    let directory: PathBuf = scratch("agents_skills");
    for (name, content) in object(&skills["files"]) {
        let file: PathBuf = directory.join(&name).join("SKILL.md");
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("created");
        std::fs::write(&file, text(&content)).expect("written");
        let read: Value = match skill_from_markdown(&file) {
            Ok(skill) => json!([skill.name, skill.description, skill.instructions]),
            Err(error) => json!({
                "error": error.to_string().split_once(": ").expect("a path").1,
            }),
        };
        assert_eq!(read, skills["read"][&name], "{name}");
    }
    assert!(discover_skills(&directory).is_err());
    std::fs::remove_dir_all(directory.join("bare")).expect("removed");
    std::fs::remove_dir_all(directory.join("open")).expect("removed");
    let names: Vec<String> = discover_skills(&directory)
        .expect("readable")
        .into_iter()
        .map(|skill| skill.name)
        .collect();
    assert_eq!(names, ["invoicing", "unnamed"]);
    assert!(
        discover_skills(directory.join("missing"))
            .expect("no directory is no skills")
            .is_empty()
    );
    let bare: Skill = Skill {
        name: "a".to_owned(),
        description: "b".to_owned(),
        ..Skill::default()
    };
    assert_eq!(skill().body(), text(&skills["body"]));
    assert_eq!(bare.body(), text(&skills["bare_body"]));
    assert_eq!(
        skills_prompt(&[skill()], LOAD_SKILL_TOOL),
        text(&skills["prompt"])
    );
    assert_eq!(skills_prompt(&[], LOAD_SKILL_TOOL), "");
    assert_eq!(
        load_skill_tool(&[skill()], LOAD_SKILL_TOOL).to_spec(),
        skills["loader"]
    );
}

#[test]
fn free_names_match_python() {
    for case in list(&fixtures()["names"]) {
        let names: Vec<&str> = list(case).iter().map(text).collect();
        let context: AgentContext = AgentContext::default();
        for pair in names.windows(2) {
            context.add_artifact(AgentArtifact::new(pair[0], "x/y", ""));
            assert_eq!(context.unique_artifact_name(names[0]), pair[1]);
        }
    }
}

#[tokio::test]
async fn moderation_matches_python() {
    for case in list(&fixtures()["moderation"]) {
        let terms: Vec<&str> = list(&case[0]).iter().map(text).collect();
        let verdict = RuleModerator::new(&terms)
            .expect("a block list")
            .check(text(&case[1]))
            .await
            .expect("a verdict");
        assert_eq!(json!(verdict), case[2], "{case}");
    }
}

#[tokio::test]
async fn exposed_errors_are_masked_as_in_python() {
    for case in list(&fixtures()["masked"]) {
        let script: Arc<Script> = Script::new(&json!([
            says("", &[("fail", json!({"message": case[0]}))]),
            says("ok", &[])
        ]));
        let agent: Agent = Agent::new(
            Arc::<Script>::clone(&script),
            AgentOptions {
                tools: vec![tool("fail")],
                expose_tool_errors: true,
                ..AgentOptions::default()
            },
        );
        let run: AgentRun = agent.run("Go.", AgentContext::default()).await;
        assert_eq!(json!(run.steps[1].error), case[1]);
        assert_eq!(script.seen()["messages"][1][3]["content"], case[1]);
    }
}

#[test]
fn a_tool_error_keeps_its_type() {
    let error: ToolError = AgentToolError::new("closed").into();
    assert_eq!(error.kind(), "AgentToolError");
    assert!(error.downcast_ref::<AgentToolError>().is_some());
}
