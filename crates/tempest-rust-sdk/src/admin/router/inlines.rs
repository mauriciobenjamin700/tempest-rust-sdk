//! The related-child blocks of a detail page: Python's
//! `_AdminRouterDetail.build_inlines`, read-only half.

use minijinja::Value;
use sea_orm::Condition;

use super::pages::all_of;
use super::{AdminError, AdminState, none};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::AdminRow;
use crate::admin::inline::{ADMIN_INLINE_ROW_LIMIT, AdminInline};
use crate::admin::site::AdminPermission;
use crate::admin::templates::cell_value;
use crate::admin::value::AdminValue;
use crate::db::Filters;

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
        blocks.push(
            read_only_block(
                state,
                principal,
                inline,
                view_admin,
                child_admin,
                &child_slug,
                &parent_id,
            )
            .await?,
        );
    }
    Ok(blocks)
}

/// Python's `ReadOnlyInlineBlock`: the first rows as a table.
async fn read_only_block<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    inline: &AdminInline,
    view_admin: &AdminModel,
    child_admin: Option<&AdminModel>,
    child_slug: &str,
    parent_id: &AdminValue,
) -> Result<Value, AdminError> {
    let entity = view_admin.entity();
    let condition: Option<Condition> = all_of(
        Some(entity.equals_condition(inline.fk_field(), parent_id)?),
        state.scope_for(principal, view_admin),
    );
    let total: u64 = entity
        .count(&state.db, &Filters::new(), condition.clone())
        .await?;
    let children: Vec<AdminRow> = entity
        .list(&state.db, condition, ADMIN_INLINE_ROW_LIMIT as u64)
        .await?;
    let hidden = view_admin.hidden_field_names();
    let display: Vec<String> = inline
        .list_display
        .clone()
        .unwrap_or_else(|| view_admin.resolved_list_display())
        .into_iter()
        .filter(|name| !hidden.contains(name))
        .collect();
    let rows: Vec<Value> = children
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
            Value::from(std::collections::BTreeMap::from([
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
    Ok(Value::from(std::collections::BTreeMap::from([
        ("label", Value::from(inline.get_label())),
        ("editable", Value::from(false)),
        ("columns", Value::from(display)),
        ("rows", Value::from(rows)),
        ("add_url", add_url),
        ("total", Value::from(total)),
        (
            "truncated",
            Value::from(total > ADMIN_INLINE_ROW_LIMIT as u64),
        ),
    ])))
}
