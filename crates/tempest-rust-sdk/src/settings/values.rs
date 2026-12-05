//! Field types of the settings mixins and how the environment decodes them.

use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::{EnvDecode, SettingsField};
use crate::python::{repr_str, strip};
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, value_error};

macro_rules! raw_field {
    ($($ty:ty),* $(,)?) => {$(
        impl SettingsField for $ty {}
    )*};
}

raw_field!(
    String, bool, i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, Uuid, Value
);

impl<T: FromInput> SettingsField for Vec<T> {
    const ENV_DECODE: EnvDecode = EnvDecode::Json;
}

impl SettingsField for Map<String, Value> {
    const ENV_DECODE: EnvDecode = EnvDecode::Json;
}

impl<T: FromInput> SettingsField for indexmap::IndexMap<String, T> {
    const ENV_DECODE: EnvDecode = EnvDecode::Json;
}

impl<T: SettingsField> SettingsField for Option<T> {
    const ENV_DECODE: EnvDecode = match T::ENV_DECODE {
        EnvDecode::Raw => EnvDecode::Raw,
        EnvDecode::Json | EnvDecode::JsonOrRaw => EnvDecode::JsonOrRaw,
    };
}

/// Parse a Python `Literal[...]`: the exact string, no strip, no case
/// folding, or Pydantic's `literal_error` listing every choice.
pub(crate) fn literal<T: Copy>(
    input: &Value,
    choices: &[(&str, T)],
    loc: &[Loc],
    errors: &mut InputErrors,
) -> Option<T> {
    if let Value::String(text) = input
        && let Some((_, value)) = choices.iter().find(|(choice, _)| choice == text)
    {
        return Some(*value);
    }
    let quoted: Vec<String> = choices.iter().map(|(choice, _)| repr_str(choice)).collect();
    let expected: String = match quoted.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
        _ => quoted.join(""),
    };
    errors.push(
        loc,
        "literal_error",
        format!("Input should be {expected}"),
        input,
        Some(Map::from_iter([(
            "expected".to_owned(),
            Value::from(expected),
        )])),
    );
    None
}

/// The deployment environments `EnvironmentSettings` recognises: the
/// Python `AppEnvironment` literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AppEnvironment {
    /// `development`.
    Development,
    /// `test`.
    Test,
    /// `production`: the production guard runs.
    Production,
}

impl AppEnvironment {
    const CHOICES: [(&'static str, Self); 3] = [
        ("development", Self::Development),
        ("test", Self::Test),
        ("production", Self::Production),
    ];
}

impl FromInput for AppEnvironment {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for AppEnvironment {}

/// The scheme the browser uses to reach the service:
/// `SERVER_PUBLIC_SCHEME`, the Python `Literal["http", "https", ""]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
pub enum PublicScheme {
    /// `http`.
    #[serde(rename = "http")]
    Http,
    /// `https`.
    #[serde(rename = "https")]
    Https,
    /// `""`: keep the scheme of the connection.
    #[default]
    #[serde(rename = "")]
    Connection,
}

impl PublicScheme {
    const CHOICES: [(&'static str, Self); 3] = [
        ("http", Self::Http),
        ("https", Self::Https),
        ("", Self::Connection),
    ];
}

impl FromInput for PublicScheme {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for PublicScheme {}

/// The language the SDK's bundled routers write their OpenAPI text in:
/// `API_DOCS_LOCALE`, the Python `DocsLocale` literal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
pub enum DocsLocale {
    /// `en-US`.
    #[default]
    #[serde(rename = "en-US")]
    EnUs,
    /// `pt-BR`.
    #[serde(rename = "pt-BR")]
    PtBr,
}

impl DocsLocale {
    /// The tag, as configured and serialized.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EnUs => "en-US",
            Self::PtBr => "pt-BR",
        }
    }
}

/// Every [`DocsLocale`], in a stable order.
pub const SUPPORTED_DOCS_LOCALES: [DocsLocale; 2] = [DocsLocale::EnUs, DocsLocale::PtBr];

/// The [`DocsLocale`] of a router not given one.
pub const DEFAULT_DOCS_LOCALE: DocsLocale = DocsLocale::EnUs;

/// Every tag of the Python `LocaleEnum`, in declaration order.
///
/// Ported from `tempest_fastapi_sdk.core.enums.LocaleEnum`: the order
/// decides which tag a bare primary subtag (`pt`, `en`) resolves to.
const LOCALE_TAGS: [&str; 35] = [
    "pt-BR", "pt-PT", "en-US", "en-GB", "es-ES", "es-MX", "es-AR", "fr-FR", "fr-CA", "de-DE",
    "it-IT", "nl-NL", "ru-RU", "uk-UA", "pl-PL", "cs-CZ", "ro-RO", "el-GR", "sv-SE", "nb-NO",
    "da-DK", "fi-FI", "hu-HU", "tr-TR", "ar-SA", "he-IL", "hi-IN", "zh-CN", "zh-TW", "ja-JP",
    "ko-KR", "th-TH", "vi-VN", "id-ID", "ms-MY",
];

/// The Python `normalize_locale_tag`: any case, `_` or `-`, or the bare
/// primary subtag (the first tag declared for it wins).
fn normalize_locale_tag(value: &str) -> Option<&'static str> {
    let key: String = strip(value).replace('_', "-").to_lowercase();
    if let Some(tag) = LOCALE_TAGS.iter().find(|tag| tag.to_lowercase() == key) {
        return Some(tag);
    }
    let primary: &str = key.split('-').next().unwrap_or_default();
    LOCALE_TAGS
        .iter()
        .find(|tag| tag.split('-').next().unwrap_or_default().to_lowercase() == primary)
        .copied()
}

/// Coerce a loose locale string into a supported [`DocsLocale`]: the
/// Python `normalize_docs_locale`.
///
/// `pt_br`, `PT-BR` and `pt` resolve to `pt-BR`. A tag the catalog does not
/// carry (`pt-PT`, `es-MX`) is refused instead of falling back to English.
///
/// # Errors
///
/// The Python `ValueError` message: `invalid API docs locale '…'` when the
/// value is no locale tag, `unsupported API docs locale '…'` when the tag
/// has no catalog.
pub fn normalize_docs_locale(value: &str) -> Result<DocsLocale, String> {
    let supported: String = SUPPORTED_DOCS_LOCALES.map(DocsLocale::as_str).join(", ");
    let Some(tag) = normalize_locale_tag(value) else {
        return Err(format!(
            "invalid API docs locale {}; supported: {supported}",
            repr_str(value)
        ));
    };
    SUPPORTED_DOCS_LOCALES
        .into_iter()
        .find(|locale| locale.as_str() == tag)
        .ok_or_else(|| {
            format!(
                "unsupported API docs locale {}; supported: {supported}",
                repr_str(value)
            )
        })
}

impl FromInput for DocsLocale {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let Value::String(text) = input else {
            return literal(
                input,
                &[("en-US", Self::EnUs), ("pt-BR", Self::PtBr)],
                loc,
                errors,
            );
        };
        match normalize_docs_locale(text) {
            Ok(locale) => Some(locale),
            Err(message) => {
                value_error(loc, input, &message, errors);
                None
            }
        }
    }
}

impl SettingsField for DocsLocale {}
