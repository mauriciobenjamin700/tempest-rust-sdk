//! [`make_agent_router`]: one agent over HTTP, Python's `agents.router`.

use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, Path, State};
use axum::http::header::{
    CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Serialize;
use serde_json::{Value, json};

use super::agent::{Agent, AgentEvent, AgentStream};
use super::schemas::{AgentArtifact, AgentRun, AgentStep, StopReasonEnum};
use super::storage::InMemoryAgentRunSink;
use super::tools::AgentContext;
use crate::Schema;
use crate::api::{ValidJson, ValidQuery};
use crate::core::BoxFuture;
use crate::exceptions::AppError;
use crate::python::repr_str;
use crate::sse::{ServerSentEvent, SseData, SseResponseOptions, sse_response};

/// Resolves the id of the caller, a user or a tenant: Python's `owner`
/// dependency. An `Err` is answered as is.
pub type AgentOwner =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<String, AppError>> + Send + Sync>;

/// Builds the agent of one request: Python's agent dependency.
pub type AgentFactory =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Agent, AppError>> + Send + Sync>;

/// The agent a router serves.
#[derive(Clone)]
pub enum AgentSource {
    /// The same agent on every request.
    Fixed(Agent),
    /// One built per request, for a prompt or tools that depend on the
    /// caller. It must write to the `run_store` of the router for its runs
    /// to show up there.
    PerRequest(AgentFactory),
}

impl fmt::Debug for AgentSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixed(agent) => formatter.debug_tuple("Fixed").field(&agent.name()).finish(),
            Self::PerRequest(_) => formatter.debug_tuple("PerRequest").finish(),
        }
    }
}

impl From<Agent> for AgentSource {
    fn from(agent: Agent) -> Self {
        Self::Fixed(agent)
    }
}

impl From<AgentFactory> for AgentSource {
    fn from(factory: AgentFactory) -> Self {
        Self::PerRequest(factory)
    }
}

/// The body of `POST {prefix}/run` and `POST {prefix}/run/stream`.
#[derive(Debug, Clone, PartialEq, Eq, Schema, Serialize)]
pub struct AgentRunRequestSchema {
    /// What the agent should accomplish.
    pub goal: String,
}

/// An artifact without its bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentArtifactSchema {
    /// The name, used to fetch it.
    pub name: String,
    /// The media type.
    pub media_type: String,
    /// How large it is.
    pub size_bytes: usize,
    /// What it is.
    pub description: Option<String>,
}

impl From<&AgentArtifact> for AgentArtifactSchema {
    fn from(artifact: &AgentArtifact) -> Self {
        Self {
            name: artifact.name.clone(),
            media_type: artifact.media_type.clone(),
            size_bytes: artifact.size_bytes(),
            description: artifact.description.clone(),
        }
    }
}

/// An [`AgentRun`] with the metadata of its artifacts in place of their
/// bytes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentRunResponseSchema {
    /// The id of the run, which the artifact URL uses.
    pub run_id: String,
    /// What was asked.
    pub goal: String,
    /// The answer.
    pub output: String,
    /// Why the run ended.
    pub stop_reason: StopReasonEnum,
    /// Whether the model finished on its own terms.
    pub succeeded: bool,
    /// How long it took.
    pub seconds: f64,
    /// The name of the agent.
    pub agent: String,
    /// The trace.
    pub steps: Vec<AgentStep>,
    /// What it produced.
    pub artifacts: Vec<AgentArtifactSchema>,
}

impl From<AgentRun> for AgentRunResponseSchema {
    fn from(run: AgentRun) -> Self {
        Self {
            succeeded: run.succeeded(),
            artifacts: run.artifacts.iter().map(Into::into).collect(),
            run_id: run.run_id,
            goal: run.goal,
            output: run.output,
            stop_reason: run.stop_reason,
            seconds: run.seconds,
            agent: run.agent,
            steps: run.steps,
        }
    }
}

/// The keyword arguments of [`make_agent_router`].
///
/// Python's `tags` and `docs_locale` document the routes in OpenAPI; the
/// Rust router is not documented there yet.
#[derive(Clone)]
pub struct AgentRouterOptions {
    /// The sink the agent writes to. Without it the history and artifact
    /// routes do not exist.
    pub run_store: Option<Arc<InMemoryAgentRunSink>>,
    /// Who is calling. Every run is tagged with the answer, and the history
    /// and the artifacts of a run are its owner's only. Without it every
    /// caller sees every kept run: only for a router a single person can
    /// reach.
    pub owner: Option<AgentOwner>,
    /// URL prefix. Default `"/api/agent"`.
    pub prefix: String,
}

