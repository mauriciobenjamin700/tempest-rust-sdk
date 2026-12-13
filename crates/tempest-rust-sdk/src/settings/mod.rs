//! Typed application settings read from the environment and a `.env` file.
//!
//! Port of `tempest_fastapi_sdk.settings`: `BaseAppSettings` and the
//! mixins `EnvironmentSettings`, `ServerSettings`, `DatabaseSettings`,
//! `CORSSettings` (here [`CorsSettings`]), `LogSettings`, `EmailSettings`,
//! `AlertSettings`, `AuthSettings`, `OAuthSettings` and the infrastructure
//! ones: `RedisSettings`, `RabbitMQSettings`, `JWTSettings`, `UploadSettings`,
//! `TokenSettings`, `KafkaSettings`, `TaskIQSettings`, `SessionSettings` and
//! `WebSocketSettings`. A service composes the fragments it needs into one
//! struct with `#[derive(Settings)]`, and [`BaseAppSettings::load`] builds it
//! the way `pydantic-settings` builds the Python class:
//!
//! - each field reads the environment variable of the same name in upper
//!   case, matched case-sensitively, with no prefix;
//! - the process environment wins over the `.env` file, which wins over
//!   the field default;
//! - lists and maps are read as JSON (`CORS_ORIGINS='["https://a.com"]'`);
//! - values are parsed with Pydantic's lax rules and every error is
//!   reported at once, in Pydantic's format;
//! - variables nobody declared are ignored;
//! - with `ENV=production`, a fragment still holding a development value
//!   refuses the build ([`EnvironmentSettings`]).
//!
//! The behavior is compared with fixtures recorded from the Python SDK in
//! `tests/settings_contract.rs`.

mod dotenv;
mod env_aliases;
mod kwargs;
mod mixins;
mod sources;
mod values;

pub(crate) use values::with_revealed_secrets;

use std::fmt;

use serde_json::{Map, Value};

use crate::schemas::Loc;
use crate::schemas::ValidationErrorItem;
use crate::schemas::input::InputErrors;

pub use dotenv::{dotenv_values, parse_dotenv};
pub use env_aliases::{DeprecatedEnv, DeprecatedEnvConverter, ENV_ALIASES_STRICT_VAR};
pub use kwargs::{
    AnthropicKwargs, DeepSeekKwargs, FirebaseKwargs, GeminiKwargs, HostBridgeKwargs,
    HostedGenAiKwargs, HttpClientKwargs, LocalStorageKwargs, OpenAiKwargs, OpenAiSpeechKwargs,
    RemoteHostBridgeKwargs, StorageKwargs, WebPushKwargs,
};
#[cfg(all(feature = "webauthn", feature = "api", feature = "db"))]
pub(crate) use mixins::split_scheme_host;
pub use mixins::{
    AlertKwargs, AlertSettings, AuthLocale, AuthSettings, CookieSameSite, CorsSettings,
    DEFAULT_OAUTH_PREFIX, DatabaseSettings, EmailAlertKwargs, EmailSettings, EnvironmentSettings,
    GitHubOAuthKwargs, GoogleOAuthKwargs, JwtSettings, KafkaSaslMechanismEnum,
    KafkaSecurityProtocolEnum, KafkaSettings, LOG_ROTATE_WHEN_CHOICES, LogSettings,
    OAuthRedirectOptions, OAuthSettings, RabbitMqSettings, RedisSettings, SPOOFABLE_IP_HEADERS,
    ServerSettings, SessionCookieDeleteKwargs, SessionCookieKwargs, SessionCookieSameSite,
    SessionSettings, TaskIqSettings, TokenDelivery, TokenSettings, UploadSettings,
    WebAuthnRequirement, WebSocketSettings, validate_rotate_when,
};
pub use mixins::{
    ApifyHttpKwargs, ApifySettings, DEFAULT_GOOGLE_PLACES_BASE_URL, DEFAULT_LOCAL_MAX_UPLOAD_BYTES,
    DEFAULT_LOCAL_STORAGE_ROUTE_PREFIX, DEV_LOCAL_STORAGE_SIGNING_SECRET, FirebaseSettings,
    GOOGLE_EFFORT_VALUES, GenAiSettings, GmapsScraperHttpKwargs, GmapsScraperSettings,
    GoogleDriveSettings, GoogleDriveStorageKwargs, GooglePlacesHttpKwargs, GooglePlacesSettings,
    HostBridgeSettings, HostedGenAiError, HostedGenAiSettings, HostedProvider,
    LOCAL_ENCRYPTION_KEY_BYTES, LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES, LinkedInHttpKwargs,
    LinkedInOAuthKwargs, LinkedInSettings, MERCADO_PAGO_DEFAULT_BASE_URL, MercadoPagoSettings,
    OpenPixEnvironmentEnum, OpenPixSettings, PushSettings, REVENUECAT_API_BASE_URL,
    RevenueCatSettings, StorageBackend, StorageBucketCredential, StorageSettings,
    VAPID_SUBJECT_PATTERN, WebPushSettings, ZapHttpKwargs, ZapSettings, check_vapid_subject,
    is_valid_vapid_subject,
};
pub use sources::SettingsSources;
pub use tempest_rust_sdk_macros::Settings;
pub use values::{
    AppEnvironment, DEFAULT_DOCS_LOCALE, DocsLocale, PublicScheme, SUPPORTED_DOCS_LOCALES,
    SecretStr, normalize_docs_locale,
};

