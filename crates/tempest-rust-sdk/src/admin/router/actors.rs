//! Who wrote a row: the `created_by` / `updated_by` stamps of the admin's
//! writes and the names the detail page shows for them. Python's
//! `_stamp_audit` and `actor_label`.

use uuid::Uuid;

use minijinja::Value;

use super::{AdminError, AdminState, none};
use crate::admin::auth::AdminAuthBackend;
use crate::admin::config::AdminModel;
use crate::admin::entity::{AdminRow, identity_value};
use crate::admin::site::AdminPermission;
use crate::admin::value::AdminValue;

/// Python's `_stamp_audit`: the acting principal in `created_by` (on
/// create) and `updated_by`, for the columns `admin` has. Nothing when
/// the principal's id is not a UUID.
pub(super) fn stamps<B: AdminAuthBackend>(
    state: &AdminState<B>,
    admin: &AdminModel,
    principal: &B::Principal,
    creating: bool,
) -> Vec<(String, AdminValue)> {
    let Ok(actor) = Uuid::parse_str(&state.backend.principal_id(principal)) else {
        return Vec::new();
    };
    let mut values: Vec<(String, AdminValue)> = Vec::new();
    if creating && admin.column("created_by").is_some() {
        values.push(("created_by".to_owned(), AdminValue::Uuid(actor)));
    }
    if admin.column("updated_by").is_some() {
        values.push(("updated_by".to_owned(), AdminValue::Uuid(actor)));
    }
    values
}

/// The detail page's `created_by` and `updated_by`: [`label`] of each,
/// `none` when absent.
pub(super) async fn labels<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    row: &AdminRow,
) -> Result<(Value, Value), AdminError> {
    let named = |found: Option<String>| found.map_or_else(none, Value::from);
    Ok((
        named(label(state, principal, row.get("created_by")).await?),
        named(label(state, principal, row.get("updated_by")).await?),
    ))
}

/// Python's `actor_label`: the name of the author of a change, within the
/// user admin's scope.
///
/// `None` for no author; the stored id when the backend no longer loads
/// that principal, or when the principal's model is registered under a
/// `row_scope` the signed-in principal does not reach it through (or may
/// not `View`); else
/// [`display_name`](AdminAuthBackend::display_name). Python asks whether
/// that admin declares a `row_scope`; here the scope is one function for
/// every model, so the check is whether it restricts that admin.
async fn label<B: AdminAuthBackend>(
    state: &AdminState<B>,
    principal: &B::Principal,
    stored: Option<&AdminValue>,
) -> Result<Option<String>, AdminError> {
    let Some(stored) = stored.filter(|value| !value.is_none()) else {
        return Ok(None);
    };
    let uid: String = stored.python_str();
    let Some(actor) = state.backend.load_principal(&state.db, &uid).await? else {
        return Ok(Some(uid));
    };
    let actor_admin: Option<&AdminModel> = state.backend.principal_model_name().and_then(|name| {
        state
            .site
            .iter_models()
            .into_iter()
            .find(|admin| admin.entity().model_name() == name)
    });
    if let Some(actor_admin) = actor_admin
        && let Some(scope) = state.scope_for(principal, actor_admin)
    {
        if !state.allows(principal, actor_admin, AdminPermission::View) {
            return Ok(Some(uid));
        }
        let visible = actor_admin
            .entity()
            .find(&state.db, "id", identity_value(&uid), Some(scope))
            .await?;
        if visible.is_none() {
            return Ok(Some(uid));
        }
    }
    Ok(Some(state.backend.display_name(&actor)))
}
