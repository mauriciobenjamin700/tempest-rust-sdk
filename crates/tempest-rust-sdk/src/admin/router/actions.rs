//! The custom-action branch of the bulk route: Python's
//! `bulk_action` for `custom:<name>`, `call_custom_action`,
//! `secrets_response` and `already_processed`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::header::{CACHE_CONTROL, PRAGMA, REFERRER_POLICY};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::{Condition, DatabaseTransaction, TransactionTrait};
use serde_json::json;

use super::m2m::{ids_condition, parse_id};
use super::{AdminError, AdminResult, AdminState, Incoming, admin_object, redirect};
use crate::admin::actions::{AdminAction, AdminActionContext, AdminActionResult};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::session::AdminSession;
use crate::admin::value::AdminValue;
use crate::schemas::link_headers::urlencode;

/// The bulk-action menu entries of the custom actions `principal` may run:
/// `(value, label, confirm)` as Python's `_bulk_actions` writes them.
pub(super) fn menu_entries<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    admin: &AdminModel,
) -> Vec<serde_json::Value> {
    admin
        .options
        .actions
        .iter()
        .filter(|action| state.allows_custom_action(principal, admin, action))
        .map(|action| {
            let confirm: String = if action.dangerous {
                crate::admin::i18n::admin_text(
                    state.locale(),
                    "list.bulk_confirm_dangerous",
                    &[("label", action.label.clone())],
                )
            } else {
                state.text("list.bulk_confirm")
            };
            json!([format!("custom:{}", action.name), action.label, confirm])
        })
        .collect()
}

/// The custom action a `custom:<name>` value names, after Python's checks:
/// an unknown name is `400` (once `Edit` passes), a denied one `403`.
pub(super) fn resolve<'a, B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    admin: &'a AdminModel,
    name: &str,
) -> Result<&'a AdminAction, AdminError> {
    let Some(action) = admin.get_action(name) else {
        state.require_access(principal, admin, crate::admin::AdminPermission::Edit)?;
        return Err(AdminError::http(StatusCode::BAD_REQUEST, "unknown action"));
    };
    if !state.allows_custom_action(principal, admin, action) {
        return Err(AdminError::http(StatusCode::FORBIDDEN, "forbidden"));
    }
    Ok(action)
}

/// The selected ids that are keys of `admin`'s `id` type and that the
/// principal's scope reaches, in the order they were posted.
pub(super) async fn reachable_ids<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    raw_ids: &[String],
    scope: Option<Condition>,
) -> Result<Vec<AdminValue>, AdminError> {
    let ids: Vec<AdminValue> = raw_ids
        .iter()
        .filter_map(|raw| parse_id(admin, raw))
        .collect();
    let Some(scope) = scope.filter(|_| !ids.is_empty()) else {
        return Ok(ids);
    };
    let condition: Condition = Condition::all().add(ids_condition(admin, &ids)).add(scope);
    let limit: u64 = u64::try_from(ids.len()).unwrap_or(u64::MAX);
    let reachable: Vec<String> = admin
        .entity()
        .list(&state.db, Some(condition), limit)
        .await?
        .iter()
        .filter_map(|row| row.get("id").map(AdminValue::python_str))
        .collect();
    Ok(ids
        .into_iter()
        .filter(|id| reachable.contains(&id.python_str()))
        .collect())
}

/// Python's `already_processed`: back to the list with a warning.
pub(super) fn already_processed<B: AdminAuthBackend>(
    state: &AdminState<B>,
    slug: &str,
) -> Response {
    let query: String = urlencode(&[
        ("flash".to_owned(), state.text("flash.already_submitted")),
        ("flash_cat".to_owned(), "warning".to_owned()),
    ]);
    redirect(&format!("{}/m/{slug}/?{query}", state.prefix))
}

/// The selection a custom action runs on.
pub(super) struct Run<'a> {
    pub(super) admin: &'a AdminModel,
    pub(super) action: &'a AdminAction,
    pub(super) ids: Vec<AdminValue>,
}

/// Run `run.action`: consume the form's nonce, call the handler inside a
/// transaction committed on `Ok` and rolled back on `Err`, then flash the
/// message or show the secrets once.
pub(super) async fn run<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    incoming: &Incoming,
    session: &AdminSession,
    principal: &B::Principal,
    run: Run<'_>,
) -> AdminResult {
    let slug: String = run.admin.get_slug();
    let nonce: Option<&str> = incoming.form_field("submission_nonce");
    if let Some(nonce) = nonce
        && !state.revocations.consume_nonce(session, nonce).await
    {
        return Ok(already_processed(state, &slug));
    }
    let txn: Arc<DatabaseTransaction> = Arc::new(state.db.begin().await.map_err(|error| {
        tracing::error!(%error, "admin action could not open a transaction");
        AdminError::Internal
    })?);
    let context: AdminActionContext = AdminActionContext {
        ids: run.ids,
        txn: Arc::clone(&txn),
        principal_id: session.principal_id.clone(),
        now: state.now(),
    };
    let outcome = run.action.call(context).await;
    let Ok(txn) = Arc::try_unwrap(txn) else {
        tracing::error!(action = %run.action.name, "admin action kept its transaction");
        return Err(AdminError::Internal);
    };
    let result: Option<AdminActionResult> = match outcome {
        Ok(result) => {
            txn.commit().await.map_err(|error| {
                tracing::error!(%error, "admin action commit failed");
                AdminError::Internal
            })?;
            result
        }
        Err(error) => {
            let _ = txn.rollback().await;
            return Ok(error.into_response());
        }
    };
    let mut target: String = format!("{}/m/{slug}/", state.prefix);
    match result {
        Some(result) if !result.secrets.is_empty() => {
            return secrets_page(
                state,
                incoming,
                session,
                principal,
                run.admin,
                &result,
                nonce.is_some(),
            )
            .await;
        }
        Some(result) => {
            target.push('?');
            target.push_str(&urlencode(&[
                ("flash".to_owned(), result.message),
                ("flash_cat".to_owned(), result.category),
            ]));
        }
        None => {}
    }
    Ok(redirect(&target))
}

/// Python's `secrets_response`: the message and each secret once, never
/// stored by a cache and never sent on as a `Referer`.
async fn secrets_page<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    incoming: &Incoming,
    session: &AdminSession,
    principal: &B::Principal,
    admin: &AdminModel,
    result: &AdminActionResult,
    reload_safe: bool,
) -> AdminResult {
    let (_, nav) = state.resolve_principal(session).await?;
    let secrets: Vec<BTreeMap<&str, String>> = result
        .secrets
        .iter()
        .map(|secret| {
            BTreeMap::from([
                ("label", secret.label.clone()),
                ("value", secret.value.clone()),
            ])
        })
        .collect();
    let mut context = state.user_context(session, principal);
    context.extend([
        ("admin", admin_object(admin)),
        (
            "result",
            Value::from(Serde(json!({
                "message": result.message,
                "category": result.category,
                "secrets": secrets,
            }))),
        ),
        ("reload_safe", Value::from(reload_safe)),
        (
            "back_url",
            Value::from(format!("{}/m/{}/", state.prefix, admin.get_slug())),
        ),
    ]);
    let mut response: Response = state.render(
        incoming,
        "action_secrets.html",
        context,
        StatusCode::OK,
        Some(&nav),
    )?;
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    Ok(response)
}
