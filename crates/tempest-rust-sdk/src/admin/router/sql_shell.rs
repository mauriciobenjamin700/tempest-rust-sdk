//! The SQL console page: Python's `sql_console`, `sql_console_run` and
//! `_sql_context` in `_routes_tools.py`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use minijinja::Value;

use super::surfaces::require_surface;
use super::{AdminError, AdminResult, AdminState, Context, Incoming, Nav, Params, endpoint, none};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::session::AdminSession;
use crate::admin::site::AdminSurface;
use crate::admin::sql_shell::{SqlResult, SqlShellError, SqlShellService};

/// The console the routes were mounted for.
fn shell<B: AdminAuthBackend>(state: &AdminState<B>) -> Result<&SqlShellService, AdminError> {
    state.sql_shell.as_ref().ok_or(AdminError::Internal)
}

/// Python's `_sql_context`: the chrome plus the active policy, shown so
/// the operator knows the limits before typing.
fn context<B: AdminAuthBackend>(
    state: &AdminState<B>,
    shell: &SqlShellService,
    session: &AdminSession,
    principal: &B::Principal,
) -> Context {
    let policy = &shell.policy;
    let mut capabilities: Vec<&str> = policy
        .capabilities
        .iter()
        .map(|capability| capability.as_str())
        .collect();
    capabilities.sort_unstable();
    let mut context: Context = state.user_context(session, principal);
    context.extend([
        ("capabilities", Value::from(capabilities)),
        (
            "allowed_tables",
            Value::from(policy.allowed_tables.iter().cloned().collect::<Vec<_>>()),
        ),
        (
            "denied_tables",
            Value::from(policy.denied_tables.iter().cloned().collect::<Vec<_>>()),
        ),
        ("max_rows", Value::from(policy.max_rows)),
        ("read_only", Value::from(policy.read_only())),
        ("principal_label", Value::from(session.principal_id.clone())),
    ]);
    context
}

/// The `result` of the template: Python's `SqlResult` as the page reads
/// it, each cell as `str()` prints it.
fn result_object(result: &SqlResult) -> Value {
    let rows: Vec<Value> = result
        .rows
        .iter()
        .map(|row| {
            Value::from(
                row.iter()
                    .map(|cell| cell.python_str().map_or_else(none, Value::from))
                    .collect::<Vec<Value>>(),
            )
        })
        .collect();
    Value::from(BTreeMap::from([
        ("capability", Value::from(result.capability.as_str())),
        ("row_count", Value::from(result.row_count)),
        ("seconds", Value::from(result.seconds)),
        ("truncated", Value::from(result.truncated)),
        ("columns", Value::from(result.columns.clone())),
        ("rows", Value::from(rows)),
    ]))
}

/// The principal and sidebar of a session allowed the console.
async fn console_principal<B: AdminAuthBackend>(
    state: &AdminState<B>,
    session: &AdminSession,
) -> Result<(B::Principal, Nav), AdminError> {
    let (principal, nav) = state.resolve_principal(session).await?;
    require_surface(&nav, AdminSurface::Sql)?;
    Ok((principal, nav))
}

async fn sql_console<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (principal, nav) = console_principal(&state, &session).await?;
    let context: Context = context(&state, shell(&state)?, &session, &principal);
    state.render(
        &incoming,
        "sql_shell.html",
        context,
        StatusCode::OK,
        Some(&nav),
    )
}

/// Python's `sql_console_run`: a refusal and a database error render
/// apart, since "you may not do that" and "your SQL is wrong" send the
/// operator to different fixes.
async fn sql_console_run<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let csrf_token: String = incoming.require_form(&["csrf_token"])?.remove(0);
    let sql: String = incoming.form_field("sql").unwrap_or_default().to_owned();
    let (principal, nav) = console_principal(&state, &session).await?;
    AdminState::<B>::check_csrf(&session, &csrf_token)?;
    let shell: &SqlShellService = shell(&state)?;
    let mut context: Context = context(&state, shell, &session, &principal);
    context.insert("submitted", Value::from(sql.clone()));
    match shell.execute(&sql, &session.principal_id).await {
        Ok(result) => {
            context.insert("result", result_object(&result));
        }
        Err(error) => {
            let kind: &str = match error {
                SqlShellError::Denied(_) => "sql.error.denied",
                SqlShellError::Failed(_) => "sql.error.failed",
            };
            context.insert("error_kind", Value::from(state.text(kind)));
            context.insert("error", Value::from(error.to_string()));
        }
    }
    state.render(
        &incoming,
        "sql_shell.html",
        context,
        StatusCode::OK,
        Some(&nav),
    )
}

/// The console routes.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/sql"),
        get(endpoint(state, sql_console::<B>)).post(endpoint(state, sql_console_run::<B>)),
    )
}
