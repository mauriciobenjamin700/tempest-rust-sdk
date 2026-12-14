//! The CSV import pages: Python's `import_form`, `import_submit`,
//! `import_confirm`, `_import_page` and `_import_pass`. With the
//! `spreadsheet` feature an `.xlsx` upload is read too ([`xlsx`]).

#[cfg(feature = "spreadsheet")]
mod xlsx;

use std::sync::Arc;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use minijinja::Value;
use minijinja::value::Serde;
use sea_orm::{Condition, DatabaseTransaction, TransactionTrait};
use serde_json::json;

use super::{
    AdminError, AdminResult, AdminState, Incoming, Nav, Params, actions, actors, admin_object,
    endpoint, fk, none, param, redirect,
};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::csv_import::{
    ADMIN_IMPORT_MAX_BYTES, ADMIN_IMPORT_PREVIEW_ROWS, CsvRow, ImportOutcome, read_import_payload,
    read_rows, sign_import_payload,
};
use crate::admin::entity::AdminInsert;
use crate::admin::forms::{FormValues, parse_submission};
use crate::admin::i18n::{admin_plural, admin_text};
use crate::admin::session::AdminSession;
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;
use crate::exceptions::AppError;
use crate::schemas::link_headers::urlencode;

/// Leading bytes of a ZIP archive, which every `.xlsx` is: Python's
/// `_ZIP_SIGNATURE`.
const ZIP_SIGNATURE: &[u8] = b"PK\x03\x04";

/// The extra Python names when `.xlsx` cannot be read: Python's
/// `ADMIN_SPREADSHEET_EXTRA`.
#[cfg(not(feature = "spreadsheet"))]
const SPREADSHEET_EXTRA: &str = "tempest-fastapi-sdk[spreadsheet]";

/// Who is importing into which admin.
struct Importing<'a, B: AdminAuthBackend> {
    incoming: &'a Incoming,
    session: &'a AdminSession,
    principal: &'a B::Principal,
    nav: &'a Nav,
    admin: &'a AdminModel,
}

/// What the import page shows besides the upload form.
#[derive(Default)]
struct ImportPage {
    outcome: Option<ImportOutcome>,
    payload: Option<String>,
    form_error: Option<String>,
    status: Option<StatusCode>,
}

impl ImportPage {
    /// The page with `message` on top, `400`.
    fn refused(message: String) -> Self {
        Self {
            form_error: Some(message),
            status: Some(StatusCode::BAD_REQUEST),
            ..Self::default()
        }
    }
}

/// Python's `_import_page`: the upload form, and a preview when given.
fn render<B: AdminAuthBackend>(
    state: &AdminState<B>,
    importing: &Importing<'_, B>,
    page: ImportPage,
) -> AdminResult {
    let admin: &AdminModel = importing.admin;
    let slug: String = admin.get_slug();
    let nonce: Value = if page.payload.is_some() {
        Value::from(state.token(32))
    } else {
        none()
    };
    let mut context = state.user_context(importing.session, importing.principal);
    context.extend([
        ("admin", admin_object(admin)),
        ("columns", Value::from(admin.editable_field_names(true))),
        (
            "action_url",
            Value::from(format!("{}/m/{slug}/import", state.prefix)),
        ),
        (
            "confirm_url",
            Value::from(format!("{}/m/{slug}/import/confirm", state.prefix)),
        ),
        (
            "back_url",
            Value::from(format!("{}/m/{slug}/", state.prefix)),
        ),
        (
            "preview",
            page.outcome
                .as_ref()
                .map_or_else(none, |outcome| Value::from(Serde(outcome))),
        ),
        ("payload", page.payload.map_or_else(none, Value::from)),
        ("submission_nonce", nonce),
        ("max_bytes", Value::from(ADMIN_IMPORT_MAX_BYTES)),
        ("xlsx_available", Value::from(cfg!(feature = "spreadsheet"))),
        ("form_error", page.form_error.map_or_else(none, Value::from)),
    ]);
    state.render(
        importing.incoming,
        "import.html",
        context,
        page.status.unwrap_or(StatusCode::OK),
        Some(importing.nav),
    )
}

