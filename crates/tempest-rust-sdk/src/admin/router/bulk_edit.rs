//! The bulk "Edit field" branch of the bulk route: Python's `_bulk_edit`
//! and `_bulk_edit_form`.

use std::sync::Arc;

use axum::http::StatusCode;
use indexmap::IndexMap;
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::Condition;

use super::fk::{self, FormKind};
use super::m2m::ids_condition;
use super::{AdminError, AdminResult, AdminState, Incoming, Nav, admin_object, none, redirect};
use crate::admin::audit::AdminAuditWrite;
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::display::humanize_field;
use crate::admin::entity::{AdminBulkUpdate, AdminRow};
use crate::admin::forms::{FormField, FormValues, parse_submission};
use crate::admin::i18n::{admin_plural, admin_text};
use crate::admin::session::AdminSession;
use crate::admin::value::AdminValue;
use crate::schemas::link_headers::urlencode;

/// The `action` value of the bulk "Edit field": Python's
/// `_BULK_EDIT_ACTION`.
pub(super) const BULK_EDIT_ACTION: &str = "bulk_edit";

/// The form field naming the chosen column: Python's `_BULK_FIELD`.
const BULK_FIELD: &str = "bulk_field";

/// The form field marking the value step: Python's `_BULK_INPUT_FIELD`.
const BULK_INPUT_FIELD: &str = "bulk_input";

/// Who runs the bulk edit, on which admin, over which selection.
pub(super) struct BulkEdit<'a, B: AdminAuthBackend> {
    pub(super) incoming: &'a Incoming,
    pub(super) session: &'a AdminSession,
    pub(super) principal: &'a B::Principal,
    pub(super) nav: &'a Nav,
    pub(super) admin: &'a AdminModel,
    /// The selected raw ids the principal reaches, as posted.
    pub(super) raw_ids: Vec<String>,
    /// Their typed values, in the same order.
    pub(super) ids: Vec<AdminValue>,
    pub(super) scope: Option<Condition>,
}

/// What a step of the bulk-edit form redraws.
struct Step<'a> {
    field: Option<&'a str>,
    submitted: Option<&'a FormValues>,
    errors: IndexMap<String, String>,
    status: StatusCode,
}

/// Run the bulk "Edit field" flow: Python's `_bulk_edit`.
///
/// Three posts to the bulk route: which column (skipped when
/// `bulk_edit_fields` names one), its value, then the write. The value is
/// parsed with the edit form's rules, its foreign key checked against the
/// target's scope, a column that `readonly_fields_for` locks on any
/// selected row refuses the whole edit and `validate_edit` is asked for
/// every row. The write is one `UPDATE` rolled back when a row leaves the
/// scope or the database refuses the value; `updated_at` moves, so an edit
/// form opened before reports the conflict.
pub(super) async fn run<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    edit: BulkEdit<'_, B>,
) -> AdminResult {
    let admin: &AdminModel = edit.admin;
    if !admin.options.can_edit || admin.options.bulk_edit_fields.is_empty() {
        return Err(AdminError::http(
            StatusCode::BAD_REQUEST,
            "bulk edit disabled",
        ));
    }
    let list_url: String = format!("{}/m/{}/", state.prefix, admin.get_slug());
    if edit.raw_ids.is_empty() {
        return Ok(redirect(&list_url));
    }
    let fields: &[String] = &admin.options.bulk_edit_fields;
    let chosen: Option<&str> = if fields.len() == 1 {
        Some(fields[0].as_str())
    } else {
        edit.incoming
            .form_field(BULK_FIELD)
            .filter(|name| fields.iter().any(|field| field == name))
    };
    let Some(chosen) = chosen else {
        return form_step(state, &edit, Step::blank(None)).await;
    };
    if edit.incoming.form_field(BULK_INPUT_FIELD) != Some("1") {
        return form_step(state, &edit, Step::blank(Some(chosen))).await;
    }
    let condition: Condition = Condition::all().add(ids_condition(admin, &edit.ids));
    let limit: u64 = u64::try_from(edit.ids.len()).unwrap_or(u64::MAX);
    let rows: Vec<AdminRow> = admin
        .entity()
        .list(
            &state.db,
            super::pages::all_of(Some(condition), edit.scope.clone()),
            limit,
        )
        .await?;
    let form: FormValues = edit.incoming.form_values();
    let only: Vec<String> = vec![chosen.to_owned()];
    let (data, errors) = parse_submission(admin, &form, false, Some(&only), state.locale());
    let errors: IndexMap<String, String> =
        value_errors(state, &edit, chosen, &rows, &form, &data, errors).await?;
    if !errors.is_empty() {
        let step = Step {
            field: Some(chosen),
            submitted: Some(&form),
            errors,
            status: StatusCode::BAD_REQUEST,
        };
        return form_step(state, &edit, step).await;
    }
    let Some(nonce) = edit
        .incoming
        .form_field("submission_nonce")
        .filter(|nonce| !nonce.is_empty())
    else {
        return Err(AdminError::http(
            StatusCode::BAD_REQUEST,
            "missing submission nonce",
        ));
    };
    if !state.revocations.consume_nonce(edit.session, nonce).await {
        return Ok(super::actions::already_processed(state, &admin.get_slug()));
    }
    apply(state, &edit, chosen, &rows, data, &list_url).await
}

