//! `SessionSettings`: the server-side session cookie and its lifetime.

use serde::Serialize;
use serde_json::Value;

use crate::python::strip;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};
use crate::settings::values::literal;
use crate::settings::{Settings, SettingsField};

/// The `SameSite` policy of the session cookie: the Python
/// `SessionCookieSameSite` literal, lower case.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionCookieSameSite {
    /// `lax`: sent on top-level cross-site navigations, not on cross-site
    /// `POST`s.
    #[default]
    Lax,
    /// `strict`: never sent cross-site.
    Strict,
    /// `none`: always sent; requires `SESSION_COOKIE_SECURE`.
    None,
}

impl SessionCookieSameSite {
    const CHOICES: [(&'static str, Self); 3] = [
        ("lax", Self::Lax),
        ("strict", Self::Strict),
        ("none", Self::None),
    ];
}

impl FromInput for SessionCookieSameSite {
    /// Surrounding whitespace is trimmed before the literal check, as the
    /// Python `before` validator does (`"lax "` from a `.env` is `lax`);
    /// case is not folded (`Lax` is refused).
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let stripped: Value = match input {
            Value::String(text) => Value::from(strip(text)),
            other => other.clone(),
        };
        literal(&stripped, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for SessionCookieSameSite {}

#[cfg(feature = "api")]
impl From<SessionCookieSameSite> for crate::api::SameSite {
    fn from(samesite: SessionCookieSameSite) -> Self {
        match samesite {
            SessionCookieSameSite::Lax => Self::Lax,
            SessionCookieSameSite::Strict => Self::Strict,
            SessionCookieSameSite::None => Self::None,
        }
    }
}

/// The arguments that delete the session cookie, from
/// [`SessionSettings::session_cookie_delete_kwargs`]. A browser drops a
/// cookie only when the deletion names the `path` and `domain` it was set
/// with, so these come from the same fields as [`SessionCookieKwargs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionCookieDeleteKwargs {
    /// The cookie name (`SESSION_COOKIE_NAME`).
    pub key: String,
    /// The `Path` attribute (`SESSION_COOKIE_PATH`).
    pub path: String,
    /// The `Domain` attribute (`SESSION_COOKIE_DOMAIN`).
    pub domain: Option<String>,
    /// The `Secure` flag (`SESSION_COOKIE_SECURE`).
    pub secure: bool,
    /// The `HttpOnly` flag (`SESSION_COOKIE_HTTPONLY`).
    pub httponly: bool,
    /// The `SameSite` policy (`SESSION_COOKIE_SAMESITE`).
    pub samesite: SessionCookieSameSite,
}

/// The arguments that write the session cookie, from
/// [`SessionSettings::session_cookie_kwargs`]: every field of
/// [`SessionCookieDeleteKwargs`] plus the lifetime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionCookieKwargs {
    /// The cookie name (`SESSION_COOKIE_NAME`).
    pub key: String,
    /// The `Max-Age` in seconds (`SESSION_TTL_SECONDS`).
    pub max_age: i64,
    /// The `Path` attribute (`SESSION_COOKIE_PATH`).
    pub path: String,
    /// The `Domain` attribute (`SESSION_COOKIE_DOMAIN`).
    pub domain: Option<String>,
    /// The `Secure` flag (`SESSION_COOKIE_SECURE`).
    pub secure: bool,
    /// The `HttpOnly` flag (`SESSION_COOKIE_HTTPONLY`).
    pub httponly: bool,
    /// The `SameSite` policy (`SESSION_COOKIE_SAMESITE`).
    pub samesite: SessionCookieSameSite,
}

#[cfg(feature = "api")]
impl From<&SessionCookieKwargs> for crate::api::SetCookieOptions {
    /// The options of [`set_cookie`](crate::api::set_cookie); the name is
    /// `key`.
    fn from(kwargs: &SessionCookieKwargs) -> Self {
        Self {
            max_age: Some(kwargs.max_age),
            path: kwargs.path.clone(),
            domain: kwargs.domain.clone(),
            http_only: kwargs.httponly,
            secure: kwargs.secure,
            samesite: kwargs.samesite.into(),
        }
    }
}

#[cfg(feature = "api")]
impl From<&SessionCookieDeleteKwargs> for crate::api::ClearCookieOptions {
    /// The options of [`clear_cookie`](crate::api::clear_cookie); the name
    /// is `key`.
    fn from(kwargs: &SessionCookieDeleteKwargs) -> Self {
        Self {
            path: kwargs.path.clone(),
            domain: kwargs.domain.clone(),
            http_only: kwargs.httponly,
            secure: kwargs.secure,
            samesite: kwargs.samesite.into(),
        }
    }
}

/// Server-side session cookie and storage configuration. Each field reads
/// the variable of the same name in upper case.
///
/// The defaults assume HTTPS (`SESSION_COOKIE_SECURE=true`) and a
/// same-site topology (`SESSION_COOKIE_SAMESITE=lax`); relax them only for
/// local plain-HTTP development.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one environment variable of the Python mixin"
)]
pub struct SessionSettings {
    /// `SESSION_TTL_SECONDS`: lifetime of a session, at least 60; the
    /// cookie's `Max-Age` and the store's TTL both follow it. Default:
    /// `86400`.
    #[settings(default = 86_400, ge = 60)]
    pub session_ttl_seconds: i64,
    /// `SESSION_SLIDING`: refresh the expiry on every request, so an
    /// active user is never logged out. Default: `true`.
    #[settings(default = true)]
    pub session_sliding: bool,
    /// `SESSION_COOKIE_NAME`: the cookie name; pick an app-specific one in
    /// production. Default: `tempest_session`.
    #[settings(default = "tempest_session")]
    pub session_cookie_name: String,
    /// `SESSION_COOKIE_DOMAIN`: the `Domain` attribute; `None` scopes the
    /// cookie to the issuing host. Default: `None`.
    pub session_cookie_domain: Option<String>,
    /// `SESSION_COOKIE_PATH`: the `Path` attribute. Default: `/`.
    #[settings(default = "/")]
    pub session_cookie_path: String,
    /// `SESSION_COOKIE_SECURE`: send the cookie only over HTTPS. Default:
    /// `true`.
    #[settings(default = true)]
    pub session_cookie_secure: bool,
    /// `SESSION_COOKIE_HTTPONLY`: hide the cookie from page JavaScript.
    /// Default: `true`.
    #[settings(default = true)]
    pub session_cookie_httponly: bool,
    /// `SESSION_COOKIE_SAMESITE`: `lax`, `strict` or `none`, lower case;
    /// surrounding whitespace is trimmed. Default: `lax`.
    #[settings(default)]
    pub session_cookie_samesite: SessionCookieSameSite,
    /// `SESSION_ROTATE_ON_LOGIN`: issue a new session id on login, closing
    /// session fixation. Default: `true`.
    #[settings(default = true)]
    pub session_rotate_on_login: bool,
}

