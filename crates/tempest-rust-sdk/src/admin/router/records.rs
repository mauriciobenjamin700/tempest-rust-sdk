//! One record: create, read, edit and delete, plus the list's bulk
//! actions.

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use chrono::{DateTime, NaiveDateTime, Utc};
use indexmap::IndexMap;
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::Condition;

use super::fk::FormKind;
use super::{
    AdminError, AdminResult, AdminState, Context, Incoming, Nav, Params, admin_object, endpoint,
    none, param, redirect,
};
use super::{
    actions, actors, bulk_edit, create_handler, fk, history, impersonation, inlines, m2m, uploads,
};
use crate::admin::actions::AdminAction;
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::{AdminRow, AdminUpdate, ColumnKind, identity_value};
use crate::admin::forms::{
    FormField, FormValues, duplicate_values, parse_password_submission, parse_submission,
};
use crate::admin::session::AdminSession;
use crate::admin::site::AdminPermission;
use crate::admin::templates::zoned_cell_value;
use crate::admin::value::AdminValue;
use crate::admin::zone::DisplayZone;
use crate::auth::PasswordUtils;
use crate::python::{dumps_indent, isoformat, sort_keys};
use crate::schemas::link_headers::urlencode;

/// The hidden input carrying the `updated_at` an edit form was drawn
/// from: Python's `_VERSION_FIELD`.
const VERSION_FIELD: &str = "_row_version";

/// The bookkeeping columns the detail view shows apart: Python's
/// `_AUDIT_FIELDS`.
const AUDIT_FIELDS: [&str; 4] = ["created_at", "updated_at", "created_by", "updated_by"];

/// Python's `_version_token`: the stored `updated_at` as `isoformat()`.
pub(super) fn version_token(admin: &AdminModel, row: &AdminRow) -> Option<String> {
    admin.column("updated_at")?;
    match row.get("updated_at") {
        Some(AdminValue::DateTime(value)) => Some(isoformat(value)),
        _ => None,
    }
}

/// Python's `_parse_version`: `datetime.fromisoformat` over the posted
/// token, a naive value read as UTC.
fn parse_version(admin: &AdminModel, token: Option<&str>) -> Option<DateTime<Utc>> {
    let token: &str = token?;
    admin.column("updated_at")?;
    DateTime::parse_from_rfc3339(token)
        .map(|value| value.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(token, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|value| value.and_utc())
        })
}

/// The row `identity` names inside the principal's scope, else
/// `404 record not found`: Python's `_get_scoped`.
pub(super) async fn find_record<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    identity: &str,
) -> Result<AdminRow, AdminError> {
    admin
        .entity()
        .find(
            &state.db,
            &admin.options.identity_field,
            identity_value(identity),
            state.scope_for(principal, admin),
        )
        .await?
        .ok_or_else(|| AdminError::http(StatusCode::NOT_FOUND, "record not found"))
}

/// The bcrypt hash of each `password_fields` plaintext, computed off the
/// async runtime: Python's `apply_password_fields` through
/// `asyncio.to_thread`.
async fn hash_passwords(
    passwords: IndexMap<String, String>,
) -> Result<Vec<(String, AdminValue)>, AdminError> {
    if passwords.is_empty() {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(move || {
        let hasher: PasswordUtils = PasswordUtils::default();
        passwords
            .into_iter()
            .map(|(name, plain)| {
                hasher
                    .hash(&plain)
                    .map(|hashed| (name, AdminValue::Text(hashed)))
            })
            .collect::<Result<Vec<_>, _>>()
    })
    .await
    .map_err(|error| {
        tracing::error!(%error, "admin password hashing task failed");
        AdminError::Internal
    })?
    .map_err(|violation| {
        tracing::error!(message = %violation.message, "admin password could not be hashed");
        AdminError::Internal
    })
}

/// What every form page renders besides its fields.
pub(super) struct FormPage<'a> {
    pub(super) admin: &'a AdminModel,
    pub(super) mode: &'static str,
    pub(super) identity: Option<&'a str>,
    pub(super) fields: Vec<FormField>,
    pub(super) action_url: String,
    pub(super) back_url: String,
    pub(super) form_error: Option<String>,
    pub(super) version: Option<String>,
    pub(super) intro: Option<String>,
    pub(super) title: Option<String>,
}

