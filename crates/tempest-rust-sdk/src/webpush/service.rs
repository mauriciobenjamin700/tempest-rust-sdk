//! Store, prune and deliver Web Push subscriptions: the port of
//! `tempest_fastapi_sdk.webpush.service`.

use std::collections::HashSet;
use std::num::NonZeroU64;

use sea_orm::{
    ActiveValue, ConnectionTrait, DatabaseConnection, DatabaseTransaction, IntoActiveModel,
    TransactionTrait,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use super::dispatcher::{WebPushBody, WebPushDispatcher, WebPushErrorKind, WebPushSendManyOptions};
use super::schemas::{WebPushKeysSchema, WebPushSubscriptionSchema};
use super::web_push_subscription_model::{ActiveModel, Entity, Model};
use crate::AppError;
use crate::db::{BaseRepository, CursorPaginateOptions, Filters, GetOptions, ListOptions};
use crate::exceptions::PushEndpointNotPublicException;

/// Rows [`WebPushSubscriptionService::notify_all`] loads per batch.
pub const DEFAULT_BROADCAST_PAGE_SIZE: NonZeroU64 = NonZeroU64::new(500).expect("500 is not zero");

/// Dispatches [`WebPushSubscriptionService::notify_all`] keeps in flight.
pub const DEFAULT_BROADCAST_CONCURRENCY: usize = 32;

/// The per-call options of [`WebPushSubscriptionService::notify_user`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotifyUserOptions {
    /// Overrides the dispatcher's TTL.
    pub ttl_seconds: Option<i64>,
    /// Endpoints never contacted and never pruned: the device that made
    /// the change a multi-device sync notification is about.
    pub exclude_endpoints: Vec<String>,
}

/// The per-call options of [`WebPushSubscriptionService::notify_all`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyAllOptions {
    /// Overrides the dispatcher's TTL.
    pub ttl_seconds: Option<i64>,
    /// Endpoints never contacted and never pruned.
    pub exclude_endpoints: Vec<String>,
    /// Rows loaded per batch. `NonZeroU64` makes Python's
    /// `ValueError("page_size must be >= 1")` unrepresentable.
    pub page_size: NonZeroU64,
    /// Dispatches in flight at once; `None` sends a batch at once.
    pub max_concurrency: Option<usize>,
}

impl Default for NotifyAllOptions {
    fn default() -> Self {
        Self {
            ttl_seconds: None,
            exclude_endpoints: Vec::new(),
            page_size: DEFAULT_BROADCAST_PAGE_SIZE,
            max_concurrency: Some(DEFAULT_BROADCAST_CONCURRENCY),
        }
    }
}

fn filters(pairs: &[(&str, Value)]) -> Filters {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect::<Map<String, Value>>()
}

/// Store, prune and deliver Web Push subscriptions: Python's
/// `WebPushSubscriptionService`, over the
/// [`web_push_subscription_model`](super::web_push_subscription_model)
/// table.
#[derive(Debug)]
pub struct WebPushSubscriptionService<'c, C = DatabaseConnection> {
    repository: BaseRepository<'c, Entity, C>,
    dispatcher: WebPushDispatcher,
}

