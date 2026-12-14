//! The `create_handler` flow behind "+ New": Python's `handler_form` and
//! `run_create_handler`, with `inserts_in_scope` as a count.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use indexmap::IndexMap;
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::{Condition, DatabaseTransaction, TransactionTrait};

use super::{
    AdminError, AdminResult, AdminState, Incoming, Nav, actions, admin_object, fk, none, redirect,
};
use crate::admin::actions::{AdminActionContext, AdminActionResult, AdminCreateHandler};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::forms::{FormField, FormValues};
use crate::admin::schema_form::schema_form_fields;
use crate::admin::session::AdminSession;
use crate::admin::value::AdminValue;
use crate::exceptions::AppError;
use crate::schemas::link_headers::urlencode;

/// Who is creating, and through which handler.
pub(super) struct Creating<'a, B: AdminAuthBackend> {
    pub(super) incoming: &'a Incoming,
    pub(super) session: &'a AdminSession,
    pub(super) principal: &'a B::Principal,
    pub(super) nav: &'a Nav,
    pub(super) admin: &'a AdminModel,
    pub(super) handler: &'a AdminCreateHandler,
}

impl<'a, B: AdminAuthBackend> Creating<'a, B> {
    /// The create flow of `admin`, or `None` when it has no
    /// `create_handler` and the column form answers.
    pub(super) fn of(
        incoming: &'a Incoming,
        session: &'a AdminSession,
        principal: &'a B::Principal,
        nav: &'a Nav,
        admin: &'a AdminModel,
    ) -> Option<Self> {
        let handler: &AdminCreateHandler = admin.options.create_handler.as_ref()?;
        Some(Self {
            incoming,
            session,
            principal,
            nav,
            admin,
            handler,
        })
    }
}

/// A render of the handler's form.
pub(super) struct HandlerForm<'a> {
    pub(super) submitted: Option<&'a FormValues>,
    pub(super) errors: IndexMap<String, String>,
    pub(super) form_error: Option<String>,
    pub(super) status: StatusCode,
}

impl HandlerForm<'_> {
    /// The blank form.
    pub(super) fn blank() -> Self {
        Self {
            submitted: None,
            errors: IndexMap::new(),
            form_error: None,
            status: StatusCode::OK,
        }
    }
}

/// Python's `handler_form`: the schema's controls posting to `/new`, with
/// a fresh single-use nonce on every render.
pub(super) async fn render_form<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    creating: &Creating<'_, B>,
    form: HandlerForm<'_>,
) -> AdminResult {
    let admin: &AdminModel = creating.admin;
    let slug: String = admin.get_slug();
    let mut fields: Vec<FormField> = schema_form_fields(
        &creating.handler.input_fields(),
        &admin.options.autocomplete_fields,
        form.submitted,
        &form.errors,
    );
    if !admin.options.autocomplete_fields.is_empty() {
        fk::decorate_autocomplete_fields(state, admin, &mut fields, creating.principal).await?;
    }
    let form_error: Option<String> = form
        .form_error
        .or_else(|| form.errors.get("__all__").cloned());
    let mut context = state.user_context(creating.session, creating.principal);
    context.extend([
        ("admin", admin_object(admin)),
        ("mode", Value::from("create")),
        (
            "form_title",
            creating
                .handler
                .label
                .as_deref()
                .map_or_else(none, Value::from),
        ),
        ("form_fields", Value::from(Serde(&fields))),
        (
            "action_url",
            Value::from(format!("{}/m/{slug}/new", state.prefix)),
        ),
        (
            "back_url",
            Value::from(format!("{}/m/{slug}/", state.prefix)),
        ),
        ("form_error", form_error.map_or_else(none, Value::from)),
        ("submission_nonce", Value::from(state.token(32))),
    ]);
    state.render(
        creating.incoming,
        "form.html",
        context,
        form.status,
        Some(creating.nav),
    )
}

/// How many rows of `admin` inside `transaction` fall outside `scope`.
async fn outside(
    admin: &AdminModel,
    transaction: &DatabaseTransaction,
    scope: &Condition,
) -> Result<u64, AppError> {
    let total: u64 = admin.entity().count_in(transaction, None).await?;
    let inside: u64 = admin
        .entity()
        .count_in(transaction, Some(scope.clone()))
        .await?;
    Ok(total.saturating_sub(inside))
}

