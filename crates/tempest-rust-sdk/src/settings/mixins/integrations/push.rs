//! `PushSettings`: Web Push and Firebase together.

use crate::settings::{FirebaseSettings, Settings, WebPushSettings};

/// Every variable a service delivering to browsers *and* phones needs: the
/// Python `PushSettings(WebPushSettings, FirebaseSettings)`.
///
/// Composing the two fragments by hand works too; this struct adds the
/// question neither half answers, [`enabled`](Self::enabled): can this
/// service push at all.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct PushSettings {
    /// The FCM half.
    #[settings(flatten)]
    pub firebase: FirebaseSettings,
    /// The browser half.
    #[settings(flatten)]
    pub webpush: WebPushSettings,
}

impl PushSettings {
    /// Whether Web Push dispatch is configured: a VAPID private key is set.
    #[must_use]
    pub const fn web_enabled(&self) -> bool {
        self.webpush.webpush_enabled()
    }

    /// Whether Firebase is switched on and has an explicit service account.
    #[must_use]
    pub const fn mobile_enabled(&self) -> bool {
        self.firebase.firebase_enabled()
    }

    /// Whether the service can push to at least one platform.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.web_enabled() || self.mobile_enabled()
    }
}
