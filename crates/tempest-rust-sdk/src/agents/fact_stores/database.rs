//! Facts in a table.

use std::fmt;
use std::marker::PhantomData;

use sea_orm::sea_query::{Expr, Index, IndexCreateStatement};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbErr, QueryFilter, QueryOrder,
};

use super::super::AgentTable;
use super::super::memory::{Fact, FactFuture, FactStore, FactStoreError};
use crate::core::unix_time;
use crate::db::is_integrity_error;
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

    async fn overwrite(
        &self,
        key: &str,
        value: &str,
        subject: Option<&str>,
        now: f64,
    ) -> Result<bool, DbErr> {
        let updated = E::update_many()
            .col_expr(column::<E>("value")?, Expr::value(value))
            .col_expr(column::<E>("written_at")?, Expr::value(now))
            .col_expr(E::updated_at_column(), Expr::value(utc_now()))
            .filter(exactly::<E>(key, subject)?)
            .exec(&self.db)
            .await?;
        Ok(updated.rows_affected > 0)
    }

    async fn write(&self, key: &str, value: &str, subject: Option<&str>) -> Result<Fact, DbErr> {
        let now: f64 = unix_time();
        let fact: Fact = Fact::new(key, value, subject, now);
        if self.overwrite(key, value, subject, now).await? {
            return Ok(fact);
        }
        let mut row: E::ActiveModel = E::ActiveModel::default();
        set_column::<E, _>(&mut row, "key", key);
        set_column::<E, _>(&mut row, "value", value);
        set_column::<E, _>(&mut row, "subject", subject.map(str::to_owned));
        set_column::<E, _>(&mut row, "written_at", now);
        match row.insert(&self.db).await {
            Ok(_) => Ok(fact),
            Err(error) if is_integrity_error(&error) => {
                if self.overwrite(key, value, subject, now).await? {
                    Ok(fact)
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    async fn delete(&self, key: &str, subject: Option<&str>) -> Result<bool, DbErr> {
        let deleted = E::delete_many()
            .filter(exactly::<E>(key, subject)?)
            .exec(&self.db)
            .await?;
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
