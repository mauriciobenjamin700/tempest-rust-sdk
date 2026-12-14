//! The "log in as" routes: the port of
//! `tempest_fastapi_sdk.admin._routes_impersonation`.

use std::sync::Arc;

use axum::Router;
use axum::http::header::{CACHE_CONTROL, REFERRER_POLICY};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use minijinja::Value;
use sea_orm::{DatabaseTransaction, TransactionTrait};
use serde_json::{Map, Value as Json};

use super::actions::already_processed;
use super::records::find_record;
use super::{
    AdminError, AdminResult, AdminState, Context, Incoming, Nav, Params, admin_object, endpoint,
    none, param, redirect,
};
use crate::admin::audit::AdminAuditRecord;
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::AdminRow;
use crate::admin::forms::fk_label;
use crate::admin::impersonation::{
    ADMIN_IMPERSONATION_EVENT, ADMIN_IMPERSONATION_FAILED_EVENT, AdminImpersonateHandler,
    AdminImpersonation,
};
use crate::admin::session::AdminSession;
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;
use crate::db::AuditActionEnum;
use crate::exceptions::AppError;

/// Python's `impersonation_refused`: the row is an admin account, or its
/// `id` names one.
async fn refused<B: AdminAuthBackend>(
    state: &AdminState<B>,
    row: &AdminRow,
) -> Result<bool, AdminError> {
    if state.backend.is_admin_account(row) {
        return Ok(true);
    }
    match row.get("id").filter(|id| !id.is_none()) {
        None => Ok(false),
        Some(id) => Ok(state
            .backend
            .is_admin_identity(&state.db, &id.python_str())
            .await?),
    }
}

/// Python's `may_impersonate`: whether the detail page offers "log in as".
pub(super) async fn may_impersonate<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    admin: &AdminModel,
    row: &AdminRow,
) -> Result<bool, AdminError> {
    if !state.impersonate.contains_key(&admin.get_slug())
        || !state.allows(principal, admin, AdminPermission::Impersonate)
    {
        return Ok(false);
    }
    Ok(!refused(state, row).await?)
}

/// What one impersonation request resolved: the admin, the principal and
/// the row inside its scope.
struct Target<'a, B: AdminAuthBackend> {
    admin: &'a AdminModel,
    handler: &'a AdminImpersonateHandler<B::Principal>,
    principal: B::Principal,
    nav: Nav,
    row: AdminRow,
}

/// Python's `_require_admin` plus `_impersonation_target`: the admin with
/// a handler, `Impersonate` granted, and the row inside the scope.
async fn target<'a, B: AdminAuthBackend>(
    state: &'a AdminState<B>,
    session: &AdminSession,
    params: &Params,
) -> Result<Target<'a, B>, AdminError> {
    let slug: &str = param(params, "slug");
    let handler: Option<&AdminImpersonateHandler<B::Principal>> = state.impersonate.get(slug);
    let admin: &AdminModel = state.require_admin(slug, |_| handler.is_some())?;
    let handler: &AdminImpersonateHandler<B::Principal> =
        handler.ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "not found"))?;
    let (principal, nav) = state.resolve_principal(session).await?;
    state.require_access(&principal, admin, AdminPermission::Impersonate)?;
    let row: AdminRow = find_record(state, admin, &principal, param(params, "identity")).await?;
    Ok(Target {
        admin,
        handler,
        principal,
        nav,
        row,
    })
}

/// Python's `_impersonation_audit_entry`, committed on its own: the
/// attempt (`admin.impersonate`) before the handler runs, or the failure
/// (`admin.impersonate.failed`, with `reason`) after. Nothing without an
/// `audit_model`.
async fn record_event<B: AdminAuthBackend>(
    state: &AdminState<B>,
    target: &Target<'_, B>,
    entity_id: &str,
    event: &str,
    reason: Option<&str>,
) -> Result<(), AppError> {
    let Some(log) = &target.admin.options.audit_model else {
        return Ok(());
    };
    let mut context: Map<String, Json> = Map::new();
    context.insert("event".to_owned(), Json::from(event));
    context.insert(
        "operator".to_owned(),
        Json::from(state.backend.display_name(&target.principal)),
    );
    if let Some(reason) = reason {
        context.insert("reason".to_owned(), Json::from(reason));
    }
    let record = AdminAuditRecord {
        id: (state.uuid_factory)(),
        at: state.now(),
        entity: target.admin.entity().model_name().to_owned(),
        entity_id: entity_id.to_owned(),
        action: AuditActionEnum::Event,
        changes: Json::Object(Map::new()),
        actor: Some(state.backend.principal_id(&target.principal)),
        context: Some(context),
    };
    let transaction: DatabaseTransaction = state.db.begin().await?;
    log.record(&transaction, record).await?;
    transaction.commit().await?;
    Ok(())
}