/// How a raw environment string becomes the value a field parses.
///
/// `pydantic-settings` decodes the value of a "complex" field (a list, a
/// map, a nested model) as JSON before validating it, and passes every
/// other value as the string it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvDecode {
    /// Pass the string as it is.
    Raw,
    /// Decode as JSON; a malformed value refuses the build.
    Json,
    /// Decode as JSON, and keep the string when it is not JSON: an
    /// optional list or map (`list[str] | None`).
    JsonOrRaw,
}

/// A type a settings field can hold.
///
/// Implemented for the scalars, `String`, `Vec`, JSON maps and `Option`.
/// For a type of your own (an enum parsed from a string), implement it
/// empty: the default reads the raw string.
pub trait SettingsField: crate::schemas::FromInput {
    /// How the environment string is decoded before parsing.
    const ENV_DECODE: EnvDecode = EnvDecode::Raw;
}

/// One environment variable a settings struct reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvField {
    /// The variable name, which is also the error location.
    pub name: &'static str,
    /// How its value is decoded.
    pub decode: EnvDecode,
}

/// Why settings could not be built.
#[derive(Debug, Clone, PartialEq)]
pub enum SettingsError {
    /// Values failed validation: Pydantic's `ValidationError`, every item
    /// in field order. Production violations come as one `value_error`
    /// with an empty location.
    Validation {
        /// The settings struct name, as Pydantic titles the error.
        title: &'static str,
        /// The error items.
        errors: Vec<ValidationErrorItem>,
    },
    /// A source could not be read: `pydantic-settings`' `SettingsError`
    /// (malformed JSON, conflicting or strictly refused deprecated
    /// variables, an unreadable `.env`).
    Source(String),
}

