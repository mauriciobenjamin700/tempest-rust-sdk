//! `AlertSettings`: who is told, and how often, when the API fails badly.

use crate::alerts::{AlertNotifierOptions, EmailAlertChannelOptions};
use crate::core::{
    AppErrorSeverityEnum, DEFAULT_ALERT_MAX_PER_WINDOW, DEFAULT_ALERT_SUBJECT_PREFIX,
    DEFAULT_ALERT_WINDOW_SECONDS,
};
use crate::settings::Settings;

/// What [`AlertSettings::alert_kwargs`] returns: the settings part of
/// [`AlertNotifierOptions`].
///
/// The channel and the recipients stay with the caller: they are objects,
/// not settings. Convert with `.into()` and fill the rest with struct
/// update syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlertKwargs {
    /// `ALERT_ENABLED`.
    pub enabled: bool,
    /// `ALERT_WINDOW_SECONDS`.
    pub window_seconds: u64,
    /// `ALERT_MAX_PER_WINDOW`.
    pub max_per_window: u64,
}

impl From<AlertKwargs> for AlertNotifierOptions {
    fn from(kwargs: AlertKwargs) -> Self {
        Self {
            enabled: kwargs.enabled,
            window_seconds: kwargs.window_seconds,
            max_per_window: kwargs.max_per_window,
            ..Self::default()
        }
    }
}

/// What [`AlertSettings::email_alert_kwargs`] returns: the settings part of
/// [`EmailAlertChannelOptions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailAlertKwargs {
    /// `ALERT_SUBJECT_PREFIX`.
    pub subject_prefix: String,
}

impl From<EmailAlertKwargs> for EmailAlertChannelOptions {
    fn from(kwargs: EmailAlertKwargs) -> Self {
        Self {
            subject_prefix: kwargs.subject_prefix,
        }
    }
}

/// Who is told, and how often, when the API or the app fails badly. Each
/// field reads the variable of the same name in upper case.
///
/// With `ALERT_ENABLED` off, [`disabled_integrations`](crate::settings::BaseAppSettings::disabled_integrations)
/// lists `"alerts"`.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(disabled_integrations = Self::alerts_when_off)]
pub struct AlertSettings {
    /// `ALERT_ENABLED`: master switch for the alerts on API `5xx` responses
    /// and app crash reports. Default: `false`.
    #[settings(default)]
    pub alert_enabled: bool,
    /// `ALERT_EMAILS`: recipients, as a JSON list
    /// (`ALERT_EMAILS='["ops@example.com"]'`). Default: `[]`.
    #[settings(default)]
    pub alert_emails: Vec<String>,
    /// `ALERT_WINDOW_SECONDS`: silence window per fingerprint; the held-back
    /// count goes out with the next alert. Default: `900` (15 minutes).
    #[settings(default = DEFAULT_ALERT_WINDOW_SECONDS.cast_signed(), gt = 0)]
    pub alert_window_seconds: i64,
    /// `ALERT_MAX_PER_WINDOW`: deliveries allowed per window across every
    /// fingerprint of one source (API, app). Default: `20`.
    #[settings(default = DEFAULT_ALERT_MAX_PER_WINDOW.cast_signed(), ge = 1)]
    pub alert_max_per_window: i64,
    /// `ALERT_SUBJECT_PREFIX`: prepended to every subject, for mail
    /// filters. Default: `"[ALERT]"`.
    #[settings(default = DEFAULT_ALERT_SUBJECT_PREFIX)]
    pub alert_subject_prefix: String,
    /// `ALERT_APP_MIN_SEVERITY`: lowest app-report severity that alerts.
    /// The value comes from the client, so the throttle still applies.
    /// Default: `fatal`.
    #[settings(default = AppErrorSeverityEnum::Fatal)]
    pub alert_app_min_severity: AppErrorSeverityEnum,
}

impl AlertSettings {
    /// Map these settings onto [`AlertNotifierOptions`].
    ///
    /// ```
    /// use std::sync::Arc;
    /// use tempest_rust_sdk::alerts::{AlertChannel, AlertNotifier, AlertNotifierOptions, AlertSchema, static_recipients};
    /// use tempest_rust_sdk::core::{BoxError, BoxFuture};
    /// use tempest_rust_sdk::settings::{AlertSettings, BaseAppSettings, SettingsSources};
    ///
    /// struct Discard;
    ///
    /// impl AlertChannel for Discard {
    ///     fn send<'a>(&'a self, _alert: &'a AlertSchema, _to: &'a [String]) -> BoxFuture<'a, Result<(), BoxError>> {
    ///         Box::pin(async { Ok(()) })
    ///     }
    /// }
    ///
    /// let settings = AlertSettings::load_from(SettingsSources::new()).unwrap();
    /// let notifier = AlertNotifier::new(
    ///     Arc::new(Discard),
    ///     static_recipients(&settings.alert_emails),
    ///     AlertNotifierOptions { environment: Some("production".to_owned()), ..settings.alert_kwargs().into() },
    /// )
    /// .unwrap();
    /// assert!(!notifier.enabled());
    /// ```
    #[must_use]
    pub fn alert_kwargs(&self) -> AlertKwargs {
        AlertKwargs {
            enabled: self.alert_enabled,
            window_seconds: self.alert_window_seconds.unsigned_abs(),
            max_per_window: self.alert_max_per_window.unsigned_abs(),
        }
    }

    /// Map these settings onto [`EmailAlertChannelOptions`].
    #[must_use]
    pub fn email_alert_kwargs(&self) -> EmailAlertKwargs {
        EmailAlertKwargs {
            subject_prefix: self.alert_subject_prefix.clone(),
        }
    }

    /// Append `"alerts"` when `ALERT_ENABLED` is off.
    fn alerts_when_off(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.alert_enabled {
            disabled.push("alerts".to_owned());
        }
        disabled
    }
}
