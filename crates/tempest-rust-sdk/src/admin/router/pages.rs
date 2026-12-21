//! The dashboard, the model lists and the global search.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::Condition;
use serde_json::{Map, Value as Json, json};

use super::{ADMIN_SEARCH_MAX_QUERY_LENGTH, ADMIN_SEARCH_MAX_TERMS};
use super::{
    AdminError, AdminResult, AdminState, Context, Incoming, Nav, Params, admin_object, endpoint,
    none, param,
};
use super::{dates, fk, related};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::{AdminCountStrategy, AdminModel, python_title};
use crate::admin::entity::{AdminRow, ColumnKind, PageQuery};
use crate::admin::forms::fk_label;
use crate::admin::lens::AdminLens;
use crate::admin::site::AdminPermission;
use crate::admin::templates::{PaginationObject, zoned_cell_value};
use crate::admin::value::AdminValue;
use crate::db::Filters;
use crate::python::{is_python_whitespace, strip};
use crate::schemas::link_headers::urlencode;

/// Python's `int(text)` as Pydantic reads a query integer.
pub(super) fn query_int(text: &str) -> Option<i64> {
    let stripped: &str = strip(text);
    let (negative, digits) = match stripped.as_bytes().first() {
        Some(b'-') => (true, &stripped[1..]),
        Some(b'+') => (false, &stripped[1..]),
        _ => (false, stripped),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: i64 = digits.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// Python's `_coerce_filter_value`: `true`/`false`, an integer, or text.
fn coerce_filter_value(raw: &str) -> Json {
    match raw.to_lowercase().as_str() {
        "true" => return Json::Bool(true),
        "false" => return Json::Bool(false),
        _ => {}
    }
    query_int(raw).map_or_else(|| Json::from(raw), Json::from)
}

/// How many rows a model has for the dashboard: Python's
/// `_count_for_strategy` (the PostgreSQL estimate is not ported).
async fn dashboard_count<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
) -> Option<u64> {
    if admin.options.count_strategy == AdminCountStrategy::None {
        return None;
    }
    let scope: Option<Condition> = state.scope_for(principal, admin);
    match admin
        .entity()
        .count(&state.db, &Filters::new(), scope)
        .await
    {
        Ok(count) => Some(count),
        Err(error) => {
            tracing::error!(slug = admin.get_slug(), message = %error.message, "admin dashboard could not count");
            None
        }
    }
}

async fn dashboard<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _: Params,
) -> AdminResult {
    let session = state.require_session(&incoming.headers).await?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    let mut models_view: Vec<Value> = Vec::new();
    for admin in state.site.iter_models() {
        if !state.allows(&principal, admin, AdminPermission::View) {
            continue;
        }
        let count: Option<u64> = dashboard_count(&state, admin, &principal).await;
        let slug: String = admin.get_slug();
        let new_url: Value =
            if admin.creates() && state.allows(&principal, admin, AdminPermission::Create) {
                Value::from(format!("{}/m/{slug}/new", state.prefix))
            } else {
                none()
            };
        models_view.push(Value::from(BTreeMap::from([
            ("admin", admin_object(admin)),
            ("count", count.map_or_else(none, Value::from)),
            ("count_estimated", Value::from(false)),
            ("url", Value::from(format!("{}/m/{slug}/", state.prefix))),
            ("new_url", new_url),
        ])));
    }
    let mut context: Context = state.user_context(&session, &principal);
    context.extend([
        ("models_view", Value::from(models_view)),
        (
            "cards",
            Value::from(super::metrics::dashboard_cards(&state).await),
        ),
        ("activity", Value::from(Vec::<Value>::new())),
        ("activity_enabled", Value::from(false)),
        ("metrics", none()),
    ]);
    state.render(
        &incoming,
        "dashboard.html",
        context,
        StatusCode::OK,
        Some(&nav),
    )
}

/// The list's filters and order: Python's `_resolve_filters_and_order`.
pub(super) struct ListQuery {
    pub(super) filters: Filters,
    active_filters: Vec<(String, String)>,
    pub(super) order: Option<(String, bool)>,
    active_sort: String,
    active_ascending: bool,
}

