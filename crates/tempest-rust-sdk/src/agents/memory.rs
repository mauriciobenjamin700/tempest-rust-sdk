//! What an agent remembers: Python's `agents.memory`.
//!
//! - the **scratchpad** ([`scratchpad_tools`]) lives for one run;
//! - **facts** ([`fact_tools`], [`facts_prompt`]) are exact and durable:
//!   they can be listed, corrected and shown to the user;
//! - **recall** ([`recall_prompt`]) is fuzzy: past text that looks related.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::tools::{AgentContext, AgentTool, AgentToolError, sorted_names};
use crate::Schema;
use crate::core::unix_time;
use crate::core::{BoxError, BoxFuture};
#[cfg(feature = "db")]
use crate::genai::rag::{MemoryHit, MemorySearch, PgChatMemory};
use crate::genai::{GenAiFuture, ToolError};
use crate::python::{repr_str, str_value, strip};

/// Where the scratchpad lives in the state of a run.
const SCRATCH_KEY: &str = "__scratchpad__";

/// The longest key a fact tool writes, in characters: the size of the
/// column of [`BaseFactModel`](super::BaseFactModel).
const MAX_FACT_KEY_CHARS: usize = 255;

/// One durable, editable thing the agent knows.
#[derive(Debug, Clone, PartialEq, Schema, Serialize)]
pub struct Fact {
    /// The stable identifier: `"plan"`, `"timezone"`.
    pub key: String,
    /// What is believed.
    pub value: String,
    /// Who or what it is about, when the store holds more than one.
    pub subject: Option<String>,
    /// Unix timestamp of the last write.
    #[schema(default = 0.0)]
    pub updated_at: f64,
}

impl Fact {
    /// A fact, its texts without the whitespace around them.
    #[must_use]
    pub fn new(key: &str, value: &str, subject: Option<&str>, updated_at: f64) -> Self {
        Self {
            key: strip(key).to_owned(),
            value: strip(value).to_owned(),
            subject: subject.map(|subject| strip(subject).to_owned()),
            updated_at,
        }
    }
}

/// A [`FactStore`] that could not answer. The cause is the
/// [`source`](std::error::Error::source), not the message.
#[derive(Debug)]
pub struct FactStoreError(BoxError);

impl FactStoreError {
    /// A failure caused by `source`.
    #[must_use]
    pub fn new(source: impl Into<BoxError>) -> Self {
        Self(source.into())
    }
}

impl fmt::Display for FactStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the fact store failed")
    }
}

impl std::error::Error for FactStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// What a [`FactStore`] method returns.
pub type FactFuture<'a, T> = BoxFuture<'a, Result<T, FactStoreError>>;

/// Where durable facts live: four operations, all keyed.
///
/// `subject` is whose fact it is. `None` is a namespace of its own, never
/// "everybody's".
pub trait FactStore: Send + Sync {
    /// The fact `key` of `subject`.
    fn get<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, Option<Fact>>;

    /// Write a fact, replacing the one there was.
    fn put<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        subject: Option<&'a str>,
    ) -> FactFuture<'a, Fact>;

    /// Delete a fact; whether there was one.
    fn forget<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, bool>;

    /// Every fact of `subject`, by key.
    fn all<'a>(&'a self, subject: Option<&'a str>) -> FactFuture<'a, Vec<Fact>>;
}

type Facts = BTreeMap<(Option<String>, String), Fact>;

/// A [`FactStore`] that forgets on restart: for tests and to get started.
#[derive(Default)]
pub struct InMemoryFactStore {
    facts: Mutex<Facts>,
}

impl fmt::Debug for InMemoryFactStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InMemoryFactStore")
            .field("facts", &self.locked().len())
            .finish()
    }
}

fn entry(key: &str, subject: Option<&str>) -> (Option<String>, String) {
    (subject.map(str::to_owned), key.to_owned())
}

impl InMemoryFactStore {
    fn locked(&self) -> MutexGuard<'_, Facts> {
        self.facts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn ready<'a, T: Send + 'a>(value: T) -> FactFuture<'a, T> {
    Box::pin(std::future::ready(Ok(value)))
}

