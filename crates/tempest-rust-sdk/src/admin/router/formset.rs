//! The editable inline formset's submit: Python's `inline_submit`.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::post;
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use sea_orm::Condition;

use super::inlines::{SubmittedRow, inline_editable_names};
use super::records::{DetailPage, find_record, render_detail};
use super::{AdminError, AdminResult, AdminState, Incoming, Params, endpoint, fk, param, redirect};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::{AdminRow, AdminUpdate, identity_value};
use crate::admin::forms::{FormValues, parse_submission};
use crate::admin::inline::AdminInline;
use crate::admin::session::AdminSession;
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;

/// `__delete` values that leave a row alone, as Python reads the box.
const KEEP_VALUES: [&str; 5] = ["", "false", "off", "0", "no"];

/// The posted `row.<key>.<field>` inputs grouped by row key, in the order
/// keys first appear, and the keys whose delete box is ticked.
fn group_rows(form: &FormValues) -> (IndexMap<String, FormValues>, Vec<String>) {
    let mut grouped: IndexMap<String, FormValues> = IndexMap::new();
    let mut to_delete: Vec<String> = Vec::new();
    for (full_key, value) in form {
        let Some(rest) = full_key.strip_prefix("row.") else {
            continue;
        };
        let Some((key, field)) = rest.split_once('.') else {
            continue;
        };
        if field == "__delete" {
            if !KEEP_VALUES.contains(&value.to_lowercase().as_str()) {
                to_delete.push(key.to_owned());
            }
            continue;
        }
        grouped
            .entry(key.to_owned())
            .or_default()
            .insert(field.to_owned(), value.clone());
    }
    (grouped, to_delete)
}

/// Whether a row typed anything but blanks.
fn filled(values: &FormValues) -> bool {
    values.values().any(|value| !value.trim().is_empty())
}

/// What one submit reaches: the child admin, its scope and the parent.
struct Target<'a> {
    inline: &'a AdminInline,
    child: &'a AdminModel,
    scope: Option<Condition>,
    parent_id: AdminValue,
}

impl Target<'_> {
    /// Python's `_owned`: the child row `key` when it belongs to the parent
    /// and lies inside the child's scope.
    async fn owned<B: AdminAuthBackend>(
        &self,
        state: &AdminState<B>,
        key: &str,
    ) -> Result<Option<AdminRow>, AdminError> {
        let found: Option<AdminRow> = self
            .child
            .entity()
            .find(&state.db, "id", identity_value(key), self.scope.clone())
            .await?;
        Ok(found.filter(|row| row.get(self.inline.fk_field()) == Some(&self.parent_id)))
    }
}

/// A row the formset re-draws, with the form error its write raised.
type Rejected = Option<(SubmittedRow, Option<String>)>;

impl Target<'_> {
    /// Apply one posted row: delete it, skip it, or parse, check and write
    /// it. `None` when it was saved or left alone.
    async fn save<B: AdminAuthBackend>(
        &self,
        state: &AdminState<B>,
        principal: &B::Principal,
        names: &[String],
        key: &str,
        values: &FormValues,
        delete: bool,
    ) -> Result<Rejected, AdminError> {
        let is_new: bool = key.starts_with("new");
        if !is_new && delete {
            if let Some(existing) = self.owned(state, key).await? {
                let id: AdminValue = existing.get("id").cloned().unwrap_or(AdminValue::None);
                self.child
                    .entity()
                    .delete(&state.db, vec![id], self.scope.clone())
                    .await?;
            }
            return Ok(None);
        }
        if is_new && !filled(values) {
            return Ok(None);
        }
        let (mut data, mut errors) =
            parse_submission(self.child, values, false, None, state.locale());
        data.retain(|(name, _)| names.contains(name));
        errors.retain(|name, _| names.contains(name));
        let current: Option<AdminRow> = if is_new {
            None
        } else {
            match self.owned(state, key).await? {
                Some(row) => Some(row),
                None => return Ok(None),
            }
        };
        errors.extend(
            fk::fk_scope_errors(state, self.child, principal, &data, current.as_ref()).await?,
        );
        if !errors.is_empty() {
            return Ok(Some(((key.to_owned(), values.clone(), errors), None)));
        }
        let stamps = super::actors::stamps(state, self.child, principal, current.is_none());
        data.extend(stamps);
        Ok(write_row(state, self, current.as_ref(), data)
            .await
            .map(|message| {
                (
                    (key.to_owned(), values.clone(), IndexMap::new()),
                    Some(message),
                )
            }))
    }
}

