//! `genai::AiChatPipeline`, `make_ai_chat_router` and `make_genai_router`
//! against what Python v1.0.0 answers and sends to the model
//! (`scripts/python_genai_pipeline_fixtures.py`).

#![cfg(all(feature = "api", feature = "sse", feature = "http"))]

mod genai_pipeline_support;

use std::sync::Arc;

use axum::Router;
use genai_pipeline_support::{
    Answer, Embedder, Kind, Memory, Retriever, Scripted, Speech, Web, body_of, fixtures, list,
    post, tools, who,
};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::genai::rag::{SupportsChatMemory, WebSearch, WebSearchBackend};
use tempest_rust_sdk::genai::{
    AiChatPipeline, AiChatPipelineOptions, AiChatRequest, AiChatRouterOptions, GenAiError,
    GenAiRequestLimits, GenAiRouterOptions, ModerationBackend, RuleModerator, SpeechSynthesizer,
    StreamModeration, TextBackend, TokenEncoder, make_ai_chat_router, make_genai_router,
};

/// The pipeline of a scenario, and what its pieces recorded.
struct Scenario {
    pipeline: AiChatPipeline,
    backend: Arc<Scripted>,
    memory: Option<Arc<Memory>>,
    web: Arc<Web>,
}

fn truth(case: &Value, name: &str) -> bool {
    case[name] == json!(true)
}