/// The cells of one data row as a posted form: a missing cell is absent.
fn row_form(row: &CsvRow) -> FormValues {
    row.iter()
        .filter_map(|(name, cell)| cell.as_ref().map(|cell| (name.clone(), cell.clone())))
        .collect()
}

/// Python's `_import_pass` and `run_import`: parse every row with the
/// create form's rules and the foreign-key scope check, insert each in a
/// savepoint of one transaction (stamped and scope-checked), and commit
/// only when `commit` is set and no row was refused. `Ok(Err)` when the
/// text is not CSV.
async fn import_pass<B: AdminAuthBackend>(
    state: &AdminState<B>,
    importing: &Importing<'_, B>,
    text: &str,
    commit: bool,
) -> Result<Option<ImportOutcome>, AdminError> {
    let Ok(rows) = read_rows(text) else {
        return Ok(None);
    };
    let admin: &AdminModel = importing.admin;
    let columns: Vec<String> = admin.editable_field_names(true);
    let scope: Option<Condition> = state.scope_for(importing.principal, admin);
    let txn: DatabaseTransaction = state.db.begin().await.map_err(AppError::from)?;
    let mut outcome: ImportOutcome = ImportOutcome::default();
    for (index, row) in rows.iter().enumerate() {
        let line: usize = index + 2;
        outcome.total += 1;
        let (data, mut errors) =
            parse_submission(admin, &row_form(row), true, None, state.locale());
        if errors.is_empty() {
            errors = fk::fk_scope_errors(state, admin, importing.principal, &data, None).await?;
        }
        if !errors.is_empty() {
            outcome.errors.push(json!({"row": line, "errors": errors}));
            continue;
        }
        let mut values: Vec<(String, AdminValue)> =
            vec![("id".to_owned(), AdminValue::Uuid((state.uuid_factory)()))];
        for stamp in ["created_at", "updated_at"] {
            if admin.column(stamp).is_some() {
                values.push((stamp.to_owned(), AdminValue::DateTime(state.now())));
            }
        }
        values.extend(data);
        values.extend(actors::stamps(state, admin, importing.principal, true));
        let refusal: Option<String> =
            match admin.entity().insert_in(&txn, values, scope.clone()).await {
                Ok(AdminInsert::Inserted) => None,
                Ok(AdminInsert::OutOfScope) => Some(state.text("error.out_of_scope")),
                Ok(AdminInsert::Refused) => Some(state.text("import.error.conflict")),
                Err(error) => Some(error.message),
            };
        if let Some(message) = refusal {
            outcome
                .errors
                .push(json!({"row": line, "errors": {"": message}}));
            continue;
        }
        outcome.accepted += 1;
        if outcome.sample.len() < ADMIN_IMPORT_PREVIEW_ROWS {
            outcome.sample.push(
                columns
                    .iter()
                    .map(|name| {
                        let cell: String = row.get(name).cloned().flatten().unwrap_or_default();
                        (name.clone(), cell)
                    })
                    .collect(),
            );
        }
    }
    if commit && outcome.errors.is_empty() {
        txn.commit().await.map_err(AppError::from)?;
        outcome.committed = true;
    } else {
        txn.rollback().await.map_err(AppError::from)?;
    }
    Ok(Some(outcome))
}

/// The admin a slug names when it imports, after the `Create` check.
async fn importing_admin<'a, B: AdminAuthBackend>(
    state: &'a AdminState<B>,
    session: &AdminSession,
    slug: &str,
) -> Result<(&'a AdminModel, B::Principal, Nav), AdminError> {
    let admin: &AdminModel = state.require_admin(slug, |admin| {
        admin.options.can_import && admin.options.can_create
    })?;
    let (principal, nav) = state.resolve_principal(session).await?;
    state.require_access(&principal, admin, AdminPermission::Create)?;
    Ok((admin, principal, nav))
}