impl<'c, C> WebPushSubscriptionService<'c, C>
where
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// The service over `repository`, delivering through `dispatcher`.
    #[must_use]
    pub const fn new(
        repository: BaseRepository<'c, Entity, C>,
        dispatcher: WebPushDispatcher,
    ) -> Self {
        Self {
            repository,
            dispatcher,
        }
    }

    /// The dispatcher deliveries go through.
    #[must_use]
    pub const fn dispatcher(&self) -> &WebPushDispatcher {
        &self.dispatcher
    }

    /// Persist a subscription, keyed by `endpoint`: Python's `subscribe`.
    ///
    /// The endpoint is checked first with
    /// [`WebPushDispatcher::check_endpoint`], so registration and delivery
    /// share one policy; a host that does not resolve right now is
    /// accepted (every send checks again). The same owner subscribing again
    /// updates keys, `expiration_time` and (when given) `user_agent`. An
    /// endpoint registered to another account is returned unchanged unless
    /// `transfer_ownership`: knowing an endpoint must not be enough to take
    /// a device from its owner. Never echo the row to the requester.
    ///
    /// # Errors
    ///
    /// [`PushEndpointNotPublicException`] (`422`) when the dispatcher
    /// would refuse the endpoint; the repository errors.
    pub async fn subscribe(
        &self,
        user_id: Uuid,
        subscription: &WebPushSubscriptionSchema,
        user_agent: Option<String>,
        transfer_ownership: bool,
    ) -> Result<Model, AppError> {
        if let Err(error) = self.dispatcher.check_endpoint(&subscription.endpoint).await {
            if matches!(error.kind, WebPushErrorKind::EndpointRefused { .. }) {
                return Err(PushEndpointNotPublicException.into());
            }
            tracing::info!("Accepting push endpoint whose host did not resolve: {error}");
        }
        let existing: Option<Model> = self
            .repository
            .get_or_none(
                &filters(&[("endpoint", Value::from(subscription.endpoint.as_str()))]),
                GetOptions::default(),
            )
            .await?;
        if let Some(existing) = existing {
            if existing.user_id != user_id && !transfer_ownership {
                return Ok(existing);
            }
            let mut active: ActiveModel = existing.into_active_model();
            active.user_id = ActiveValue::Set(user_id);
            active.p256dh = ActiveValue::Set(subscription.keys.p256dh.clone());
            active.auth = ActiveValue::Set(subscription.keys.auth.clone());
            active.expiration_time = ActiveValue::Set(subscription.expiration_time);
            if let Some(user_agent) = user_agent {
                active.user_agent = ActiveValue::Set(Some(user_agent));
            }
            return self.repository.update(active).await;
        }
        self.repository
            .add(ActiveModel {
                user_id: ActiveValue::Set(user_id),
                endpoint: ActiveValue::Set(subscription.endpoint.clone()),
                p256dh: ActiveValue::Set(subscription.keys.p256dh.clone()),
                auth: ActiveValue::Set(subscription.keys.auth.clone()),
                expiration_time: ActiveValue::Set(subscription.expiration_time),
                user_agent: ActiveValue::Set(user_agent),
                ..Default::default()
            })
            .await
    }

    /// Remove the subscription with `endpoint`: Python's `unsubscribe`.
    ///
    /// With `user_id` the delete is scoped to that owner, and a row of
    /// another account answers `false` exactly as an unknown endpoint, so
    /// the caller cannot learn who holds it. Every request-driven path must
    /// pass it; `None` is for maintenance, such as pruning.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn unsubscribe(
        &self,
        endpoint: &str,
        user_id: Option<Uuid>,
    ) -> Result<bool, AppError> {
        let mut pairs: Vec<(&str, Value)> = vec![("endpoint", Value::from(endpoint))];
        if let Some(user_id) = user_id {
            pairs.push(("user_id", Value::from(user_id.to_string())));
        }
        let Some(existing) = self
            .repository
            .get_or_none(&filters(&pairs), GetOptions::default())
            .await?
        else {
            return Ok(false);
        };
        self.repository.delete(existing.id).await?;
        Ok(true)
    }

    /// Every subscription of a user; `[]` when none.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn list_for_user(&self, user_id: Uuid) -> Result<Vec<Model>, AppError> {
        self.repository
            .list(
                &filters(&[("user_id", Value::from(user_id.to_string()))]),
                ListOptions::default(),
            )
            .await
    }

    /// Every subscription of every user, in one list. For delivery prefer
    /// [`notify_all`](Self::notify_all), which walks the table in batches.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn list_all(&self) -> Result<Vec<Model>, AppError> {
        self.repository
            .list(&Filters::new(), ListOptions::default())
            .await
    }

    /// Delete the subscriptions of `endpoints`; how many rows went.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn prune(&self, endpoints: &[String]) -> Result<usize, AppError> {
        let mut deleted: usize = 0;
        for endpoint in endpoints {
            if self.unsubscribe(endpoint, None).await? {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    fn to_schema(row: &Model) -> WebPushSubscriptionSchema {
        WebPushSubscriptionSchema {
            endpoint: row.endpoint.clone(),
            keys: WebPushKeysSchema {
                p256dh: row.p256dh.clone(),
                auth: row.auth.clone(),
            },
            expiration_time: row.expiration_time,
        }
    }

    async fn deliver(
        &self,
        rows: &[Model],
        body: &WebPushBody,
        ttl_seconds: Option<i64>,
        max_concurrency: Option<usize>,
    ) -> Result<usize, AppError> {
        let subscriptions: Vec<WebPushSubscriptionSchema> =
            rows.iter().map(Self::to_schema).collect();
        let gone: Vec<String> = self
            .dispatcher
            .send_many(
                &subscriptions,
                body,
                &WebPushSendManyOptions {
                    ttl_seconds,
                    headers: Vec::new(),
                    max_concurrency,
                },
            )
            .await;
        if !gone.is_empty() {
            self.prune(&gone).await?;
        }
        Ok(rows.len() - gone.len())
    }

    /// Send `body` to every device of a user and delete the ones the push
    /// service reports gone: Python's `notify_user`.
    ///
    /// Returns the devices targeted minus the ones pruned: a delivery that
    /// failed for another reason still counts, as in Python.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn notify_user(
        &self,
        user_id: Uuid,
        body: &WebPushBody,
        options: &NotifyUserOptions,
    ) -> Result<usize, AppError> {
        let excluded: HashSet<&str> = options
            .exclude_endpoints
            .iter()
            .map(String::as_str)
            .collect();
        let rows: Vec<Model> = self
            .list_for_user(user_id)
            .await?
            .into_iter()
            .filter(|row| !excluded.contains(row.endpoint.as_str()))
            .collect();
        if rows.is_empty() {
            return Ok(0);
        }
        self.deliver(&rows, body, options.ttl_seconds, None).await
    }

    /// Send `body` to every stored device, pruning the dead ones: Python's
    /// `notify_all`.
    ///
    /// The table is walked by cursor, newest first, `page_size` rows at a
    /// time, so memory does not grow with the subscriber base and rows
    /// deleted on an earlier page never make the walk skip one. Rows
    /// created while it runs are not visited.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn notify_all(
        &self,
        body: &WebPushBody,
        options: &NotifyAllOptions,
    ) -> Result<usize, AppError> {
        let excluded: HashSet<&str> = options
            .exclude_endpoints
            .iter()
            .map(String::as_str)
            .collect();
        let limit: i64 = i64::try_from(options.page_size.get()).unwrap_or(i64::MAX);
        let mut delivered: usize = 0;
        let mut cursor: Option<String> = None;
        loop {
            let page = self
                .repository
                .cursor_paginate(
                    &Filters::new(),
                    CursorPaginateOptions {
                        cursor,
                        limit,
                        ..CursorPaginateOptions::default()
                    },
                )
                .await?;
            let rows: Vec<Model> = page
                .items
                .into_iter()
                .filter(|row| !excluded.contains(row.endpoint.as_str()))
                .collect();
            if !rows.is_empty() {
                delivered += self
                    .deliver(&rows, body, options.ttl_seconds, options.max_concurrency)
                    .await?;
            }
            match page.next_cursor {
                Some(next) if page.has_more => cursor = Some(next),
                _ => return Ok(delivered),
            }
        }
    }
}