fn options_of(case: &Value, memory: Option<&Arc<Memory>>, web: &Arc<Web>) -> AiChatPipelineOptions {
    let given: &Value = &case["options"];
    let defaults: AiChatPipelineOptions = AiChatPipelineOptions::default();
    let count = |name: &str| {
        given[name]
            .as_u64()
            .map(|count| usize::try_from(count).expect("a count"))
    };
    let words = |text: &str| -> Vec<u32> { text.split(' ').map(|_| 0).collect() };
    let terms: Option<Vec<&str>> = case["moderated"]
        .as_array()
        .map(|terms| terms.iter().filter_map(Value::as_str).collect());
    AiChatPipelineOptions {
        memory: memory.map(|memory| Arc::clone(memory) as Arc<dyn SupportsChatMemory>),
        web_search: truth(case, "web")
            .then(|| WebSearch::new(Arc::clone(web) as Arc<dyn WebSearchBackend>)),
        tts: truth(case, "tts").then(|| Arc::new(Speech) as Arc<dyn SpeechSynthesizer>),
        tools: if truth(case, "tools") {
            tools()
        } else {
            Vec::new()
        },
        base_system_prompt: given["base_system_prompt"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        max_tool_iterations: count("max_tool_iterations").unwrap_or(defaults.max_tool_iterations),
        tokenizer: truth(case, "words")
            .then(|| Arc::new(words) as Arc<dyn TokenEncoder + Send + Sync>),
        max_context_tokens: count("max_context_tokens"),
        moderator: terms.map(|terms| {
            Arc::new(RuleModerator::new(&terms).expect("a block list"))
                as Arc<dyn ModerationBackend>
        }),
        blocked_message: given["blocked_message"]
            .as_str()
            .map_or(defaults.blocked_message, str::to_owned),
        stream_moderation: if given["stream_moderation"] == "buffered" {
            StreamModeration::Buffered
        } else {
            StreamModeration::Incremental
        },
        parse_text_tool_calls: given["parse_text_tool_calls"] != json!(false),
    }
}

fn build(case: &Value) -> Scenario {
    let kind: Kind = Kind::from(case["backend"].as_str().expect("kind"));
    let backend: Arc<Scripted> = Arc::new(Scripted::new(kind, list(&case["script"])));
    let memory: Option<Arc<Memory>> =
        truth(case, "memory").then(|| Arc::new(Memory::new(truth(case, "memory_fails"))));
    let web: Arc<Web> = Arc::new(Web::default());
    let generator: Arc<dyn TextBackend> = Arc::clone(&backend) as Arc<dyn TextBackend>;
    Scenario {
        pipeline: AiChatPipeline::new(generator, options_of(case, memory.as_ref(), &web)),
        backend,
        memory,
        web,
    }
}

/// The recorded calls to the model, as Rust makes them: a tool turn also
/// answers the id of its call, which Python v1.0.0 leaves out.
fn with_call_ids(sent: &Value) -> Value {
    let mut sent: Value = sent.clone();
    for call in sent.as_array_mut().expect("calls") {
        let Some(messages) = call[1].as_array_mut() else {
            continue;
        };
        let mut ids: Vec<Value> = Vec::new();
        for message in messages {
            if let Some(calls) = message["tool_calls"].as_array() {
                ids = calls.iter().map(|call| call["id"].clone()).collect();
            }
            if message["role"] == "tool" {
                let id: Value = ids.remove(0);
                if !id.is_null() {
                    message["tool_call_id"] = id;
                }
            }
            if let Some(message) = message.as_object_mut() {
                message.retain(|_, value| !value.is_null());
            }
        }
    }
    sent
}

async fn assert_answers(router: &Router, requests: &Value, answers: &Value, name: &str) {
    for (request, expected) in list(requests).iter().zip(list(answers)) {
        let answer: Answer = post(router, request).await;
        let label: String = format!("{name}: {request}");
        assert_eq!(json!(answer.status), expected["status"], "{label}");
        assert_eq!(
            json!(answer.content_type),
            expected["content_type"],
            "{label}"
        );
        assert_eq!(body_of(&answer), expected["body"], "{label}");
    }
}

#[tokio::test]
async fn a_chat_turn_matches_python() {
    let recorded: Value = fixtures()["pipeline"].clone();
    for case in list(&recorded) {
        let name: &str = case["name"].as_str().expect("name");
        let scenario: Scenario = build(&case);
        let router: Router = make_ai_chat_router(
            scenario.pipeline.clone(),
            AiChatRouterOptions {
                current_user_id: scenario.memory.is_some().then(who),
                ..AiChatRouterOptions::default()
            },
        )
        .expect("router");
        assert_answers(&router, &case["requests"], &case["answers"], name).await;
        assert_eq!(
            json!(scenario.backend.sent()),
            with_call_ids(&case["sent"]),
            "{name}"
        );
        let remembered: Value = scenario
            .memory
            .as_ref()
            .map_or(Value::Null, |memory| json!(memory.calls()));
        assert_eq!(remembered, case["remembered"], "{name}");
        let searched: Vec<Value> = scenario.web.searched();
        assert_eq!(
            searched.len() * 2,
            list(&case["searched"]).len(),
            "{name}: one search a turn, where Python makes the same one twice"
        );
        assert!(
            searched
                .iter()
                .all(|search| list(&case["searched"]).contains(search))
        );
    }
}

#[tokio::test]
async fn the_backends_over_http_match_python() {
    let recorded: Value = fixtures()["router"].clone();
    let limit = |name: &str| {
        let limit: u64 = recorded["limits"][name].as_u64().expect("limit");
        std::num::NonZeroUsize::new(usize::try_from(limit).expect("limit")).expect("limit")
    };
    let defaults: GenAiRequestLimits = GenAiRequestLimits::default();
    assert_eq!(
        json!({
            "max_prompt_chars": defaults.max_prompt_chars,
            "max_chat_messages": defaults.max_chat_messages,
            "max_new_tokens": defaults.max_new_tokens,
            "max_embed_texts": defaults.max_embed_texts,
            "max_top_k": defaults.max_top_k,
        }),
        recorded["default_limits"]
    );
    let script: Vec<Value> =
        vec![json!({"pieces": [" Olá", "\n", "mundo "]}); list(&recorded["requests"]).len()];
    let backend: Arc<Scripted> = Arc::new(Scripted::new(Kind::Chat, script));
    let router: Router = make_genai_router(GenAiRouterOptions {
        text_generator: Some(Arc::clone(&backend) as Arc<dyn TextBackend>),
        embedder: Some(Arc::new(Embedder)),
        retriever: Some(Arc::new(Retriever)),
        limits: GenAiRequestLimits {
            max_prompt_chars: limit("max_prompt_chars"),
            max_chat_messages: limit("max_chat_messages"),
            max_new_tokens: limit("max_new_tokens"),
            max_embed_texts: limit("max_embed_texts"),
            max_top_k: limit("max_top_k"),
            ..GenAiRequestLimits::default()
        },
        ..GenAiRouterOptions::default()
    })
    .expect("router");
    assert_answers(
        &router,
        &recorded["requests"],
        &recorded["answers"],
        "router",
    )
    .await;
    assert_eq!(json!(backend.sent()), recorded["sent"]);
}

#[test]
fn what_would_be_unsafe_or_empty_is_refused_as_in_python() {
    let refusals: Value = fixtures()["refusals"].clone();
    let backend: Arc<dyn TextBackend> = Arc::new(Scripted::new(Kind::Chat, Vec::new()));
    let pipeline: AiChatPipeline = AiChatPipeline::new(
        backend,
        AiChatPipelineOptions {
            memory: Some(Arc::new(Memory::new(false))),
            ..AiChatPipelineOptions::default()
        },
    );
    let error: GenAiError =
        make_ai_chat_router::<()>(pipeline, AiChatRouterOptions::default()).expect_err("no user");
    assert_eq!(json!(error.to_string()), refusals["ai_chat"]);
    let error: GenAiError =
        make_genai_router::<()>(GenAiRouterOptions::default()).expect_err("empty");
    let (reason, _): (&str, &str) = refusals["genai"]
        .as_str()
        .and_then(|text| text.split_once("retriever"))
        .expect("names the objects");
    assert!(error.to_string().starts_with(reason));
}

#[tokio::test]
async fn a_turn_without_text_is_empty_and_not_none() {
    let recorded: Value = fixtures()["null_content"].clone();
    assert_eq!(recorded, json!({"reply": "None", "turn": "None"}));
    let call: Value = json!({"function": {"name": "add", "arguments": {"a": 2, "b": 3}}});
    let script: Vec<Value> = vec![json!({"null": true, "calls": [call]}); 2];
    let backend: Arc<Scripted> = Arc::new(Scripted::new(Kind::Tools, script));
    let pipeline: AiChatPipeline = AiChatPipeline::new(
        Arc::clone(&backend) as Arc<dyn TextBackend>,
        AiChatPipelineOptions {
            tools: tools(),
            max_tool_iterations: 2,
            ..AiChatPipelineOptions::default()
        },
    );
    let result = pipeline
        .respond(AiChatRequest::new("c1", "2+3?"))
        .await
        .expect("result");
    assert_eq!(result.reply, "");
    let turn: Map<String, Value> = backend.sent()[1][1][1].as_object().expect("turn").clone();
    assert_eq!(turn["content"], "");
}
