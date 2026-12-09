//! Where the alert recipients come from: the `.env` or the user table.

use std::collections::HashSet;
use std::sync::Arc;

#[cfg(feature = "db")]
use sea_orm::{ColumnTrait, DatabaseConnection, QueryFilter, QueryOrder, QuerySelect};

use super::protocols::AlertRecipientsProvider;
use crate::core::BoxError;
#[cfg(feature = "db")]
use crate::db::{BaseUserModel, TempestModel};
use crate::python::strip;

/// Recipients fixed at boot, typically `ALERT_EMAILS`.
///
/// Each address is stripped of Python's white space; blank entries are
/// dropped and duplicates collapse, keeping the first spelling, so a
/// trailing comma in the `.env` costs nothing.
///
/// ```
/// use tempest_rust_sdk::alerts::{AlertRecipientsProvider, static_recipients};
///
/// # tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
/// let provider: AlertRecipientsProvider =
///     static_recipients(&[" ops@example.com ", "", "ops@example.com"]);
/// assert_eq!(provider().await.unwrap(), vec!["ops@example.com".to_owned()]);
/// # });
/// ```
#[must_use]
pub fn static_recipients<S: AsRef<str>>(emails: &[S]) -> AlertRecipientsProvider {
    let mut seen: HashSet<&str> = HashSet::new();
    let fixed: Arc<Vec<String>> = Arc::new(
        emails
            .iter()
            .map(|email| strip(email.as_ref()))
            .filter(|email| !email.is_empty() && seen.insert(email))
            .map(ToOwned::to_owned)
            .collect(),
    );
    Arc::new(move || {
        let fixed: Arc<Vec<String>> = Arc::clone(&fixed);
        Box::pin(async move { Ok::<Vec<String>, BoxError>(fixed.as_ref().clone()) })
    })
}

/// Recipients read from the user table: every active admin, then `extra`.
///
/// Queried once per **delivery**, after deduplication, so a burst of
/// errors costs one `SELECT` per e-mail and a newly promoted admin starts
/// receiving without a restart. It runs on its own pool connection: the
/// alert goes out after the response, when the request's transaction is
/// gone. `extra` is typically `ALERT_EMAILS` (an on-call inbox nobody logs
/// in with); duplicates collapse, keeping the first.
///
/// ```
/// use sea_orm::DatabaseConnection;
/// use tempest_rust_sdk::alerts::{AlertRecipientsProvider, admin_recipients};
///
/// mod user {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "UserModel", user)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "users")]
///     pub struct Model {}
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// fn recipients(db: DatabaseConnection) -> AlertRecipientsProvider {
///     admin_recipients::<user::Entity, &str>(db, &["oncall@example.com"])
/// }
/// ```
#[cfg(feature = "db")]
#[must_use]
pub fn admin_recipients<U, S>(
    connection: DatabaseConnection,
    extra: &[S],
) -> AlertRecipientsProvider
where
    U: BaseUserModel,
    S: AsRef<str>,
{
    let fixed: AlertRecipientsProvider = static_recipients(extra);
    Arc::new(move || {
        let connection: DatabaseConnection = connection.clone();
        let fixed: AlertRecipientsProvider = Arc::clone(&fixed);
        Box::pin(async move {
            let admins: Vec<String> = U::find()
                .select_only()
                .column(U::email_column())
                .filter(U::is_admin_column().eq(true))
                .filter(<U as TempestModel>::is_active_column().eq(true))
                .order_by_asc(U::email_column())
                .into_tuple::<String>()
                .all(&connection)
                .await?;
            let mut seen: HashSet<String> = HashSet::new();
            Ok::<Vec<String>, BoxError>(
                admins
                    .into_iter()
                    .chain(fixed().await?)
                    .filter(|email| seen.insert(email.clone()))
                    .collect(),
            )
        })
    })
}
