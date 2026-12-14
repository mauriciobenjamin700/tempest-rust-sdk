//! The task panel: Python's `task_panel`, `task_detail` and `task_cancel`
//! in `admin/_routes_tools.py`.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use minijinja::Value;
use minijinja::value::Serde;
use serde_json::{Value as Json, json};
use uuid::Uuid;

use super::surfaces::require_surface;
use super::{
    AdminError, AdminResult, AdminState, Incoming, Nav, Params, endpoint, none, param, redirect,
};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::session::AdminSession;
use crate::admin::site::AdminSurface;
use crate::admin::tasks::{
    AdminJob, CANCELLABLE_JOB_STATUSES, JobStatusEnum, ScheduledTask, TaskPanelService, TaskTrigger,
};
use crate::admin::value::AdminValue;
use crate::schemas::input::parse_input;
use crate::{Loc, ValidateError};

/// `str()` of an aware datetime, as Jinja prints it.
fn instant(value: chrono::DateTime<chrono::Utc>) -> Json {
    Json::from(AdminValue::DateTime(value).python_str())
}

/// A job row as the templates read it.
fn job_object(job: &AdminJob) -> Json {
    json!({
        "id": job.id.to_string(),
        "kind": job.kind,
        "status": job.status.as_str(),
        "stage": job.stage,
        "progress": job.progress,
        "attempts": job.attempts,
        "max_attempts": job.max_attempts,
        "created_at": instant(job.created_at),
        "started_at": job.started_at.map(instant),
        "finished_at": job.finished_at.map(instant),
        "result_id": job.result_id,
        "error": job.error,
    })
}

/// A trigger as the schedule table reads it.
fn trigger_object(trigger: &TaskTrigger) -> Json {
    json!({
        "cron": trigger.cron,
        "cron_offset_label": trigger.cron_offset_label(),
        "interval_seconds": trigger.interval_seconds,
        "run_at": trigger.run_at.map(instant),
    })
}

/// A registered task as the schedule table reads it.
fn task_object(task: &ScheduledTask) -> Json {
    json!({
        "name": task.name,
        "triggers": task.triggers.iter().map(trigger_object).collect::<Vec<Json>>(),
        "retry_on_error": task.retry_on_error,
        "max_retries": task.max_retries,
    })
}

/// The panel, the session and the principal of a task page; `403` when
/// the principal may not open the panel.
async fn open<B: AdminAuthBackend>(
    state: &AdminState<B>,
    session: &AdminSession,
) -> Result<(B::Principal, Nav, TaskPanelService), AdminError> {
    let (principal, nav) = state.resolve_principal(session).await?;
    require_surface(&nav, AdminSurface::Tasks)?;
    let panel: TaskPanelService = state.tasks.clone().ok_or(AdminError::Internal)?;
    Ok((principal, nav, panel))
}

/// The `job_id` path parameter as a UUID, else FastAPI's `422` item.
fn job_id(params: &Params) -> Result<Uuid, Vec<Json>> {
    let raw: &str = param(params, "job_id");
    parse_input::<Uuid>(&Json::from(raw), &[Loc::from("path"), Loc::from("job_id")]).map_err(
        |error| match error {
            ValidateError::Fields(items) => items
                .iter()
                .map(|item| serde_json::to_value(item).unwrap_or(Json::Null))
                .collect(),
            ValidateError::App(_) => Vec::new(),
        },
    )
}

/// `GET /tasks`: the declared schedule and the persisted runs.
async fn task_panel<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (principal, nav, panel) = open(&state, &session).await?;
    let status: String = incoming
        .query_param("status")
        .unwrap_or_default()
        .to_owned();
    let runs: Vec<AdminJob> = panel
        .recent_runs(Some(status.as_str()).filter(|value| !value.is_empty()))
        .await?;
    let statuses: Vec<Json> = JobStatusEnum::SORTED
        .iter()
        .map(|value| json!({"value": value.as_str()}))
        .collect();
    let mut context = state.user_context(&session, &principal);
    context.extend([
        ("shows_runs", Value::from(panel.shows_runs())),
        ("shows_schedule", Value::from(panel.shows_schedule())),
        (
            "runs",
            Value::from(Serde(runs.iter().map(job_object).collect::<Vec<Json>>())),
        ),
        (
            "schedule",
            Value::from(Serde(
                panel
                    .schedule()
                    .iter()
                    .map(task_object)
                    .collect::<Vec<Json>>(),
            )),
        ),
        ("status_filter", Value::from(status)),
        ("statuses", Value::from(Serde(statuses))),
        ("tasks_url", Value::from(format!("{}/tasks", state.prefix))),
    ]);
    state.render(&incoming, "tasks.html", context, StatusCode::OK, Some(&nav))
}

/// `GET /tasks/{job_id}`: one run, or a `404` page when it is gone.
async fn task_detail<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let job_id: Uuid = job_id(&params).map_err(AdminError::Validation)?;
    let (principal, nav, panel) = open(&state, &session).await?;
    let mut context = state.user_context(&session, &principal);
    context.insert("tasks_url", Value::from(format!("{}/tasks", state.prefix)));
    let Some(job) = panel.run(job_id).await? else {
        context.insert("job", none());
        return state.render(
            &incoming,
            "task_detail.html",
            context,
            StatusCode::NOT_FOUND,
            Some(&nav),
        );
    };
    context.extend([
        (
            "cancellable",
            Value::from(CANCELLABLE_JOB_STATUSES.contains(&job.status)),
        ),
        (
            "cancel_url",
            Value::from(format!("{}/tasks/{job_id}/cancel", state.prefix)),
        ),
        ("job", Value::from(Serde(job_object(&job)))),
    ]);
    state.render(
        &incoming,
        "task_detail.html",
        context,
        StatusCode::OK,
        Some(&nav),
    )
}

/// `POST /tasks/{job_id}/cancel`: ask the run to stop, then show it again.
async fn task_cancel<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let parsed: Result<Uuid, Vec<Json>> = job_id(&params);
    let csrf: Result<Vec<String>, AdminError> = incoming.require_form(&["csrf_token"]);
    let (job_id, csrf_token): (Uuid, String) = match (parsed, csrf) {
        (Ok(job_id), Ok(mut values)) => (job_id, values.remove(0)),
        (parsed, csrf) => {
            let mut items: Vec<Json> = parsed.err().unwrap_or_default();
            if let Err(AdminError::Validation(missing)) = csrf {
                items.extend(missing);
            }
            return Err(AdminError::Validation(items));
        }
    };
    let (_, _, panel) = open(&state, &session).await?;
    AdminState::<B>::check_csrf(&session, &csrf_token)?;
    panel.cancel(job_id).await?;
    Ok(redirect(&format!("{}/tasks/{job_id}", state.prefix)))
}

/// The task routes, mounted only when the router has a task panel.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    if state.tasks.is_none() {
        return Router::new();
    }
    Router::new()
        .route(
            &format!("{prefix}/tasks"),
            get(endpoint(state, task_panel::<B>)),
        )
        .route(
            &format!("{prefix}/tasks/{{job_id}}"),
            get(endpoint(state, task_detail::<B>)),
        )
        .route(
            &format!("{prefix}/tasks/{{job_id}}/cancel"),
            post(endpoint(state, task_cancel::<B>)),
        )
}
