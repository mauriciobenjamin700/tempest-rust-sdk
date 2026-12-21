//! The many-to-many fields of the forms and the detail page: Python's
//! `m2m_targets`, `m2m_form_fields`, `parse_m2m` and `m2m_detail`.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use minijinja::Value;
use sea_orm::Condition;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
use uuid::Uuid;

use super::{AdminError, AdminState, FK_OPTION_CAP, Incoming, none};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::display::humanize_field;
use crate::admin::entity::{AdminRow, ColumnKind};
use crate::admin::forms::{FormField, fk_label};
use crate::admin::junction::link_value;
use crate::admin::m2m::{AdminLinks, AdminManyToMany};
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;

/// The linked rows one read loads at most: Python loads the whole
/// collection, so this only keeps the `LIMIT` inside what every backend
/// takes.
const LINKED_READ_LIMIT: u64 = i64::MAX.unsigned_abs();

/// One relation whose target the principal may view.
struct Target<'a> {
    field: &'a AdminManyToMany,
    admin: &'a AdminModel,
    registered: bool,
}

/// Python's `m2m_targets`: the relations of `admin` whose target the
/// principal may `View`, minus the `locked` ones.
fn targets<'a, B: AdminAuthBackend>(
    state: &'a AdminState<B>,
    admin: &'a AdminModel,
    principal: &B::Principal,
    locked: &[String],
) -> Vec<Target<'a>> {
    admin
        .options
        .m2m_fields
        .iter()
        .filter(|field| !locked.iter().any(|name| name == field.name()))
        .filter_map(|field| {
            let registered: Option<&AdminModel> = state.site.get(&field.get_slug());
            let target: &AdminModel = registered.unwrap_or_else(|| field.unregistered_admin());
            state
                .allows(principal, target, AdminPermission::View)
                .then_some(Target {
                    field,
                    admin: target,
                    registered: registered.is_some(),
                })
        })
        .collect()
}

/// `<target>.id IN (ids)`.
pub(super) fn ids_condition(target: &AdminModel, ids: &[AdminValue]) -> Condition {
    let column = Expr::col((Alias::new(target.get_slug()), Alias::new("id")));
    Condition::all().add(column.is_in(ids.iter().map(link_value)))
}

/// Python's `_identity_value` on the target's `id`: `None` when `raw` is
/// not a key of that type.
pub(super) fn parse_id(target: &AdminModel, raw: &str) -> Option<AdminValue> {
    match target.column("id").map(|column| column.kind) {
        Some(ColumnKind::Uuid) => Uuid::parse_str(raw).ok().map(AdminValue::Uuid),
        Some(ColumnKind::Int) => raw.trim().parse().ok().map(AdminValue::Int),
        _ => Some(AdminValue::Text(raw.to_owned())),
    }
}

/// The `id` of a row.
fn row_id(row: &AdminRow) -> AdminValue {
    row.get("id").cloned().unwrap_or(AdminValue::None)
}

