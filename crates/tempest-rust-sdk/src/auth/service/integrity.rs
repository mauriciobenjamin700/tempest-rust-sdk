//! Reading the constraint a failed signup insert broke: the part of
//! `tempest_fastapi_sdk.db.integrity.parse_integrity_error` the signup
//! path needs.

use sea_orm::DbErr;

/// The kind of violation, when the driver reported one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Violation {
    #[cfg_attr(
        not(any(feature = "sqlite", feature = "postgres")),
        expect(dead_code, reason = "built only from a driver error")
    )]
    Unique,
    NotNull,
}

/// What a constraint violation names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IntegrityFailure {
    pub(super) kind: Violation,
    pub(super) columns: Vec<String>,
    pub(super) constraint: Option<String>,
}

impl IntegrityFailure {
    /// The single column involved, `None` for zero or several: Python's
    /// `IntegrityFailure.column`.
    pub(super) fn column(&self) -> Option<&str> {
        match self.columns.as_slice() {
            [only] => Some(only),
            _ => None,
        }
    }
}

/// The columns of SQLite's `<KIND> constraint failed: t.a, t.b`.
#[cfg_attr(
    all(not(feature = "sqlite"), not(feature = "postgres"), not(test)),
    expect(dead_code, reason = "read only from a driver error")
)]
fn sqlite_columns(message: &str, marker: &str) -> Option<Vec<String>> {
    let (_, tail) = message.split_once(marker)?;
    Some(
        tail.split(", ")
            .map(|qualified| {
                qualified
                    .trim()
                    .rsplit_once('.')
                    .map_or(qualified.trim(), |(_, column)| column)
                    .to_owned()
            })
            .collect(),
    )
}

/// The columns of Postgres' `Key (a, b)=(...) already exists.`.
#[cfg_attr(
    all(not(feature = "postgres"), not(test)),
    expect(dead_code, reason = "read only from the Postgres driver error")
)]
fn postgres_columns(detail: &str) -> Vec<String> {
    detail
        .split_once("Key (")
        .and_then(|(_, tail)| tail.split_once(")="))
        .map(|(columns, _)| columns.split(", ").map(str::to_owned).collect())
        .unwrap_or_default()
}

/// The unique or not-null violation behind `error`, if that is what it is.
pub(super) fn parse_integrity_error(error: &DbErr) -> Option<IntegrityFailure> {
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        use sea_orm::RuntimeErr;
        use sea_orm::sqlx::error::{Error as SqlxError, ErrorKind};

        if let DbErr::Exec(RuntimeErr::SqlxError(cause))
        | DbErr::Query(RuntimeErr::SqlxError(cause)) = error
            && let SqlxError::Database(database) = cause.as_ref()
        {
            let message: &str = database.message();
            let constraint: Option<String> = database.constraint().map(str::to_owned);
            let kind: Violation = match database.kind() {
                ErrorKind::UniqueViolation => Violation::Unique,
                ErrorKind::NotNullViolation => Violation::NotNull,
                _ => return None,
            };
            let marker: &str = match kind {
                Violation::Unique => "UNIQUE constraint failed: ",
                Violation::NotNull => "NOT NULL constraint failed: ",
            };
            #[cfg(feature = "postgres")]
            let postgres: Option<Vec<String>> = database
                .try_downcast_ref::<sea_orm::sqlx::postgres::PgDatabaseError>()
                .map(|pg| match kind {
                    Violation::Unique => pg.detail().map(postgres_columns).unwrap_or_default(),
                    Violation::NotNull => pg
                        .column()
                        .map(|column| vec![column.to_owned()])
                        .unwrap_or_default(),
                });
            #[cfg(not(feature = "postgres"))]
            let postgres: Option<Vec<String>> = None;
            let columns: Vec<String> = postgres
                .or_else(|| sqlite_columns(message, marker))
                .unwrap_or_default();
            return Some(IntegrityFailure {
                kind,
                columns,
                constraint,
            });
        }
    }
    #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
    let _ = error;
    None
}

#[cfg(test)]
mod tests {
    use super::{postgres_columns, sqlite_columns};

    #[test]
    fn the_driver_sentences_name_their_columns() {
        assert_eq!(
            sqlite_columns(
                "UNIQUE constraint failed: users.phone",
                "UNIQUE constraint failed: "
            ),
            Some(vec!["phone".to_owned()])
        );
        assert_eq!(
            postgres_columns("Key (tenant, phone)=(a, b) already exists."),
            vec!["tenant".to_owned(), "phone".to_owned()]
        );
    }
}
