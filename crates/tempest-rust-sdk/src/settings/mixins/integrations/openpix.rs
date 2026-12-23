//! `OpenPixSettings`: the OpenPix / Woovi `AppID` and environment.

pub use crate::integrations::payment::environment::OpenPixEnvironmentEnum;
use crate::settings::{HttpClientKwargs, SecretStr, Settings, SettingsField};
use indexmap::IndexMap;

impl SettingsField for OpenPixEnvironmentEnum {}

/// OpenPix / Woovi credentials and environment: the Python
/// `OpenPixSettings`. Each field reads the variable of the same name in
/// upper case.
///
/// No `enabled` method, as in Python: check `!openpix_app_id.is_empty()`.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct OpenPixSettings {
    /// `OPENPIX_APP_ID`: the `AppID`, sent raw in `Authorization` (no
    /// `Bearer`). Default: `""`.
    #[settings(default)]
    pub openpix_app_id: SecretStr,
    /// `OPENPIX_ENVIRONMENT`: `production` or `sandbox`. Default:
    /// `sandbox`, because charging real money by accident is worse than
    /// failing against the test host.
    #[settings(default)]
    pub openpix_environment: OpenPixEnvironmentEnum,
}

impl OpenPixSettings {
    /// The HTTP client's options: the environment's base URL and the `AppID`
    /// as `Authorization`, raw.
    #[must_use]
    pub fn openpix_kwargs(&self) -> HttpClientKwargs {
        HttpClientKwargs {
            base_url: self.openpix_environment.base_url().to_owned(),
            default_headers: IndexMap::from([(
                "Authorization".to_owned(),
                self.openpix_app_id.get_secret_value().to_owned(),
            )]),
        }
    }
}