async fn import_form<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let (admin, principal, nav) = importing_admin(&state, &session, param(&params, "slug")).await?;
    let importing = Importing {
        incoming: &incoming,
        session: &session,
        principal: &principal,
        nav: &nav,
        admin,
    };
    render(&state, &importing, ImportPage::default())
}

/// The uploaded file as CSV text, or the message the page shows instead:
/// the size cap, `.xlsx` (read only with the `spreadsheet` feature, and
/// then turned into CSV, which must fit the cap too), UTF-8.
async fn upload_text<B: AdminAuthBackend>(
    state: &AdminState<B>,
    filename: &str,
    raw: &[u8],
) -> Result<Result<String, String>, AdminError> {
    let too_large = || {
        admin_text(
            state.locale(),
            "import.error.too_large",
            &[("max_kib", (ADMIN_IMPORT_MAX_BYTES / 1024).to_string())],
        )
    };
    if raw.len() > ADMIN_IMPORT_MAX_BYTES {
        return Ok(Err(too_large()));
    }
    let converted: Vec<u8>;
    let mut raw: &[u8] = raw;
    if filename.to_lowercase().ends_with(".xlsx") || raw.starts_with(ZIP_SIGNATURE) {
        converted = match xlsx_text(state, raw).await? {
            Ok(text) if text.len() > ADMIN_IMPORT_MAX_BYTES => return Ok(Err(too_large())),
            Ok(text) => text.into_bytes(),
            Err(message) => return Ok(Err(message)),
        };
        raw = &converted;
    }
    let raw: &[u8] = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    Ok(String::from_utf8(raw.to_vec()).map_err(|_| state.text("import.error.unreadable")))
}

/// Without the `spreadsheet` feature an `.xlsx` is refused, naming the
/// extra, as Python does without `openpyxl`.
#[cfg(not(feature = "spreadsheet"))]
#[allow(clippy::unused_async)]
async fn xlsx_text<B: AdminAuthBackend>(
    state: &AdminState<B>,
    _raw: &[u8],
) -> Result<Result<String, String>, AdminError> {
    Ok(Err(admin_text(
        state.locale(),
        "import.error.xlsx_extra",
        &[("extra", SPREADSHEET_EXTRA.to_owned())],
    )))
}

/// The first tab of an `.xlsx` as CSV text, or the refusal the page
/// shows: formulas without a cached value (the first
/// [`xlsx::FORMULA_CELLS_SHOWN`] named), a reader limit, not a workbook.
#[cfg(feature = "spreadsheet")]
async fn xlsx_text<B: AdminAuthBackend>(
    state: &AdminState<B>,
    raw: &[u8],
) -> Result<Result<String, String>, AdminError> {
    use xlsx::{
        ADMIN_XLSX_IMPORT_MAX_ROWS, ADMIN_XLSX_IMPORT_MAX_UNCOMPRESSED_BYTES, FORMULA_CELLS_SHOWN,
        XlsxRefusal,
    };
    let refusal: XlsxRefusal = match xlsx::xlsx_to_csv(raw.to_vec()).await {
        Ok(text) => return Ok(Ok(text)),
        Err(refusal) => refusal,
    };
    let message: String = match refusal {
        XlsxRefusal::UncachedFormula(cells) => {
            let mut shown: String = cells
                .iter()
                .take(FORMULA_CELLS_SHOWN)
                .cloned()
                .collect::<Vec<String>>()
                .join(", ");
            if cells.len() > FORMULA_CELLS_SHOWN {
                shown.push_str(", …");
            }
            admin_text(
                state.locale(),
                "import.error.xlsx_formula",
                &[("cells", shown)],
            )
        }
        XlsxRefusal::TooLarge => admin_text(
            state.locale(),
            "import.error.xlsx_too_large",
            &[
                ("max_rows", ADMIN_XLSX_IMPORT_MAX_ROWS.to_string()),
                (
                    "max_mib",
                    (ADMIN_XLSX_IMPORT_MAX_UNCOMPRESSED_BYTES / (1024 * 1024)).to_string(),
                ),
            ],
        ),
        XlsxRefusal::Unreadable => state.text("import.error.unreadable_xlsx"),
        XlsxRefusal::Internal(error) => return Err(AdminError::from(error)),
    };
    Ok(Err(message))
}

