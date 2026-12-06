//! The closed values of [`AuthSettings`](super::AuthSettings): the Python
//! `Literal` fields and the normalized `AUTH_DEFAULT_LOCALE`.

use serde::Serialize;
use serde_json::Value;

use crate::python::strip;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};
use crate::settings::SettingsField;
use crate::settings::values::literal;

/// The language of the bundled auth e-mails and pages:
/// `AUTH_DEFAULT_LOCALE`, the locales the Python `SUPPORTED_LOCALES` lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
pub enum AuthLocale {
    /// `pt-BR`, the default.
    #[default]
    #[serde(rename = "pt-BR")]
    PtBr,
    /// `en-US`.
    #[serde(rename = "en-US")]
    EnUs,
}

impl AuthLocale {
    /// The tag, as configured and serialized.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PtBr => "pt-BR",
            Self::EnUs => "en-US",
        }
    }

    /// The supported locale `value` names, or `None`: the Python
    /// `auth.locale._match`.
    ///
    /// Case, `_` and `-` are ignored (`PT_br`, `ptbr`), and an unknown
    /// full tag falls back to its primary subtag (`pt-PT` is `pt`).
    #[must_use]
    pub fn matching(value: &str) -> Option<Self> {
        if value.is_empty() {
            return None;
        }
        let key: String = strip(value).to_lowercase().replace('_', "-");
        let canonical = |key: &str| -> Option<Self> {
            match key {
                "pt" | "ptbr" | "pt-br" => Some(Self::PtBr),
                "en" | "enus" | "en-us" => Some(Self::EnUs),
                _ => None,
            }
        };
        canonical(&key).or_else(|| canonical(key.split('-').next().unwrap_or_default()))
    }

    /// Coerce a loose locale into a supported one, `pt-BR` when nothing
    /// matches: the Python `normalize_locale` with its default.
    #[must_use]
    pub fn normalize(value: &str) -> Self {
        Self::matching(value).unwrap_or_default()
    }
}

impl FromInput for AuthLocale {
    /// A string, normalized; anything unrecognized is `pt-BR`. A value
    /// that is not a string is Pydantic's `string_type` error.
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        String::from_input(input, loc, errors).map(|text| Self::normalize(&text))
    }
}

impl SettingsField for AuthLocale {}

/// How login and refresh return the JWT pair: `AUTH_TOKEN_DELIVERY`, the
/// Python `Literal["bearer", "cookie", "both"]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TokenDelivery {
    /// In the JSON body only, sent back as `Authorization: Bearer`.
    #[default]
    Bearer,
    /// As `HttpOnly` cookies; the body leaves the token values out.
    Cookie,
    /// Bearer endpoints under the prefix and cookie endpoints under
    /// `{prefix}/cookie`.
    Both,
}

impl TokenDelivery {
    const CHOICES: [(&'static str, Self); 3] = [
        ("bearer", Self::Bearer),
        ("cookie", Self::Cookie),
        ("both", Self::Both),
    ];
}

impl FromInput for TokenDelivery {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for TokenDelivery {}

/// A `WebAuthn` requirement level: `AUTH_WEBAUTHN_USER_VERIFICATION` and
/// `AUTH_WEBAUTHN_RESIDENT_KEY`, the Python
/// `Literal["required", "preferred", "discouraged"]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WebAuthnRequirement {
    /// The ceremony fails without it.
    Required,
    /// Asked for, and accepted without.
    #[default]
    Preferred,
    /// Not asked for.
    Discouraged,
}

impl WebAuthnRequirement {
    const CHOICES: [(&'static str, Self); 3] = [
        ("required", Self::Required),
        ("preferred", Self::Preferred),
        ("discouraged", Self::Discouraged),
    ];

    /// The value as the settings and the `WebAuthn` options spell it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Preferred => "preferred",
            Self::Discouraged => "discouraged",
        }
    }
}

impl FromInput for WebAuthnRequirement {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for WebAuthnRequirement {}

/// The `SameSite` attribute of the auth cookies: `AUTH_COOKIE_SAMESITE`,
/// the Python `Literal["lax", "strict", "none"]`.
///
/// The settings layer does not depend on the `api` feature; with it,
/// `api::SameSite::from` converts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CookieSameSite {
    /// Sent on top-level navigations from other sites.
    #[default]
    Lax,
    /// Never sent cross-site.
    Strict,
    /// Always sent; the browser demands `Secure` with it.
    None,
}

impl CookieSameSite {
    const CHOICES: [(&'static str, Self); 3] = [
        ("lax", Self::Lax),
        ("strict", Self::Strict),
        ("none", Self::None),
    ];
}

impl FromInput for CookieSameSite {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for CookieSameSite {}

#[cfg(feature = "api")]
impl From<CookieSameSite> for crate::api::SameSite {
    fn from(value: CookieSameSite) -> Self {
        match value {
            CookieSameSite::Lax => Self::Lax,
            CookieSameSite::Strict => Self::Strict,
            CookieSameSite::None => Self::None,
        }
    }
}