impl FactStore for InMemoryFactStore {
    fn get<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, Option<Fact>> {
        ready(self.locked().get(&entry(key, subject)).cloned())
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        subject: Option<&'a str>,
    ) -> FactFuture<'a, Fact> {
        let fact: Fact = Fact::new(key, value, subject, unix_time());
        self.locked().insert(entry(key, subject), fact.clone());
        ready(fact)
    }

    fn forget<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, bool> {
        ready(self.locked().remove(&entry(key, subject)).is_some())
    }

    fn all<'a>(&'a self, subject: Option<&'a str>) -> FactFuture<'a, Vec<Fact>> {
        ready(
            self.locked()
                .iter()
                .filter(|((owner, _), _)| owner.as_deref() == subject)
                .map(|(_, fact)| fact.clone())
                .collect(),
        )
    }
}

fn argument(arguments: &Map<String, Value>, name: &str) -> String {
    let text: String = arguments.get(name).map(str_value).unwrap_or_default();
    strip(&text).to_owned()
}

fn key_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {"key": {"type": "string", "description": description}},
        "required": ["key"],
    })
}

fn no_parameters() -> Value {
    json!({"type": "object", "properties": {}})
}

fn write_note(
    arguments: &Map<String, Value>,
    context: &AgentContext,
) -> Result<String, AgentToolError> {
    let key: String = argument(arguments, "key");
    if key.is_empty() {
        return Err(AgentToolError::new("'key' is required"));
    }
    let answer: String = format!("Noted '{key}'.");
    let value: String = arguments.get("value").map(str_value).unwrap_or_default();
    context.with_state(|state| {
        let notes: &mut Value = state
            .entry(SCRATCH_KEY)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(notes) = notes {
            notes.insert(key, Value::String(value));
        }
    });
    Ok(answer)
}

fn read_note(
    arguments: &Map<String, Value>,
    context: &AgentContext,
) -> Result<String, AgentToolError> {
    let key: String = argument(arguments, "key");
    let mut notes: BTreeMap<String, String> = scratchpad(context);
    notes.remove(&key).ok_or_else(|| {
        AgentToolError::new(format!(
            "no note named {}; notes so far: {}",
            repr_str(&key),
            sorted_names(notes.keys().map(String::as_str))
        ))
    })
}

fn list_notes(context: &AgentContext) -> String {
    let notes: BTreeMap<String, String> = scratchpad(context);
    if notes.is_empty() {
        return "No notes yet.".to_owned();
    }
    sorted_names(notes.keys().map(String::as_str))
}

/// Three tools to park a finding for a later step of the same run:
/// `{prefix}_write`, `{prefix}_read` and `{prefix}_list`. Python's default
/// prefix is `"note"`.
///
/// The notes live in the [state](AgentContext::with_state) of the run,
/// which its delegations share, and end with it.
#[must_use]
pub fn scratchpad_tools(prefix: &str) -> Vec<AgentTool> {
    vec![
        AgentTool::new(
            format!("{prefix}_write"),
            "Save a short note under a name so a later step can use it \
             without working it out again.",
            json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "Name for the note."},
                    "value": {"type": "string", "description": "What to remember."},
                },
                "required": ["key", "value"],
            }),
            |arguments, context| {
                std::future::ready(write_note(&arguments, &context).map_err(ToolError::from))
            },
        ),
        AgentTool::new(
            format!("{prefix}_read"),
            "Read back a note saved earlier in this task.",
            key_schema("The note's name."),
            |arguments, context| {
                std::future::ready(read_note(&arguments, &context).map_err(ToolError::from))
            },
        ),
        AgentTool::new(
            format!("{prefix}_list"),
            "List the names of the notes saved so far.",
            no_parameters(),
            |_arguments, context| std::future::ready(Ok::<_, ToolError>(list_notes(&context))),
        ),
    ]
}

/// The notes taken during a run, by name.
#[must_use]
pub fn scratchpad(context: &AgentContext) -> BTreeMap<String, String> {
    context.with_state(|state| {
        state
            .get(SCRATCH_KEY)
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), str_value(value)))
            .collect()
    })
}

/// The keyword arguments of [`fact_tools`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactToolsOptions {
    /// Prefix of the tool names. Default `"fact"`.
    pub prefix: String,
    /// Include the delete tool. Turn it off when facts are curated
    /// elsewhere: a model that can delete what it disagrees with will.
    /// Default `true`.
    pub allow_forget: bool,
    /// The longest value the model may store, in characters: a fact comes
    /// back in every prompt of [`facts_prompt`]. Default `4000`.
    pub max_value_chars: usize,
}

impl Default for FactToolsOptions {
    fn default() -> Self {
        Self {
            prefix: "fact".to_owned(),
            allow_forget: true,
            max_value_chars: 4000,
        }
    }
}

