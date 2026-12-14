//! Foreign-key select options, autocomplete search and target `row_scope`
//! validation: the port of `router.py`'s `_fk_scope_errors`,
//! `_resolve_fk_options`, `_fk_filter_options`, `_form_fields`,
//! `_decorate_autocomplete_fields` and `autocomplete`.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use indexmap::IndexMap;
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::Condition;

use super::pages::all_of;
use super::{AdminError, AdminResult, AdminState, Context, Incoming, Params, endpoint, param};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::{AdminRow, identity_value};
use crate::admin::forms::{FormField, FormValues, build_form_fields, fk_fields, fk_label};
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;
use crate::python::strip;

/// Most rows a foreign-key `<select>` or list filter loads: Python's
/// `FK_OPTION_CAP`.
pub const FK_OPTION_CAP: u64 = 1000;

/// Most rows an autocomplete search returns: Python's
/// `_AUTOCOMPLETE_LIMIT`.
pub const ADMIN_AUTOCOMPLETE_LIMIT: u64 = 20;

/// `(id, label)` pairs for every visible row of `referenced` up to
/// [`FK_OPTION_CAP`].
async fn target_options<B: AdminAuthBackend>(
    state: &AdminState<B>,
    referenced: &AdminModel,
    principal: &B::Principal,
) -> Result<Vec<(String, String)>, AdminError> {
    let scope: Option<Condition> = state.scope_for(principal, referenced);
    let rows: Vec<AdminRow> = referenced
        .entity()
        .list(&state.db, scope, FK_OPTION_CAP)
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let id: String = row
                .get("id")
                .map_or_else(String::new, AdminValue::python_str);
            (id, fk_label(referenced, row))
        })
        .collect())
}

/// Select options for every editable FK column whose target is registered
/// and viewable by `principal`, skipping `autocomplete_fields`: Python's
/// `_resolve_fk_options`.
pub(super) async fn resolve_fk_options<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
) -> Result<IndexMap<String, Vec<(String, String)>>, AdminError> {
    let mut options: IndexMap<String, Vec<(String, String)>> = IndexMap::new();
    for (field_name, table) in fk_fields(admin) {
        if admin
            .options
            .autocomplete_fields
            .iter()
            .any(|field| field == &field_name)
        {
            continue;
        }
        let Some(referenced) = state.site.get(&table) else {
            continue;
        };
        if !state.allows(principal, referenced, AdminPermission::View) {
            continue;
        }
        options.insert(
            field_name,
            target_options(state, referenced, principal).await?,
        );
    }
    Ok(options)
}

/// Select options for a foreign-key column in `list_filter`: Python's
/// `_fk_filter_options`.
pub(super) async fn fk_filter_options<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    field: &str,
    principal: &B::Principal,
) -> Result<Vec<(String, String)>, AdminError> {
    let Some(table) = admin
        .column(field)
        .and_then(|column| column.foreign_key.as_ref())
        .map(|fk| fk.table.as_str())
    else {
        return Ok(Vec::new());
    };
    let Some(referenced) = state.site.get(table) else {
        return Ok(Vec::new());
    };
    if !state.allows(principal, referenced, AdminPermission::View) {
        return Ok(Vec::new());
    }
    target_options(state, referenced, principal).await
}

/// Fill `autocomplete_url` and `display_label` on autocomplete widgets:
/// Python's `_decorate_autocomplete_fields`.
pub(super) async fn decorate_autocomplete_fields<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    fields: &mut [FormField],
    principal: &B::Principal,
) -> Result<(), AdminError> {
    let tables: IndexMap<String, String> = fk_fields(admin);
    let slug: String = admin.get_slug();
    for form_field in fields {
        if form_field.widget != "autocomplete" {
            continue;
        }
        form_field.autocomplete_url = Some(format!(
            "{}/m/{slug}/autocomplete/{}",
            state.prefix, form_field.name
        ));
        let Some(referenced) = tables
            .get(&form_field.name)
            .and_then(|table| state.site.get(table))
        else {
            continue;
        };
        if form_field.value.is_empty()
            || !state.allows(principal, referenced, AdminPermission::View)
        {
            continue;
        }
        let current: Option<AdminRow> = referenced
            .entity()
            .find(
                &state.db,
                &referenced.options.identity_field,
                identity_value(&form_field.value),
                state.scope_for(principal, referenced),
            )
            .await?;
        if let Some(row) = current {
            form_field.display_label = fk_label(referenced, &row);
        }
    }
    Ok(())
}

/// Which form [`form_fields`] draws: the create form, or one row's edit
/// form with the columns it edits.
#[derive(Clone, Copy)]
pub(super) enum FormKind<'a> {
    Create,
    Edit(&'a [String]),
}