impl<B: AdminAuthBackend> AdminState<B> {
    pub(super) fn render_form(
        &self,
        incoming: &Incoming,
        session: &AdminSession,
        principal: &B::Principal,
        nav: &Nav,
        page: FormPage<'_>,
        status: StatusCode,
    ) -> AdminResult {
        let mut context: Context = self.user_context(session, principal);
        context.extend([
            ("admin", admin_object(page.admin)),
            ("mode", Value::from(page.mode)),
            ("form_fields", Value::from(Serde(&page.fields))),
            ("action_url", Value::from(page.action_url)),
            ("back_url", Value::from(page.back_url)),
            ("form_error", page.form_error.map_or_else(none, Value::from)),
        ]);
        if let Some(identity) = page.identity {
            context.insert("identity", Value::from(identity));
        }
        if let Some(intro) = page.intro {
            context.insert("form_intro", Value::from(intro));
        }
        if let Some(title) = page.title {
            context.insert("form_title", Value::from(title));
        }
        context.insert("version_field", Value::from(VERSION_FIELD));
        context.insert("version_token", page.version.map_or_else(none, Value::from));
        self.render(incoming, "form.html", context, status, Some(nav))
    }
}

async fn create_form<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let admin: &AdminModel = state.require_admin(slug, AdminModel::creates)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::Create)?;
    if let Some(creating) =
        create_handler::Creating::of(&incoming, &session, &principal, &nav, admin)
    {
        return create_handler::render_form(
            &state,
            &creating,
            create_handler::HandlerForm::blank(),
        )
        .await;
    }
    let editable: Vec<String> = admin.editable_field_names(true);
    let prefill: FormValues = incoming
        .query
        .iter()
        .filter(|(name, _)| editable.contains(name))
        .cloned()
        .collect();
    let submitted: Option<&FormValues> = (!prefill.is_empty()).then_some(&prefill);
    let mut fields: Vec<FormField> = fk::form_fields(
        &state,
        admin,
        &principal,
        None,
        submitted,
        &IndexMap::new(),
        FormKind::Create,
    )
    .await?;
    fields.extend(
        m2m::form_fields(
            &state,
            admin,
            &principal,
            None,
            None,
            &IndexMap::new(),
            &admin.options.readonly_fields,
        )
        .await?,
    );
    let page = FormPage {
        admin,
        mode: "create",
        identity: None,
        fields,
        action_url: format!("{}/m/{slug}/new", state.prefix),
        back_url: format!("{}/m/{slug}/", state.prefix),
        form_error: None,
        version: None,
        intro: None,
        title: None,
    };
    state.render_form(&incoming, &session, &principal, &nav, page, StatusCode::OK)
}

