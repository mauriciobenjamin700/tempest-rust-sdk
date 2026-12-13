//! `OpenPixSettings`: the OpenPix / Woovi `AppID` and environment.

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};
use crate::settings::values::literal;
use crate::settings::{HttpClientKwargs, SecretStr, Settings, SettingsField};

/// An OpenPix API environment: `OPENPIX_ENVIRONMENT`, the Python
/// `Literal["production", "sandbox"]` (`OpenPixEnvironmentEnum`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OpenPixEnvironmentEnum {
    /// Live money: `https://api.woovi.com`.
    Production,
    /// The test environment: `https://api.woovi-sandbox.com`.
    #[default]
    Sandbox,
}

impl OpenPixEnvironmentEnum {
    const CHOICES: [(&'static str, Self); 2] =
        [("production", Self::Production), ("sandbox", Self::Sandbox)];

    /// The API base URL of this environment, with no trailing slash.
    #[must_use]
    pub const fn base_url(self) -> &'static str {
        match self {
            Self::Production => "https://api.woovi.com",
            Self::Sandbox => "https://api.woovi-sandbox.com",
        }
    }
}

impl FromInput for OpenPixEnvironmentEnum {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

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
