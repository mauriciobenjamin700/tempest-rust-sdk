//! Register, fan out and prune push devices: the port of
//! `tempest_fastapi_sdk.push.service`.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Arc;

use sea_orm::{
    ActiveValue, ConnectionTrait, DatabaseConnection, DatabaseTransaction, IntoActiveModel,
    TransactionTrait,
};
use serde_json::{Map, Value};
use tokio::task::JoinSet;
use uuid::Uuid;

use super::device_token_model::{ActiveModel, Entity, Model};
use super::schemas::{
    DeviceRegistrationSchema, PushDevice, PushFanoutResult, PushPayloadSchema, PushPlatformEnum,
    PushResult, mask_push_token,
};
use super::transport::{PushDispatcher, PushError};
use crate::AppError;
use crate::core::{UtcClock, utc_clock};
use crate::db::{BaseRepository, Filters, GetOptions, ListOptions};
use crate::exceptions::PushEndpointNotPublicException;
use crate::webpush::WebPushErrorKind;

fn filters(pairs: &[(&str, Value)]) -> Filters {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect::<Map<String, Value>>()
}

/// Try one device and turn the outcome into its [`PushResult`].
async fn deliver(
    transport: Arc<dyn PushDispatcher>,
    device: PushDevice,
    payload: &PushPayloadSchema,
) -> PushResult {
    let masked: String = device.masked_token();
    let outcome: Result<(), PushError> = transport.send(&device, payload).await;
    let (delivered, pruned, error): (bool, bool, Option<String>) = match outcome {
        Ok(()) => (true, false, None),
        Err(error) if error.is_gone() => {
            tracing::info!("Pruning push device {masked}");
            (false, true, None)
        }
        Err(error) => {
            tracing::warn!("Push delivery failed for {masked}: {error}");
            (false, false, Some(error.message))
        }
    };
    PushResult {
        platform: device.platform,
        masked_token: masked,
        delivered,
        pruned,
        error,
    }
}

/// The per-call options of [`DeviceService::notify_user`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotifyDevicesOptions {
    /// Tokens never contacted and never pruned: the device that made the
    /// change a sync notification is about.
    pub exclude_tokens: Vec<String>,
    /// Only devices of these platforms; empty means every platform.
    pub platforms: Vec<PushPlatformEnum>,
}

/// Store devices and deliver to them through the transport of each
/// platform: Python's `DeviceService`, over the
/// [`device_token_model`](super::device_token_model) table.
///
/// The first transport that claims a platform serves it. A device whose
/// platform no transport serves is skipped, never attempted.
pub struct DeviceService<'c, C = DatabaseConnection> {
    repository: BaseRepository<'c, Entity, C>,
    by_platform: BTreeMap<PushPlatformEnum, Arc<dyn PushDispatcher>>,
    clock: UtcClock,
}

