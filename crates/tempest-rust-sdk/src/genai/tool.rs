//! A tool of a chat turn, and the error a tool fails with: Python's
//! `genai.Tool`.

use std::borrow::Cow;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::core::timing::short_type_name;
use crate::core::{BoxError, BoxFuture};

/// Any error of a tool, with the name of its type.
///
/// `?` converts every [`Error`](std::error::Error) into one, so a handler
/// needs no error type of its own. An agent shows the model the text of an
/// [`AgentToolError`](crate::agents::AgentToolError) and only the type name
/// of anything else; `Debug` shows the type name too, because the text of an
/// arbitrary error can carry a URL with its key.
///
/// ```
/// use tempest_rust_sdk::genai::ToolError;
///
/// fn parse(text: &str) -> Result<i64, ToolError> {
///     Ok(text.parse::<i64>()?)
/// }
///
/// let error: ToolError = parse("many").unwrap_err();
/// assert_eq!(error.kind(), "ParseIntError");
/// assert_eq!(error.message(), "invalid digit found in string");
/// ```
pub struct ToolError {
    kind: Cow<'static, str>,
    source: BoxError,
}

impl ToolError {
    /// An error of `kind` with a `message`, for a failure without a type.
    #[must_use]
    pub fn new(kind: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        let message: String = message.into();
        Self {
            kind: kind.into(),
            source: message.into(),
        }
    }

    /// The name of the error type: Python's `type(exc).__name__`.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The text of the error: Python's `str(exc)`. It may carry a secret.
    #[must_use]
    pub fn message(&self) -> String {
        self.source.to_string()
    }

    /// The original error, when it is an `E`.
    #[must_use]
    pub fn downcast_ref<E: std::error::Error + 'static>(&self) -> Option<&E> {
        self.source.downcast_ref::<E>()
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for ToolError {
    fn from(error: E) -> Self {
        Self {
            kind: Cow::Borrowed(short_type_name::<E>()),
            source: Box::new(error),
        }
    }
}

impl fmt::Debug for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolError")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

type Handler =
    Arc<dyn Fn(Map<String, Value>) -> BoxFuture<'static, Result<String, ToolError>> + Send + Sync>;

/// A function the model can call by name in a chat turn.
///
/// ```
/// use serde_json::{Map, Value, json};
/// use tempest_rust_sdk::genai::Tool;
///
/// let tool: Tool = Tool::new(
///     "clock",
///     "The time now.",
///     json!({"type": "object", "properties": {}}),
///     |_arguments: Map<String, Value>| async move { Ok("noon".to_owned()) },
/// );
/// assert_eq!(tool.to_spec()["function"]["name"], "clock");
/// ```
#[derive(Clone)]
pub struct Tool {
    /// The name the model calls.
    pub name: String,
    /// What it does, for the model to choose by.
    pub description: String,
    /// The JSON Schema of the arguments.
    pub parameters: Value,
    handler: Handler,
}

impl Tool {
    /// A tool running `handler` with the arguments of the call. What it
    /// returns is fed back to the model.
    #[must_use]
    pub fn new<F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        handler: F,
    ) -> Self
    where
        F: Fn(Map<String, Value>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<String, ToolError>> + Send + 'static,
    {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
            handler: Arc::new(move |arguments| Box::pin(handler(arguments))),
        }
    }

    /// The tool as `{"type": "function", "function": {...}}`, what
    /// [`chat_with_tools`](super::ToolCallingBackend::chat_with_tools)
    /// takes.
    #[must_use]
    pub fn to_spec(&self) -> Value {
        function_spec(&self.name, &self.description, &self.parameters)
    }

    /// Run the tool.
    ///
    /// # Errors
    ///
    /// What the handler failed with.
    pub async fn invoke(&self, arguments: Map<String, Value>) -> Result<String, ToolError> {
        (self.handler)(arguments).await
    }
}

impl fmt::Debug for Tool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Tool")
            .field("name", &self.name)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

/// A function specification in the `OpenAI` and Ollama shape.
pub(crate) fn function_spec(name: &str, description: &str, parameters: &Value) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": parameters,
        },
    })
}
