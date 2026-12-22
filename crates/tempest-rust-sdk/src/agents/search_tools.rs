//! Tools that look things up in a known list: names and municipalities.
//!
//! - [`name_search_tool`] searches any name index the service built, by
//!   spelling, by meaning or by both.
//! - `municipality_search_tool`, with `geo`, finds the Brazilian
//!   municipality a text mentions, offline.
//!
//! Both answer one match per line, and say so when nothing matched.

use std::fmt;
use std::sync::Arc;

use serde_json::json;

use super::builtin::{lookup, result_count};
use super::memory::one_line;
use super::tools::AgentTool;
use crate::genai::ToolError;
use crate::genai::rag::{
    HybridNameIndex, HybridNameSearchOptions, NameMatch, NameSearchOptions, SemanticNameIndex,
};
use crate::python::repr_str;
use crate::text::{FuzzyIndex, SearchOptions};

/// What [`name_search_tool`] searches. Every index converts into it, by
/// value or behind the `Arc` the service shares.
#[derive(Debug, Clone)]
pub enum NameIndex<T> {
    /// By spelling, with no model.
    Fuzzy(Arc<FuzzyIndex<T>>),
    /// By meaning.
    Semantic(Arc<SemanticNameIndex<T>>),
    /// By both.
    Hybrid(Arc<HybridNameIndex<T>>),
}

impl<T> From<Arc<FuzzyIndex<T>>> for NameIndex<T> {
    fn from(index: Arc<FuzzyIndex<T>>) -> Self {
        Self::Fuzzy(index)
    }
}

impl<T> From<FuzzyIndex<T>> for NameIndex<T> {
    fn from(index: FuzzyIndex<T>) -> Self {
        Self::Fuzzy(Arc::new(index))
    }
}

impl<T> From<Arc<SemanticNameIndex<T>>> for NameIndex<T> {
    fn from(index: Arc<SemanticNameIndex<T>>) -> Self {
        Self::Semantic(index)
    }
}

impl<T> From<SemanticNameIndex<T>> for NameIndex<T> {
    fn from(index: SemanticNameIndex<T>) -> Self {
        Self::Semantic(Arc::new(index))
    }
}

impl<T> From<Arc<HybridNameIndex<T>>> for NameIndex<T> {
    fn from(index: Arc<HybridNameIndex<T>>) -> Self {
        Self::Hybrid(index)
    }
}

impl<T> From<HybridNameIndex<T>> for NameIndex<T> {
    fn from(index: HybridNameIndex<T>) -> Self {
        Self::Hybrid(Arc::new(index))
    }
}

/// `key -> value (why)`, on one line whatever the list holds.
fn entry(key: &str, value: &impl fmt::Display, note: &str) -> String {
    one_line(&format!("{key} -> {value} ({note})"))
}

/// The scores of a match: `spelling 0.93, meaning 0.79`.
fn score_note<T>(found: &NameMatch<T>) -> String {
    let parts: Vec<String> = [
        ("spelling", found.lexical_score),
        ("meaning", found.semantic_score),
    ]
    .into_iter()
    .filter_map(|(side, score)| Some(format!("{side} {:.2}", score?)))
    .collect();
    if parts.is_empty() {
        return format!("score {:.2}", found.score);
    }
    parts.join(", ")
}

fn entries<T: fmt::Display>(found: &[NameMatch<T>]) -> Vec<String> {
    found
        .iter()
        .map(|found| entry(&found.key, &found.value, &score_note(found)))
        .collect()
}

impl<T: Clone + fmt::Display> NameIndex<T> {
    async fn lines(&self, query: &str, limit: usize) -> Result<Vec<String>, ToolError> {
        let limit: Option<usize> = Some(limit);
        Ok(match self {
            Self::Fuzzy(index) => index
                .search(
                    query,
                    SearchOptions {
                        limit,
                        ..SearchOptions::default()
                    },
                )?
                .iter()
                .map(|found| {
                    entry(
                        &found.key,
                        &found.value,
                        &format!("score {:.2}", found.score),
                    )
                })
                .collect(),
            Self::Semantic(index) => entries(
                &index
                    .search(
                        query,
                        NameSearchOptions {
                            limit,
                            ..NameSearchOptions::default()
                        },
                    )
                    .await?,
            ),
            Self::Hybrid(index) => entries(
                &index
                    .search(
                        query,
                        HybridNameSearchOptions {
                            limit,
                            ..HybridNameSearchOptions::default()
                        },
                    )
                    .await?,
            ),
        })
    }
}

/// The keyword arguments of [`name_search_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameSearchToolOptions {
    /// The name the model calls: `search_names`.
    pub name: String,
    /// What it does, for the model. Say what the list holds (products,
    /// categories): nothing else steers the model to the tool.
    pub description: String,
    /// Matches when the model asks for no number. Default 5. The model gets
    /// at most 50, or this when it is higher.
    pub limit: usize,
}

impl Default for NameSearchToolOptions {
    fn default() -> Self {
        Self {
            name: "search_names".to_owned(),
            description: "Find entries of a known list whose name matches what the user wrote, \
                          tolerating typos (and synonyms when the list is indexed by meaning). \
                          Returns one entry per line: name, value and why it matched."
                .to_owned(),
            limit: 5,
        }
    }
}

/// A tool that searches a name index.
///
/// The query has at most 2000 characters. The model reads the name and the value of every match: store in the
/// index what this user may see.
///
/// ```
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// use serde_json::{Map, json};
/// use tempest_rust_sdk::agents::{
///     AgentContext, AgentTool, NameSearchToolOptions, name_search_tool,
/// };
/// use tempest_rust_sdk::text::FuzzyIndex;
///
/// let tool: AgentTool = name_search_tool(
///     FuzzyIndex::new([("Camiseta básica", 101)]),
///     NameSearchToolOptions::default(),
/// );
/// let asked = Map::from_iter([("query".to_owned(), json!("camizeta basica"))]);
/// let found = tool.invoke(asked, AgentContext::default()).await.unwrap();
/// assert_eq!(found.text, "camiseta basica -> 101 (score 0.93)");
/// # });
/// ```
#[must_use]
pub fn name_search_tool<T: Clone + fmt::Display + Send + Sync + 'static>(
    index: impl Into<NameIndex<T>>,
    options: NameSearchToolOptions,
) -> AgentTool {
    let index: NameIndex<T> = index.into();
    let default: usize = options.limit;
    AgentTool::new(
        options.name,
        options.description,
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "The name as the user wrote it.",
                },
                "limit": {
                    "type": "integer",
                    "description": "How many matches to return.",
                },
            },
            "required": ["query"],
        }),
        move |arguments, _context| {
            let index: NameIndex<T> = index.clone();
            async move {
                let query: String = lookup(&arguments, "query")?;
                let limit: usize = result_count(&arguments, "limit", default)?;
                let lines: Vec<String> = index.lines(&query, limit).await?;
                Ok::<String, ToolError>(if lines.is_empty() {
                    format!("No entry matches {}.", repr_str(&query))
                } else {
                    lines.join("\n")
                })
            }
        },
    )
}