pub(super) fn resolve_list_query(
    admin: &AdminModel,
    incoming: &Incoming,
    sort: &str,
    direction: &str,
    extra_fk_filters: &[String],
) -> ListQuery {
    let mut filters: Filters = Map::new();
    let mut active_filters: Vec<(String, String)> = Vec::new();
    for field in &admin.options.list_filter {
        if let Some(kind) = dates::date_kind(admin, field) {
            dates::resolve_bounds(
                admin,
                field,
                kind,
                incoming,
                &mut filters,
                &mut active_filters,
            );
            continue;
        }
        let key: String = format!("filter_{field}");
        if let Some(value) = incoming.query_param(&key).filter(|value| !value.is_empty()) {
            active_filters.push((key, value.to_owned()));
            let coerced: Json = match admin.column(field) {
                Some(column) if column.foreign_key.is_some() => {
                    fk_filter_value(admin, field, value)
                }
                _ => coerce_filter_value(value),
            };
            filters.insert(field.clone(), coerced);
        }
    }
    for field in extra_fk_filters {
        let key: String = format!("filter_{field}");
        if let Some(value) = incoming.query_param(&key).filter(|value| !value.is_empty()) {
            active_filters.push((key, value.to_owned()));
            filters.insert(field.clone(), fk_filter_value(admin, field, value));
        }
    }
    if !sort.is_empty() && admin.sortable_columns().iter().any(|column| column == sort) {
        let ascending: bool = direction != "desc";
        return ListQuery {
            filters,
            active_filters,
            order: Some((sort.to_owned(), ascending)),
            active_sort: sort.to_owned(),
            active_ascending: ascending,
        };
    }
    ListQuery {
        filters,
        active_filters,
        order: admin
            .order_key()
            .map(|key| (key.to_owned(), admin.order_ascending())),
        active_sort: String::new(),
        active_ascending: true,
    }
}

/// A foreign-key filter value: Python's `_fk_filter_value`, an integer for
/// an integer key that parses, the raw text otherwise.
fn fk_filter_value(admin: &AdminModel, field: &str, value: &str) -> Json {
    match admin.column(field) {
        Some(column) if column.kind == ColumnKind::Int => {
            query_int(value).map_or_else(|| Json::from(value), Json::from)
        }
        _ => Json::from(value),
    }
}

/// The list's text search: Python's `_search_where`, `None` when the term
/// is blank or the model has no `search_fields`.
/// Python's `_all_of`: both conditions, either one, or none.
pub(super) fn all_of(left: Option<Condition>, right: Option<Condition>) -> Option<Condition> {
    match (left, right) {
        (Some(left), Some(right)) => Some(Condition::all().add(left).add(right)),
        (left, right) => left.or(right),
    }
}

pub(super) fn list_search(admin: &AdminModel, q: &str) -> Result<Option<Condition>, AdminError> {
    if admin.options.search_fields.is_empty() {
        return Ok(None);
    }
    Ok(admin
        .entity()
        .search_condition(q, &admin.options.search_fields)?)
}

/// The list's filter inputs: Python's `_filter_specs`.
async fn filter_specs<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    admin: &AdminModel,
    incoming: &Incoming,
) -> Result<Vec<Json>, AdminError> {
    let mut specs: Vec<Json> = Vec::with_capacity(admin.options.list_filter.len());
    for field in &admin.options.list_filter {
        let label: String = python_title(strip(&field.replace('_', " ")));
        if dates::date_kind(admin, field).is_some() {
            specs.push(dates::date_spec(state, admin, incoming, field, &label));
            continue;
        }
        let active: &str = incoming
            .query_param(&format!("filter_{field}"))
            .unwrap_or_default();
        let column = admin.column(field);
        if let Some(choices) = admin.choices_for(field) {
            let options: Vec<Json> = choices
                .iter()
                .map(|(value, text)| json!({"value": value, "label": text, "selected": active == value}))
                .collect();
            specs.push(
                json!({"field": field, "label": label, "type": "select", "options": options}),
            );
        } else if column.is_some_and(|column| column.foreign_key.is_some()) {
            let pairs: Vec<(String, String)> =
                fk::fk_filter_options(state, admin, field, principal).await?;
            let options: Vec<Json> = pairs
                .into_iter()
                .map(|(value, text)| json!({"value": value, "label": text, "selected": active == value}))
                .collect();
            specs.push(
                json!({"field": field, "label": label, "type": "select", "options": options}),
            );
        } else if column.is_some_and(|column| column.kind == ColumnKind::Bool) {
            let options: Vec<Json> = [
                ("true", state.text("common.yes")),
                ("false", state.text("common.no")),
            ]
            .into_iter()
            .map(
                |(value, text)| json!({"value": value, "label": text, "selected": active == value}),
            )
            .collect();
            specs.push(
                json!({"field": field, "label": label, "type": "select", "options": options}),
            );
        } else {
            specs.push(json!({"field": field, "label": label, "type": "text", "value": active}));
        }
    }
    Ok(specs)
}