/// Resolve FK options, build form fields, preserve out-of-scope selected
/// values and decorate autocomplete widgets: Python's `_form_fields`.
pub(super) async fn form_fields<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    instance: Option<&AdminRow>,
    submitted: Option<&FormValues>,
    errors: &IndexMap<String, String>,
    kind: FormKind<'_>,
) -> Result<Vec<FormField>, AdminError> {
    let (creating, only): (bool, Option<&[String]>) = match kind {
        FormKind::Create => (true, None),
        FormKind::Edit(editable) => (false, Some(editable)),
    };
    let fk_options: IndexMap<String, Vec<(String, String)>> =
        resolve_fk_options(state, admin, principal).await?;
    let mut fields: Vec<FormField> = build_form_fields(
        admin,
        instance,
        submitted,
        errors,
        &fk_options,
        creating,
        only,
    );
    for form_field in &mut fields {
        if let Some(options) = fk_options.get(&form_field.name)
            && !form_field.value.is_empty()
            && !options.iter().any(|(value, _)| value == &form_field.value)
        {
            form_field
                .options
                .push((form_field.value.clone(), form_field.value.clone()));
        }
    }
    if !admin.options.autocomplete_fields.is_empty() {
        decorate_autocomplete_fields(state, admin, &mut fields, principal).await?;
    }
    Ok(fields)
}

/// Refuse foreign-key values pointing outside a scoped target admin:
/// Python's `_fk_scope_errors`.
pub(super) async fn fk_scope_errors<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    data: &[(String, AdminValue)],
    current: Option<&AdminRow>,
) -> Result<IndexMap<String, String>, AdminError> {
    let mut errors: IndexMap<String, String> = IndexMap::new();
    for (field_name, table) in fk_fields(admin) {
        let Some((_, value)) = data.iter().find(|(name, _)| name == &field_name) else {
            continue;
        };
        if value.is_none() {
            continue;
        }
        if current.and_then(|row| row.get(&field_name)) == Some(value) {
            continue;
        }
        let Some(referenced) = state.site.get(&table) else {
            continue;
        };
        let Some(scope) = state.scope_for(principal, referenced) else {
            continue;
        };
        let Some(target) = admin
            .column(&field_name)
            .and_then(|column| column.foreign_key.as_ref())
            .map(|fk| fk.column.as_str())
        else {
            continue;
        };
        let lookup: AdminValue = match value {
            AdminValue::Text(raw) => identity_value(raw),
            other => other.clone(),
        };
        let found: Option<AdminRow> = referenced
            .entity()
            .find(&state.db, target, lookup, Some(scope))
            .await?;
        if found.is_none() {
            errors.insert(field_name, state.text("form.error.fk_missing"));
        }
    }
    Ok(errors)
}

async fn autocomplete<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let field: &str = param(&params, "field");
    let admin: &AdminModel = state.known_admin(slug)?;
    let (principal, _) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::View)?;
    if !admin
        .options
        .autocomplete_fields
        .iter()
        .any(|name| name == field)
    {
        return Err(AdminError::http(
            StatusCode::NOT_FOUND,
            "field is not an autocomplete field",
        ));
    }
    let referenced: Option<&AdminModel> = fk_fields(admin)
        .get(field)
        .and_then(|table| state.site.get(table));
    if let Some(target) = referenced {
        state.require_access(&principal, target, AdminPermission::View)?;
    }
    let mut results: Vec<(String, String)> = Vec::new();
    if let Some(target) = referenced {
        let term: &str = strip(incoming.query_param("q").unwrap_or_default());
        let search: Option<Condition> = target
            .entity()
            .autocomplete_condition(term, &target.options.search_fields);
        let condition: Option<Condition> = all_of(search, state.scope_for(&principal, target));
        let rows: Vec<AdminRow> = target
            .entity()
            .list(&state.db, condition, ADMIN_AUTOCOMPLETE_LIMIT)
            .await?;
        results = rows
            .iter()
            .map(|row| {
                let id: String = row
                    .get("id")
                    .map_or_else(String::new, AdminValue::python_str);
                (id, fk_label(target, row))
            })
            .collect();
    }
    let mut context: Context = Context::new();
    context.insert("results", Value::from(Serde(results)));
    state.render(
        &incoming,
        "autocomplete.html",
        context,
        StatusCode::OK,
        None,
    )
}

/// The autocomplete route.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/m/{{slug}}/autocomplete/{{field}}"),
        get(endpoint(state, autocomplete::<B>)),
    )
}
