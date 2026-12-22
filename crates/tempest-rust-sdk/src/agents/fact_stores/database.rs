//! Facts in a table.

use std::fmt;
use std::marker::PhantomData;

use sea_orm::sea_query::{Expr, Index, IndexCreateStatement};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbBackend, DbErr, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};
use uuid::Uuid;

use super::super::AgentTable;
use super::super::memory::{Fact, FactFuture, FactStore, FactStoreError};
use crate::core::unix_time;
use crate::db::errors::{is_integrity_error, is_transaction_conflict};
use crate::db::model::{read_column, set_column, utc_now};
use crate::db::repository::column_named;

/// One durable fact, as a row: the port of `BaseFactModel`.
///
/// Implemented by `#[model(..., agent_fact)]`, which adds `key`, `value`,
/// `subject` and `written_at`. Create [`fact_indexes`] with the table.
pub trait BaseFactModel: AgentTable {}

/// `UNIQUE (subject, key)`, named `uq_<table>_subject_key`, the constraint
/// Python asks the migration to add.
///
/// A database takes two `NULL` subjects for different ones, so it does not
/// guard the shared namespace. [`DbFactStore`] reads the newest row and
/// writes and deletes every copy.
#[must_use]
pub fn fact_indexes<E: BaseFactModel>() -> Vec<IndexCreateStatement> {
    let table: E = E::default();
    let mut index: IndexCreateStatement = Index::create();
    index
        .name(format!("uq_{}_subject_key", table.table_name()))
        .table(E::default())
        .unique();
    for column in ["subject", "key"].into_iter().filter_map(column_named::<E>) {
        index.col(column);
    }
    vec![index]
}

/// How many times a write starts over: a `put` can lose the row it waited
/// for to a `forget`.
const WRITE_ATTEMPTS: usize = 5;

/// A [`FactStore`] over a table.
///
/// Every operation commits on its own, so what the agent asserted stays
/// even when its run fails later.
pub struct DbFactStore<E: BaseFactModel> {
    db: DatabaseConnection,
    model: PhantomData<E>,
}

impl<E: BaseFactModel> Clone for DbFactStore<E> {
    fn clone(&self) -> Self {
        Self::new(self.db.clone())
    }
}

impl<E: BaseFactModel> fmt::Debug for DbFactStore<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DbFactStore")
            .field("model", &E::MODEL_NAME)
            .finish_non_exhaustive()
    }
}

fn column<E: BaseFactModel>(name: &str) -> Result<E::Column, DbErr> {
    column_named::<E>(name)
        .ok_or_else(|| DbErr::Custom(format!("{} has no column {name}", E::MODEL_NAME)))
}

fn of_subject<E: BaseFactModel>(subject: Option<&str>) -> Result<Condition, DbErr> {
    let column: E::Column = column::<E>("subject")?;
    Ok(Condition::all().add(match subject {
        Some(subject) => column.eq(subject),
        None => column.is_null(),
    }))
}

fn exactly<E: BaseFactModel>(key: &str, subject: Option<&str>) -> Result<Condition, DbErr> {
    Ok(of_subject::<E>(subject)?.add(column::<E>("key")?.eq(key)))
}

fn fact_of<E: BaseFactModel>(row: &E::Model) -> Fact {
    let text = |name: &str| read_column::<E, String>(row, name);
    Fact::new(
        &text("key").unwrap_or_default(),
        &text("value").unwrap_or_default(),
        text("subject").as_deref(),
        read_column::<E, f64>(row, "written_at").unwrap_or_default(),
    )
}

impl<E: BaseFactModel> DbFactStore<E> {
    /// A store over the table of `E`.
    #[must_use]
    pub const fn new(db: DatabaseConnection) -> Self {
        Self {
            db,
            model: PhantomData,
        }
    }

    async fn find(&self, key: &str, subject: Option<&str>) -> Result<Option<Fact>, DbErr> {
        let row: Option<E::Model> = E::find()
            .filter(exactly::<E>(key, subject)?)
            .order_by_desc(column::<E>("written_at")?)
            .one(&self.db)
            .await?;
        Ok(row.as_ref().map(fact_of::<E>))
    }

