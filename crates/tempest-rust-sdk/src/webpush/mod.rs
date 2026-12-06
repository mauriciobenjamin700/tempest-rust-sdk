//! Browser Web Push: VAPID-signed, `aes128gcm`-encrypted notifications to
//! the subscriptions browsers hand out. The port of
//! `tempest_fastapi_sdk.webpush`.

mod dispatcher;
mod ece;
pub(crate) mod router;
pub(crate) mod schemas;
mod service;
mod session;
mod vapid;
pub mod web_push_subscription_model;

pub use dispatcher::{
    DEFAULT_DNS_REFUSAL_WINDOW_SECONDS, DEFAULT_PRUNE_AFTER_DNS_REFUSALS, DEFAULT_WEBPUSH_TIMEOUT,
    Entropy, KNOWN_PUSH_SERVICE_HOSTS, MAX_TRACKED_DNS_REFUSALS, WebPushBody,
    WebPushConfigurationError, WebPushDispatcher, WebPushDispatcherOptions, WebPushError,
    WebPushErrorKind, WebPushSendManyOptions, WebPushSendOptions, system_entropy,
};
pub use router::{CurrentUserId, VapidPublicKey, WebPushRouterOptions, make_web_push_router};
pub use schemas::{
    WebPushActionSchema, WebPushDir, WebPushKeysSchema, WebPushPayloadSchema,
    WebPushSubscriptionSchema, WebPushVibrate,
};
pub use service::{
    DEFAULT_BROADCAST_CONCURRENCY, DEFAULT_BROADCAST_PAGE_SIZE, NotifyAllOptions,
    NotifyUserOptions, WebPushSubscriptionService,
};
pub use session::{ReqwestWebPushSession, WebPushRequest, WebPushSession, WebPushSessionError};