/// The store and the subject the fact tools are bound to.
#[derive(Clone)]
struct Bound {
    store: Arc<dyn FactStore>,
    subject: Option<Arc<str>>,
    max_value_chars: usize,
}

impl Bound {
    async fn remember(&self, arguments: &Map<String, Value>) -> Result<String, ToolError> {
        let key: String = argument(arguments, "key");
        let value: String = argument(arguments, "value");
        if key.is_empty() || value.is_empty() {
            return Err(AgentToolError::new("'key' and 'value' are both required").into());
        }
        for (name, text, limit) in [
            ("key", &key, MAX_FACT_KEY_CHARS),
            ("value", &value, self.max_value_chars),
        ] {
            if text.chars().count() > limit {
                return Err(AgentToolError::new(format!(
                    "'{name}' cannot have more than {limit} characters"
                ))
                .into());
            }
        }
        self.store
            .put(&key, &value, self.subject.as_deref())
            .await?;
        Ok(format!("Remembered {}.", repr_str(&key)))
    }

    async fn recall(&self, arguments: &Map<String, Value>) -> Result<String, ToolError> {
        let key: String = argument(arguments, "key");
        if let Some(fact) = self.store.get(&key, self.subject.as_deref()).await? {
            return Ok(fact.value);
        }
        let known: Vec<String> = self
            .store
            .all(self.subject.as_deref())
            .await?
            .into_iter()
            .map(|fact| fact.key)
            .collect();
        let known: String = if known.is_empty() {
            "nothing".to_owned()
        } else {
            known.join(", ")
        };
        Err(AgentToolError::new(format!(
            "nothing remembered for {}; known: {known}",
            repr_str(&key)
        ))
        .into())
    }

    async fn list(&self) -> Result<String, ToolError> {
        let facts: Vec<Fact> = self.store.all(self.subject.as_deref()).await?;
        if facts.is_empty() {
            return Ok("Nothing remembered yet.".to_owned());
        }
        let lines: Vec<String> = facts
            .iter()
            .map(|fact| format!("{}: {}", fact.key, fact.value))
            .collect();
        Ok(lines.join("\n"))
    }

    async fn forget(&self, arguments: &Map<String, Value>) -> Result<String, ToolError> {
        let key: String = argument(arguments, "key");
        let shown: String = repr_str(&key);
        if self.store.forget(&key, self.subject.as_deref()).await? {
            Ok(format!("Forgot {shown}."))
        } else {
            Ok(format!("Nothing was stored for {shown}."))
        }
    }
}

/// Tools over the durable facts of `subject`: `{prefix}_remember`,
/// `{prefix}_recall`, `{prefix}_list` and `{prefix}_forget`.
///
/// `subject` is the user or the tenant, taken from the authenticated
/// request and never from the model: no argument of a tool names it.
/// `None` is one namespace shared by every run, which is wrong for anything
/// about a person.
///
/// ```
/// use std::sync::Arc;
/// use tempest_rust_sdk::agents::{
///     AgentTool, FactToolsOptions, InMemoryFactStore, fact_tools,
/// };
///
/// let tools: Vec<AgentTool> = fact_tools(
///     Arc::new(InMemoryFactStore::default()),
///     Some("user-42"),
///     FactToolsOptions::default(),
/// );
/// let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
/// assert_eq!(names, ["fact_remember", "fact_recall", "fact_list", "fact_forget"]);
/// ```
#[must_use]
pub fn fact_tools(
    store: Arc<dyn FactStore>,
    subject: Option<&str>,
    options: FactToolsOptions,
) -> Vec<AgentTool> {
    let FactToolsOptions {
        prefix,
        allow_forget,
        max_value_chars,
    } = options;
    let bound: Bound = Bound {
        store,
        subject: subject.map(Arc::from),
        max_value_chars,
    };
    let (remember, recall, list, forget) = (bound.clone(), bound.clone(), bound.clone(), bound);
    let mut tools: Vec<AgentTool> = vec![
        AgentTool::new(
            format!("{prefix}_remember"),
            "Remember something durably, across conversations. Use it \
             for stable truths like preferences or identifiers, not for \
             passing notes within this task.",
            json!({
                "type": "object",
                "properties": {
                    "key": {"type": "string", "description": "Short name."},
                    "value": {"type": "string", "description": "What is true."},
                },
                "required": ["key", "value"],
            }),
            move |arguments, _context| {
                let bound: Bound = remember.clone();
                async move { bound.remember(&arguments).await }
            },
        ),
        AgentTool::new(
            format!("{prefix}_recall"),
            "Look up something remembered earlier, by name.",
            key_schema("The fact's name."),
            move |arguments, _context| {
                let bound: Bound = recall.clone();
                async move { bound.recall(&arguments).await }
            },
        ),
        AgentTool::new(
            format!("{prefix}_list"),
            "List everything remembered durably.",
            no_parameters(),
            move |_arguments, _context| {
                let bound: Bound = list.clone();
                async move { bound.list().await }
            },
        ),
    ];
    if allow_forget {
        tools.push(AgentTool::new(
            format!("{prefix}_forget"),
            "Delete something remembered, when it is wrong.",
            key_schema("The fact's name."),
            move |arguments, _context| {
                let bound: Bound = forget.clone();
                async move { bound.forget(&arguments).await }
            },
        ));
    }
    tools
}

