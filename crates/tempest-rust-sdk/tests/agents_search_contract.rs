//! Contract tests: the lookup tools of an agent say what Python v1.0.0 says.
//!
//! `tests/fixtures/agents_search.json` is recorded by
//! `scripts/python_agents_search_fixtures.py`.

mod genai_rag_support;

use std::sync::Arc;

use genai_rag_support::{CountingEmbedder, list, text};
use serde_json::{Value, json};
use tempest_rust_sdk::agents::{
    AgentContext, AgentTool, NameIndex, NameSearchToolOptions, name_search_tool,
};
#[cfg(feature = "geo")]
use tempest_rust_sdk::agents::{MunicipalitySearchToolOptions, municipality_search_tool};
use tempest_rust_sdk::genai::rag::{HybridNameIndex, SemanticNameIndex};
use tempest_rust_sdk::text::FuzzyIndex;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/agents_search.json"))
        .expect("fixture is valid JSON")
}

async fn assert_says(tool: &AgentTool, case: &Value) {
    let Value::Object(arguments) = case["arguments"].clone() else {
        panic!("arguments are an object");
    };
    let said: Value = match tool.invoke(arguments, AgentContext::default()).await {
        Ok(result) => json!([result.text, null]),
        Err(error) => json!([null, error.message()]),
    };
    assert_eq!(said, json!([case.get("text"), case.get("error")]), "{case}");
}

#[tokio::test]
async fn names_are_found_as_in_python() {
    let fixture: Value = fixtures();
    let entries: Vec<(String, String)> = list(&fixture["entries"])
        .iter()
        .map(|entry| (text(&entry[0]).to_owned(), text(&entry[1]).to_owned()))
        .collect();
    let search = |name: &str| -> AgentTool {
        let entries: Vec<(String, String)> = entries.clone();
        let index: NameIndex<String> = match name {
            "fuzzy" => FuzzyIndex::new(entries).into(),
            "semantic" => Arc::new(SemanticNameIndex::new(
                CountingEmbedder::new(false),
                entries,
            ))
            .into(),
            _ => HybridNameIndex::new(CountingEmbedder::new(false), entries).into(),
        };
        name_search_tool(index, NameSearchToolOptions::default())
    };
    assert_eq!(search("fuzzy").to_spec(), fixture["specs"][0]);
    for case in list(&fixture["names"]) {
        assert_says(&search(text(&case["index"])), case).await;
    }
}

#[cfg(feature = "geo")]
#[tokio::test]
async fn municipalities_are_found_as_in_python() {
    let fixture: Value = fixtures();
    let tool: AgentTool = municipality_search_tool(MunicipalitySearchToolOptions::default());
    assert_eq!(tool.to_spec(), fixture["specs"][1]);
    for case in list(&fixture["municipalities"]) {
        assert_says(&tool, case).await;
    }
}

#[cfg(feature = "geo")]
#[tokio::test]
async fn a_long_text_is_refused() {
    let tool: AgentTool = municipality_search_tool(MunicipalitySearchToolOptions::default());
    let text: String = "palavra solta ".repeat(200);
    for (length, accepted) in [(2000, true), (2001, false)] {
        let Value::Object(arguments) = json!({"text": text[..length]}) else {
            panic!("arguments are an object");
        };
        let said: Result<String, String> = tool
            .invoke(arguments, AgentContext::default())
            .await
            .map(|result| result.text)
            .map_err(|error| error.message());
        assert_eq!(said.is_ok(), accepted);
        if let Err(refused) = said {
            assert_eq!(refused, "'text' cannot have more than 2000 characters");
        }
    }
}
