//! The detail page's change timeline and the restore form: the admin
//! side of `audit_model`, from `_router_detail.py`, `_router_records.py`
//! and `_routes_edit.py`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use indexmap::IndexMap;
use minijinja::Value;
use minijinja::value::Serde;
use serde_json::Value as Json;
use uuid::Uuid;

use super::fk::FormKind;
use super::records::{FormPage, find_record, version_token};
use super::{AdminError, AdminResult, AdminState, Incoming, Params, endpoint, none, param};
use super::{actors, fk, m2m};
use crate::admin::audit::{ADMIN_AUDIT_HISTORY_LIMIT, AdminAuditEntry, AdminAuditLog};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::display::humanize_field;
use crate::admin::entity::{AdminRow, ColumnKind};
use crate::admin::forms::FormField;
use crate::admin::i18n::admin_text;
use crate::admin::impersonation::{ADMIN_IMPERSONATION_EVENT, ADMIN_IMPERSONATION_FAILED_EVENT};
use crate::admin::session::AdminSession;
use crate::admin::site::AdminPermission;
use crate::admin::templates::zoned_cell_value;
use crate::admin::value::AdminValue;
use crate::db::AUDIT_REDACTED;
use crate::exceptions::AppError;
use crate::python::str_value;

/// One changed field of an entry: `(field, before, after)`.
type Change = (String, Json, Json);