/// The bulk actions `principal` may run: Python's
/// `_permitted_bulk_actions` over `_bulk_actions`.
fn bulk_actions<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    admin: &AdminModel,
) -> Vec<Json> {
    let locale: &str = state.locale();
    let plain: String = state.text("list.bulk_confirm");
    let mut actions: Vec<Json> = Vec::new();
    if admin.options.can_edit
        && admin.options.can_toggle_active
        && state.allows(principal, admin, AdminPermission::Edit)
    {
        actions.push(json!(["activate", state.text("list.activate"), plain]));
        actions.push(json!(["deactivate", state.text("list.deactivate"), plain]));
    }
    if admin.options.can_edit
        && !admin.options.bulk_edit_fields.is_empty()
        && state.allows(principal, admin, AdminPermission::Edit)
    {
        actions.push(json!(["bulk_edit", state.text("list.bulk_edit"), plain]));
    }
    if admin.options.can_delete && state.allows(principal, admin, AdminPermission::Delete) {
        let label: String = state.text("common.delete");
        let confirm: String = crate::admin::i18n::admin_text(
            locale,
            "list.bulk_confirm_dangerous",
            &[("label", label.clone())],
        );
        actions.push(json!(["delete", label, confirm]));
    }
    actions.extend(super::actions::menu_entries(state, principal, admin));
    actions
}

struct ListPage {
    rows: Vec<AdminRow>,
    total: Option<u64>,
    has_next: Option<bool>,
}

async fn fetch_page<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    query: &ListQuery,
    search: Option<Condition>,
    page: u64,
    size: u64,
) -> Result<ListPage, AdminError> {
    let entity = admin.entity();
    let offset: u64 = (page - 1).saturating_mul(size);
    if admin.options.count_strategy == AdminCountStrategy::None {
        let mut rows: Vec<AdminRow> = entity
            .page(
                &state.db,
                PageQuery {
                    filters: query.filters.clone(),
                    condition: search,
                    order: query.order.clone(),
                    offset,
                    limit: size + 1,
                },
            )
            .await?;
        let has_next: bool = rows.len() > usize::try_from(size).unwrap_or(usize::MAX);
        rows.truncate(usize::try_from(size).unwrap_or(usize::MAX));
        return Ok(ListPage {
            rows,
            total: None,
            has_next: Some(has_next),
        });
    }
    let total: u64 = entity
        .count(&state.db, &query.filters, search.clone())
        .await?;
    let rows: Vec<AdminRow> = entity
        .page(
            &state.db,
            PageQuery {
                filters: query.filters.clone(),
                condition: search,
                order: query.order.clone(),
                offset,
                limit: size,
            },
        )
        .await?;
    Ok(ListPage {
        rows,
        total: Some(total),
        has_next: None,
    })
}

fn pagination(
    page: u64,
    size: u64,
    fetched: &ListPage,
    query_params: Vec<(String, String)>,
) -> Value {
    let pages: u64 = match fetched.total {
        Some(total) if total > 0 => total.div_ceil(size).max(1),
        _ => 1,
    };
    let has_next: bool = fetched.has_next.unwrap_or(page < pages);
    let show_nav: bool = fetched.has_next.map_or(pages > 1, |next| page > 1 || next);
    Value::from_object(PaginationObject {
        attributes: BTreeMap::from([
            ("page", Value::from(page)),
            ("size", Value::from(size)),
            ("total", fetched.total.map_or_else(none, Value::from)),
            ("estimated", Value::from(false)),
            ("pages", Value::from(pages)),
            ("has_next", Value::from(has_next)),
            ("show_nav", Value::from(show_nav)),
        ]),
        query_params,
    })
}

