//! Unified push notifications: one API for browsers and phones, the port
//! of `tempest_fastapi_sdk.push`.
//!
//! The application says "notify this user" and [`DeviceService`] picks the
//! transport per device: [`WebPushTransport`] for browsers, [`FcmTransport`]
//! (feature `firebase`) for iOS and Android. A device the provider disowned
//! (HTTP `404`/`410` on the web, `UNREGISTERED` on FCM) is deleted.

pub mod device_token_model;
#[cfg(feature = "firebase")]
mod fcm;
mod router;
mod schemas;
mod service;
mod transport;

#[cfg(feature = "firebase")]
pub use fcm::{
    DEFAULT_FCM_TIMEOUT, FCM_URL, FcmConfigError, FcmCredentials, FcmTransport, FcmTransportOptions,
};
pub use router::{PushRouterOptions, make_push_router};
pub use schemas::{
    DeviceRegistrationSchema, PushDevice, PushFanoutResult, PushPayloadSchema, PushPlatformEnum,
    PushResult, mask_push_token,
};
pub use service::{DeviceService, NotifyDevicesOptions};
pub use transport::{PushDispatcher, PushError, PushErrorKind, WebPushTransport};