async fn create_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let csrf_token: String = incoming.require_form(&["csrf_token"])?.remove(0);
    let slug: &str = param(&params, "slug");
    let admin: &AdminModel = state.require_admin(slug, AdminModel::creates)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::Create)?;
    AdminState::<B>::check_csrf(&session, &csrf_token)?;
    if let Some(creating) =
        create_handler::Creating::of(&incoming, &session, &principal, &nav, admin)
    {
        return create_handler::submit(&state, &creating).await;
    }
    let form: FormValues = incoming.form_values();
    let (mut data, mut errors) = parse_submission(admin, &form, true, None, state.locale());
    errors.extend(fk::fk_scope_errors(&state, admin, &principal, &data, None).await?);
    let uploaded: Vec<String> =
        uploads::save_uploads(&state, admin, &incoming, &mut data, &mut errors, true).await?;
    let (passwords, password_errors) =
        parse_password_submission(admin, &form, true, state.locale());
    errors.extend(password_errors);
    let (links, link_errors) = m2m::parse(
        &state,
        admin,
        &principal,
        &incoming,
        None,
        &admin.options.readonly_fields,
    )
    .await?;
    errors.extend(link_errors);
    let mut form_error: Option<String> = None;
    if errors.is_empty() {
        let now: DateTime<Utc> = state.now();
        let mut values: Vec<(String, AdminValue)> =
            vec![("id".to_owned(), AdminValue::Uuid((state.uuid_factory)()))];
        for stamp in ["created_at", "updated_at"] {
            if admin.column(stamp).is_some() {
                values.push((stamp.to_owned(), AdminValue::DateTime(now)));
            }
        }
        values.extend(data);
        values.extend(hash_passwords(passwords).await?);
        values.extend(actors::stamps(&state, admin, &principal, true));
        let scope: Option<Condition> = state.scope_for(&principal, admin);
        match admin.entity().insert(&state.db, values, links, scope).await {
            Ok(None) => form_error = Some(state.text("error.out_of_scope")),
            Ok(Some(saved)) => {
                let identity: String = saved
                    .get(&admin.options.identity_field)
                    .map_or_else(|| "None".to_owned(), AdminValue::python_str);
                return Ok(redirect(&format!("{}/m/{slug}/{identity}", state.prefix)));
            }
            Err(error) => form_error = Some(error.message),
        }
    }
    uploads::discard_uploads(admin, &uploaded).await;
    let mut fields: Vec<FormField> = fk::form_fields(
        &state,
        admin,
        &principal,
        None,
        Some(&form),
        &errors,
        FormKind::Create,
    )
    .await?;
    fields.extend(
        m2m::form_fields(
            &state,
            admin,
            &principal,
            None,
            Some(&incoming),
            &errors,
            &admin.options.readonly_fields,
        )
        .await?,
    );
    let page = FormPage {
        admin,
        mode: "create",
        identity: None,
        fields,
        action_url: format!("{}/m/{slug}/new", state.prefix),
        back_url: format!("{}/m/{slug}/", state.prefix),
        form_error,
        version: None,
        intro: None,
        title: None,
    };
    state.render_form(
        &incoming,
        &session,
        &principal,
        &nav,
        page,
        StatusCode::BAD_REQUEST,
    )
}

/// A detail field's value: JSON pretty-printed as Python's
/// `json.dumps(indent=2, ensure_ascii=False, sort_keys=True)`, a datetime
/// in the admin's `display_timezone`.
fn detail_value(kind: ColumnKind, value: &AdminValue, zone: Option<&DisplayZone>) -> Value {
    match value {
        AdminValue::Json(json) if kind == ColumnKind::Json => {
            Value::from(dumps_indent(&sort_keys(json), 2, false))
        }
        other => zoned_cell_value(other, zone),
    }
}

async fn detail_view<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let admin: &AdminModel = state.known_admin(slug)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::View)?;
    let row: AdminRow = find_record(&state, admin, &principal, identity).await?;
    let page = DetailPage {
        admin,
        identity,
        row: &row,
        overrides: None,
        inline_error: None,
    };
    render_detail(
        &state,
        &incoming,
        &session,
        &principal,
        &nav,
        page,
        StatusCode::OK,
    )
    .await
}

/// What a detail page renders: the row, plus a rejected formset to re-draw.
pub(super) struct DetailPage<'a> {
    pub(super) admin: &'a AdminModel,
    pub(super) identity: &'a str,
    pub(super) row: &'a AdminRow,
    pub(super) overrides: inlines::InlineOverride<'a>,
    pub(super) inline_error: Option<String>,
}

