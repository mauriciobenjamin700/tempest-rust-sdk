//! `BaseController`: what a router calls, over a [`BaseService`].
//!
//! The port of `tempest_fastapi_sdk.controllers.BaseController`: the
//! boundary the router depends on, so a route never builds a service or
//! a repository. A domain controller embeds this one and adds the
//! endpoints of its own.

use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, IntoActiveModel, TransactionTrait,
};
use serde::Serialize;

use crate::db::Filters;
use crate::db::model::TempestModel;
use crate::db::repository::{ListOptions, PaginateOptions};
use crate::exceptions::AppError;
use crate::schemas::BasePaginationSchema;
use crate::services::BaseService;

/// The CRUD endpoints of one model, delegated to its service.
#[derive(Debug)]
pub struct BaseController<'c, E: TempestModel, R, C = DatabaseConnection> {
    /// The service the controller delegates to.
    pub service: BaseService<'c, E, R, C>,
}

impl<'c, E, R, C> BaseController<'c, E, R, C>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
    R: From<E::Model>,
{
    /// A controller over `service`.
    #[must_use]
    pub fn new(service: BaseService<'c, E, R, C>) -> Self {
        Self { service }
    }

    /// See [`BaseService::get_by_id`].
    ///
    /// # Errors
    ///
    /// The not-found error.
    pub async fn get_by_id(&self, id: impl Into<sea_orm::Value> + Send) -> Result<R, AppError> {
        self.service.get_by_id(id).await
    }

    /// See [`BaseService::list`].
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn list(
        &self,
        filters: &Filters,
        options: ListOptions<E>,
    ) -> Result<Vec<R>, AppError> {
        self.service.list(filters, options).await
    }

    /// See [`BaseService::paginate`].
    ///
    /// # Errors
    ///
    /// The errors of [`BaseService::paginate`].
    pub async fn paginate(
        &self,
        filters: &Filters,
        options: PaginateOptions,
    ) -> Result<BasePaginationSchema<R>, AppError> {
        self.service.paginate(filters, options).await
    }

    /// See [`BaseService::count`].
    ///
    /// # Errors
    ///
    /// The filter errors.
    pub async fn count(&self, filters: &Filters) -> Result<u64, AppError> {
        self.service.count(filters).await
    }

    /// See [`BaseService::update`].
    ///
    /// # Errors
    ///
    /// The not-found and conflict errors.
    pub async fn update<U: Serialize + Sync>(
        &self,
        id: impl Into<sea_orm::Value> + Send,
        data: &U,
    ) -> Result<R, AppError> {
        self.service.update(id, data).await
    }

    /// See [`BaseService::delete`].
    ///
    /// # Errors
    ///
    /// The not-found error.
    pub async fn delete(&self, id: impl Into<sea_orm::Value> + Send) -> Result<(), AppError> {
        self.service.delete(id).await
    }
}
