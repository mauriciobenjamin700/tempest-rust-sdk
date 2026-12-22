//! Endpoints, headers and HTTP client factory: the port of
//! `linkedin/environment.py`.

use crate::http_client::{HttpClient, HttpClientConfigError, HttpClientOptions};
use crate::python::{repr_str, strip};
use crate::retry::RetryPolicy;

/// Host of LinkedIn's REST APIs, without a trailing slash.
pub const LINKEDIN_BASE_URL: &str = "https://api.linkedin.com";

/// Default `LinkedIn-Version` (`YYYYMM`). LinkedIn retires versions after
/// about a year: pin a recent one in `LINKEDIN_API_VERSION`.
pub const LINKEDIN_API_VERSION: &str = "202505";

/// Value of `X-Restli-Protocol-Version`.
pub const LINKEDIN_RESTLI_PROTOCOL_VERSION: &str = "2.0.0";

/// Header with the monthly API version.
pub const LINKEDIN_VERSION_HEADER: &str = "LinkedIn-Version";

/// Header that selects Rest.li 2.0.
pub const LINKEDIN_RESTLI_PROTOCOL_HEADER: &str = "X-Restli-Protocol-Version";

/// Response header with the URN of the post just created.
pub const LINKEDIN_RESTLI_ID_HEADER: &str = "x-restli-id";

/// OAuth 2.0 consent page.
pub const LINKEDIN_AUTH_URL: &str = "https://www.linkedin.com/oauth/v2/authorization";

/// OAuth 2.0 token endpoint.
pub const LINKEDIN_TOKEN_URL: &str = "https://www.linkedin.com/oauth/v2/accessToken";

/// Path of the `OpenID` Connect userinfo endpoint.
pub const LINKEDIN_USERINFO_PATH: &str = "/v2/userinfo";

/// Scopes to post as the member. No organization scope is here: LinkedIn
/// refuses the consent of an app that asks for one it was not approved for.
pub const LINKEDIN_PERSONAL_SCOPES: [&str; 3] = ["openid", "profile", "w_member_social"];

/// Scopes to post as, and read, a company page. The app needs LinkedIn's
/// Community Management API approved.
pub const LINKEDIN_ORGANIZATION_SCOPES: [&str; 4] = [
    "openid",
    "profile",
    "w_organization_social",
    "r_organization_social",
];

/// Check a `LinkedIn-Version` and strip it.
///
/// # Errors
///
/// [`HttpClientConfigError`], with Python's message, when it is not six
/// ASCII digits or the month is not `01` to `12`.
pub fn validate_linkedin_api_version(api_version: &str) -> Result<String, HttpClientConfigError> {
    let normalized: &str = strip(api_version);
    let refuse = |reason: &str| {
        Err(HttpClientConfigError(format!(
            "invalid LinkedIn api_version {}: {reason}",
            repr_str(api_version)
        )))
    };
    if normalized.len() != 6 || !normalized.bytes().all(|byte| byte.is_ascii_digit()) {
        return refuse("expected YYYYMM format");
    }
    if !("01"..="12").contains(&&normalized[4..]) {
        return refuse("month must be 01..12");
    }
    Ok(normalized.to_owned())
}

/// Whether a timeout is finite and above zero, as LinkedIn's clients ask.
pub(super) fn checked_timeout(timeout: f64) -> Result<f64, HttpClientConfigError> {
    if timeout.is_finite() && timeout > 0.0 {
        Ok(timeout)
    } else {
        Err(HttpClientConfigError(
            "LinkedIn timeout must be a finite positive number".to_owned(),
        ))
    }
}

/// `value` stripped, or `message` when there is nothing left.
pub(super) fn filled<'a>(value: &'a str, message: &str) -> Result<&'a str, HttpClientConfigError> {
    let value: &str = strip(value);
    if value.is_empty() {
        return Err(HttpClientConfigError(message.to_owned()));
    }
    Ok(value)
}

/// The keyword arguments of Python's `linkedin_http_client(...)`, other than
/// the token.
#[derive(Debug, Clone)]
pub struct LinkedInHttpClientOptions {
    /// `YYYYMM` sent in [`LINKEDIN_VERSION_HEADER`].
    pub api_version: String,
    /// API host; override only for a proxy or a local server.
    pub base_url: String,
    /// Seconds per request, finite and above zero.
    pub timeout: f64,
    /// `None` keeps the SDK's policy.
    pub retry_policy: Option<RetryPolicy>,
}

impl Default for LinkedInHttpClientOptions {
    fn default() -> Self {
        Self {
            api_version: LINKEDIN_API_VERSION.to_owned(),
            base_url: LINKEDIN_BASE_URL.to_owned(),
            timeout: 30.0,
            retry_policy: None,
        }
    }
}

#[cfg(feature = "settings")]
impl From<&crate::settings::LinkedInHttpKwargs> for LinkedInHttpClientOptions {
    /// The version and the timeout; the token goes on its own to
    /// [`linkedin_http_client`].
    fn from(kwargs: &crate::settings::LinkedInHttpKwargs) -> Self {
        Self {
            api_version: kwargs.api_version.clone(),
            timeout: kwargs.timeout,
            ..Self::default()
        }
    }
}

/// Build the [`HttpClient`] of
/// [`LinkedInClient`](super::LinkedInClient) for one member's token, with
/// the headers the versioned APIs require on every request.
///
/// # Errors
///
/// [`HttpClientConfigError`], with Python's message, when the token or the
/// URL is blank, the version is not `YYYYMM` or the timeout is not a finite
/// number above zero; also when the URL does not parse or the token cannot
/// be a header value.
pub fn linkedin_http_client(
    access_token: &str,
    options: LinkedInHttpClientOptions,
) -> Result<HttpClient, HttpClientConfigError> {
    let token: &str = filled(
        access_token,
        "LinkedIn access_token must be a non-empty string",
    )?;
    let version: String = validate_linkedin_api_version(&options.api_version)?;
    let base_url: &str = strip(&options.base_url).trim_end_matches('/');
    let base_url: &str = filled(base_url, "LinkedIn base_url must be a non-empty URL")?;
    let header = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    HttpClient::new(HttpClientOptions {
        base_url: base_url.to_owned(),
        timeout: checked_timeout(options.timeout)?,
        retry_policy: options.retry_policy.unwrap_or_default(),
        default_headers: vec![
            header("Authorization", &format!("Bearer {token}")),
            header(LINKEDIN_VERSION_HEADER, &version),
            header(
                LINKEDIN_RESTLI_PROTOCOL_HEADER,
                LINKEDIN_RESTLI_PROTOCOL_VERSION,
            ),
            header("Content-Type", "application/json"),
            header("Accept", "application/json"),
        ],
        ..HttpClientOptions::default()
    })
}
