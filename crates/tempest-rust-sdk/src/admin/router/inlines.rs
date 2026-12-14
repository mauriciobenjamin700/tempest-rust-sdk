//! The related-child blocks of a detail page: Python's
//! `_AdminRouterDetail.build_inlines` and `_build_editable_inline`.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::Condition;

use super::pages::all_of;
use super::{AdminError, AdminState, none};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::AdminRow;
use crate::admin::forms::{FormField, FormValues, build_form_fields};
use crate::admin::inline::{ADMIN_INLINE_ROW_LIMIT, AdminInline};
use crate::admin::site::AdminPermission;
use crate::admin::templates::cell_value;
use crate::admin::value::AdminValue;
use crate::db::Filters;

/// One posted formset row: its key (child id or `newN`), the values typed
/// and the field errors, as Python's `(rowkey, values, errors)`.
pub(super) type SubmittedRow = (String, FormValues, IndexMap<String, String>);

/// The rows of a rejected formset, for the child `slug`, re-drawn as
/// typed: Python's `inline_overrides`.
pub(super) type InlineOverride<'a> = Option<(&'a str, &'a [SubmittedRow])>;

/// The children of one inline: the scoped condition, how many match and
/// the first [`ADMIN_INLINE_ROW_LIMIT`].
struct Children {
    total: u64,
    rows: Vec<AdminRow>,
}

/// The columns an inline formset edits: Python's `inline_editable_names`
/// minus the parent key: `upload_fields` and `autocomplete_fields` drop
/// out besides the key.
pub(super) fn inline_editable_names(child: &AdminModel, fk_field: &str) -> Vec<String> {
    child
        .editable_field_names(false)
        .into_iter()
        .filter(|name| {
            name != fk_field
                && !child.options.autocomplete_fields.contains(name)
                && !child.options.upload_fields.contains(name)
        })
        .collect()
}

/// Whether `inline` renders as a formset for `principal`.
fn formset_admin<'a, B: AdminAuthBackend>(
    state: &'a AdminState<B>,
    principal: &B::Principal,
    inline: &AdminInline,
) -> Option<&'a AdminModel> {
    state.site.get(&inline.get_slug()).filter(|child| {
        inline.editable
            && child.options.can_edit
            && state.allows(principal, child, AdminPermission::Edit)
    })
}

/// One block per inline of `admin` the principal may view, for the
/// detail page of `parent`.
///
/// A child table with no registered admin is judged through the inline's
/// throwaway admin: the policy is asked about it, its hidden columns stay
/// out and its rows carry no link nor "Add".
pub(super) async fn build_inlines<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    parent: &AdminRow,
    identity: &str,
    overrides: InlineOverride<'_>,
) -> Result<Vec<Value>, AdminError> {
    let parent_id: AdminValue = parent.get("id").cloned().unwrap_or(AdminValue::None);
    let mut blocks: Vec<Value> = Vec::new();
    for inline in &admin.options.inlines {
        let child_slug: String = inline.get_slug();
        let child_admin: Option<&AdminModel> = state.site.get(&child_slug);
        let view_admin: &AdminModel = child_admin.unwrap_or_else(|| inline.unregistered_admin());
        if !state.allows(principal, view_admin, AdminPermission::View) {
            continue;
        }
        let children: Children = children(state, principal, inline, view_admin, &parent_id).await?;
        if let Some(child) = formset_admin(state, principal, inline) {
            let submitted: &[SubmittedRow] = overrides
                .filter(|(slug, _)| *slug == child_slug)
                .map_or(&[], |(_, rows)| rows);
            let form_action: String = format!(
                "{}/m/{}/{identity}/inlines/{child_slug}",
                state.prefix,
                admin.get_slug()
            );
            blocks.push(editable_block(
                state,
                principal,
                inline,
                child,
                &children,
                form_action,
                submitted,
            ));
            continue;
        }
        blocks.push(read_only_block(
            state,
            principal,
            inline,
            view_admin,
            child_admin,
            &child_slug,
            &parent_id,
            &children,
        ));
    }
    Ok(blocks)
}

/// The children of `inline` pointing at `parent_id`, inside the child's
/// `row_scope`, in storage order as Python's `repository.list`.
async fn children<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    inline: &AdminInline,
    view_admin: &AdminModel,
    parent_id: &AdminValue,
) -> Result<Children, AdminError> {
    let entity = view_admin.entity();
    let condition: Option<Condition> = all_of(
        Some(entity.equals_condition(inline.fk_field(), parent_id)?),
        state.scope_for(principal, view_admin),
    );
    let total: u64 = entity
        .count(&state.db, &Filters::new(), condition.clone())
        .await?;
    let rows: Vec<AdminRow> = entity
        .list(&state.db, condition, ADMIN_INLINE_ROW_LIMIT as u64)
        .await?;
    Ok(Children { total, rows })
}

/// Python's `_prefix_row_fields`: `row.<key>.<field>` names.
fn prefixed(key: &str, fields: Vec<FormField>) -> Value {
    let fields: Vec<FormField> = fields
        .into_iter()
        .map(|mut field| {
            field.name = format!("row.{key}.{}", field.name);
            field
        })
        .collect();
    Value::from(Serde(fields))
}