/// The field errors of a valid submission: the schema fields named like a
/// foreign-key column whose value the target's `row_scope` does not reach.
async fn scope_errors<B: AdminAuthBackend>(
    state: &AdminState<B>,
    creating: &Creating<'_, B>,
    form: &FormValues,
) -> Result<IndexMap<String, String>, AdminError> {
    let data: Vec<(String, AdminValue)> = creating
        .handler
        .input_fields()
        .iter()
        .filter_map(|field| {
            form.get(field.name)
                .filter(|raw| !raw.is_empty())
                .map(|raw| (field.name.to_owned(), AdminValue::Text(raw.clone())))
        })
        .collect();
    fk::fk_scope_errors(state, creating.admin, creating.principal, &data, None).await
}

/// Python's `run_create_handler`: validate (an invalid submission keeps
/// its nonce), consume the nonce, run the handler in a transaction, then
/// show the secrets once or go back to the list with the flash.
///
/// With a `row_scope`, the rows of the model outside it are counted before
/// and after the handler in the same transaction: more after is a row the
/// operator may not reach, rolled back with `error.out_of_scope`.
pub(super) async fn submit<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    creating: &Creating<'_, B>,
) -> AdminResult {
    let form: FormValues = creating.incoming.form_values();
    let schema = creating.handler.schema_handler();
    let mut errors: IndexMap<String, String> = IndexMap::new();
    let data = match schema.parse(&form) {
        Err(error) => return Ok(error.into_response()),
        Ok(Err(found)) => {
            errors = found;
            None
        }
        Ok(Ok(data)) => {
            errors.extend(scope_errors(state, creating, &form).await?);
            errors.is_empty().then_some(data)
        }
    };
    let Some(data) = data else {
        let page = HandlerForm {
            submitted: Some(&form),
            errors,
            form_error: None,
            status: StatusCode::BAD_REQUEST,
        };
        return render_form(state, creating, page).await;
    };
    let slug: String = creating.admin.get_slug();
    let Some(nonce) = creating
        .incoming
        .form_field("submission_nonce")
        .filter(|nonce| !nonce.is_empty())
    else {
        return Err(AdminError::http(
            StatusCode::BAD_REQUEST,
            "missing submission nonce",
        ));
    };
    if !state
        .revocations
        .consume_nonce(creating.session, nonce)
        .await
    {
        return Ok(actions::already_processed(state, &slug));
    }
    let refused = |message: String| HandlerForm {
        submitted: Some(&form),
        errors: IndexMap::new(),
        form_error: Some(message),
        status: StatusCode::BAD_REQUEST,
    };
    let txn: Arc<DatabaseTransaction> = Arc::new(state.db.begin().await.map_err(AppError::from)?);
    let scope: Option<Condition> = state.scope_for(creating.principal, creating.admin);
    let before: Option<u64> = match &scope {
        Some(scope) => Some(outside(creating.admin, &txn, scope).await?),
        None => None,
    };
    let context: AdminActionContext = AdminActionContext {
        ids: Vec::new(),
        txn: Arc::clone(&txn),
        principal_id: creating.session.principal_id.clone(),
        now: state.now(),
        uuid_factory: Arc::clone(&state.uuid_factory),
    };
    let outcome = schema.call(data, context).await;
    let escaped: bool = match (&scope, before, &outcome) {
        (Some(scope), Some(before), Ok(_)) => outside(creating.admin, &txn, scope).await? > before,
        _ => false,
    };
    let Ok(txn) = Arc::try_unwrap(txn) else {
        tracing::error!(model = %slug, "admin create handler kept its transaction");
        return Err(AdminError::Internal);
    };
    let result: Option<AdminActionResult> = match outcome {
        Err(error) => {
            let _ = txn.rollback().await;
            return render_form(state, creating, refused(error.message)).await;
        }
        Ok(_) if escaped => {
            let _ = txn.rollback().await;
            return render_form(state, creating, refused(state.text("error.out_of_scope"))).await;
        }
        Ok(result) => {
            txn.commit().await.map_err(AppError::from)?;
            result
        }
    };
    answer(state, creating, result).await
}

/// What a committed handler answers: its secrets once, or the list with
/// its flash.
async fn answer<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    creating: &Creating<'_, B>,
    result: Option<AdminActionResult>,
) -> AdminResult {
    let slug: String = creating.admin.get_slug();
    match result {
        Some(result) if !result.secrets.is_empty() => {
            actions::secrets_page(
                state,
                creating.incoming,
                creating.session,
                creating.principal,
                creating.admin,
                &result,
                true,
            )
            .await
        }
        Some(result) => {
            let query: String = urlencode(&[
                ("flash".to_owned(), result.message),
                ("flash_cat".to_owned(), result.category),
            ]);
            Ok(redirect(&format!("{}/m/{slug}/?{query}", state.prefix)))
        }
        None => Ok(redirect(&format!("{}/m/{slug}/", state.prefix))),
    }
}