/// `text` on one line, so a stored value cannot open a section of its own
/// in the system prompt.
pub(super) fn one_line(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                character
            }
        })
        .collect()
}

fn block(heading: &str, lines: impl Iterator<Item = String>) -> String {
    let lines: Vec<String> = lines.map(|line| format!("- {}", one_line(&line))).collect();
    if lines.is_empty() {
        return String::new();
    }
    format!("\n\n{heading}:\n{}", lines.join("\n"))
}

/// The facts of `subject` as a block to append to a system prompt; empty
/// when there are none. Python's default heading is
/// `"What you already know"`.
///
/// Each fact takes one line. The model wrote them, from what people said to
/// it: they inform the prompt, they do not grant anything.
///
/// # Errors
///
/// When the store fails.
pub async fn facts_prompt(
    store: &dyn FactStore,
    subject: Option<&str>,
    heading: &str,
) -> Result<String, FactStoreError> {
    let facts: Vec<Fact> = store.all(subject).await?;
    Ok(block(
        heading,
        facts
            .iter()
            .map(|fact| format!("{}: {}", fact.key, fact.value)),
    ))
}

/// The semantic chat memory [`recall_prompt`] asks.
pub trait SupportsMemorySearch: Send + Sync {
    /// The text of the messages of `user_id` closest to `query`, best
    /// first, at most `top_k`.
    fn search<'a>(
        &'a self,
        user_id: &'a str,
        query: &'a str,
        top_k: usize,
    ) -> GenAiFuture<'a, Vec<String>>;
}

/// The search of `PgChatMemory` over every chat of `user_id`, with the
/// memory's own similarity floor. No other user's rows are read.
#[cfg(feature = "db")]
impl SupportsMemorySearch for PgChatMemory {
    fn search<'a>(
        &'a self,
        user_id: &'a str,
        query: &'a str,
        top_k: usize,
    ) -> GenAiFuture<'a, Vec<String>> {
        Box::pin(async move {
            let hits: Vec<MemoryHit> = Self::search(
                self,
                MemorySearch {
                    top_k: Some(top_k),
                    ..MemorySearch::new(user_id, query)
                },
            )
            .await?;
            Ok(hits.into_iter().map(|hit| hit.content).collect())
        })
    }
}

/// The keyword arguments of [`recall_prompt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecallPromptOptions {
    /// How many messages to include. Default `4`.
    pub top_k: usize,
    /// The heading of the block. Default
    /// `"Possibly relevant from earlier conversations"`.
    pub heading: String,
}

impl Default for RecallPromptOptions {
    fn default() -> Self {
        Self {
            top_k: 4,
            heading: "Possibly relevant from earlier conversations".to_owned(),
        }
    }
}

/// What past conversations of `user_id` may add to `query`, as a block to
/// append to a system prompt.
///
/// Recall is an extra: when the memory fails, the failure is logged and the
/// block is empty.
pub async fn recall_prompt(
    memory: &dyn SupportsMemorySearch,
    query: &str,
    user_id: &str,
    options: RecallPromptOptions,
) -> String {
    match memory.search(user_id, query, options.top_k).await {
        Ok(hits) => block(&options.heading, hits.into_iter()),
        Err(error) => {
            tracing::warn!("recall_prompt: memory search failed, continuing without recall");
            tracing::debug!(
                error = super::failure::mask_secrets(&error.to_string()),
                "what the memory search failed with"
            );
            String::new()
        }
    }
}
