//! `FirebaseSettings`: the service account of Firebase Admin.

use crate::settings::{FirebaseKwargs, SecretStr, Settings};

/// Firebase Admin credentials for ID token verification and FCM: the
/// Python `FirebaseSettings`. Each field reads the variable of the same
/// name in upper case.
///
/// `FIREBASE_CREDENTIALS_JSON` and `FIREBASE_CREDENTIALS_PATH` describe the
/// same service account through different channels; with both set the
/// inline JSON wins. With neither, the client falls back to the
/// environment's application-default credential.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(disabled_integrations = Self::firebase_disabled)]
pub struct FirebaseSettings {
    /// `FIREBASE_ENABLED`: kill-switch for the whole integration; `false`
    /// lists `"firebase"` in `disabled_integrations()` and reduces
    /// [`firebase_kwargs`](Self::firebase_kwargs) to `enabled: false`.
    /// Default: `true`.
    #[settings(default = true)]
    pub firebase_enabled: bool,
    /// `FIREBASE_PROJECT_ID`: the project the ID tokens are issued for.
    /// Default: `""`.
    #[settings(default)]
    pub firebase_project_id: String,
    /// `FIREBASE_CREDENTIALS_PATH`: path to a service-account JSON file.
    /// Default: `""`.
    #[settings(default)]
    pub firebase_credentials_path: String,
    /// `FIREBASE_CREDENTIALS_JSON`: the service-account JSON inline.
    /// Default: `""`.
    #[settings(default)]
    pub firebase_credentials_json: SecretStr,
}

impl FirebaseSettings {
    /// The client's options: the Python `firebase_kwargs()`. Empty strings
    /// are left out, so the client's own default applies; with
    /// `FIREBASE_ENABLED` off only `enabled: false` is set, and no
    /// credential is forwarded.
    #[must_use]
    pub fn firebase_kwargs(&self) -> FirebaseKwargs {
        if !self.firebase_enabled {
            return FirebaseKwargs {
                enabled: Some(false),
                ..FirebaseKwargs::default()
            };
        }
        let filled = |value: &str| (!value.is_empty()).then(|| value.to_owned());
        FirebaseKwargs {
            credentials_json: filled(self.firebase_credentials_json.get_secret_value()),
            credentials_path: filled(&self.firebase_credentials_path),
            project_id: filled(&self.firebase_project_id),
            enabled: None,
        }
    }

    /// Whether Firebase is switched on and has an explicit service account
    /// (a path or inline JSON): the Python `firebase_enabled` property.
    ///
    /// `false` with the flag on does not mean verification is impossible:
    /// an application-default credential still works.
    #[must_use]
    pub const fn firebase_enabled(&self) -> bool {
        self.firebase_enabled
            && !(self.firebase_credentials_json.is_empty()
                && self.firebase_credentials_path.is_empty())
    }

    /// List `"firebase"` when `FIREBASE_ENABLED` is off.
    fn firebase_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.firebase_enabled {
            disabled.push("firebase".to_owned());
        }
        disabled
    }
}
