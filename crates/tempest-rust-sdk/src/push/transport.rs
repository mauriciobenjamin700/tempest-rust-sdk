//! The transport contract and the Web Push transport: the port of
//! `tempest_fastapi_sdk.push.dispatcher` and `push.transports.webpush`.

use std::fmt;

use super::schemas::{PushDevice, PushPayloadSchema, PushPlatformEnum};
use crate::core::BoxFuture;
use crate::webpush::{
    WebPushBody, WebPushDispatcher, WebPushErrorKind, WebPushKeysSchema, WebPushPayloadSchema,
    WebPushSendOptions, WebPushSubscriptionSchema,
};

/// What kind of failure a [`PushError`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushErrorKind {
    /// `PushError`: the device keeps its row and is tried again on the
    /// next fan-out.
    Failed,
    /// `PushDeviceGoneError`: the provider disowned the device; delete it.
    Gone,
    /// The transport was built with its integration switched off: Python's
    /// `IntegrationDisabledException` from `FCMTransport.send`.
    Disabled,
}

/// A delivery attempt that failed: Python's `PushError` /
/// `PushDeviceGoneError`. The message never holds the raw token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushError {
    /// Which failure.
    pub kind: PushErrorKind,
    /// What happened.
    pub message: String,
    /// The device, masked.
    pub masked_token: Option<String>,
    /// The provider's status, when the transport exposes one.
    pub status_code: Option<u16>,
}

impl PushError {
    /// A failure that keeps the device.
    #[must_use]
    pub fn failed(message: impl Into<String>, device: &PushDevice) -> Self {
        Self {
            kind: PushErrorKind::Failed,
            message: message.into(),
            masked_token: Some(device.masked_token()),
            status_code: None,
        }
    }

    /// The provider disowned the device.
    #[must_use]
    pub fn gone(message: impl Into<String>, device: &PushDevice) -> Self {
        Self {
            kind: PushErrorKind::Gone,
            ..Self::failed(message, device)
        }
    }

    /// Whether the device should be deleted.
    #[must_use]
    pub const fn is_gone(&self) -> bool {
        matches!(self.kind, PushErrorKind::Gone)
    }
}

impl fmt::Display for PushError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PushError {}

/// Deliver one notification to one device: Python's `PushDispatcher`
/// protocol. The fan-out, the pruning and partial failure belong to
/// [`DeviceService`](super::DeviceService), not to each transport.
pub trait PushDispatcher: Send + Sync {
    /// The platforms this transport delivers to.
    fn platforms(&self) -> Vec<PushPlatformEnum>;

    /// Deliver `payload` to `device`.
    ///
    /// # Errors
    ///
    /// [`PushErrorKind::Gone`] when the provider reports the device unknown
    /// or expired; [`PushErrorKind::Failed`] for any other failure.
    fn send<'a>(
        &'a self,
        device: &'a PushDevice,
        payload: &'a PushPayloadSchema,
    ) -> BoxFuture<'a, Result<(), PushError>>;

    /// The Web Push dispatcher behind this transport, when it is one:
    /// [`DeviceService::register`](super::DeviceService::register) checks a
    /// web endpoint against it before storing it.
    fn web_push_dispatcher(&self) -> Option<&WebPushDispatcher> {
        None
    }
}

/// Browsers, through the VAPID [`WebPushDispatcher`]: Python's
/// `WebPushTransport`.
#[derive(Debug, Clone)]
pub struct WebPushTransport {
    /// The dispatcher deliveries go through; device registration checks
    /// endpoints against it too.
    pub dispatcher: WebPushDispatcher,
}

impl WebPushTransport {
    /// The transport over `dispatcher`.
    #[must_use]
    pub const fn new(dispatcher: WebPushDispatcher) -> Self {
        Self { dispatcher }
    }

    /// The payload as the service worker reads it: `image` is the icon, an
    /// empty `data` is left out.
    fn web_payload(payload: &PushPayloadSchema) -> WebPushPayloadSchema {
        WebPushPayloadSchema {
            title: payload.title.clone(),
            body: payload.body.clone(),
            icon: payload.image.clone(),
            tag: payload.tag.clone(),
            data: (!payload.data.is_empty()).then(|| {
                payload
                    .data
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone().into()))
                    .collect()
            }),
            ..WebPushPayloadSchema::default()
        }
    }
}

impl PushDispatcher for WebPushTransport {
    fn platforms(&self) -> Vec<PushPlatformEnum> {
        vec![PushPlatformEnum::Web]
    }

    fn web_push_dispatcher(&self) -> Option<&WebPushDispatcher> {
        Some(&self.dispatcher)
    }

    fn send<'a>(
        &'a self,
        device: &'a PushDevice,
        payload: &'a PushPayloadSchema,
    ) -> BoxFuture<'a, Result<(), PushError>> {
        Box::pin(async move {
            let (Some(p256dh), Some(auth)) = (
                device.p256dh.as_ref().filter(|key| !key.is_empty()),
                device.auth.as_ref().filter(|key| !key.is_empty()),
            ) else {
                return Err(PushError::failed(
                    "Web device is missing its encryption keys",
                    device,
                ));
            };
            let subscription: WebPushSubscriptionSchema = WebPushSubscriptionSchema {
                endpoint: device.token.clone(),
                keys: WebPushKeysSchema {
                    p256dh: p256dh.clone(),
                    auth: auth.clone(),
                },
                expiration_time: device.expiration_time,
            };
            let body: WebPushBody = WebPushBody::Payload(Self::web_payload(payload));
            let Err(error) = self
                .dispatcher
                .send(&subscription, &body, &WebPushSendOptions::default())
                .await
            else {
                return Ok(());
            };
            let masked: String = device.masked_token();
            Err(match error.kind {
                WebPushErrorKind::Gone => PushError {
                    status_code: error.status_code,
                    ..PushError::gone(format!("Subscription gone for {masked}"), device)
                },
                WebPushErrorKind::EndpointRefused { permanent: true } => {
                    PushError::gone(format!("Endpoint refused for {masked}"), device)
                }
                WebPushErrorKind::EndpointRefused { permanent: false } => {
                    PushError::failed(format!("Web Push delivery failed for {masked}"), device)
                }
                WebPushErrorKind::Delivery => PushError {
                    status_code: error.status_code,
                    ..PushError::failed(format!("Web Push delivery failed for {masked}"), device)
                },
            })
        })
    }
}