/// Python's `_detail_response`.
pub(super) async fn render_detail<B: AdminAuthBackend>(
    state: &AdminState<B>,
    incoming: &Incoming,
    session: &AdminSession,
    principal: &B::Principal,
    nav: &Nav,
    page: DetailPage<'_>,
    status: StatusCode,
) -> AdminResult {
    let DetailPage {
        admin,
        identity,
        row,
        overrides,
        inline_error,
    } = page;
    let slug: String = admin.get_slug();
    let hidden = admin.hidden_field_names();
    let mut fields: Vec<Value> = Vec::new();
    let mut json_columns: Vec<String> = Vec::new();
    for column in admin.entity().columns() {
        if hidden.contains(&column.name) || AUDIT_FIELDS.contains(&column.name.as_str()) {
            continue;
        }
        let value: &AdminValue = row.get(&column.name).unwrap_or(&AdminValue::None);
        if column.kind == ColumnKind::Json && !value.is_none() {
            json_columns.push(column.name.clone());
        }
        fields.push(Value::from(vec![
            Value::from(column.name.clone()),
            detail_value(column.kind, value, admin.display_zone()),
        ]));
    }
    let audit: Value = actors::audit_panel(state, principal, admin, row).await?;
    let can_edit: bool =
        admin.options.can_edit && state.allows(principal, admin, AdminPermission::Edit);
    let can_delete: bool =
        admin.options.can_delete && state.allows(principal, admin, AdminPermission::Delete);
    let inline_blocks: Vec<Value> =
        inlines::build_inlines(state, admin, principal, row, identity, overrides).await?;
    let id: AdminValue = row.get("id").cloned().unwrap_or(AdminValue::None);
    let links: Vec<Value> = m2m::detail(state, admin, principal, &id).await?;
    let mut context: Context = state.user_context(session, principal);
    context.extend([
        ("admin", admin_object(admin)),
        ("identity", Value::from(identity)),
        ("fields", Value::from(fields)),
        ("json_columns", Value::from(json_columns)),
        (
            "upload_urls",
            Value::from(
                admin
                    .options
                    .upload_fields
                    .iter()
                    .filter(|name| row.get(*name).is_some_and(AdminValue::is_truthy))
                    .map(|name| {
                        let url: String =
                            format!("{}/m/{slug}/{identity}/upload/{name}", state.prefix);
                        (name.clone(), url)
                    })
                    .collect::<std::collections::BTreeMap<String, String>>(),
            ),
        ),
        (
            "readonly",
            Value::from(admin.options.readonly_fields.clone()),
        ),
        ("audit", audit),
        (
            "history",
            history::history(state, principal, admin, row, identity, can_edit).await?,
        ),
        ("inlines", Value::from(inline_blocks)),
        ("inline_error", Value::from(inline_error)),
        ("can_edit", Value::from(can_edit)),
        ("can_delete", Value::from(can_delete)),
        (
            "edit_url",
            Value::from(format!("{}/m/{slug}/{identity}/edit", state.prefix)),
        ),
        (
            "delete_url",
            Value::from(format!("{}/m/{slug}/{identity}/delete", state.prefix)),
        ),
        ("links", Value::from(links)),
        (
            "duplicate_url",
            if admin.options.can_duplicate
                && admin.options.can_create
                && state.allows(principal, admin, AdminPermission::Create)
            {
                Value::from(format!("{}/m/{slug}/{identity}/duplicate", state.prefix))
            } else {
                none()
            },
        ),
        (
            "impersonate_url",
            if impersonation::may_impersonate(state, principal, admin, row).await? {
                Value::from(format!("{}/m/{slug}/{identity}/impersonate", state.prefix))
            } else {
                none()
            },
        ),
    ]);
    state.render(incoming, "detail.html", context, status, Some(nav))
}