/// Write the value to the selected rows, stamped and (with an
/// `audit_model`) audited, and go back to the list with the outcome.
async fn apply<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    edit: &BulkEdit<'_, B>,
    chosen: &str,
    rows: &[AdminRow],
    data: Vec<(String, AdminValue)>,
    list_url: &str,
) -> AdminResult {
    let admin: &AdminModel = edit.admin;
    let mut data: Vec<(String, AdminValue)> = data;
    data.extend(super::actors::stamps(state, admin, edit.principal, false));
    let row_ids: Vec<AdminValue> = rows
        .iter()
        .filter_map(|row| row.get("id").cloned())
        .collect();
    let label: String = humanize_field(chosen);
    let (flash, category): (String, &str) = match admin
        .entity()
        .update_many(
            &state.db,
            row_ids,
            data,
            state.now(),
            edit.scope.clone(),
            admin
                .options
                .audit_model
                .clone()
                .map(|log| AdminAuditWrite {
                    log,
                    actor: Some(state.backend.principal_id(edit.principal)),
                    uuid_factory: Arc::clone(&state.uuid_factory),
                    at: state.now(),
                }),
        )
        .await?
    {
        AdminBulkUpdate::Updated(touched) => (
            admin_plural(
                state.locale(),
                "bulk_edit.done",
                i64::try_from(touched).unwrap_or(i64::MAX),
                &[("field", label)],
            ),
            "success",
        ),
        AdminBulkUpdate::OutOfScope => (state.text("error.out_of_scope"), "error"),
        AdminBulkUpdate::Refused => (
            admin_text(
                state.locale(),
                "bulk_edit.error.conflict",
                &[("field", label)],
            ),
            "error",
        ),
    };
    let query: String = urlencode(&[
        ("flash".to_owned(), flash),
        ("flash_cat".to_owned(), category.to_owned()),
    ]);
    Ok(redirect(&format!("{list_url}?{query}")))
}

/// The errors of the value step, in Python's order: the parse (with a
/// missing value as `required`), then the foreign-key scope, the row
/// locks and `validate_edit`, each only while the previous found nothing.
async fn value_errors<B: AdminAuthBackend>(
    state: &AdminState<B>,
    edit: &BulkEdit<'_, B>,
    chosen: &str,
    rows: &[AdminRow],
    form: &FormValues,
    data: &[(String, AdminValue)],
    mut errors: IndexMap<String, String>,
) -> Result<IndexMap<String, String>, AdminError> {
    let admin: &AdminModel = edit.admin;
    if errors.is_empty() && !data.iter().any(|(name, _)| name == chosen) {
        errors.insert(chosen.to_owned(), state.text("form.error.required"));
    }
    if errors.is_empty() {
        errors.extend(fk::fk_scope_errors(state, admin, edit.principal, data, None).await?);
    }
    if errors.is_empty() {
        let locked: usize = rows
            .iter()
            .filter(|row| {
                admin
                    .readonly_field_names_for(row)
                    .iter()
                    .any(|name| name == chosen)
            })
            .count();
        if locked > 0 {
            errors.insert(
                chosen.to_owned(),
                admin_plural(
                    state.locale(),
                    "bulk_edit.error.locked",
                    i64::try_from(locked).unwrap_or(i64::MAX),
                    &[],
                ),
            );
        }
    }
    if errors.is_empty()
        && let Some(validator) = &admin.options.validate_edit
    {
        for row in rows {
            let refused: IndexMap<String, String> = validator.check(row, form);
            if !refused.is_empty() {
                errors.extend(refused);
                break;
            }
        }
    }
    Ok(errors)
}