impl<C> fmt::Debug for DeviceService<'_, C> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DeviceService")
            .field("platforms", &self.by_platform.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl<'c, C> DeviceService<'c, C>
where
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    /// The service over `repository`, delivering through `transports`.
    #[must_use]
    pub fn new(
        repository: BaseRepository<'c, Entity, C>,
        transports: &[Arc<dyn PushDispatcher>],
    ) -> Self {
        let mut by_platform: BTreeMap<PushPlatformEnum, Arc<dyn PushDispatcher>> = BTreeMap::new();
        for transport in transports {
            for platform in transport.platforms() {
                by_platform
                    .entry(platform)
                    .or_insert_with(|| Arc::clone(transport));
            }
        }
        Self {
            repository,
            by_platform,
            clock: utc_clock(),
        }
    }

    /// Read `last_seen_at` from `clock` instead of the system clock.
    #[must_use]
    pub fn with_clock(mut self, clock: UtcClock) -> Self {
        self.clock = clock;
        self
    }

    /// The transport that serves `platform`, if any.
    #[must_use]
    pub fn transport_for(&self, platform: PushPlatformEnum) -> Option<&Arc<dyn PushDispatcher>> {
        self.by_platform.get(&platform)
    }

    /// Persist a device, keyed by `token`: Python's `register`.
    ///
    /// A web device is checked first against the Web Push transport's
    /// dispatcher, as `WebPushSubscriptionService::subscribe` does. The
    /// same owner registering again updates the row and `last_seen_at`; a
    /// token registered to another account is returned unchanged unless
    /// `transfer_ownership`. Never echo the row to the requester.
    ///
    /// # Errors
    ///
    /// [`PushEndpointNotPublicException`] (`422`) for a web endpoint the
    /// dispatcher would refuse; the repository errors.
    pub async fn register(
        &self,
        user_id: Uuid,
        registration: &DeviceRegistrationSchema,
        transfer_ownership: bool,
    ) -> Result<Model, AppError> {
        if registration.platform == PushPlatformEnum::Web
            && let Some(dispatcher) = self
                .transport_for(PushPlatformEnum::Web)
                .and_then(|transport| transport.web_push_dispatcher())
            && let Err(error) = dispatcher.check_endpoint(&registration.token).await
        {
            if matches!(error.kind, WebPushErrorKind::EndpointRefused { .. }) {
                return Err(PushEndpointNotPublicException.into());
            }
            tracing::info!("Accepting push endpoint whose host did not resolve: {error}");
        }
        let now = (self.clock)();
        let existing: Option<Model> = self
            .repository
            .get_or_none(
                &filters(&[("token", Value::from(registration.token.as_str()))]),
                GetOptions::default(),
            )
            .await?;
        if let Some(existing) = existing {
            if existing.user_id != user_id && !transfer_ownership {
                return Ok(existing);
            }
            let mut active: ActiveModel = existing.into_active_model();
            active.user_id = ActiveValue::Set(user_id);
            active.platform = ActiveValue::Set(registration.platform.as_str().to_owned());
            active.p256dh = ActiveValue::Set(registration.p256dh.clone());
            active.auth = ActiveValue::Set(registration.auth.clone());
            active.expiration_time = ActiveValue::Set(registration.expiration_time);
            active.app_version = ActiveValue::Set(registration.app_version.clone());
            active.last_seen_at = ActiveValue::Set(Some(now));
            return self.repository.update(active).await;
        }
        self.repository
            .add(ActiveModel {
                user_id: ActiveValue::Set(user_id),
                token: ActiveValue::Set(registration.token.clone()),
                platform: ActiveValue::Set(registration.platform.as_str().to_owned()),
                p256dh: ActiveValue::Set(registration.p256dh.clone()),
                auth: ActiveValue::Set(registration.auth.clone()),
                expiration_time: ActiveValue::Set(registration.expiration_time),
                app_version: ActiveValue::Set(registration.app_version.clone()),
                last_seen_at: ActiveValue::Set(Some(now)),
                ..Default::default()
            })
            .await
    }

    /// Remove the device with `token`: Python's `unregister`. With
    /// `user_id` the delete is scoped to that owner, answering `false` for
    /// another account's device as for an unknown one.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn unregister(&self, token: &str, user_id: Option<Uuid>) -> Result<bool, AppError> {
        let mut pairs: Vec<(&str, Value)> = vec![("token", Value::from(token))];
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

    /// Every device of a user; `[]` when none.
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

    /// The delivery target of a stored row; `None` for a platform this SDK
    /// does not know.
    #[must_use]
    pub fn to_device(row: &Model) -> Option<PushDevice> {
        Some(PushDevice {
            platform: PushPlatformEnum::parse(&row.platform)?,
            token: row.token.clone(),
            p256dh: row.p256dh.clone(),
            auth: row.auth.clone(),
            expiration_time: row.expiration_time,
        })
    }

    /// Send `payload` to every device of a user, each through its
    /// platform's transport, and delete the ones the provider disowned:
    /// Python's `notify_user`. The deliveries run concurrently; one that
    /// fails never stops the others.
    ///
    /// # Errors
    ///
    /// The repository errors.
    pub async fn notify_user(
        &self,
        user_id: Uuid,
        payload: &PushPayloadSchema,
        options: &NotifyDevicesOptions,
    ) -> Result<PushFanoutResult, AppError> {
        let excluded: HashSet<&str> = options.exclude_tokens.iter().map(String::as_str).collect();
        let wanted: HashSet<&str> = options
            .platforms
            .iter()
            .map(|platform| platform.as_str())
            .collect();
        let mut skipped: Vec<String> = Vec::new();
        let mut tokens: Vec<String> = Vec::new();
        let shared: Arc<PushPayloadSchema> = Arc::new(payload.clone());
        let mut deliveries: JoinSet<(usize, PushResult)> = JoinSet::new();
        for row in self.list_for_user(user_id).await? {
            if excluded.contains(row.token.as_str())
                || !(wanted.is_empty() || wanted.contains(row.platform.as_str()))
            {
                continue;
            }
            match Self::to_device(&row).and_then(|device| {
                self.transport_for(device.platform)
                    .map(|transport| (Arc::clone(transport), device))
            }) {
                Some((transport, device)) => {
                    let index: usize = tokens.len();
                    let payload: Arc<PushPayloadSchema> = Arc::clone(&shared);
                    tokens.push(row.token);
                    deliveries
                        .spawn(async move { (index, deliver(transport, device, &payload).await) });
                }
                None => skipped.push(format!("{}/{}", row.platform, mask_push_token(&row.token))),
            }
        }
        let mut finished: Vec<(usize, PushResult)> = deliveries.join_all().await;
        finished.sort_by_key(|(index, _)| *index);
        let results: Vec<PushResult> = finished.into_iter().map(|(_, result)| result).collect();
        for (token, result) in tokens.iter().zip(&results) {
            if result.pruned {
                self.unregister(token, None).await?;
            }
        }
        let fanout: PushFanoutResult = PushFanoutResult { results, skipped };
        Ok(fanout)
    }
}