/// `GET {prefix}/m/{slug}/{identity}/duplicate`: the create form filled
/// with a copy of one row: Python's `duplicate_form`.
///
/// The values come from [`duplicate_values`], plus the source's
/// many-to-many links the principal reaches. The form posts to the
/// ordinary create route, so the copy passes every check a new row does.
async fn duplicate_form<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let admin: &AdminModel = state.require_admin(slug, |admin| {
        admin.options.can_duplicate && admin.options.can_create
    })?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::View)?;
    state.require_access(&principal, admin, AdminPermission::Create)?;
    let row: AdminRow = find_record(&state, admin, &principal, identity).await?;
    let prefill: FormValues = duplicate_values(admin, &row);
    let mut fields: Vec<FormField> = fk::form_fields(
        &state,
        admin,
        &principal,
        None,
        Some(&prefill),
        &IndexMap::new(),
        FormKind::Create,
    )
    .await?;
    let id: AdminValue = row.get("id").cloned().unwrap_or(AdminValue::None);
    fields.extend(
        m2m::form_fields(
            &state,
            admin,
            &principal,
            Some(&id),
            None,
            &IndexMap::new(),
            &admin.options.readonly_fields,
        )
        .await?,
    );
    let page = FormPage {
        admin,
        mode: "create",
        identity: None,
        fields,
        action_url: format!("{}/m/{slug}/new", state.prefix),
        back_url: format!("{}/m/{slug}/{identity}", state.prefix),
        form_error: None,
        version: None,
        intro: None,
        title: Some(crate::admin::i18n::admin_text(
            state.locale(),
            "form.title.duplicate",
            &[("model", admin.get_verbose_name())],
        )),
    };
    state.render_form(&incoming, &session, &principal, &nav, page, StatusCode::OK)
}

async fn edit_form<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let admin: &AdminModel = state.require_admin(slug, |admin| admin.options.can_edit)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::Edit)?;
    let row: AdminRow = find_record(&state, admin, &principal, identity).await?;
    let editable: Vec<String> = admin.editable_field_names_for(&row);
    let locked: Vec<String> = admin.readonly_field_names_for(&row);
    let mut fields: Vec<FormField> = fk::form_fields(
        &state,
        admin,
        &principal,
        Some(&row),
        None,
        &IndexMap::new(),
        FormKind::Edit(&editable),
    )
    .await?;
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
    let page = FormPage {
        admin,
        mode: "edit",
        identity: Some(identity),
        fields,
        action_url: format!("{}/m/{slug}/{identity}/edit", state.prefix),
        back_url: format!("{}/m/{slug}/{identity}", state.prefix),
        form_error: None,
        version: version_token(admin, &row),
        intro: None,
        title: None,
    };
    state.render_form(&incoming, &session, &principal, &nav, page, StatusCode::OK)
}

/// The inputs of an edit form re-drawn with what `incoming` posted.
async fn posted_edit_fields<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    incoming: &Incoming,
    errors: &IndexMap<String, String>,
    editable: &[String],
    locked: &[String],
) -> Result<Vec<FormField>, AdminError> {
    let form: FormValues = incoming.form_values();
    let mut fields: Vec<FormField> = fk::form_fields(
        state,
        admin,
        principal,
        None,
        Some(&form),
        errors,
        FormKind::Edit(editable),
    )
    .await?;
    fields.extend(
        m2m::form_fields(
            state,
            admin,
            principal,
            None,
            Some(incoming),
            errors,
            locked,
        )
        .await?,
    );
    Ok(fields)
}

