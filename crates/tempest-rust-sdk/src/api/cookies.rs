//! Secure-by-default cookie helpers for auth flows, the Python
//! `api/cookies.py`.

use std::fmt::{self, Write};

use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue};
use chrono::{DateTime, Utc};

use crate::python::repr_str;

/// The `SameSite` attribute of a cookie.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SameSite {
    /// Sent on top-level navigations from other sites, the default.
    #[default]
    Lax,
    /// Never sent cross-site.
    Strict,
    /// Always sent; the browser demands `Secure` with it.
    None,
}

impl SameSite {
    /// The attribute value, lower case as Python writes it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lax => "lax",
            Self::Strict => "strict",
            Self::None => "none",
        }
    }
}

/// Options of [`set_cookie`], the keyword arguments of the Python
/// `set_cookie`.
///
/// The default is the hardened one: `HttpOnly`, `Secure`, `SameSite=lax`,
/// path `/`, a session cookie.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCookieOptions {
    /// Lifetime in seconds. `None` or `Some(0)` emits a session cookie with
    /// no `Max-Age`; mirror the token's TTL so the browser drops it when the
    /// token expires.
    pub max_age: Option<i64>,
    /// Cookie path. Scope sensitive cookies (refresh tokens) to their
    /// endpoint. Empty leaves the attribute out.
    pub path: String,
    /// Cookie domain. `None` (or empty) binds to the current host.
    pub domain: Option<String>,
    /// Block `document.cookie` access.
    pub http_only: bool,
    /// Require HTTPS; mandatory with [`SameSite::None`].
    pub secure: bool,
    /// The `SameSite` attribute.
    pub samesite: SameSite,
}

impl Default for SetCookieOptions {
    fn default() -> Self {
        Self {
            max_age: None,
            path: "/".to_owned(),
            domain: None,
            http_only: true,
            secure: true,
            samesite: SameSite::Lax,
        }
    }
}

/// Options of [`clear_cookie`]: they must match the ones the cookie was set
/// with, or the browser ignores the deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearCookieOptions {
    /// Path the cookie was set on.
    pub path: String,
    /// Domain the cookie was set on.
    pub domain: Option<String>,
    /// Must match the original flag.
    pub http_only: bool,
    /// Must match the original flag.
    pub secure: bool,
    /// Must match the original attribute.
    pub samesite: SameSite,
}

impl Default for ClearCookieOptions {
    fn default() -> Self {
        Self {
            path: "/".to_owned(),
            domain: None,
            http_only: true,
            secure: true,
            samesite: SameSite::Lax,
        }
    }
}

/// Why [`set_cookie`] or [`clear_cookie`] wrote nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CookieError {
    /// The name is an attribute (`Path`, `Max-Age`…), Python's
    /// `CookieError('Attempt to set a reserved key ...')`.
    ReservedKey(String),
    /// The name has a character outside the cookie token alphabet, Python's
    /// `CookieError('Illegal key ...')`.
    IllegalKey(String),
    /// The header would carry a character above U+00FF (Python's
    /// `UnicodeEncodeError`) or a control character HTTP forbids.
    InvalidHeaderValue(String),
}

impl fmt::Display for CookieError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservedKey(name) => {
                write!(
                    formatter,
                    "Attempt to set a reserved key {}",
                    repr_str(name)
                )
            }
            Self::IllegalKey(name) => write!(formatter, "Illegal key {}", repr_str(name)),
            Self::InvalidHeaderValue(header) => {
                write!(formatter, "invalid Set-Cookie header: {}", repr_str(header))
            }
        }
    }
}

impl std::error::Error for CookieError {}

/// Characters a cookie name, or a value left unquoted, may use: Python's
/// `http.cookies._LegalChars`.
fn is_legal(character: char) -> bool {
    character.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~:".contains(character)
}

/// Characters a quoted value keeps as they are: Python's `_UnescapedChars`.
fn is_unescaped(character: char) -> bool {
    is_legal(character) || " ()/<=>?@[]{}".contains(character)
}

const RESERVED: [&str; 9] = [
    "expires", "path", "comment", "domain", "max-age", "secure", "httponly", "version", "samesite",
];

/// Python's `http.cookies._quote`: a value of legal characters as is,
/// anything else in double quotes with `"` and `\` backslash-escaped and
/// every other Latin-1 character outside the unescaped set as `\ooo`.
fn quote(value: &str) -> String {
    if !value.is_empty() && value.chars().all(is_legal) {
        return value.to_owned();
    }
    let mut quoted: String = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            other if is_unescaped(other) || u32::from(other) > 0xff => quoted.push(other),
            other => {
                let _ = write!(quoted, "\\{:03o}", u32::from(other));
            }
        }
    }
    quoted.push('"');
    quoted
}

fn check_key(name: &str) -> Result<(), CookieError> {
    if RESERVED.contains(&name.to_lowercase().as_str()) {
        return Err(CookieError::ReservedKey(name.to_owned()));
    }
    if name.is_empty() || !name.chars().all(is_legal) {
        return Err(CookieError::IllegalKey(name.to_owned()));
    }
    Ok(())
}