fn sort_state(admin: &AdminModel, query: &ListQuery, base: &[(String, String)]) -> Value {
    let mut state: BTreeMap<String, Json> = BTreeMap::new();
    for column in admin.sortable_columns() {
        let active: bool = column == query.active_sort;
        let next: &str = if active && query.active_ascending {
            "desc"
        } else {
            "asc"
        };
        let mut params: Vec<(String, String)> = base
            .iter()
            .filter(|(name, _)| name != "sort" && name != "dir")
            .cloned()
            .collect();
        params.push(("sort".to_owned(), column.clone()));
        params.push(("dir".to_owned(), next.to_owned()));
        let ascending: Json = if active {
            Json::Bool(query.active_ascending)
        } else {
            Json::Null
        };
        state.insert(
            column,
            json!({"url": format!("?{}", urlencode(&params)), "active": active, "ascending": ascending}),
        );
    }
    Value::from(Serde(state))
}

/// The lens tabs of the list: "All", then one per lens, empty when the
/// admin has none.
fn lens_tabs<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    active: Option<&AdminLens>,
) -> Vec<Json> {
    if admin.options.lenses.is_empty() {
        return Vec::new();
    }
    let base: String = format!("{}/m/{}/", state.prefix, admin.get_slug());
    let active_slug: Option<String> = active.map(AdminLens::slug);
    let mut tabs: Vec<Json> = vec![json!({
        "label": state.text("list.lens_all"),
        "url": base,
        "active": active.is_none(),
    })];
    for defined in &admin.options.lenses {
        let slug: String = defined.slug();
        tabs.push(json!({
            "label": defined.get_label(),
            "url": format!("{base}?lens={slug}"),
            "active": active_slug.as_deref() == Some(slug.as_str()),
        }));
    }
    tabs
}

fn row_object(admin: &AdminModel, columns: &[String], row: &AdminRow, related: Vec<Json>) -> Value {
    let text = |name: &str| {
        row.get(name)
            .map_or_else(|| "None".to_owned(), AdminValue::python_str)
    };
    let values: BTreeMap<String, Value> = columns
        .iter()
        .map(|column| {
            (
                column.clone(),
                zoned_cell_value(
                    row.get(column).unwrap_or(&AdminValue::None),
                    admin.display_zone(),
                ),
            )
        })
        .collect();
    Value::from(BTreeMap::from([
        ("identity", Value::from(text(&admin.options.identity_field))),
        ("pk", Value::from(text("id"))),
        ("values", Value::from(values)),
        ("related", Value::from(Serde(related))),
    ]))
}

/// The `page` query parameter, `1` when absent; FastAPI's `422
/// int_parsing` when it is not an integer.
fn page_param(incoming: &Incoming) -> Result<i64, AdminError> {
    let Some(raw) = incoming.query_param("page") else {
        return Ok(1);
    };
    query_int(raw).ok_or_else(|| {
        AdminError::Validation(vec![json!({
            "type": "int_parsing",
            "loc": ["query", "page"],
            "msg": "Input should be a valid integer, unable to parse string as an integer",
            "input": raw,
        })])
    })
}

/// Apply the lens `slug` names to `query`: Python's `active_lens` branch.
///
/// Its filters go under the user's (the user's value wins on the same
/// key) and its ordering applies unless the URL carries a `sort`. An
/// empty or unknown slug is no lens.
fn apply_lens<'a>(
    admin: &'a AdminModel,
    slug: &str,
    sort: &str,
    query: &mut ListQuery,
) -> Option<&'a AdminLens> {
    if slug.is_empty() {
        return None;
    }
    let active: &AdminLens = admin.get_lens(slug)?;
    let mut merged: Filters = active.filters.clone();
    merged.extend(std::mem::take(&mut query.filters));
    query.filters = merged;
    if let Some(order_by) = active.order_by.as_deref().filter(|order| !order.is_empty())
        && sort.is_empty()
    {
        query.order = Some(match order_by.strip_prefix('-') {
            Some(descending) => (descending.to_owned(), false),
            None => (order_by.to_owned(), true),
        });
    }
    Some(active)
}

