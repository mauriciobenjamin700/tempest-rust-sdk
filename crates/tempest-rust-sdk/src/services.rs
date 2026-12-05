//! `BaseService`: the business layer over a [`BaseRepository`].
//!
//! The port of `tempest_fastapi_sdk.services.BaseService`. Python maps a
//! row to its response with the repository's `map_to_response`; here the
//! response type implements `From<Model>`.

use std::str::FromStr;

use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, IntoActiveModel, TransactionTrait,
};
use serde::Serialize;

use crate::db::model::TempestModel;
use crate::db::repository::{
    BaseRepository, GetOptions, ListOptions, PaginateOptions, WhereOptions,
};
use crate::db::{Filters, values};
use crate::exceptions::AppError;
use crate::schemas::{BasePaginationSchema, BaseSchema, ToDictOptions};

/// The CRUD of one model, answered as the response type `R`.
///
/// Every method delegates to the repository and maps the rows with
/// `R::from`. A domain service embeds this one and adds or replaces what
/// involves orchestration: several repositories, side effects, rules.
#[derive(Debug)]
pub struct BaseService<'c, E: TempestModel, R, C = DatabaseConnection> {
    /// The repository the service delegates to.
    pub repository: BaseRepository<'c, E, C>,
    response: std::marker::PhantomData<R>,
}

impl<'c, E, R, C> BaseService<'c, E, R, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
    R: From<E::Model>,
{
    /// A service over `repository`.
    #[must_use]
    pub fn new(repository: BaseRepository<'c, E, C>) -> Self {
        Self {
            repository,
            response: std::marker::PhantomData,
        }
    }

    /// The record with this `id`.
    ///
    /// # Errors
    ///
    /// The repository's not-found error.
    pub async fn get_by_id(&self, id: impl Into<sea_orm::Value> + Send) -> Result<R, AppError> {
        Ok(R::from(
            self.repository.get_by_id(id, GetOptions::default()).await?,
        ))
    }

    /// The record matching `filters`, or `None`.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn get_or_none(&self, filters: &Filters) -> Result<Option<R>, AppError> {
        Ok(self
            .repository
            .get_or_none(filters, GetOptions::default())
            .await?
            .map(R::from))
    }

    /// Every record matching `filters`. Empty is success.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn list(
        &self,
        filters: &Filters,
        options: ListOptions<E>,
    ) -> Result<Vec<R>, AppError> {
        Ok(self
            .repository
            .list(filters, options)
            .await?
            .into_iter()
            .map(R::from)
            .collect())
    }

    /// One numbered page, its items mapped.
    ///
    /// # Errors
    ///
    /// The errors of [`BaseRepository::paginate`].
    pub async fn paginate(
        &self,
        filters: &Filters,
        options: PaginateOptions,
    ) -> Result<BasePaginationSchema<R>, AppError> {
        let page = self.repository.paginate(filters, options).await?;
        Ok(BasePaginationSchema {
            items: page.items.into_iter().map(R::from).collect(),
            total: page.total,
            page: page.page,
            page_size: page.page_size,
            pages: page.pages,
        })
    }

    /// How many records match.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn count(&self, filters: &Filters) -> Result<u64, AppError> {
        self.repository
            .count(filters, WhereOptions::default())
            .await
    }

    /// Whether a record matches.
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn exists(&self, filters: &Filters) -> Result<bool, AppError> {
        self.repository
            .exists(filters, WhereOptions::default())
            .await
    }

    /// Apply `data` to the record with this `id` and save it.
    ///
    /// Every field of `data.to_dict()` that names a column is set, so a
    /// `None` field leaves its column as it is. A field that is not a
    /// column is skipped, as Python's `setattr` on a non-column attribute
    /// never reaches the database.
    ///
    /// # Errors
    ///
    /// The not-found and update conflict errors of the repository; a
    /// `500` when a value does not fit its column, a mismatch between the
    /// update schema and the model.
    pub async fn update<U: Serialize + Sync>(
        &self,
        id: impl Into<sea_orm::Value> + Send,
        data: &U,
    ) -> Result<R, AppError> {
        let found: E::Model = self.repository.get_by_id(id, GetOptions::default()).await?;
        let mut changed: E::ActiveModel = found.into_active_model();
        for (field, value) in data.to_dict(&ToDictOptions::default()) {
            if field.chars().any(char::is_uppercase) {
                continue;
            }
            let Ok(column) = <E as EntityTrait>::Column::from_str(&field) else {
                continue;
            };
            let column_type = sea_orm::ColumnTrait::def(&column).get_column_type().clone();
            let bound = values::bind(&column_type, &field, &value).map_err(|_| {
                tracing::error!(
                    model = E::MODEL_NAME,
                    field,
                    "update value does not fit its column"
                );
                AppError::default()
            })?;
            changed.set(column, bound);
        }
        Ok(R::from(self.repository.update(changed).await?))
    }

    /// Delete the record with this `id`.
    ///
    /// # Errors
    ///
    /// The repository's not-found error.
    pub async fn delete(&self, id: impl Into<sea_orm::Value> + Send) -> Result<(), AppError> {
        self.repository.delete(id).await
    }
}