/// The fields Starlette's `set_cookie` hands to `SimpleCookie`.
struct Morsel<'a> {
    max_age: Option<i64>,
    expires: Option<DateTime<Utc>>,
    path: &'a str,
    domain: Option<&'a str>,
    http_only: bool,
    secure: bool,
    samesite: SameSite,
}

/// `SimpleCookie` output: `name=value`, then the attributes sorted by
/// their lower-case key, an empty one left out.
fn render(name: &str, value: &str, morsel: &Morsel<'_>) -> String {
    let mut parts: Vec<String> = vec![format!("{name}={}", quote(value))];
    if let Some(domain) = morsel.domain.filter(|domain| !domain.is_empty()) {
        parts.push(format!("Domain={domain}"));
    }
    if let Some(expires) = morsel.expires {
        parts.push(format!(
            "expires={}",
            expires.format("%a, %d %b %Y %H:%M:%S GMT")
        ));
    }
    if morsel.http_only {
        parts.push("HttpOnly".to_owned());
    }
    if let Some(max_age) = morsel.max_age {
        parts.push(format!("Max-Age={max_age}"));
    }
    if !morsel.path.is_empty() {
        parts.push(format!("Path={}", morsel.path));
    }
    parts.push(format!("SameSite={}", morsel.samesite.as_str()));
    if morsel.secure {
        parts.push("Secure".to_owned());
    }
    parts.join("; ")
}

fn append(
    headers: &mut HeaderMap,
    name: &str,
    value: &str,
    morsel: &Morsel<'_>,
) -> Result<(), CookieError> {
    check_key(name)?;
    let rendered: String = render(name, value, morsel);
    let latin1: Option<Vec<u8>> = rendered
        .chars()
        .map(|character| u8::try_from(u32::from(character)).ok())
        .collect();
    let header: HeaderValue = latin1
        .and_then(|bytes| HeaderValue::from_bytes(&bytes).ok())
        .ok_or_else(|| CookieError::InvalidHeaderValue(rendered.clone()))?;
    headers.append(SET_COOKIE, header);
    Ok(())
}

/// Append a security-hardened `Set-Cookie` to `headers`.
///
/// The header is the one Starlette's `Response.set_cookie` writes, byte for
/// byte: the value is quoted as `http.cookies` quotes it and the attributes
/// come in its order.
///
/// ```
/// use axum::http::HeaderMap;
/// use tempest_rust_sdk::api::{SetCookieOptions, set_cookie};
///
/// let mut headers: HeaderMap = HeaderMap::new();
/// set_cookie(&mut headers, "access_token", "abc", &SetCookieOptions {
///     max_age: Some(900),
///     ..SetCookieOptions::default()
/// })
/// .unwrap();
/// assert_eq!(
///     headers["set-cookie"],
///     "access_token=abc; HttpOnly; Max-Age=900; Path=/; SameSite=lax; Secure",
/// );
/// ```
///
/// # Errors
///
/// [`CookieError`] when the name is reserved or illegal, or the header would
/// not be valid HTTP; nothing is appended then.
pub fn set_cookie(
    headers: &mut HeaderMap,
    name: &str,
    value: &str,
    options: &SetCookieOptions,
) -> Result<(), CookieError> {
    append(
        headers,
        name,
        value,
        &Morsel {
            max_age: options.max_age.filter(|max_age| *max_age != 0),
            expires: None,
            path: &options.path,
            domain: options.domain.as_deref(),
            http_only: options.http_only,
            secure: options.secure,
            samesite: options.samesite,
        },
    )
}

/// Append the `Set-Cookie` that deletes a cookie set with [`set_cookie`]:
/// empty value, `Max-Age=0` and `expires` at the current instant, as
/// Starlette's `delete_cookie`.
///
/// ```
/// use axum::http::HeaderMap;
/// use tempest_rust_sdk::api::{ClearCookieOptions, clear_cookie};
///
/// let mut headers: HeaderMap = HeaderMap::new();
/// clear_cookie(&mut headers, "access_token", &ClearCookieOptions::default()).unwrap();
/// let header: &str = headers["set-cookie"].to_str().unwrap();
/// assert!(header.starts_with("access_token=\"\"; expires="));
/// assert!(header.ends_with("GMT; HttpOnly; Max-Age=0; Path=/; SameSite=lax; Secure"));
/// ```
///
/// # Errors
///
/// [`CookieError`], as [`set_cookie`].
pub fn clear_cookie(
    headers: &mut HeaderMap,
    name: &str,
    options: &ClearCookieOptions,
) -> Result<(), CookieError> {
    append(
        headers,
        name,
        "",
        &Morsel {
            max_age: Some(0),
            expires: Some(Utc::now()),
            path: &options.path,
            domain: options.domain.as_deref(),
            http_only: options.http_only,
            secure: options.secure,
            samesite: options.samesite,
        },
    )
}