impl Target<'_> {
    /// Every target row `source` links to, outside any scope.
    async fn linked<B: AdminAuthBackend>(
        &self,
        state: &AdminState<B>,
        source: &AdminValue,
    ) -> Result<Vec<AdminRow>, AdminError> {
        let junction = Query::select()
            .column(Alias::new(self.field.target_column()))
            .from(Alias::new(self.field.junction()))
            .and_where(Expr::col(Alias::new(self.field.source_column())).eq(link_value(source)))
            .to_owned();
        let column = Expr::col((Alias::new(self.admin.get_slug()), Alias::new("id")));
        let condition: Condition = Condition::all().add(column.in_subquery(junction));
        Ok(self
            .admin
            .entity()
            .list(&state.db, Some(condition), LINKED_READ_LIMIT)
            .await?)
    }

    /// Python's `_reachable_ids`: the ids of `rows` inside the scope.
    async fn reachable<B: AdminAuthBackend>(
        &self,
        state: &AdminState<B>,
        principal: &B::Principal,
        rows: &[AdminRow],
    ) -> Result<Vec<AdminValue>, AdminError> {
        let ids: Vec<AdminValue> = rows.iter().map(row_id).collect();
        let Some(scope) = state.scope_for(principal, self.admin) else {
            return Ok(ids);
        };
        if ids.is_empty() {
            return Ok(ids);
        }
        let condition: Condition = ids_condition(self.admin, &ids).add(scope);
        Ok(self
            .admin
            .entity()
            .list(&state.db, Some(condition), ids.len() as u64)
            .await?
            .iter()
            .map(row_id)
            .collect())
    }

    /// Python's `_m2m_option_rows` (`extra` empty) and `_m2m_extra_rows`:
    /// the first [`FK_OPTION_CAP`] scoped target rows by `created_at, id`,
    /// among `extra` when given.
    async fn options<B: AdminAuthBackend>(
        &self,
        state: &AdminState<B>,
        principal: &B::Principal,
        extra: Option<&[AdminValue]>,
    ) -> Result<Vec<AdminRow>, AdminError> {
        let mut condition: Option<Condition> = state.scope_for(principal, self.admin);
        if let Some(ids) = extra {
            if ids.is_empty() {
                return Ok(Vec::new());
            }
            let among: Condition = ids_condition(self.admin, ids);
            condition = Some(match condition {
                Some(scope) => among.add(scope),
                None => among,
            });
        }
        Ok(self
            .admin
            .entity()
            .list_in_creation_order(&state.db, condition, FK_OPTION_CAP)
            .await?)
    }
}

/// Python's `m2m_form_fields`: one multi-select per relation the principal
/// may see, selecting what was posted (`submitted`), else what `source`
/// links to.
pub(super) async fn form_fields<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    source: Option<&AdminValue>,
    submitted: Option<&Incoming>,
    errors: &IndexMap<String, String>,
    locked: &[String],
) -> Result<Vec<FormField>, AdminError> {
    let mut fields: Vec<FormField> = Vec::new();
    for target in targets(state, admin, principal, locked) {
        let name: &str = target.field.name();
        let rows: Vec<AdminRow> = target.options(state, principal, None).await?;
        let mut options: Vec<(String, String)> = rows
            .iter()
            .map(|row| (row_id(row).python_str(), fk_label(target.admin, row)))
            .collect();
        let selected: Vec<String> = match (submitted, source) {
            (Some(form), _) => form
                .form_list(name)
                .into_iter()
                .filter(|value| !value.is_empty())
                .collect(),
            (None, Some(source)) => target
                .linked(state, source)
                .await?
                .iter()
                .map(|row| row_id(row).python_str())
                .collect(),
            (None, None) => Vec::new(),
        };
        let beyond: Vec<AdminValue> = selected
            .iter()
            .filter_map(|raw| parse_id(target.admin, raw))
            .filter(|value| {
                let text: String = value.python_str();
                !options.iter().any(|(offered, _)| *offered == text)
            })
            .collect();
        for row in target.options(state, principal, Some(&beyond)).await? {
            options.push((row_id(&row).python_str(), fk_label(target.admin, &row)));
        }
        let selected: Vec<String> = selected
            .into_iter()
            .filter(|value| options.iter().any(|(offered, _)| offered == value))
            .collect();
        fields.push(FormField {
            name: name.to_owned(),
            label: humanize_field(name),
            widget: "multiselect",
            value: String::new(),
            required: false,
            checked: false,
            step: None,
            options,
            error: errors.get(name).cloned(),
            autocomplete_url: None,
            display_label: String::new(),
            selected,
            timezone: None,
            accept: None,
        });
    }
    Ok(fields)
}