/// The list's row objects with their related-count cells, and the
/// related-count column heads.
async fn list_rows<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    columns: &[String],
    rows: &[AdminRow],
) -> Result<(Vec<Value>, Vec<Json>), AdminError> {
    let related_columns: Vec<related::RelatedColumn> =
        related::related_columns(state, admin, principal, rows).await?;
    let objects: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let cells: Vec<Json> = related_columns
                .iter()
                .map(|column| column.cells[index].clone())
                .collect();
            row_object(admin, columns, row, cells)
        })
        .collect();
    let heads: Vec<Json> = related_columns
        .iter()
        .map(|column| json!({"label": column.label, "cells": column.cells}))
        .collect();
    Ok((objects, heads))
}

async fn list_view<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session = state.require_session(&incoming.headers).await?;
    let page: i64 = page_param(&incoming)?;
    let slug: &str = param(&params, "slug");
    let admin: &AdminModel = state.known_admin(slug)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::View)?;
    let q: String = incoming.query_param("q").unwrap_or_default().to_owned();
    let sort: &str = incoming.query_param("sort").unwrap_or_default();
    let direction: &str = incoming.query_param("dir").unwrap_or("asc");
    let parent_fields: Vec<String> = related::parent_filter_fields(&state, admin);
    let mut query: ListQuery =
        resolve_list_query(admin, &incoming, sort, direction, &parent_fields);
    let lens: &str = incoming.query_param("lens").unwrap_or_default();
    let active_lens: Option<&AdminLens> = apply_lens(admin, lens, sort, &mut query);
    let page: u64 = u64::try_from(page.max(1)).unwrap_or(1);
    let size: u64 = u64::try_from(admin.options.page_size.max(1)).unwrap_or(1);
    let search: Option<Condition> =
        all_of(list_search(admin, &q)?, state.scope_for(&principal, admin));
    let fetched: ListPage = fetch_page(&state, admin, &query, search, page, size).await?;
    let columns: Vec<String> = admin.resolved_list_display();
    let (rows, related_heads): (Vec<Value>, Vec<Json>) =
        list_rows(&state, admin, &principal, &columns, &fetched.rows).await?;
    let parent_filters: Vec<Json> =
        related::parent_filter_chips(&state, admin, &principal, &incoming, &parent_fields).await?;
    let mut query_params: Vec<(String, String)> = Vec::new();
    if !q.is_empty() {
        query_params.push(("q".to_owned(), q.clone()));
    }
    if active_lens.is_some() {
        query_params.push(("lens".to_owned(), lens.to_owned()));
    }
    query_params.extend(query.active_filters.iter().cloned());
    let sort_base: Vec<(String, String)> = query_params.clone();
    if !query.active_sort.is_empty() {
        query_params.push(("sort".to_owned(), query.active_sort.clone()));
        let direction: &str = if query.active_ascending {
            "asc"
        } else {
            "desc"
        };
        query_params.push(("dir".to_owned(), direction.to_owned()));
    }
    let filters: Vec<Json> = filter_specs(&state, &principal, admin, &incoming).await?;
    let mut context: Context = state.user_context(&session, &principal);
    context.extend([
        ("admin", admin_object(admin)),
        (
            "flash",
            Value::from(incoming.query_param("flash").unwrap_or_default()),
        ),
        (
            "flash_cat",
            Value::from(incoming.query_param("flash_cat").unwrap_or("success")),
        ),
        ("columns", Value::from(columns.clone())),
        ("rows", Value::from(rows)),
        (
            "lens_tabs",
            Value::from(Serde(lens_tabs(&state, admin, active_lens))),
        ),
        ("export_query", Value::from(urlencode(&query_params))),
        ("pagination", pagination(page, size, &fetched, query_params)),
        ("query", Value::from(Serde(json!({"q": q})))),
        ("sort_state", sort_state(admin, &query, &sort_base)),
        (
            "can_create",
            Value::from(
                admin.creates() && state.allows(&principal, admin, AdminPermission::Create),
            ),
        ),
        (
            "new_label",
            admin
                .options
                .create_handler
                .as_ref()
                .and_then(|handler| handler.label.as_deref())
                .map_or_else(none, Value::from),
        ),
        (
            "new_url",
            Value::from(format!("{}/m/{slug}/new", state.prefix)),
        ),
        (
            "bulk_actions",
            Value::from(Serde(bulk_actions(&state, &principal, admin))),
        ),
        ("submission_nonce", Value::from(state.token(32))),
        (
            "bulk_url",
            Value::from(format!("{}/m/{slug}/bulk", state.prefix)),
        ),
        ("filters", Value::from(Serde(filters))),
        ("related_columns", Value::from(Serde(related_heads))),
        ("parent_filters", Value::from(Serde(parent_filters))),
        ("xlsx_available", Value::from(cfg!(feature = "spreadsheet"))),
    ]);
    state.render(&incoming, "list.html", context, StatusCode::OK, Some(&nav))
}

