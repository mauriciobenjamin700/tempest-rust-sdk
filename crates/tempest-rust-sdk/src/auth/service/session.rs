//! [`AuthSession`]: the request's unit of work.

use sea_orm::{DatabaseConnection, DatabaseTransaction, TransactionTrait};

use crate::exceptions::AppError;

/// The unit of work a flow method writes through: Python's `AsyncSession`.
///
/// The transaction opens on the first write or read and stays open until
/// [`commit`](Self::commit) or [`rollback`](Self::rollback); a session
/// dropped uncommitted rolls back, as a request that raised does in Python.
/// The refresh-reuse path rolls back, revokes and commits in the middle of
/// a call, which is why the methods take the session and not a bare
/// connection.
#[derive(Debug)]
pub struct AuthSession {
    connection: DatabaseConnection,
    transaction: Option<DatabaseTransaction>,
}

impl AuthSession {
    /// A session over `connection`, with no transaction open yet.
    #[must_use]
    pub fn new(connection: DatabaseConnection) -> Self {
        Self {
            connection,
            transaction: None,
        }
    }

    /// The pool the session opens its transactions on.
    #[must_use]
    pub fn connection(&self) -> &DatabaseConnection {
        &self.connection
    }

    /// The open transaction, opening one when there is none.
    ///
    /// # Errors
    ///
    /// A `500` when the transaction cannot begin.
    pub async fn transaction(&mut self) -> Result<&DatabaseTransaction, AppError> {
        if self.transaction.is_none() {
            self.transaction = Some(self.connection.begin().await?);
        }
        self.transaction.as_ref().ok_or_else(AppError::default)
    }

    /// Commit what the session wrote; a no-op with nothing open.
    ///
    /// # Errors
    ///
    /// A `500` when the commit fails.
    pub async fn commit(&mut self) -> Result<(), AppError> {
        if let Some(transaction) = self.transaction.take() {
            transaction.commit().await?;
        }
        Ok(())
    }

    /// Discard what the session wrote; a no-op with nothing open.
    ///
    /// # Errors
    ///
    /// A `500` when the rollback fails.
    pub async fn rollback(&mut self) -> Result<(), AppError> {
        if let Some(transaction) = self.transaction.take() {
            transaction.rollback().await?;
        }
        Ok(())
    }
}
