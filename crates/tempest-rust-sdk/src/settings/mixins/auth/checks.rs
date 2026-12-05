//! The field validators of [`AuthSettings`](super::AuthSettings): the
//! Python `field_validator`s, with the same messages.

use crate::python::{repr_str, strip};

/// Whether `value` is `#rgb` or `#rrggbb`, ASCII hex digits only.
///
/// Ported from `tempest_fastapi_sdk.utils.color`'s `HEX_COLOR_PATTERN`
/// (`#(?:[0-9a-fA-F]{3}){1,2}`, full match).
fn is_hex_color(value: &str) -> bool {
    value.strip_prefix('#').is_some_and(|digits| {
        matches!(digits.len(), 3 | 6) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Whether redirecting to `value` stays on this site: the Python
/// `auth.form_csrf.is_local_path`.
///
/// `/x`, `/x?y=1` and `/` pass. An absolute URL, `//host`, `/\host` and a
/// path holding a backslash or a control character below U+0020 do not.
fn is_local_path(value: &str) -> bool {
    if !value.starts_with('/') || value.starts_with("//") || value.starts_with("/\\") {
        return false;
    }
    value
        .chars()
        .all(|character| character >= ' ' && character != '\\')
}

impl super::AuthSettings {
    /// `AUTH_EMAIL_BRAND_COLOR`: stripped, and only `#rgb` / `#rrggbb`,
    /// since it lands inside the e-mails' `style` attributes.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a `validate` hook takes the parsed value"
    )]
    pub(super) fn check_brand_color(value: String) -> Result<String, String> {
        let color: &str = strip(&value);
        if is_hex_color(color) {
            return Ok(color.to_owned());
        }
        Err(format!(
            "AUTH_EMAIL_BRAND_COLOR must be #rgb or #rrggbb, got {}",
            repr_str(&value)
        ))
    }

    /// `AUTH_EMAIL_BRAND_LOGO_URL`: stripped; empty, or an absolute
    /// `http(s)` URL an e-mail client can load.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a `validate` hook takes the parsed value"
    )]
    pub(super) fn check_brand_logo_url(value: String) -> Result<String, String> {
        let url: &str = strip(&value);
        if !url.is_empty() && !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(format!(
                "AUTH_EMAIL_BRAND_LOGO_URL must be an absolute http(s) URL, got {}",
                repr_str(&value)
            ));
        }
        Ok(url.to_owned())
    }

    /// `AUTH_PAGES_PREFIX`: empty, or a path starting with `/` and not
    /// ending with one, so it composes with the page paths.
    pub(super) fn check_pages_prefix(value: String) -> Result<String, String> {
        if !value.is_empty() && (!value.starts_with('/') || value.ends_with('/')) {
            return Err(format!(
                "AUTH_PAGES_PREFIX must be empty or start with '/' and not end with one, got {}",
                repr_str(&value)
            ));
        }
        Ok(value)
    }

    /// `AUTH_PAGES_LOGIN_REDIRECT`: a path on this site, so the redirect
    /// can never leave it.
    pub(super) fn check_login_redirect(value: String) -> Result<String, String> {
        if is_local_path(&value) {
            return Ok(value);
        }
        Err(Self::redirect_error(&value))
    }

    /// `AUTH_PAGES_LOGOUT_REDIRECT`: `None`, or a path on this site.
    pub(super) fn check_logout_redirect(value: Option<String>) -> Result<Option<String>, String> {
        match value {
            Some(path) if !is_local_path(&path) => Err(Self::redirect_error(&path)),
            other => Ok(other),
        }
    }

    /// The message of a refused redirect target.
    fn redirect_error(value: &str) -> String {
        format!(
            "auth page redirects must be a path on this site, such as '/dashboard', got {}",
            repr_str(value)
        )
    }
}