async fn global_search<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _: Params,
) -> AdminResult {
    let session = state.require_session(&incoming.headers).await?;
    let (principal, nav): (B::Principal, Nav) = state.resolve_principal(&session).await?;
    let term: String = strip(incoming.query_param("q").unwrap_or_default()).to_owned();
    let words: usize = term
        .split(is_python_whitespace)
        .filter(|word| !word.is_empty())
        .count();
    let too_long: bool =
        term.chars().count() > ADMIN_SEARCH_MAX_QUERY_LENGTH || words > ADMIN_SEARCH_MAX_TERMS;
    let mut groups: Vec<Json> = Vec::new();
    if !term.is_empty() && !too_long {
        let limit: u64 = state.search_results_per_model;
        for admin in state.site.iter_models() {
            if admin.options.search_fields.is_empty()
                || !state.allows(&principal, admin, AdminPermission::View)
            {
                continue;
            }
            let Some(search) = admin
                .entity()
                .search_condition(&term, &admin.options.search_fields)?
            else {
                continue;
            };
            let mut rows: Vec<AdminRow> = admin
                .entity()
                .page(
                    &state.db,
                    PageQuery {
                        filters: Filters::new(),
                        condition: all_of(Some(search), state.scope_for(&principal, admin)),
                        order: admin
                            .order_key()
                            .map(|key| (key.to_owned(), admin.order_ascending())),
                        offset: 0,
                        limit: limit + 1,
                    },
                )
                .await?;
            if rows.is_empty() {
                continue;
            }
            let more: bool = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
            rows.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
            let slug: String = admin.get_slug();
            let results: Vec<Json> = rows
                .iter()
                .map(|row| {
                    let identity: String = row
                        .get(&admin.options.identity_field)
                        .map_or_else(|| "None".to_owned(), AdminValue::python_str);
                    json!({"label": fk_label(admin, row), "url": format!("{}/m/{slug}/{identity}", state.prefix)})
                })
                .collect();
            groups.push(json!({
                "label": admin.get_verbose_name_plural(),
                "list_url": format!("{}/m/{slug}/?{}", state.prefix, urlencode(&[("q".to_owned(), term.clone())])),
                "more": more,
                "results": results,
            }));
        }
    }
    let mut context: Context = state.user_context(&session, &principal);
    context.extend([
        ("query", Value::from(term)),
        ("groups", Value::from(Serde(groups))),
        ("too_long", Value::from(too_long)),
        ("max_length", Value::from(ADMIN_SEARCH_MAX_QUERY_LENGTH)),
        ("max_terms", Value::from(ADMIN_SEARCH_MAX_TERMS)),
    ]);
    let status: StatusCode = if too_long {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::OK
    };
    state.render(&incoming, "search.html", context, status, Some(&nav))
}

/// The dashboard, list and search routes.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new()
        .route(&format!("{prefix}/"), get(endpoint(state, dashboard::<B>)))
        .route(
            &format!("{prefix}/search"),
            get(endpoint(state, global_search::<B>)),
        )
        .route(
            &format!("{prefix}/m/{{slug}}/"),
            get(endpoint(state, list_view::<B>)),
        )
}
