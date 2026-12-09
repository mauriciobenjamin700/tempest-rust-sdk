//! The table a client application's error reports land in: the port of
//! `tempest_fastapi_sdk.app_errors.models`.
//!
//! The service declares it with `#[model(..., app_error)]` and picks the
//! table name, as it subclasses the abstract Python model. The macro adds
//! `code` (`VARCHAR(120)`), `message` (`TEXT`), `severity` (`VARCHAR(20)`,
//! nullable, column default `error`), `platform` (`VARCHAR(20)`), the four
//! device columns (`VARCHAR(200)`) and a nullable `user_id`; `code`,
//! `severity`, `platform`, `app_version` and `user_id` are indexed.
//!
//! Python's `make_app_error_model` builds the class at runtime with two
//! decisions a Rust entity leaves to the service:
//!
//! - the `user_id` foreign key is **`ON DELETE SET NULL`**, not the
//!   `CASCADE` of the rest of the schema: the report describes a defect of
//!   the application, and deleting the account must not delete the evidence
//!   of the bug. Declare it as the entity's `Relation`;
//! - `created_at` gets its own index, [`app_error_created_at_index`],
//!   because the standard read is newest first and this table grows with no
//!   natural bound.

use sea_orm::sea_query::{Index, IndexCreateStatement};

use crate::db::TempestModel;

/// An error reported by a client application: `BaseAppErrorModel`.
/// Implemented by `#[model(..., app_error)]`.
pub trait BaseAppErrorModel: TempestModel {}

/// The `ix_<table>_created_at` index of `make_app_error_model`.
///
/// ```
/// use sea_orm::sea_query::SqliteQueryBuilder;
/// use tempest_rust_sdk::app_errors::app_error_created_at_index;
///
/// mod app_error {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "AppErrorModel", app_error)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "app_errors")]
///     pub struct Model {}
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// assert_eq!(
///     app_error_created_at_index::<app_error::Entity>().to_string(SqliteQueryBuilder),
///     r#"CREATE INDEX "ix_app_errors_created_at" ON "app_errors" ("created_at")"#,
/// );
/// ```
#[must_use]
pub fn app_error_created_at_index<E: BaseAppErrorModel>() -> IndexCreateStatement {
    let table: E = E::default();
    let mut index: IndexCreateStatement = Index::create();
    index
        .name(format!("ix_{}_created_at", table.table_name()))
        .table(table)
        .col(<E as TempestModel>::created_at_column());
    index
}