async fn import_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let csrf_token: String = incoming.require_form(&["csrf_token"])?.remove(0);
    let Some(file) = incoming.files.iter().rev().find(|file| file.name == "file") else {
        return Err(AdminError::Validation(vec![AdminError::missing(
            "body", "file",
        )]));
    };
    let slug: &str = param(&params, "slug");
    let (admin, principal, nav) = importing_admin(&state, &session, slug).await?;
    AdminState::<B>::check_csrf(&session, &csrf_token)?;
    let importing = Importing {
        incoming: &incoming,
        session: &session,
        principal: &principal,
        nav: &nav,
        admin,
    };
    let text: String = match upload_text(&state, &file.filename, &file.bytes).await? {
        Ok(text) => text,
        Err(message) => return render(&state, &importing, ImportPage::refused(message)),
    };
    let Some(outcome) = import_pass(&state, &importing, &text, false).await? else {
        return render(
            &state,
            &importing,
            ImportPage::refused(state.text("import.error.unreadable")),
        );
    };
    let payload: Option<String> = (outcome.accepted > 0 && outcome.errors.is_empty()).then(|| {
        sign_import_payload(
            &state.secret_key,
            Arc::clone(&state.clock),
            slug,
            &state.backend.principal_id(&principal),
            &text,
        )
    });
    let page = ImportPage {
        outcome: Some(outcome),
        payload,
        ..ImportPage::default()
    };
    render(&state, &importing, page)
}

async fn import_confirm<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    params: Params,
) -> AdminResult {
    let session: AdminSession = state.require_session(&incoming.headers).await?;
    let fields: Vec<String> =
        incoming.require_form(&["csrf_token", "payload", "submission_nonce"])?;
    let slug: &str = param(&params, "slug");
    let (admin, principal, nav) = importing_admin(&state, &session, slug).await?;
    AdminState::<B>::check_csrf(&session, &fields[0])?;
    let importing = Importing {
        incoming: &incoming,
        session: &session,
        principal: &principal,
        nav: &nav,
        admin,
    };
    let Some(text) = read_import_payload(
        &state.secret_key,
        Arc::clone(&state.clock),
        &fields[1],
        slug,
        &state.backend.principal_id(&principal),
    ) else {
        return render(
            &state,
            &importing,
            ImportPage::refused(state.text("import.error.payload")),
        );
    };
    if !state.revocations.consume_nonce(&session, &fields[2]).await {
        return Ok(actions::already_processed(&state, slug));
    }
    let outcome: ImportOutcome = import_pass(&state, &importing, &text, true)
        .await?
        .unwrap_or_default();
    if !outcome.committed {
        let page = ImportPage {
            outcome: Some(outcome),
            form_error: Some(state.text("import.error.not_committed")),
            status: Some(StatusCode::BAD_REQUEST),
            ..ImportPage::default()
        };
        return render(&state, &importing, page);
    }
    let query: String = urlencode(&[
        (
            "flash".to_owned(),
            admin_plural(
                state.locale(),
                "import.created",
                i64::try_from(outcome.accepted).unwrap_or(i64::MAX),
                &[],
            ),
        ),
        ("flash_cat".to_owned(), "success".to_owned()),
    ]);
    Ok(redirect(&format!("{}/m/{slug}/?{query}", state.prefix)))
}

/// The import routes.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new()
        .route(
            &format!("{prefix}/m/{{slug}}/import"),
            get(endpoint(state, import_form::<B>)).post(endpoint(state, import_submit::<B>)),
        )
        .route(
            &format!("{prefix}/m/{{slug}}/import/confirm"),
            post(endpoint(state, import_confirm::<B>)),
        )
}