impl Default for AgentRouterOptions {
    fn default() -> Self {
        Self {
            run_store: None,
            owner: None,
            prefix: "/api/agent".to_owned(),
        }
    }
}

impl fmt::Debug for AgentRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentRouterOptions")
            .field("run_store", &self.run_store)
            .field("owner", &self.owner.is_some())
            .field("prefix", &self.prefix)
            .finish()
    }
}

/// The query of `GET {prefix}/runs`.
#[derive(Schema)]
struct RunsQuery {
    #[schema(default = 20, ge = 1)]
    limit: i64,
}

struct RouterState {
    agent: AgentSource,
    owner: Option<AgentOwner>,
}

/// Who calls, before anything of the request is validated.
struct Caller(Option<String>);

impl FromRequestParts<Arc<RouterState>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<RouterState>,
    ) -> Result<Self, Self::Rejection> {
        match &state.owner {
            None => Ok(Self(None)),
            Some(owner) => owner(parts)
                .await
                .map(|principal| Self(Some(principal)))
                .map_err(IntoResponse::into_response),
        }
    }
}

/// The agent of the request.
struct Serving(Agent);

impl FromRequestParts<Arc<RouterState>> for Serving {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<RouterState>,
    ) -> Result<Self, Self::Rejection> {
        match &state.agent {
            AgentSource::Fixed(agent) => Ok(Self(agent.clone())),
            AgentSource::PerRequest(factory) => factory(parts)
                .await
                .map(Self)
                .map_err(IntoResponse::into_response),
        }
    }
}

fn context_of(owner: Option<String>) -> AgentContext {
    let mut context: AgentContext = AgentContext::default();
    context.owner = owner;
    context
}

/// `POST {prefix}/run`.
async fn run_agent(
    Caller(principal): Caller,
    Serving(agent): Serving,
    ValidJson(body): ValidJson<AgentRunRequestSchema>,
) -> Response {
    let run: AgentRun = agent.run(&body.goal, context_of(principal)).await;
    axum::Json(AgentRunResponseSchema::from(run)).into_response()
}

fn frame(event: &str, data: Value) -> Bytes {
    let mut frame: ServerSentEvent = ServerSentEvent::new(SseData::Json(data));
    frame.event = Some(event.to_owned());
    Bytes::from(frame.encode())
}

fn frame_of(event: AgentEvent) -> Bytes {
    match event {
        AgentEvent::Step(step) => frame("step", serde_json::to_value(step).unwrap_or(Value::Null)),
        AgentEvent::Finished(run) => frame("done", json!({"run_id": run.run_id})),
    }
}

/// `POST {prefix}/run/stream`. A client that goes away drops the body,
/// which drops the run.
async fn stream_agent(
    Caller(principal): Caller,
    Serving(agent): Serving,
    ValidJson(body): ValidJson<AgentRunRequestSchema>,
) -> Response {
    let events: AgentStream = agent.stream(&body.goal, context_of(principal));
    let body: Body = Body::from_stream(futures_util::stream::unfold(
        events,
        |mut events| async move {
            let event: AgentEvent = events.next().await?;
            Some((Ok::<Bytes, Infallible>(frame_of(event)), events))
        },
    ));
    sse_response(body, SseResponseOptions::default())
}

/// The history routes' own state: the store, and whether runs have owners.
struct HistoryState {
    router: Arc<RouterState>,
    store: Arc<InMemoryAgentRunSink>,
}

impl FromRequestParts<Arc<HistoryState>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<HistoryState>,
    ) -> Result<Self, Self::Rejection> {
        <Self as FromRequestParts<Arc<RouterState>>>::from_request_parts(parts, &state.router).await
    }
}

/// `GET {prefix}/runs`.
async fn list_runs(
    State(state): State<Arc<HistoryState>>,
    Caller(principal): Caller,
    ValidQuery(query): ValidQuery<RunsQuery>,
) -> Response {
    let limit: Option<usize> = Some(usize::try_from(query.limit).unwrap_or(usize::MAX));
    let runs: Vec<AgentRun> = if state.router.owner.is_some() {
        state.store.recent_of(principal.as_deref(), limit)
    } else {
        state.store.recent(limit)
    };
    let runs: Vec<AgentRunResponseSchema> = runs.into_iter().map(Into::into).collect();
    axum::Json(runs).into_response()
}

