//! Database errors as the Python SDK surfaces them.

use sea_orm::DbErr;

use crate::exceptions::AppError;

impl From<DbErr> for AppError {
    /// A database failure the repository does not translate is a
    /// `500 INTERNAL_SERVER_ERROR`, as an unhandled SQLAlchemy error is in
    /// Python. The cause is logged, never sent to the client.
    fn from(error: DbErr) -> Self {
        tracing::error!(error = %error, "database error");
        Self::default()
    }
}

/// What the database itself answered, when `error` carries it.
#[cfg(any(feature = "sqlite", feature = "postgres"))]
fn database_error(error: &DbErr) -> Option<&dyn sea_orm::sqlx::error::DatabaseError> {
    use sea_orm::RuntimeErr;
    use sea_orm::sqlx::error::Error as SqlxError;

    if let DbErr::Exec(RuntimeErr::SqlxError(cause)) | DbErr::Query(RuntimeErr::SqlxError(cause)) =
        error
        && let SqlxError::Database(database) = cause.as_ref()
    {
        return Some(database.as_ref());
    }
    None
}

/// Whether `error` is a constraint violation: unique, foreign key, not
/// null or check. The cases SQLAlchemy raises as `IntegrityError`.
#[must_use]
pub fn is_integrity_error(error: &DbErr) -> bool {
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        use sea_orm::sqlx::error::ErrorKind;

        database_error(error).is_some_and(|database| {
            matches!(
                database.kind(),
                ErrorKind::UniqueViolation
                    | ErrorKind::ForeignKeyViolation
                    | ErrorKind::NotNullViolation
                    | ErrorKind::CheckViolation
            )
        })
    }
    #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
    {
        let _ = error;
        false
    }
}

/// Whether `PostgreSQL` undid the transaction because of another one: a
/// deadlock (`40P01`) or a serialization failure (`40001`). Nothing was
/// written, so the whole transaction can run again.
pub(crate) fn is_transaction_conflict(error: &DbErr) -> bool {
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        database_error(error)
            .and_then(sea_orm::sqlx::error::DatabaseError::code)
            .is_some_and(|code| matches!(code.as_ref(), "40P01" | "40001"))
    }
    #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
    {
        let _ = error;
        false
    }
}
