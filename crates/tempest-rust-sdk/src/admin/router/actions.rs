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

use indexmap::IndexMap;

use super::fk;
use super::m2m::{ids_condition, parse_id};
use super::{AdminError, AdminResult, AdminState, Incoming, admin_object, none, redirect};
use crate::admin::actions::{ActionInput, AdminAction, AdminActionContext, AdminActionResult};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::forms::{FormField, FormValues};
use crate::admin::i18n::admin_plural;
use crate::admin::schema_form::schema_form_fields;
use crate::admin::session::AdminSession;
use crate::admin::value::AdminValue;
use crate::schemas::link_headers::urlencode;

/// The hidden marker an input form posts: Python's `_ACTION_INPUT_FIELD`.
const ACTION_INPUT_FIELD: &str = "action_input";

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
    /// The reachable ids as the list posted them, carried by the input
    /// form.
    pub(super) raw_ids: Vec<String>,
}

/// The posted ids whose value `ids` holds, in the order they were posted.
pub(super) fn reached_raw(
    admin: &AdminModel,
    posted: Vec<String>,
    ids: &[AdminValue],
) -> Vec<String> {
    let reached: Vec<String> = ids.iter().map(AdminValue::python_str).collect();
    posted
        .into_iter()
        .filter(|raw| {
            parse_id(admin, raw).is_some_and(|value| reached.contains(&value.python_str()))
        })
        .collect()
}

/// A re-render of an action's input form.
struct InputForm<'a> {
    submitted: Option<&'a FormValues>,
    errors: IndexMap<String, String>,
    form_error: Option<String>,
    status: StatusCode,
}

/// Python's `_custom_action_form`: the input form of an action declared
/// with a schema, posting back to the bulk route with the action, the
/// selection and the `action_input` marker, plus a fresh nonce.
async fn input_form<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    incoming: &Incoming,
    session: &AdminSession,
    principal: &B::Principal,
    run: &Run<'_>,
    form: InputForm<'_>,
) -> AdminResult {
    let (_, nav) = state.resolve_principal(session).await?;
    let admin: &AdminModel = run.admin;
    let slug: String = admin.get_slug();
    let mut fields: Vec<FormField> = schema_form_fields(
        &run.action.input_fields().unwrap_or_default(),
        &admin.options.autocomplete_fields,
        form.submitted,
        &form.errors,
    );
    if !admin.options.autocomplete_fields.is_empty() {
        fk::decorate_autocomplete_fields(state, admin, &mut fields, principal).await?;
    }
    let mut hidden: Vec<(String, String)> = vec![
        ("action".to_owned(), format!("custom:{}", run.action.name)),
        (ACTION_INPUT_FIELD.to_owned(), "1".to_owned()),
    ];
    hidden.extend(
        run.raw_ids
            .iter()
            .map(|raw| ("ids".to_owned(), raw.clone())),
    );
    let form_error: Option<String> = form
        .form_error
        .or_else(|| form.errors.get("__all__").cloned());
    let mut context = state.user_context(session, principal);
    context.extend([
        ("admin", admin_object(admin)),
        ("mode", Value::from("action")),
        ("form_title", Value::from(run.action.label.as_str())),
        (
            "form_intro",
            Value::from(admin_plural(
                state.locale(),
                "action.rows_selected",
                i64::try_from(run.raw_ids.len()).unwrap_or(i64::MAX),
                &[],
            )),
        ),
        ("form_fields", Value::from(Serde(&fields))),
        ("hidden_inputs", Value::from(Serde(&hidden))),
        ("submit_label", Value::from(run.action.label.as_str())),
        (
            "action_url",
            Value::from(format!("{}/m/{slug}/bulk", state.prefix)),
        ),
        (
            "back_url",
            Value::from(format!("{}/m/{slug}/", state.prefix)),
        ),
        ("form_error", form_error.map_or_else(none, Value::from)),
        ("submission_nonce", Value::from(state.token(32))),
    ]);
    state.render(incoming, "form.html", context, form.status, Some(&nav))
}

/// The validated input of an action declared with a schema: `Ok(None)`
/// for one without, `Err` with the answer while there is none (the form,
/// or the form again with its errors). A valid submission still needs a
/// nonce.
async fn take_input<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    incoming: &Incoming,
    session: &AdminSession,
    principal: &B::Principal,
    run: &Run<'_>,
    submitted: &FormValues,
) -> Result<Result<Option<ActionInput>, Response>, AdminError> {
    let mut form = InputForm {
        submitted: None,
        errors: IndexMap::new(),
        form_error: None,
        status: StatusCode::OK,
    };
    let data: ActionInput = match run.action.parse_input(submitted) {
        None => return Ok(Ok(None)),
        Some(_) if incoming.form_field(ACTION_INPUT_FIELD) != Some("1") => {
            return input_form(state, incoming, session, principal, run, form)
                .await
                .map(Err);
        }
        Some(Ok(Ok(data))) => data,
        Some(Ok(Err(errors))) => {
            form.submitted = Some(submitted);
            form.errors = errors;
            form.status = StatusCode::BAD_REQUEST;
            return input_form(state, incoming, session, principal, run, form)
                .await
                .map(Err);
        }
        Some(Err(error)) => return Ok(Err(error.into_response())),
    };
    if incoming
        .form_field("submission_nonce")
        .is_none_or(str::is_empty)
    {
        return Err(AdminError::http(
            StatusCode::BAD_REQUEST,
            "missing submission nonce",
        ));
    }
    Ok(Ok(Some(data)))
}

/// Run `run.action`: for one declared with a schema, answer its input form
/// until a valid submission comes; consume the form's nonce, call the
/// handler inside a transaction committed on `Ok` and rolled back on
/// `Err`, then flash the message or show the secrets once.
pub(super) async fn run<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    incoming: &Incoming,
    session: &AdminSession,
    principal: &B::Principal,
    run: Run<'_>,
) -> AdminResult {
    let slug: String = run.admin.get_slug();
    let submitted: FormValues = incoming.form_values();
    let input: Option<ActionInput> =
        match take_input(state, incoming, session, principal, &run, &submitted).await? {
            Ok(input) => input,
            Err(answer) => return Ok(answer),
        };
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
        ids: run.ids.clone(),
        txn: Arc::clone(&txn),
        principal_id: session.principal_id.clone(),
        now: state.now(),
        uuid_factory: Arc::clone(&state.uuid_factory),
    };
    let with_input: bool = input.is_some();
    let outcome = run.action.call(input, context).await;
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
            if with_input {
                let form = InputForm {
                    submitted: Some(&submitted),
                    errors: IndexMap::new(),
                    form_error: Some(error.message),
                    status: StatusCode::BAD_REQUEST,
                };
                return input_form(state, incoming, session, principal, &run, form).await;
            }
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
pub(super) async fn secrets_page<B: AdminAuthBackend>(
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