async fn edit_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let csrf_token: String = incoming.require_form(&["csrf_token"])?.remove(0);
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let admin: &AdminModel = state.require_admin(slug, |admin| admin.options.can_edit)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::Edit)?;
    AdminState::<B>::check_csrf(&session, &csrf_token)?;
    let row: AdminRow = find_record(&state, admin, &principal, identity).await?;
    let form: FormValues = incoming.form_values();
    let editable: Vec<String> = admin.editable_field_names_for(&row);
    let locked: Vec<String> = admin.readonly_field_names_for(&row);
    let (mut data, mut errors) =
        parse_submission(admin, &form, false, Some(&editable), state.locale());
    if let Some(validator) = &admin.options.validate_edit {
        let mut validator_form: FormValues = form.clone();
        for name in &admin.options.upload_fields {
            validator_form.shift_remove(name);
        }
        for file in &incoming.files {
            if file.filename.is_empty() {
                validator_form.shift_remove(&file.name);
            } else {
                validator_form.insert(file.name.clone(), file.filename.clone());
            }
        }
        errors.extend(validator.check(&row, &validator_form));
    }
    errors.extend(fk::fk_scope_errors(&state, admin, &principal, &data, Some(&row)).await?);
    let uploaded: Vec<String> =
        uploads::save_uploads(&state, admin, &incoming, &mut data, &mut errors, false).await?;
    let (passwords, password_errors) =
        parse_password_submission(admin, &form, false, state.locale());
    errors.extend(password_errors);
    let id: AdminValue = row.get("id").cloned().unwrap_or(AdminValue::None);
    let (links, link_errors) =
        m2m::parse(&state, admin, &principal, &incoming, Some(&id), &locked).await?;
    errors.extend(link_errors);
    let mut version: Option<String> = form
        .get(VERSION_FIELD)
        .filter(|token| !token.is_empty())
        .cloned();
    let expected: Option<DateTime<Utc>> = parse_version(admin, version.as_deref());
    let mut form_error: Option<String> = None;
    let mut status: StatusCode = StatusCode::BAD_REQUEST;
    if errors.is_empty() {
        data.extend(hash_passwords(passwords).await?);
        data.extend(actors::stamps(&state, admin, &principal, false));
        match admin
            .entity()
            .update(
                &state.db,
                id,
                data,
                links,
                expected,
                state.now(),
                state.scope_for(&principal, admin),
            )
            .await
        {
            Ok(AdminUpdate::Saved(_)) => {
                return Ok(redirect(&format!("{}/m/{slug}/{identity}", state.prefix)));
            }
            Ok(AdminUpdate::OutOfScope) => form_error = Some(state.text("error.out_of_scope")),
            Ok(AdminUpdate::Conflict) => {
                form_error = Some(state.text("error.edit_conflict"));
                let current: AdminRow = find_record(&state, admin, &principal, identity).await?;
                version = version_token(admin, &current);
                status = StatusCode::CONFLICT;
            }
            Err(error) => form_error = Some(error.message),
        }
    }
    uploads::discard_uploads(admin, &uploaded).await;
    let fields: Vec<FormField> = posted_edit_fields(
        &state, admin, &principal, &incoming, &errors, &editable, &locked,
    )
    .await?;
    let page = FormPage {
        admin,
        mode: "edit",
        identity: Some(identity),
        fields,
        action_url: format!("{}/m/{slug}/{identity}/edit", state.prefix),
        back_url: format!("{}/m/{slug}/{identity}", state.prefix),
        form_error,
        version,
        intro: None,
        title: None,
    };
    state.render_form(&incoming, &session, &principal, &nav, page, status)
}

async fn delete_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let csrf_token: String = incoming.require_form(&["csrf_token"])?.remove(0);
    let slug: &str = param(&params, "slug");
    let identity: &str = param(&params, "identity");
    let admin: &AdminModel = state.require_admin(slug, |admin| admin.options.can_delete)?;
    let (principal, _) = state.resolve_principal(&session).await?;
    state.require_access(&principal, admin, AdminPermission::Delete)?;
    AdminState::<B>::check_csrf(&session, &csrf_token)?;
    let row: AdminRow = find_record(&state, admin, &principal, identity).await?;
    let id: AdminValue = row.get("id").cloned().unwrap_or(AdminValue::None);
    let scope: Option<Condition> = state.scope_for(&principal, admin);
    if admin.entity().delete(&state.db, vec![id], scope).await? == 0 {
        return Err(AdminError::http(StatusCode::NOT_FOUND, "record not found"));
    }
    Ok(redirect(&format!("{}/m/{slug}/", state.prefix)))
}