/// The failure entry, logged rather than raised when it cannot be
/// written: Python's `_record_failure`.
async fn record_failure<B: AdminAuthBackend>(
    state: &AdminState<B>,
    target: &Target<'_, B>,
    entity_id: &str,
    reason: &str,
) {
    if let Err(error) = record_event(
        state,
        target,
        entity_id,
        ADMIN_IMPERSONATION_FAILED_EVENT,
        Some(reason),
    )
    .await
    {
        tracing::error!(
            error = %error.message,
            model = %target.admin.get_slug(),
            target = %entity_id,
            "admin could not record the failed impersonation"
        );
    }
}

/// How the confirmation page is drawn.
struct PageState {
    refused: bool,
    form_error: Option<String>,
    status: StatusCode,
}

/// Python's `_impersonate_page`.
fn page<B: AdminAuthBackend>(
    state: &AdminState<B>,
    incoming: &Incoming,
    session: &AdminSession,
    target: &Target<'_, B>,
    identity: &str,
    shown: PageState,
) -> AdminResult {
    let slug: String = target.admin.get_slug();
    let prefix: &str = &state.prefix;
    let mut context: Context = state.user_context(session, &target.principal);
    context.extend([
        ("admin", admin_object(target.admin)),
        ("identity", Value::from(identity)),
        (
            "target_label",
            Value::from(fk_label(target.admin, &target.row)),
        ),
        ("refused", Value::from(shown.refused)),
        (
            "form_error",
            shown.form_error.map_or_else(none, Value::from),
        ),
        (
            "action_url",
            Value::from(format!("{prefix}/m/{slug}/{identity}/impersonate")),
        ),
        (
            "back_url",
            Value::from(format!("{prefix}/m/{slug}/{identity}")),
        ),
        (
            "submission_nonce",
            if shown.refused {
                none()
            } else {
                Value::from(state.token(32))
            },
        ),
    ]);
    let mut response: Response = state.render(
        incoming,
        "impersonate.html",
        context,
        shown.status,
        Some(&target.nav),
    )?;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn impersonate_form<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let target: Target<'_, B> = target(&state, &session, &params).await?;
    let refused: bool = refused(&state, &target.row).await?;
    let status: StatusCode = if refused {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::OK
    };
    page(
        &state,
        &incoming,
        &session,
        &target,
        param(&params, "identity"),
        PageState {
            refused,
            form_error: None,
            status,
        },
    )
}

async fn impersonate_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let fields: Vec<String> = incoming.require_form(&["csrf_token", "submission_nonce"])?;
    let identity: &str = param(&params, "identity");
    let target: Target<'_, B> = target(&state, &session, &params).await?;
    AdminState::<B>::check_csrf(&session, &fields[0])?;
    if refused(&state, &target.row).await? {
        return page(
            &state,
            &incoming,
            &session,
            &target,
            identity,
            PageState {
                refused: true,
                form_error: None,
                status: StatusCode::FORBIDDEN,
            },
        );
    }
    let slug: String = target.admin.get_slug();
    if !state.revocations.consume_nonce(&session, &fields[1]).await {
        return Ok(already_processed(&state, &slug));
    }
    let operator_id: String = state.backend.principal_id(&target.principal);
    let target_id: String = target
        .row
        .get("id")
        .map_or_else(|| identity.to_owned(), AdminValue::python_str);
    record_event(&state, &target, &target_id, ADMIN_IMPERSONATION_EVENT, None).await?;
    let outcome = (target.handler)(AdminImpersonation {
        operator: target.principal.clone(),
        operator_id: operator_id.clone(),
        account: target.row.clone(),
    })
    .await;
    match outcome {
        Err(error) => {
            tracing::warn!(
                operator = %operator_id,
                model = %slug,
                target = %target_id,
                reason = %error.message,
                "admin impersonation refused by the handler"
            );
            record_failure(&state, &target, &target_id, &error.message).await;
            page(
                &state,
                &incoming,
                &session,
                &target,
                identity,
                PageState {
                    refused: false,
                    form_error: Some(error.message),
                    status: StatusCode::BAD_REQUEST,
                },
            )
        }
        Ok(url) if url.is_empty() => {
            tracing::error!(
                model = %slug,
                "admin impersonate handler must return the redirect URL as a non-empty str"
            );
            record_failure(&state, &target, &target_id, "TypeError").await;
            Err(AdminError::Internal)
        }
        Ok(url) => {
            tracing::info!(operator = %operator_id, model = %slug, target = %target_id, "admin impersonated");
            let mut response: Response = redirect(&url);
            let headers = response.headers_mut();
            headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
            Ok(response)
        }
    }
}

/// The confirmation page and its submit.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/m/{{slug}}/{{identity}}/impersonate"),
        get(endpoint(state, impersonate_form::<B>)).post(endpoint(state, impersonate_submit::<B>)),
    )
}
