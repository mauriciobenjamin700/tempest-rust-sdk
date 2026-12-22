//! Tools declared by a struct of arguments: Python's `agents.typed`.
//!
//! Python reads the arguments model off the handler's annotation. Here the
//! handler's first parameter *is* the struct, so the schema the model sees
//! and the value the code receives cannot disagree, and a handler with the
//! wrong shape does not compile.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::schemas::ToolResult;
use super::tools::{AgentContext, AgentTool, AgentToolError};
use crate::genai::ToolError;
use crate::schemas::input::Schema;
use crate::schemas::{Loc, ValidateError};

const REF_PREFIX: &str = "#/$defs/";

/// Inlines the `$defs` of a schema, remembering the ones that refer back to
/// themselves.
struct Inliner {
    definitions: Map<String, Value>,
    kept: BTreeSet<String>,
}

impl Inliner {
    fn node(&mut self, node: &Value, expanding: &BTreeSet<String>) -> Value {
        match node {
            Value::Object(object) => Value::Object(self.object(object, expanding)),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| self.node(item, expanding))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn object(
        &mut self,
        node: &Map<String, Value>,
        expanding: &BTreeSet<String>,
    ) -> Map<String, Value> {
        let target: Option<String> = node
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|reference| reference.strip_prefix(REF_PREFIX))
            .map(str::to_owned);
        let mut merged: Map<String, Value> = Map::new();
        if let Some(target) = target {
            match self.definitions.get(&target).cloned() {
                Some(Value::Object(definition)) if !expanding.contains(&target) => {
                    let mut inside: BTreeSet<String> = expanding.clone();
                    inside.insert(target);
                    merged = self.object(&definition, &inside);
                }
                _ => {
                    merged.insert(
                        "$ref".to_owned(),
                        Value::from(format!("{REF_PREFIX}{target}")),
                    );
                    self.kept.insert(target);
                }
            }
        }
        for (key, value) in node {
            if key != "$ref" {
                let value: Value = self.node(value, expanding);
                merged.insert(key.clone(), value);
            }
        }
        merged
    }

    /// The definitions still referred to, each expanded once.
    fn kept_definitions(&mut self) -> Map<String, Value> {
        let mut found: BTreeMap<String, Value> = BTreeMap::new();
        loop {
            let pending: Option<(String, Map<String, Value>)> = self
                .kept
                .iter()
                .filter(|name| !found.contains_key(*name))
                .find_map(|name| {
                    let definition: &Map<String, Value> =
                        self.definitions.get(name)?.as_object()?;
                    Some((name.clone(), definition.clone()))
                });
            let Some((name, definition)) = pending else {
                return found.into_iter().collect();
            };
            let inlined: Map<String, Value> =
                self.object(&definition, &BTreeSet::from([name.clone()]));
            found.insert(name, Value::Object(inlined));
        }
    }
}

/// The JSON Schema a model sees for `T`: `T::model_json_schema()` with the
/// nested structs written in place, because small models follow a flat
/// schema better.
///
/// A struct that refers to itself keeps its `$ref` and its entry under
/// `$defs`.
///
/// ```
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::agents::schema_of;
///
/// #[derive(Schema)]
/// struct Search {
///     #[schema(description = "What to look for.")]
///     query: String,
/// }
///
/// assert_eq!(schema_of::<Search>()["properties"]["query"]["type"], "string");
/// ```
#[must_use]
pub fn schema_of<T: Schema>() -> Value {
    let Value::Object(mut root) = T::model_json_schema() else {
        return Value::Object(Map::new());
    };
    let definitions: Map<String, Value> = match root.shift_remove("$defs") {
        Some(Value::Object(definitions)) => definitions,
        _ => Map::new(),
    };
    let mut inliner: Inliner = Inliner {
        definitions,
        kept: BTreeSet::new(),
    };
    let mut schema: Map<String, Value> = inliner.object(&root, &BTreeSet::new());
    let kept: Map<String, Value> = inliner.kept_definitions();
    if !kept.is_empty() {
        schema.insert("$defs".to_owned(), Value::Object(kept));
    }
    schema.shift_remove("title");
    schema
        .entry("type")
        .or_insert_with(|| Value::from("object"));
    Value::Object(schema)
}

/// A validation error in one line a model can act on: `field: message`,
/// joined by `; `.
pub(super) fn explain(error: &ValidateError) -> String {
    match error {
        ValidateError::Fields(items) => items
            .iter()
            .map(|item| {
                let path: Vec<String> = item
                    .loc
                    .iter()
                    .map(|step| match step {
                        Loc::Key(key) => key.clone(),
                        Loc::Index(index) => index.to_string(),
                    })
                    .collect();
                let location: String = if path.is_empty() {
                    "(root)".to_owned()
                } else {
                    path.join(".")
                };
                format!("{location}: {}", item.msg)
            })
            .collect::<Vec<String>>()
            .join("; "),
        ValidateError::App(error) => format!("(root): {}", error.message),
    }
}

/// A tool whose arguments are a struct deriving
/// [`Schema`](macro@crate::Schema): Python's `@tool` and `typed_tool`.
///
/// The struct gives the schema the model reads and checks what the model
/// sends, bounds included. Arguments that do not fit go back to the model
/// as `invalid arguments for <name>: <field>: <what is wrong>`, and
/// `handler` does not run.
///
/// ```
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::agents::{AgentContext, AgentTool, typed_tool};
///
/// #[derive(Schema)]
/// struct SearchArgs {
///     #[schema(description = "What to search for.")]
///     query: String,
///     #[schema(default = 5, ge = 1, le = 50)]
///     limit: i64,
/// }
///
/// let search: AgentTool = typed_tool(
///     "search",
///     "Search the knowledge base.",
///     |args: SearchArgs, _context: AgentContext| async move {
///         Ok(format!("{} results for {}", args.limit, args.query))
///     },
/// );
/// assert_eq!(search.parameters["properties"]["limit"]["maximum"], 50);
/// ```
#[must_use]
pub fn typed_tool<T, F, Fut, R>(
    name: impl Into<String>,
    description: impl Into<String>,
    handler: F,
) -> AgentTool
where
    T: Schema + Send + 'static,
    F: Fn(T, AgentContext) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R, ToolError>> + Send + 'static,
    R: Into<ToolResult> + 'static,
{
    let name: String = name.into();
    let tool_name: Arc<str> = Arc::from(name.as_str());
    let handler: Arc<F> = Arc::new(handler);
    AgentTool::new(
        name,
        description,
        schema_of::<T>(),
        move |arguments, context| {
            let handler: Arc<F> = Arc::clone(&handler);
            let tool_name: Arc<str> = Arc::clone(&tool_name);
            async move {
                let running: Fut = match T::model_validate(&Value::Object(arguments)) {
                    Ok(parsed) => handler(parsed, context),
                    Err(error) => {
                        return Err(AgentToolError::new(format!(
                            "invalid arguments for {tool_name}: {}",
                            explain(&error)
                        ))
                        .into());
                    }
                };
                running.await
            }
        },
    )
}