impl Step<'_> {
    /// A first draw of the step, with nothing submitted.
    fn blank(field: Option<&str>) -> Step<'_> {
        Step {
            field,
            submitted: None,
            errors: IndexMap::new(),
            status: StatusCode::OK,
        }
    }
}

/// Render a step of the bulk "Edit field" form: Python's
/// `_bulk_edit_form`.
///
/// Without a field it asks which column to set; with one, the column's own
/// widget. Both post back to the bulk route with the selection in hidden
/// fields; the value step carries a fresh single-use nonce.
async fn form_step<B: AdminAuthBackend>(
    state: &Arc<AdminState<B>>,
    edit: &BulkEdit<'_, B>,
    step: Step<'_>,
) -> AdminResult {
    let admin: &AdminModel = edit.admin;
    let slug: String = admin.get_slug();
    let mut hidden: Vec<(String, String)> =
        vec![("action".to_owned(), BULK_EDIT_ACTION.to_owned())];
    hidden.extend(
        edit.raw_ids
            .iter()
            .map(|raw| ("ids".to_owned(), raw.clone())),
    );
    let (fields, submit_label, nonce): (Vec<FormField>, String, Value) = match step.field {
        None => {
            let options: Vec<(String, String)> = admin
                .options
                .bulk_edit_fields
                .iter()
                .map(|name| (name.clone(), humanize_field(name)))
                .collect();
            let field = FormField {
                name: BULK_FIELD.to_owned(),
                label: state.text("bulk_edit.field"),
                widget: "select",
                value: String::new(),
                required: true,
                checked: false,
                step: None,
                options,
                error: None,
                autocomplete_url: None,
                display_label: String::new(),
                selected: Vec::new(),
                timezone: None,
                accept: None,
            };
            (vec![field], state.text("bulk_edit.next"), none())
        }
        Some(field) => {
            hidden.push((BULK_FIELD.to_owned(), field.to_owned()));
            hidden.push((BULK_INPUT_FIELD.to_owned(), "1".to_owned()));
            let only: Vec<String> = vec![field.to_owned()];
            let fields: Vec<FormField> = fk::form_fields(
                state,
                admin,
                edit.principal,
                None,
                step.submitted,
                &step.errors,
                FormKind::Edit(&only),
            )
            .await?;
            (
                fields,
                state.text("bulk_edit.apply"),
                Value::from(state.token(32)),
            )
        }
    };
    let mut context = state.user_context(edit.session, edit.principal);
    context.extend([
        ("admin", admin_object(admin)),
        ("mode", Value::from("action")),
        ("form_title", Value::from(state.text("bulk_edit.title"))),
        (
            "form_intro",
            Value::from(admin_plural(
                state.locale(),
                "action.rows_selected",
                i64::try_from(edit.raw_ids.len()).unwrap_or(i64::MAX),
                &[],
            )),
        ),
        ("form_fields", Value::from(Serde(&fields))),
        ("hidden_inputs", Value::from(Serde(&hidden))),
        ("submit_label", Value::from(submit_label)),
        (
            "action_url",
            Value::from(format!("{}/m/{slug}/bulk", state.prefix)),
        ),
        (
            "back_url",
            Value::from(format!("{}/m/{slug}/", state.prefix)),
        ),
        (
            "form_error",
            step.errors
                .get("__all__")
                .map_or_else(none, |error| Value::from(error.as_str())),
        ),
        ("submission_nonce", nonce),
    ]);
    state.render(
        edit.incoming,
        "form.html",
        context,
        step.status,
        Some(edit.nav),
    )
}