fn not_found(detail: &str) -> Response {
    (StatusCode::NOT_FOUND, axum::Json(json!({"detail": detail}))).into_response()
}

/// Whether a browser shows this type without running anything in it.
fn is_inert(media_type: &str) -> bool {
    let essence: String = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    essence.starts_with("audio/")
        || essence.starts_with("video/")
        || matches!(
            essence.as_str(),
            "image/png"
                | "image/jpeg"
                | "image/gif"
                | "image/webp"
                | "image/avif"
                | "text/plain"
                | "application/json"
        )
}

/// The bytes under the media type the tool gave them, which a model may
/// have chosen: never sniffed, and a type that can carry a script is a
/// sandboxed download, because the page would run on the API's origin.
fn download(artifact: AgentArtifact) -> Response {
    let charset: &str = if artifact.media_type.starts_with("text/")
        && !artifact.media_type.to_lowercase().contains("charset=")
    {
        "; charset=utf-8"
    } else {
        ""
    };
    let content_type: HeaderValue =
        HeaderValue::try_from(format!("{}{charset}", artifact.media_type))
            .unwrap_or(HeaderValue::from_static("application/octet-stream"));
    let inert: bool = is_inert(&artifact.media_type);
    let mut response: Response = artifact.data.into_response();
    let headers: &mut HeaderMap = response.headers_mut();
    headers.insert(CONTENT_TYPE, content_type);
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !inert {
        headers.insert(CONTENT_DISPOSITION, HeaderValue::from_static("attachment"));
        headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox"));
    }
    response
}

/// `GET {prefix}/runs/{run_id}/artifacts/{name}`. A run of somebody else
/// answers as one that does not exist.
async fn get_artifact(
    State(state): State<Arc<HistoryState>>,
    Caller(principal): Caller,
    Path((run_id, name)): Path<(String, String)>,
) -> Response {
    let visible = |run: &AgentRun| state.router.owner.is_none() || run.owner == principal;
    let Some(run) = state.store.get(&run_id).filter(visible) else {
        return not_found(&format!("no kept run with id {}", repr_str(&run_id)));
    };
    match run.artifact(&name) {
        Some(artifact) => download(artifact.clone()),
        None => not_found(&format!(
            "run {} has no artifact named {}",
            repr_str(&run_id),
            repr_str(&name)
        )),
    }
}

/// Build the router of one agent.
///
/// - `POST {prefix}/run`: run to the end and answer the
///   [`AgentRunResponseSchema`].
/// - `POST {prefix}/run/stream`: one `step` event per step and a closing
///   `done` event with the `run_id`.
/// - `GET {prefix}/runs?limit=20`: the kept runs of the caller, newest
///   first (with a `run_store`).
/// - `GET {prefix}/runs/{run_id}/artifacts/{name}`: an artifact of a kept
///   run (with a `run_store`). The name may have a `/`, as the ones of a
///   delegated agent do.
///
/// Running an agent spends money: put authentication and a rate limit in
/// front of the router.
pub fn make_agent_router<S>(agent: impl Into<AgentSource>, options: AgentRouterOptions) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let AgentRouterOptions {
        run_store,
        owner,
        prefix,
    } = options;
    let prefix: &str = prefix.trim_end_matches('/');
    let state: Arc<RouterState> = Arc::new(RouterState {
        agent: agent.into(),
        owner,
    });
    let router: Router<S> = Router::new()
        .route(&format!("{prefix}/run"), post(run_agent))
        .route(&format!("{prefix}/run/stream"), post(stream_agent))
        .with_state(Arc::clone(&state));
    let Some(store) = run_store else {
        return router;
    };
    let history: Arc<HistoryState> = Arc::new(HistoryState {
        router: state,
        store,
    });
    router.merge(
        Router::new()
            .route(&format!("{prefix}/runs"), get(list_runs))
            .route(
                &format!("{prefix}/runs/{{run_id}}/artifacts/{{*name}}"),
                get(get_artifact),
            )
            .with_state(history),
    )
}