impl SessionSettings {
    /// The arguments that write the session cookie: the cookie name as
    /// `key`, so the call site passes only the session id.
    ///
    /// ```
    /// use tempest_rust_sdk::settings::{
    ///     BaseAppSettings, SessionCookieKwargs, SessionSettings, SettingsSources,
    /// };
    ///
    /// let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
    /// let kwargs: SessionCookieKwargs = settings.session_cookie_kwargs();
    /// assert_eq!(kwargs.key, "tempest_session");
    /// assert_eq!(kwargs.max_age, 86_400);
    /// ```
    #[must_use]
    pub fn session_cookie_kwargs(&self) -> SessionCookieKwargs {
        SessionCookieKwargs {
            key: self.session_cookie_name.clone(),
            max_age: self.session_ttl_seconds,
            path: self.session_cookie_path.clone(),
            domain: self.session_cookie_domain.clone(),
            secure: self.session_cookie_secure,
            httponly: self.session_cookie_httponly,
            samesite: self.session_cookie_samesite,
        }
    }

    /// The arguments that delete the session cookie, with the `path`,
    /// `domain` and flags it was written with.
    #[must_use]
    pub fn session_cookie_delete_kwargs(&self) -> SessionCookieDeleteKwargs {
        SessionCookieDeleteKwargs {
            key: self.session_cookie_name.clone(),
            path: self.session_cookie_path.clone(),
            domain: self.session_cookie_domain.clone(),
            secure: self.session_cookie_secure,
            httponly: self.session_cookie_httponly,
            samesite: self.session_cookie_samesite,
        }
    }
}