/// The outcome of writing one row: `None` when saved, else the form error.
async fn write_row<B: AdminAuthBackend>(
    state: &AdminState<B>,
    target: &Target<'_>,
    current: Option<&AdminRow>,
    mut data: Vec<(String, AdminValue)>,
) -> Option<String> {
    data.push((
        target.inline.fk_field().to_owned(),
        target.parent_id.clone(),
    ));
    let entity = target.child.entity();
    let now: DateTime<Utc> = state.now();
    if let Some(row) = current {
        let id: AdminValue = row.get("id").cloned().unwrap_or(AdminValue::None);
        return match entity
            .update(
                &state.db,
                id,
                data,
                Vec::new(),
                None,
                now,
                target.scope.clone(),
            )
            .await
        {
            Ok(AdminUpdate::Saved(_)) => None,
            Ok(AdminUpdate::OutOfScope) => Some(state.text("error.out_of_scope")),
            Ok(AdminUpdate::Conflict) => Some(state.text("error.edit_conflict")),
            Err(error) => Some(error.message),
        };
    }
    let mut values: Vec<(String, AdminValue)> =
        vec![("id".to_owned(), AdminValue::Uuid((state.uuid_factory)()))];
    for stamp in ["created_at", "updated_at"] {
        if target.child.column(stamp).is_some() {
            values.push((stamp.to_owned(), AdminValue::DateTime(now)));
        }
    }
    values.extend(data);
    match entity
        .insert(&state.db, values, Vec::new(), target.scope.clone())
        .await
    {
        Ok(Some(_)) => None,
        Ok(None) => Some(state.text("error.out_of_scope")),
        Err(error) => Some(error.message),
    }
}

/// `POST /m/{slug}/{identity}/inlines/{child_slug}`: save the formset.
///
/// Existing rows (key = child id) are updated, a new row with any value is
/// added under the parent, a ticked delete box removes its row. A row that
/// does not belong to this parent, or lies outside the child's scope, is
/// ignored; the parent key comes from the URL, never from the form. Each
/// row commits on its own, as in Python: when some rows fail, the others
/// are kept and the detail page re-draws the failed ones with `400`.
async fn inline_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let csrf_token: String = incoming.require_form(&["csrf_token"])?.remove(0);
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let child_slug: &str = param(&params, "child_slug");
    let parent_admin: &AdminModel = state.require_admin(slug, |admin| admin.options.can_edit)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, parent_admin, AdminPermission::View)?;
    AdminState::<B>::check_csrf(&session, &csrf_token)?;
    let inline: &AdminInline = parent_admin
        .options
        .inlines
        .iter()
        .find(|inline| inline.get_slug() == child_slug && inline.editable)
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "editable inline not found"))?;
    let child: &AdminModel = state
        .site
        .get(child_slug)
        .filter(|child| child.options.can_edit)
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "editable inline not found"))?;
    state.require_access(&principal, child, AdminPermission::Edit)?;
    let parent: AdminRow = find_record(&state, parent_admin, &principal, identity).await?;
    let names: Vec<String> = inline_editable_names(child, inline.fk_field());
    let (grouped, to_delete) = group_rows(&incoming.form_values());
    let adds: bool = grouped
        .iter()
        .any(|(key, values)| key.starts_with("new") && filled(values));
    if adds
        && !(child.options.can_create && state.allows(&principal, child, AdminPermission::Create))
    {
        return Err(AdminError::http(StatusCode::FORBIDDEN, "forbidden"));
    }
    let can_delete: bool = inline.can_delete && child.options.can_delete;
    if !to_delete.is_empty() && can_delete {
        state.require_access(&principal, child, AdminPermission::Delete)?;
    }
    let target = Target {
        inline,
        child,
        scope: state.scope_for(&principal, child),
        parent_id: parent.get("id").cloned().unwrap_or(AdminValue::None),
    };
    let mut error_rows: Vec<SubmittedRow> = Vec::new();
    let mut form_error: Option<String> = None;
    for (key, values) in &grouped {
        let delete: bool = can_delete && to_delete.contains(key);
        if let Some((row, message)) = target
            .save(&state, &principal, &names, key, values, delete)
            .await?
        {
            if message.is_some() {
                form_error = message;
            }
            error_rows.push(row);
        }
    }
    if error_rows.is_empty() && form_error.is_none() {
        return Ok(redirect(&format!("{}/m/{slug}/{identity}", state.prefix)));
    }
    let parent: AdminRow = find_record(&state, parent_admin, &principal, identity).await?;
    let page = DetailPage {
        admin: parent_admin,
        identity,
        row: &parent,
        overrides: Some((child_slug, &error_rows)),
        inline_error: Some(form_error.unwrap_or_else(|| state.text("detail.inline_error"))),
    };
    render_detail(
        &state,
        &incoming,
        &session,
        &principal,
        &nav,
        page,
        StatusCode::BAD_REQUEST,
    )
    .await
}

/// The formset route.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new().route(
        &format!("{prefix}/m/{{slug}}/{{identity}}/inlines/{{child_slug}}"),
        post(endpoint(state, inline_submit::<B>)),
    )
}