impl fmt::Display for SettingsError {
    /// Pydantic's `str(ValidationError)` with `hide_input_in_errors=True`,
    /// without the documentation link Pydantic appends to each item; or the
    /// `SettingsError` message.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(message) => formatter.write_str(message),
            Self::Validation { title, errors } => {
                let plural: &str = if errors.len() == 1 { "" } else { "s" };
                write!(
                    formatter,
                    "{} validation error{plural} for {title}",
                    errors.len()
                )?;
                for item in errors {
                    if !item.loc.is_empty() {
                        let path: Vec<String> = item
                            .loc
                            .iter()
                            .map(|segment| match segment {
                                Loc::Key(key) => key.clone(),
                                Loc::Index(index) => index.to_string(),
                            })
                            .collect();
                        write!(formatter, "\n{}", path.join("."))?;
                    }
                    write!(formatter, "\n  {} [type={}]", item.msg, item.error_type)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for SettingsError {}

/// A settings struct: the port of a Python class built on
/// `BaseAppSettings`.
///
/// Implemented by `#[derive(Settings)]`; call [`load`](Self::load) at
/// boot, or [`load_from`](Self::load_from) with explicit sources in tests.
pub trait BaseAppSettings: Sized {
    /// The struct name, used as the title of a validation error.
    const TITLE: &'static str;

    /// Append the variables this struct reads, fragments included, in
    /// declaration order.
    fn env_fields(fields: &mut Vec<EnvField>);

    /// The variable of the [`AppEnvironment`] field, if any fragment has one.
    fn environment_field() -> Option<&'static str>;

    /// Append the `(old, new)` deprecated variable renames this struct
    /// declares, fragments first: `DEPRECATED_ENV_ALIASES` collected across
    /// the MRO. A later entry for the same old name wins.
    fn deprecated_env_aliases(aliases: &mut Vec<(&'static str, &'static str)>);

    /// Append the converters this struct declares, fragments first:
    /// `DEPRECATED_ENV_CONVERTERS` collected across the MRO.
    fn deprecated_env_converters(converters: &mut Vec<DeprecatedEnvConverter>);

    /// Append the `(old, new)` removed variables this struct refuses,
    /// fragments first: `REMOVED_ENV_VARS` collected across the MRO.
    fn removed_env_vars(_removed: &mut Vec<(&'static str, &'static str)>) {}

    /// Parse the merged sources, recording every error.
    fn from_object(
        object: &Map<String, Value>,
        errors: &mut InputErrors,
        missing_input: &Value,
    ) -> Option<Self>;

    /// The deployment environment, when a fragment declares one.
    fn environment(&self) -> Option<AppEnvironment>;

    /// The development-only values this settings object holds, one
    /// `"FIELD: reason"` entry each, naming the field and never the value.
    ///
    /// Collected from every fragment, then passed to the struct's own
    /// `production_violations` hook, which may append or filter. The order
    /// is not part of the contract; the production guard sorts it.
    ///
    /// The rules run with this object's
    /// [`disabled_integrations`](Self::disabled_integrations), so a
    /// fragment can skip a rule when a sibling switched its integration
    /// off: in Python, `self` is the composed class and a mixin reads the
    /// sibling's attribute.
    fn production_violations(&self) -> Vec<String> {
        self.production_violations_within(&self.disabled_integrations())
    }

    /// [`production_violations`](Self::production_violations) given the
    /// integrations the outermost settings struct switched off.
    ///
    /// A fragment receives the list of the struct that embeds it, not its
    /// own, and forwards it to the fragments it embeds. Generated by
    /// `#[derive(Settings)]`; call `production_violations` instead.
    fn production_violations_within(&self, disabled: &[String]) -> Vec<String>;

    /// The integrations a `<NAME>_ENABLED` flag switched off, collected the
    /// same way as [`production_violations`](Self::production_violations).
    fn disabled_integrations(&self) -> Vec<String>;

    /// Run the `mode="after"` model validators, in Pydantic's order: each
    /// fragment's in declaration order, the production guard where the
    /// [`AppEnvironment`] field sits, and the struct's own
    /// `#[settings(model_validator = ...)]` last. The first error stops the
    /// run, as the first `ValueError` stops Pydantic.
    ///
    /// Called only when every field parsed. `guard` is the production
    /// guard of the struct being built, which sees every fragment.
    ///
    /// # Errors
    ///
    /// The message of the first validator that refused, reported as one
    /// `value_error` at the root.
    fn model_validators(&self, guard: &dyn Fn() -> Result<(), String>) -> Result<(), String>;

    /// Every field by variable name, fragments included: Pydantic's
    /// `model_dump(mode="json")`.
    fn model_dump(&self) -> Map<String, Value>;

    /// Build from the process environment and `./.env`: the Python
    /// `Settings()`.
    ///
    /// # Errors
    ///
    /// [`SettingsError::Validation`] when values fail validation or
    /// `ENV=production` finds development values, [`SettingsError::Source`]
    /// when a source cannot be read.
    fn load() -> Result<Self, SettingsError> {
        Self::load_from(SettingsSources::from_process())
    }

    /// Build from explicit sources.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load).
    fn load_from(sources: SettingsSources) -> Result<Self, SettingsError> {
        sources::build(&sources).0
    }

    /// Build from explicit sources and return, next to the outcome, the
    /// text of every deprecation warning the build emitted: one per
    /// deprecated variable that populated a field, even when validation
    /// then failed, as Python warns before it validates. Each one is also
    /// logged with `tracing::warn!`.
    fn load_with_warnings(sources: SettingsSources) -> (Result<Self, SettingsError>, Vec<String>) {
        sources::build(&sources)
    }
}