async fn bulk_action<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let fields: Vec<String> = incoming.require_form(&["csrf_token", "action"])?;
    let (csrf_token, action) = (&fields[0], fields[1].as_str());
    let slug: &str = param(&params, "slug");
    let admin: &AdminModel = state.known_admin(slug)?;
    let (principal, nav) = state.resolve_principal(&session).await?;
    let custom: Option<&AdminAction> = if let Some(name) = action.strip_prefix("custom:") {
        Some(actions::resolve(&state, &principal, admin, name)?)
    } else {
        let needed: AdminPermission = if action == "delete" {
            AdminPermission::Delete
        } else {
            AdminPermission::Edit
        };
        state.require_access(&principal, admin, needed)?;
        None
    };
    AdminState::<B>::check_csrf(&session, csrf_token)?;
    let scope: Option<Condition> = state.scope_for(&principal, admin);
    if action == bulk_edit::BULK_EDIT_ACTION {
        let posted: Vec<String> = incoming.form_list("ids");
        let ids: Vec<AdminValue> =
            actions::reachable_ids(&state, admin, &posted, scope.clone()).await?;
        let raw_ids: Vec<String> = actions::reached_raw(admin, posted, &ids);
        let edit = bulk_edit::BulkEdit {
            incoming: &incoming,
            session: &session,
            principal: &principal,
            nav: &nav,
            admin,
            raw_ids,
            ids,
            scope,
        };
        return bulk_edit::run(&state, edit).await;
    }
    if let Some(custom) = custom {
        let posted: Vec<String> = incoming.form_list("ids");
        let ids: Vec<AdminValue> = actions::reachable_ids(&state, admin, &posted, scope).await?;
        if ids.is_empty() {
            return Ok(redirect(&format!("{}/m/{slug}/", state.prefix)));
        }
        let run = actions::Run {
            admin,
            action: custom,
            raw_ids: actions::reached_raw(admin, posted, &ids),
            ids,
        };
        return actions::run(&state, &incoming, &session, &principal, run).await;
    }
    let ids: Vec<AdminValue> = incoming
        .form_list("ids")
        .iter()
        .map(|raw| identity_value(raw))
        .collect();
    let mut target: String = format!("{}/m/{slug}/", state.prefix);
    if !ids.is_empty() {
        match action {
            "delete" => {
                if !admin.options.can_delete {
                    return Err(AdminError::http(StatusCode::BAD_REQUEST, "delete disabled"));
                }
                admin.entity().delete(&state.db, ids, scope).await?;
            }
            "activate" | "deactivate" => {
                if !admin.options.can_edit || !admin.options.can_toggle_active {
                    return Err(AdminError::http(
                        StatusCode::BAD_REQUEST,
                        "activate/deactivate disabled",
                    ));
                }
                let toggled: Option<u64> = admin
                    .entity()
                    .set_active(&state.db, ids, action == "activate", state.now(), scope)
                    .await?;
                if toggled.is_none() {
                    target.push('?');
                    target.push_str(&urlencode(&[
                        ("flash".to_owned(), state.text("error.out_of_scope")),
                        ("flash_cat".to_owned(), "error".to_owned()),
                    ]));
                }
            }
            _ => return Err(AdminError::http(StatusCode::BAD_REQUEST, "unknown action")),
        }
    }
    Ok(redirect(&target))
}

/// The record routes.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new()
        .route(
            &format!("{prefix}/m/{{slug}}/new"),
            get(endpoint(state, create_form::<B>)).post(endpoint(state, create_submit::<B>)),
        )
        .route(
            &format!("{prefix}/m/{{slug}}/bulk"),
            post(endpoint(state, bulk_action::<B>)),
        )
        .route(
            &format!("{prefix}/m/{{slug}}/{{identity}}"),
            get(endpoint(state, detail_view::<B>)),
        )
        .route(
            &format!("{prefix}/m/{{slug}}/{{identity}}/edit"),
            get(endpoint(state, edit_form::<B>)).post(endpoint(state, edit_submit::<B>)),
        )
        .route(
            &format!("{prefix}/m/{{slug}}/{{identity}}/duplicate"),
            get(endpoint(state, duplicate_form::<B>)),
        )
        .route(
            &format!("{prefix}/m/{{slug}}/{{identity}}/delete"),
            post(endpoint(state, delete_submit::<B>)),
        )
}
