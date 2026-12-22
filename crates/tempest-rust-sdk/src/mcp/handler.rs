//! What answers the protocol: Python's `AgentToolAdapter` and the part of
//! `FastMCP` around it.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use axum::http::request::Parts;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomRequest,
    CustomResult, ErrorCode, Implementation, InitializeResult, ListToolsResult,
    PaginatedRequestParams, ResourceContents, ServerCapabilities, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Map, Value};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tracing::Instrument;

use super::principal::{CURRENT_CALL, McpCall};
use super::seconds;
use super::server::{McpServer, McpTool, McpToolBody};
use crate::agents::{AgentArtifact, AgentContext, AgentTool, AgentToolError, ToolResult};
use crate::encoding::encode_base64_standard;
use crate::genai::ToolError;
use crate::python::{quote, repr_str};

/// A tool that failed, as the client reads it.
pub(super) struct Refusal(pub(super) String);

/// The server of one endpoint.
#[derive(Clone)]
pub(super) struct Handler(pub(super) Arc<McpServer>);

/// `create_order` as `Create Order`: `FastMCP`'s default title, Python's
/// `str.title`.
fn title_of(name: &str) -> String {
    let mut after_letter: bool = false;
    let mut title: String = String::with_capacity(name.len());
    for character in name.chars() {
        let character: char = if matches!(character, '_' | '-') {
            ' '
        } else {
            character
        };
        if after_letter {
            title.extend(character.to_lowercase());
        } else {
            title.extend(character.to_uppercase());
        }
        after_letter = character.is_alphabetic();
    }
    title
}

fn definition(tool: &McpTool) -> Tool {
    let mut listed: Tool = Tool::default();
    listed.name = Cow::Owned(tool.name.clone());
    listed.title = Some(title_of(&tool.name));
    listed.description = Some(Cow::Owned(tool.description.clone()));
    listed.input_schema = Arc::new(tool.input_schema.clone());
    listed.output_schema = tool.output_schema.clone().map(Arc::new);
    listed
}

fn artifact_content(artifact: &AgentArtifact) -> ContentBlock {
    let data: String = encode_base64_standard(&artifact.data);
    if artifact.media_type.starts_with("image/") {
        return ContentBlock::image(data, artifact.media_type.clone());
    }
    if artifact.media_type.starts_with("audio/") {
        return ContentBlock::audio(data, artifact.media_type.clone());
    }
    ContentBlock::resource(ResourceContents::BlobResourceContents {
        uri: format!("artifact:///{}", quote(&artifact.name, b"/")),
        mime_type: Some(artifact.media_type.clone()),
        blob: data,
        meta: None,
    })
}

fn result_content(result: &ToolResult) -> Vec<ContentBlock> {
    std::iter::once(ContentBlock::text(result.text.clone()))
        .chain(result.artifacts.iter().map(artifact_content))
        .collect()
}

/// The failure of an agent tool: its own words when it wrote them for the
/// model, its type otherwise.
fn refusal_of(name: &str, error: &ToolError) -> Refusal {
    if let Some(curated) = error.downcast_ref::<AgentToolError>() {
        return Refusal(curated.to_string());
    }
    let kind: &str = error.kind();
    tracing::warn!(tool = name, kind, "an MCP tool failed");
    Refusal(format!("tool failed: {kind}"))
}

async fn run_agent_tool(
    tool: AgentTool,
    timeout: Option<Duration>,
    arguments: Map<String, Value>,
) -> Result<CallToolResult, Refusal> {
    let mut context: AgentContext = AgentContext::default();
    context.goal = format!("MCP call to {}", tool.name);
    context.deadline = timeout.and_then(|limit| Instant::now().checked_add(limit));
    let result: Result<ToolResult, ToolError> = match timeout {
        None => tool.invoke(arguments, context).await,
        Some(limit) => tokio::time::timeout(limit, tool.invoke(arguments, context))
            .await
            .map_err(|_| timed_out(&tool.name, limit))?,
    };
    result
        .map(|result| CallToolResult::success(result_content(&result)))
        .map_err(|error| refusal_of(&tool.name, &error))
}

pub(super) fn timed_out(name: &str, limit: Duration) -> Refusal {
    Refusal(format!(
        "tool {} timed out after {}s",
        repr_str(name),
        seconds(limit)
    ))
}

async fn run(
    tool: Arc<McpTool>,
    arguments: Map<String, Value>,
    parts: Arc<Parts>,
) -> Result<CallToolResult, Refusal> {
    match &tool.body {
        McpToolBody::Agent {
            tool: source,
            timeout,
        } => run_agent_tool(source.clone(), *timeout, arguments).await,
        McpToolBody::Route(route) => route.call(&tool.name, arguments, &parts).await,
    }
}

impl Handler {
    /// Run a tool on a task of its own, stopped when the client goes away,
    /// so that one that panics answers as one that failed.
    async fn answer(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, Refusal> {
        let Some(tool) = self.0.tools.get(request.name.as_ref()) else {
            return Err(Refusal(format!(
                "Unknown tool: {}",
                repr_str(&request.name)
            )));
        };
        let parts: Arc<Parts> = Arc::new(
            context
                .extensions
                .get::<Parts>()
                .cloned()
                .unwrap_or_else(|| axum::http::Request::new(()).into_parts().0),
        );
        let call: McpCall = McpCall {
            parts: Arc::clone(&parts),
        };
        let mut running: JoinSet<Result<CallToolResult, Refusal>> = JoinSet::new();
        running.spawn(
            CURRENT_CALL
                .scope(
                    call,
                    run(
                        Arc::clone(tool),
                        request.arguments.unwrap_or_default(),
                        parts,
                    ),
                )
                .in_current_span(),
        );
        let finished = tokio::select! {
            finished = running.join_next() => finished,
            () = context.ct.cancelled() => None,
        };
        match finished {
            Some(Ok(result)) => result,
            Some(Err(_)) => {
                tracing::error!(tool = %request.name, "an MCP tool panicked");
                Err(Refusal("tool failed: panic".to_owned()))
            }
            None => Err(Refusal("the call was cancelled".to_owned())),
        }
    }
}

impl ServerHandler for Handler {
    fn get_info(&self) -> InitializeResult {
        let mut info: InitializeResult =
            InitializeResult::new(ServerCapabilities::builder().enable_tools().build());
        info.server_info = Implementation::new(self.0.name.clone(), self.0.version.clone());
        info.instructions.clone_from(&self.0.instructions);
        info
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.0.tools.get(name).map(|tool| definition(tool))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.0.tools.values().map(|tool| definition(tool)).collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let result: CallToolResult = self
            .answer(request, context)
            .await
            .unwrap_or_else(|Refusal(text)| CallToolResult::error(vec![ContentBlock::text(text)]));
        Ok(CallToolResponse::Complete(result))
    }

    async fn on_custom_request(
        &self,
        request: CustomRequest,
        _context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        Err(ErrorData::new(
            ErrorCode::METHOD_NOT_FOUND,
            "Method not found",
            Some(Value::String(request.method)),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::title_of;

    #[test]
    fn a_title_is_the_name_in_words() {
        assert_eq!(title_of("create_order"), "Create Order");
        assert_eq!(title_of("read-HTTPS_v2x"), "Read Https V2X");
    }
}
