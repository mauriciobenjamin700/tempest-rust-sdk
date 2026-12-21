//! The related-count columns of a list page and the parent filters their
//! links apply: Python's `related_count_columns`, `parent_filter_fields`
//! and `parent_filter_chips`.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde_json::{Value as Json, json};

use super::{AdminError, AdminState, Incoming};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::display::humanize_field;
use crate::admin::entity::{AdminRow, identity_value};
use crate::admin::forms::fk_label;
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;
use crate::schemas::link_headers::urlencode;

/// One related-count column of the list: its heading and one
/// `{count, url}` cell per row, in page order.
pub(super) struct RelatedColumn {
    pub(super) label: String,
    pub(super) cells: Vec<Json>,
}

/// Count, per row of a list page, the child rows of each
/// `related_counts` entry: Python's `related_count_columns`.
///
/// One `GROUP BY` query per count, with the child admin's `row_scope`,
/// whatever the page size. A child the principal may not `View` drops its
/// column; a child without a registered admin, or whose admin hides the
/// foreign key, renders the count without a link.
pub(super) async fn related_columns<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    rows: &[AdminRow],
) -> Result<Vec<RelatedColumn>, AdminError> {
    let mut columns: Vec<RelatedColumn> = Vec::new();
    for related in &admin.options.related_counts {
        let slug: String = related.get_slug();
        let registered: Option<&AdminModel> = state.site.get(&slug);
        let child: &AdminModel = registered.unwrap_or_else(|| related.unregistered_admin());
        if !state.allows(principal, child, AdminPermission::View) {
            continue;
        }
        let keys: Vec<AdminValue> = rows
            .iter()
            .map(|row| {
                row.get(&related.target().column)
                    .cloned()
                    .unwrap_or(AdminValue::None)
            })
            .collect();
        let present: Vec<AdminValue> = keys
            .iter()
            .filter(|key| **key != AdminValue::None)
            .cloned()
            .collect();
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        if !present.is_empty() {
            for (key, total) in child
                .entity()
                .count_by(
                    &state.db,
                    related.fk_field(),
                    present,
                    state.scope_for(principal, child),
                )
                .await?
            {
                counts.insert(key.python_str(), total);
            }
        }
        let linked: bool =
            registered.is_some() && !child.hidden_field_names().contains(related.fk_field());
        let cells: Vec<Json> = keys
            .iter()
            .map(|key| {
                let text: String = key.python_str();
                let url: Json = if linked && *key != AdminValue::None {
                    let filter: Vec<(String, String)> =
                        vec![(format!("filter_{}", related.fk_field()), text.clone())];
                    Json::from(format!("{}/m/{slug}/?{}", state.prefix, urlencode(&filter)))
                } else {
                    Json::Null
                };
                json!({"count": counts.get(&text).copied().unwrap_or(0), "url": url})
            })
            .collect();
        columns.push(RelatedColumn {
            label: related
                .label
                .clone()
                .unwrap_or_else(|| child.get_verbose_name_plural()),
            cells,
        });
    }
    Ok(columns)
}

/// The foreign keys a parent's count link filters this list by: Python's
/// `parent_filter_fields`.
///
/// Every `fk_field` of a registered admin's `related_counts` that points
/// at `admin`'s table, minus the ones `list_filter` already covers and the
/// ones `admin` hides: filtering on a column the list never shows would
/// answer, row count by row count, what it holds.
pub(super) fn parent_filter_fields<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
) -> Vec<String> {
    let slug: String = admin.get_slug();
    let hidden = admin.hidden_field_names();
    let mut fields: Vec<String> = Vec::new();
    for parent in state.site.iter_models() {
        for related in &parent.options.related_counts {
            let field: &str = related.fk_field();
            if related.get_slug() == slug
                && !admin.options.list_filter.iter().any(|name| name == field)
                && !hidden.contains(field)
                && !fields.iter().any(|name| name == field)
            {
                fields.push(field.to_owned());
            }
        }
    }
    fields
}

/// The parent filters a count link applied to this list: Python's
/// `parent_filter_chips`.
///
/// `{field, value, clear_url}` per active filter; `value` is the parent
/// row's label when the principal may `View` its admin and reaches the
/// row, the raw id otherwise.
pub(super) async fn parent_filter_chips<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    incoming: &Incoming,
    fields: &[String],
) -> Result<Vec<Json>, AdminError> {
    let mut chips: Vec<Json> = Vec::new();
    for field in fields {
        let key: String = format!("filter_{field}");
        let Some(raw) = incoming.query_param(&key).filter(|raw| !raw.is_empty()) else {
            continue;
        };
        let mut label: String = raw.to_owned();
        let parent: Option<&AdminModel> = admin
            .column(field)
            .and_then(|column| column.foreign_key.as_ref())
            .and_then(|target| state.site.get(&target.table));
        if let Some(parent) = parent
            && state.allows(principal, parent, AdminPermission::View)
            && let Some(row) = parent
                .entity()
                .find(
                    &state.db,
                    &parent.options.identity_field,
                    identity_value(raw),
                    state.scope_for(principal, parent),
                )
                .await?
        {
            label = fk_label(parent, &row);
        }
        let mut remaining: IndexMap<String, String> = IndexMap::new();
        for (name, value) in &incoming.query {
            if *name != key && name != "page" {
                remaining.insert(name.clone(), value.clone());
            }
        }
        let remaining: Vec<(String, String)> = remaining.into_iter().collect();
        chips.push(json!({
            "field": humanize_field(field),
            "value": label,
            "clear_url": format!("?{}", urlencode(&remaining)),
        }));
    }
    Ok(chips)
}
