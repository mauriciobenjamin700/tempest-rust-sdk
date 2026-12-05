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

/// Whether `error` is a constraint violation: unique, foreign key, not
/// null or check. The cases SQLAlchemy raises as `IntegrityError`.
#[must_use]
pub fn is_integrity_error(error: &DbErr) -> bool {
    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    {
        use sea_orm::RuntimeErr;
        use sea_orm::sqlx::error::{Error as SqlxError, ErrorKind};

        if let DbErr::Exec(RuntimeErr::SqlxError(cause))
        | DbErr::Query(RuntimeErr::SqlxError(cause)) = error
            && let SqlxError::Database(database) = cause.as_ref()
        {
            return matches!(
                database.kind(),
                ErrorKind::UniqueViolation
                    | ErrorKind::ForeignKeyViolation
                    | ErrorKind::NotNullViolation
                    | ErrorKind::CheckViolation
            );
        }
    }
    #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
    let _ = error;
    false
}