/// The child's form inputs restricted to `names`, in its own order.
fn row_fields(
    child: &AdminModel,
    names: &[String],
    instance: Option<&AdminRow>,
    submitted: Option<&FormValues>,
    errors: &IndexMap<String, String>,
) -> Vec<FormField> {
    build_form_fields(
        child,
        instance,
        submitted,
        errors,
        &IndexMap::new(),
        false,
        None,
    )
    .into_iter()
    .filter(|field| names.contains(&field.name))
    .collect()
}

/// Python's `EditableInlineBlock`: the first rows as a formset.
fn editable_block<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    inline: &AdminInline,
    child: &AdminModel,
    children: &Children,
    form_action: String,
    submitted: &[SubmittedRow],
) -> Value {
    let names: Vec<String> = inline_editable_names(child, inline.fk_field());
    let no_errors: IndexMap<String, String> = IndexMap::new();
    let headers: Vec<String> = row_fields(child, &names, None, None, &no_errors)
        .into_iter()
        .map(|field| field.label)
        .collect();
    let can_create: bool =
        child.options.can_create && state.allows(principal, child, AdminPermission::Create);
    let can_delete: bool = inline.can_delete
        && child.options.can_delete
        && state.allows(principal, child, AdminPermission::Delete);
    let typed = |key: &str| submitted.iter().find(|(row_key, _, _)| row_key == key);
    let mut rows: Vec<Value> = Vec::new();
    for row in &children.rows {
        let key: String = row
            .get("id")
            .map_or_else(String::new, AdminValue::python_str);
        let fields: Vec<FormField> = match typed(&key) {
            Some((_, values, errors)) => row_fields(child, &names, None, Some(values), errors),
            None => row_fields(child, &names, Some(row), None, &no_errors),
        };
        rows.push(Value::from(BTreeMap::from([
            ("fields", prefixed(&key, fields)),
            ("is_new", Value::from(false)),
            ("key", Value::from(key)),
        ])));
    }
    let mut new_count: usize = 0;
    for (key, values, errors) in submitted {
        if !key.starts_with("new") || !can_create {
            continue;
        }
        let fields: Vec<FormField> = row_fields(child, &names, None, Some(values), errors);
        rows.push(Value::from(BTreeMap::from([
            ("fields", prefixed(key, fields)),
            ("is_new", Value::from(true)),
            ("key", Value::from(key.clone())),
        ])));
        new_count += 1;
    }
    let new_row: Value = if can_create {
        let key: String = format!("new{new_count}");
        let fields: Vec<FormField> = row_fields(child, &names, None, None, &no_errors);
        Value::from(BTreeMap::from([
            ("fields", prefixed(&key, fields)),
            ("key", Value::from(key)),
        ]))
    } else {
        none()
    };
    Value::from(BTreeMap::from([
        ("label", Value::from(inline.get_label())),
        ("editable", Value::from(true)),
        ("columns", Value::from(headers)),
        ("rows", Value::from(rows)),
        ("new_row", new_row),
        ("can_delete", Value::from(can_delete)),
        ("form_action", Value::from(form_action)),
        ("total", Value::from(children.total)),
        (
            "truncated",
            Value::from(children.total > ADMIN_INLINE_ROW_LIMIT as u64),
        ),
    ]))
}

/// Python's `ReadOnlyInlineBlock`: the first rows as a table.
#[expect(
    clippy::too_many_arguments,
    reason = "the pieces Python's build_inlines holds in local variables"
)]
fn read_only_block<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    inline: &AdminInline,
    view_admin: &AdminModel,
    child_admin: Option<&AdminModel>,
    child_slug: &str,
    parent_id: &AdminValue,
    children: &Children,
) -> Value {
    let hidden = view_admin.hidden_field_names();
    let display: Vec<String> = inline
        .list_display
        .clone()
        .unwrap_or_else(|| view_admin.resolved_list_display())
        .into_iter()
        .filter(|name| !hidden.contains(name))
        .collect();
    let rows: Vec<Value> = children
        .rows
        .iter()
        .map(|child| {
            let id: String = child
                .get("id")
                .map_or_else(String::new, AdminValue::python_str);
            let cells: Vec<Value> = display
                .iter()
                .map(|column| {
                    Value::from(vec![
                        Value::from(column.clone()),
                        cell_value(child.get(column).unwrap_or(&AdminValue::None)),
                    ])
                })
                .collect();
            let url: Value = if child_admin.is_some() {
                Value::from(format!("{}/m/{child_slug}/{id}", state.prefix))
            } else {
                none()
            };
            Value::from(BTreeMap::from([
                ("id", Value::from(id)),
                ("cells", Value::from(cells)),
                ("url", url),
            ]))
        })
        .collect();
    let can_add: bool = child_admin.is_some_and(|child| {
        child.options.can_create && state.allows(principal, child, AdminPermission::Create)
    });
    let add_url: Value = if can_add {
        Value::from(format!(
            "{}/m/{child_slug}/new?{}={}",
            state.prefix,
            inline.fk_field(),
            parent_id.python_str()
        ))
    } else {
        none()
    };
    Value::from(BTreeMap::from([
        ("label", Value::from(inline.get_label())),
        ("editable", Value::from(false)),
        ("columns", Value::from(display)),
        ("rows", Value::from(rows)),
        ("add_url", add_url),
        ("total", Value::from(children.total)),
        (
            "truncated",
            Value::from(children.total > ADMIN_INLINE_ROW_LIMIT as u64),
        ),
    ]))
}
