//! A push transport that delivers to a list: the port of
//! `testing/fakes/push.py`.

use super::control::{Shared, Steering, steerable};
use crate::core::BoxFuture;
use crate::push::{PushDevice, PushDispatcher, PushError, PushPayloadSchema, PushPlatformEnum};

/// One notification the fake accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentPush {
    /// The device it went to.
    pub device: PushDevice,
    /// The notification.
    pub payload: PushPayloadSchema,
}

#[derive(Default)]
struct State {
    steering: Steering<PushError>,
    sent: Vec<SentPush>,
}

/// A [`PushDispatcher`] for the platforms a test wants to serve.
///
/// Queue a [`PushError::gone`] to see the service drop a dead device.
///
/// ```
/// use tempest_rust_sdk::push::{PushDevice, PushDispatcher, PushPayloadSchema, PushPlatformEnum};
/// use tempest_rust_sdk::testing::fakes::FakePushDispatcher;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let push = FakePushDispatcher::default();
/// let phone = PushDevice::new(PushPlatformEnum::Android, "device-token");
/// push.send(&phone, &PushPayloadSchema::default()).await?;
/// assert_eq!(push.sent_to("device-token").len(), 1);
/// # Ok::<(), tempest_rust_sdk::push::PushError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakePushDispatcher {
    state: Shared<State>,
    platforms: Vec<PushPlatformEnum>,
}

steerable!(FakePushDispatcher, PushError);

impl Default for FakePushDispatcher {
    /// A transport for every platform.
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl FakePushDispatcher {
    /// A transport for `platforms`; none means all of them.
    #[must_use]
    pub fn new(platforms: Vec<PushPlatformEnum>) -> Self {
        Self {
            state: Shared::default(),
            platforms: if platforms.is_empty() {
                PushPlatformEnum::ALL
                    .iter()
                    .map(|(_, platform)| *platform)
                    .collect()
            } else {
                platforms
            },
        }
    }

    /// The notifications accepted, in order.
    #[must_use]
    pub fn sent(&self) -> Vec<SentPush> {
        self.state.lock().sent.clone()
    }

    /// The notifications to the device whose token is `token`, in order.
    #[must_use]
    pub fn sent_to(&self, token: &str) -> Vec<SentPush> {
        self.state
            .lock()
            .sent
            .iter()
            .filter(|push| push.device.token == token)
            .cloned()
            .collect()
    }
}

impl PushDispatcher for FakePushDispatcher {
    fn platforms(&self) -> Vec<PushPlatformEnum> {
        self.platforms.clone()
    }

    fn send<'a>(
        &'a self,
        device: &'a PushDevice,
        payload: &'a PushPayloadSchema,
    ) -> BoxFuture<'a, Result<(), PushError>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.steering.record("send")?;
            state.sent.push(SentPush {
                device: device.clone(),
                payload: payload.clone(),
            });
            Ok(())
        })
    }
}