    /// The copies of the fact a write touches. In `PostgreSQL` they come
    /// locked, in the order of their ids: two writers that lock them in the
    /// order they find them deadlock. A copy inserted meanwhile is left to its
    /// writer, as if that write came later. `SQLite` has a single writer and
    /// needs no lock.
    async fn copies(
        transaction: &DatabaseTransaction,
        key: &str,
        subject: Option<&str>,
    ) -> Result<Condition, DbErr> {
        let copies: Condition = exactly::<E>(key, subject)?;
        if transaction.get_database_backend() != DbBackend::Postgres {
            return Ok(copies);
        }
        let ids: Vec<Uuid> = E::find()
            .select_only()
            .column(E::id_column())
            .filter(copies)
            .order_by_asc(E::id_column())
            .lock_exclusive()
            .into_tuple()
            .all(transaction)
            .await?;
        Ok(Condition::all().add(E::id_column().is_in(ids)))
    }

    async fn overwrite(&self, fact: &Fact) -> Result<bool, DbErr> {
        let transaction: DatabaseTransaction = self.db.begin().await?;
        let copies: Condition =
            Self::copies(&transaction, &fact.key, fact.subject.as_deref()).await?;
        let updated = E::update_many()
            .col_expr(column::<E>("value")?, Expr::value(fact.value.as_str()))
            .col_expr(column::<E>("written_at")?, Expr::value(fact.updated_at))
            .col_expr(E::updated_at_column(), Expr::value(utc_now()))
            .filter(copies)
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(updated.rows_affected > 0)
    }

    async fn write(&self, key: &str, value: &str, subject: Option<&str>) -> Result<Fact, DbErr> {
        let fact: Fact = Fact::new(key, value, subject, unix_time());
        for _ in 1..WRITE_ATTEMPTS {
            match self.write_once(&fact).await {
                Err(error) if is_integrity_error(&error) || is_transaction_conflict(&error) => {}
                Err(error) => return Err(error),
                Ok(()) => return Ok(fact),
            }
        }
        self.write_once(&fact).await?;
        Ok(fact)
    }

    /// Update the copies of the fact or, when there is none, insert it. An
    /// integrity error is another writer inserting it in between.
    async fn write_once(&self, fact: &Fact) -> Result<(), DbErr> {
        if self.overwrite(fact).await? {
            return Ok(());
        }
        let mut row: E::ActiveModel = E::ActiveModel::default();
        set_column::<E, _>(&mut row, "key", fact.key.as_str());
        set_column::<E, _>(&mut row, "value", fact.value.as_str());
        set_column::<E, _>(&mut row, "subject", fact.subject.clone());
        set_column::<E, _>(&mut row, "written_at", fact.updated_at);
        row.insert(&self.db).await?;
        Ok(())
    }

    async fn delete(&self, key: &str, subject: Option<&str>) -> Result<bool, DbErr> {
        for _ in 1..WRITE_ATTEMPTS {
            match self.delete_once(key, subject).await {
                Err(error) if is_transaction_conflict(&error) => {}
                ended => return ended,
            }
        }
        self.delete_once(key, subject).await
    }

    async fn delete_once(&self, key: &str, subject: Option<&str>) -> Result<bool, DbErr> {
        let transaction: DatabaseTransaction = self.db.begin().await?;
        let copies: Condition = Self::copies(&transaction, key, subject).await?;
        let deleted = E::delete_many().filter(copies).exec(&transaction).await?;
        transaction.commit().await?;
        Ok(deleted.rows_affected > 0)
    }

    async fn list(&self, subject: Option<&str>) -> Result<Vec<Fact>, DbErr> {
        let rows: Vec<E::Model> = E::find()
            .filter(of_subject::<E>(subject)?)
            .order_by_asc(column::<E>("key")?)
            .order_by_desc(column::<E>("written_at")?)
            .all(&self.db)
            .await?;
        let mut facts: Vec<Fact> = rows.iter().map(fact_of::<E>).collect();
        facts.dedup_by(|later, kept| later.key == kept.key);
        Ok(facts)
    }
}

impl<E: BaseFactModel> FactStore for DbFactStore<E> {
    fn get<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, Option<Fact>> {
        Box::pin(async move { self.find(key, subject).await.map_err(FactStoreError::new) })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: &'a str,
        subject: Option<&'a str>,
    ) -> FactFuture<'a, Fact> {
        Box::pin(async move {
            self.write(key, value, subject)
                .await
                .map_err(FactStoreError::new)
        })
    }

    fn forget<'a>(&'a self, key: &'a str, subject: Option<&'a str>) -> FactFuture<'a, bool> {
        Box::pin(async move { self.delete(key, subject).await.map_err(FactStoreError::new) })
    }

    fn all<'a>(&'a self, subject: Option<&'a str>) -> FactFuture<'a, Vec<Fact>> {
        Box::pin(async move { self.list(subject).await.map_err(FactStoreError::new) })
    }
}