/// Python's `_format_audit_changes`: the stored diff as one row per
/// field, sorted by name, whatever the action.
fn changes(action: &str, stored: &Json) -> Vec<Change> {
    let side = |key: &str| stored.get(key).and_then(Json::as_object).cloned();
    let mut rows: Vec<Change> = match action {
        "create" => side("after")
            .unwrap_or_default()
            .into_iter()
            .map(|(field, value)| (field, Json::Null, value))
            .collect(),
        "delete" => side("before")
            .unwrap_or_default()
            .into_iter()
            .map(|(field, value)| (field, value, Json::Null))
            .collect(),
        _ => stored
            .as_object()
            .map(|fields| {
                fields
                    .iter()
                    .filter(|(_, delta)| delta.is_object())
                    .map(|(field, delta)| {
                        (
                            field.clone(),
                            delta.get("before").cloned().unwrap_or(Json::Null),
                            delta.get("after").cloned().unwrap_or(Json::Null),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
    };
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    rows
}

/// Python's `_audit_value_for_form`: a stored snapshot value back into a
/// column value; text that no longer parses stays text.
fn form_value(admin: &AdminModel, field: &str, stored: &Json) -> AdminValue {
    let kind: Option<ColumnKind> = admin.column(field).map(|column| column.kind);
    match stored {
        Json::Null => AdminValue::None,
        Json::Bool(flag) => AdminValue::Bool(*flag),
        Json::Number(number) => number.as_i64().map_or_else(
            || AdminValue::Float(number.as_f64().unwrap_or_default()),
            AdminValue::Int,
        ),
        Json::String(text) => match kind {
            Some(ColumnKind::DateTime) => DateTime::parse_from_rfc3339(text).map_or_else(
                |_| AdminValue::Text(text.clone()),
                |instant| AdminValue::DateTime(instant.with_timezone(&Utc)),
            ),
            Some(ColumnKind::Date) => text
                .parse::<NaiveDate>()
                .map_or_else(|_| AdminValue::Text(text.clone()), AdminValue::Date),
            Some(ColumnKind::Time) => text
                .parse::<NaiveTime>()
                .map_or_else(|_| AdminValue::Text(text.clone()), AdminValue::Time),
            Some(ColumnKind::Uuid) => Uuid::parse_str(text)
                .map_or_else(|_| AdminValue::Text(text.clone()), AdminValue::Uuid),
            _ => AdminValue::Text(text.clone()),
        },
        other => AdminValue::Json(other.clone()),
    }
}

/// Python's `_restorable_values`: the previous values an `update` entry
/// can put back, for the columns the row's edit form takes.
fn restorable(
    admin: &AdminModel,
    row: &AdminRow,
    entry: &AdminAuditEntry,
) -> IndexMap<String, AdminValue> {
    let mut values: IndexMap<String, AdminValue> = IndexMap::new();
    let Some(fields) = entry
        .changes
        .as_object()
        .filter(|_| entry.action == "update")
    else {
        return values;
    };
    let hidden = admin.hidden_field_names();
    let editable: Vec<String> = admin
        .editable_field_names_for(row)
        .into_iter()
        .filter(|name| !hidden.contains(name) && !admin.options.upload_fields.contains(name))
        .collect();
    let mut names: Vec<&String> = fields.keys().collect();
    names.sort();
    for field in names {
        let Some(before) = fields[field]
            .as_object()
            .and_then(|delta| delta.get("before"))
        else {
            continue;
        };
        if !editable.contains(field) || before.as_str() == Some(AUDIT_REDACTED) {
            continue;
        }
        values.insert(field.clone(), form_value(admin, field, before));
    }
    values
}

/// The detail page's `history`: the newest entries of the row, empty
/// without an `audit_model`.
pub(super) async fn history<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    admin: &AdminModel,
    row: &AdminRow,
    identity: &str,
    can_edit: bool,
) -> Result<Value, AdminError> {
    let Some(audit) = &admin.options.audit_model else {
        return Ok(Value::from(Vec::<Value>::new()));
    };
    let entity_id: String = row
        .get("id")
        .map_or_else(|| identity.to_owned(), AdminValue::python_str);
    let entries: Vec<AdminAuditEntry> = audit
        .history(
            &state.db,
            admin.entity().model_name(),
            &entity_id,
            ADMIN_AUDIT_HISTORY_LIMIT,
        )
        .await
        .map_err(AppError::from)?;
    let hidden = admin.hidden_field_names();
    let slug: String = admin.get_slug();
    let mut items: Vec<Value> = Vec::with_capacity(entries.len());
    for entry in &entries {
        let event: Option<&str> = entry.event_name();
        let actor: Option<String> = match &entry.actor {
            Some(actor) => {
                let stored = AdminValue::Text(actor.clone());
                actors::label(state, principal, Some(&stored)).await?
            }
            None => None,
        };
        let shown: Vec<Value> = changes(&entry.action, &entry.changes)
            .into_iter()
            .filter(|(field, _, _)| !hidden.contains(field))
            .map(|(field, before, after)| {
                let text = |value: Json| {
                    if value.is_null() {
                        none()
                    } else {
                        Value::from(str_value(&value))
                    }
                };
                Value::from(BTreeMap::from([
                    ("field", Value::from(field)),
                    ("before", text(before)),
                    ("after", text(after)),
                ]))
            })
            .collect();
        let restore_url: Value = if can_edit && !restorable(admin, row, entry).is_empty() {
            Value::from(format!(
                "{}/m/{slug}/{identity}/restore/{}",
                state.prefix, entry.id
            ))
        } else {
            none()
        };
        items.push(Value::from(BTreeMap::from([
            ("action", Value::from(entry.action.clone())),
            ("event", event.map_or_else(none, Value::from)),
            (
                "impersonation",
                Value::from(event == Some(ADMIN_IMPERSONATION_EVENT)),
            ),
            (
                "impersonation_failed",
                Value::from(event == Some(ADMIN_IMPERSONATION_FAILED_EVENT)),
            ),
            (
                "at",
                entry
                    .created_at
                    .map_or_else(none, |at| zoned_cell_value(&AdminValue::DateTime(at), None)),
            ),
            ("actor", actor.map_or_else(none, Value::from)),
            ("changes", Value::from(shown)),
            ("context", Value::from(Serde(entry.context.clone()))),
            ("restore_url", restore_url),
        ])));
    }
    Ok(Value::from(items))
}

/// The entry and the values it restores, else `404 entry not found`.
async fn restoring<B: AdminAuthBackend>(
    state: &AdminState<B>,
    audit: &AdminAuditLog,
    admin: &AdminModel,
    row: &AdminRow,
    identity: &str,
    entry_id: &str,
) -> Result<(AdminAuditEntry, IndexMap<String, AdminValue>), AdminError> {
    let missing = || AdminError::http(StatusCode::NOT_FOUND, "entry not found");
    let id: Uuid = Uuid::parse_str(entry_id).map_err(|_| missing())?;
    let entity_id: String = row
        .get("id")
        .map_or_else(|| identity.to_owned(), AdminValue::python_str);
    let entry: AdminAuditEntry = audit
        .entry(&state.db, id, admin.entity().model_name(), &entity_id)
        .await
        .map_err(AppError::from)?
        .ok_or_else(missing)?;
    let values: IndexMap<String, AdminValue> = restorable(admin, row, &entry);
    if values.is_empty() {
        return Err(missing());
    }
    Ok((entry, values))
}

/// `GET /m/{slug}/{identity}/restore/{entry_id}`: the edit form filled
/// with what an `update` entry replaced. Python's `restore_form`.
async fn restore_form<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let admin: &AdminModel = state.require_admin(slug, |admin| {
        admin.options.can_edit && admin.options.audit_model.is_some()
    })?;
    let audit: &AdminAuditLog = admin
        .options
        .audit_model
        .as_ref()
        .ok_or(AdminError::Internal)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::Edit)?;
    let row: AdminRow = find_record(&state, admin, &principal, identity).await?;
    let (entry, values) = restoring(
        &state,
        audit,
        admin,
        &row,
        identity,
        param(&params, "entry_id"),
    )
    .await?;
    let mut restored: AdminRow = row.clone();
    restored.extend(values.clone());
    let editable: Vec<String> = admin.editable_field_names_for(&row);
    let locked: Vec<String> = admin.readonly_field_names_for(&row);
    let mut fields: Vec<FormField> = fk::form_fields(
        &state,
        admin,
        &principal,
        Some(&restored),
        None,
        &IndexMap::new(),
        FormKind::Edit(&editable),
    )
    .await?;
    for field in &mut fields {
        if !values.contains_key(&field.name) || field.widget != "select" || field.value.is_empty() {
            continue;
        }
        if !field
            .options
            .iter()
            .any(|(option, _)| *option == field.value)
        {
            field
                .options
                .push((field.value.clone(), field.value.clone()));
        }
    }
    let id: AdminValue = row.get("id").cloned().unwrap_or(AdminValue::None);
    fields.extend(
        m2m::form_fields(
            &state,
            admin,
            &principal,
            Some(&id),
            None,
            &IndexMap::new(),
            &locked,
        )
        .await?,
    );
    let at: String = entry.created_at.map_or_else(String::new, |at| {
        admin.display_zone().map_or_else(
            || at.format("%Y-%m-%d %H:%M").to_string(),
            |zone| zone.input_value(at).replacen('T', " ", 1),
        )
    });
    let names: Vec<String> = values.keys().map(|name| humanize_field(name)).collect();
    let page = FormPage {
        admin,
        mode: "edit",
        identity: Some(identity),
        fields,
        action_url: format!("{}/m/{slug}/{identity}/edit", state.prefix),
        back_url: format!("{}/m/{slug}/{identity}", state.prefix),
        form_error: None,
        version: version_token(admin, &row),
        intro: Some(admin_text(
            state.locale(),
            "restore.intro",
            &[("at", at), ("fields", names.join(", "))],
        )),
        title: None,
    };
    state.render_form(&incoming, &session, &principal, &nav, page, StatusCode::OK)
}

/// The restore form.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/m/{{slug}}/{{identity}}/restore/{{entry_id}}"),
        get(endpoint(state, restore_form::<B>)),
    )
}