/// Python's `parse_m2m`: the whole set each visible relation stores, and
/// the relations refused with `form.error.fk_missing`.
///
/// A posted id must name a target row inside the scope. On an edit
/// (`source`), the links outside the scope, or past what the form could
/// render, are kept: a link is only removed when the form offered it and
/// it came back unselected.
pub(super) async fn parse<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    form: &Incoming,
    source: Option<&AdminValue>,
    locked: &[String],
) -> Result<(Vec<AdminLinks>, IndexMap<String, String>), AdminError> {
    let mut links: Vec<AdminLinks> = Vec::new();
    let mut errors: IndexMap<String, String> = IndexMap::new();
    for target in targets(state, admin, principal, locked) {
        let name: &str = target.field.name();
        let mut posted: Vec<String> = Vec::new();
        for raw in form.form_list(name) {
            if !raw.is_empty() && !posted.contains(&raw) {
                posted.push(raw);
            }
        }
        let current: Vec<AdminRow> = match source {
            Some(source) => target.linked(state, source).await?,
            None => Vec::new(),
        };
        let reachable: Vec<AdminValue> = target.reachable(state, principal, &current).await?;
        let mut rendered: Vec<AdminValue> = target
            .options(state, principal, None)
            .await?
            .iter()
            .map(row_id)
            .collect();
        let unrendered: Vec<AdminValue> = current
            .iter()
            .map(row_id)
            .filter(|id| !rendered.contains(id))
            .collect();
        let extra: Vec<AdminRow> = target.options(state, principal, Some(&unrendered)).await?;
        rendered.extend(extra.iter().map(row_id));
        let kept: Vec<AdminValue> = current
            .iter()
            .map(row_id)
            .filter(|id| !reachable.contains(id) || !rendered.contains(id))
            .collect();
        let kept_text: Vec<String> = kept.iter().map(AdminValue::python_str).collect();
        let wanted: Option<Vec<AdminValue>> = posted
            .iter()
            .filter(|raw| !kept_text.contains(raw))
            .map(|raw| parse_id(target.admin, raw))
            .collect();
        let Some(wanted) = wanted else {
            errors.insert(name.to_owned(), state.text("form.error.fk_missing"));
            continue;
        };
        let mut found: Vec<AdminValue> = Vec::new();
        if !wanted.is_empty() {
            let mut condition: Condition = ids_condition(target.admin, &wanted);
            if let Some(scope) = state.scope_for(principal, target.admin) {
                condition = condition.add(scope);
            }
            found = target
                .admin
                .entity()
                .list(&state.db, Some(condition), wanted.len() as u64)
                .await?
                .iter()
                .map(row_id)
                .collect();
        }
        if found.len() != wanted.len() {
            errors.insert(name.to_owned(), state.text("form.error.fk_missing"));
            continue;
        }
        found.extend(kept);
        links.push(target.field.links(found));
    }
    Ok((links, errors))
}

/// Python's `m2m_detail`: per visible relation, the linked rows inside the
/// target's scope, with a link when the target admin is registered.
pub(super) async fn detail<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    source: &AdminValue,
) -> Result<Vec<Value>, AdminError> {
    let mut blocks: Vec<Value> = Vec::new();
    for target in targets(state, admin, principal, &[]) {
        let current: Vec<AdminRow> = target.linked(state, source).await?;
        let reachable: Vec<AdminValue> = target.reachable(state, principal, &current).await?;
        let items: Vec<Value> = current
            .iter()
            .filter(|row| reachable.contains(&row_id(row)))
            .map(|row| {
                let url: Value = if target.registered {
                    let identity: String = row
                        .get(&target.admin.options.identity_field)
                        .map_or_else(|| "None".to_owned(), AdminValue::python_str);
                    Value::from(format!(
                        "{}/m/{}/{identity}",
                        state.prefix,
                        target.admin.get_slug()
                    ))
                } else {
                    none()
                };
                Value::from(BTreeMap::from([
                    ("label", Value::from(fk_label(target.admin, row))),
                    ("url", url),
                ]))
            })
            .collect();
        blocks.push(Value::from(BTreeMap::from([
            ("name", Value::from(target.field.name())),
            ("items", Value::from(items)),
        ])));
    }
    Ok(blocks)
}
