//! The OAuth 2.0 client: the port of `linkedin/oauth.py`.

use std::fmt;

use serde_json::Value;

use super::environment::{
    LINKEDIN_AUTH_URL, LINKEDIN_BASE_URL, LINKEDIN_PERSONAL_SCOPES, LINKEDIN_TOKEN_URL,
    LINKEDIN_USERINFO_PATH, checked_timeout, filled,
};
use super::errors::{LinkedInError, api_error, checked, ensure_enabled, invalid};
use super::schemas::{LinkedInTokenSchema, LinkedInUserInfoSchema};
use crate::http_client::{
    HttpClient, HttpClientConfigError, HttpClientError, HttpClientOptions, HttpResponse,
    RequestBody, RequestOptions,
};
use crate::python::strip;
use crate::retry::RetryPolicy;
use crate::schemas::input::Schema;
use crate::schemas::link_headers::urlencode;

/// The keyword arguments of [`LinkedInOAuthClient::new`].
///
/// `Debug` leaves the secret out.
#[derive(Clone)]
pub struct LinkedInOAuthClientOptions {
    /// Client id of the LinkedIn app. Required by the calls, not here, so a
    /// service boots before it is configured.
    pub client_id: String,
    /// Client secret of the LinkedIn app, as above.
    pub client_secret: String,
    /// Consent page.
    pub auth_url: String,
    /// Token endpoint.
    pub token_url: String,
    /// Host of the userinfo endpoint.
    pub api_base_url: String,
    /// Seconds per request, finite and above zero.
    pub timeout: f64,
    /// `None` keeps the SDK's policy.
    pub retry_policy: Option<RetryPolicy>,
    /// `LINKEDIN_ENABLED`: when `false`, every call answers
    /// [`LinkedInError::Disabled`].
    pub enabled: bool,
}

impl Default for LinkedInOAuthClientOptions {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_secret: String::new(),
            auth_url: LINKEDIN_AUTH_URL.to_owned(),
            token_url: LINKEDIN_TOKEN_URL.to_owned(),
            api_base_url: LINKEDIN_BASE_URL.to_owned(),
            timeout: 30.0,
            retry_policy: None,
            enabled: true,
        }
    }
}

impl fmt::Debug for LinkedInOAuthClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkedInOAuthClientOptions")
            .field("client_id", &self.client_id)
            .field("auth_url", &self.auth_url)
            .field("token_url", &self.token_url)
            .field("api_base_url", &self.api_base_url)
            .field("timeout", &self.timeout)
            .field("retry_policy", &self.retry_policy)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "settings")]
impl From<crate::settings::LinkedInOAuthKwargs> for LinkedInOAuthClientOptions {
    fn from(kwargs: crate::settings::LinkedInOAuthKwargs) -> Self {
        Self {
            client_id: kwargs.client_id,
            client_secret: kwargs.client_secret,
            timeout: kwargs.timeout,
            enabled: kwargs.enabled,
            ..Self::default()
        }
    }
}

/// The keyword arguments of [`LinkedInOAuthClient::authorization_url`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationUrlOptions {
    /// Callback URL, exactly as registered in the LinkedIn app.
    pub redirect_uri: String,
    /// Random value kept in the browser and compared in the callback.
    pub state: String,
    /// Scopes to ask for. Default: [`LINKEDIN_PERSONAL_SCOPES`].
    pub scopes: Vec<String>,
}

impl Default for AuthorizationUrlOptions {
    fn default() -> Self {
        Self {
            redirect_uri: String::new(),
            state: String::new(),
            scopes: LINKEDIN_PERSONAL_SCOPES.map(str::to_owned).to_vec(),
        }
    }
}

/// `value` stripped, or a refusal with `message`.
fn required<'a>(value: &'a str, message: &str) -> Result<&'a str, LinkedInError> {
    let value: &str = strip(value);
    if value.is_empty() {
        return Err(invalid(message));
    }
    Ok(value)
}

/// The three OAuth calls before a [`LinkedInClient`](super::LinkedInClient):
/// Python's `LinkedInOAuthClient`.
#[derive(Clone)]
pub struct LinkedInOAuthClient {
    client_id: String,
    client_secret: String,
    auth_url: String,
    token_url: String,
    api_base_url: String,
    enabled: bool,
    http: HttpClient,
}

impl fmt::Debug for LinkedInOAuthClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkedInOAuthClient")
            .field("client_id", &self.client_id)
            .field("auth_url", &self.auth_url)
            .field("token_url", &self.token_url)
            .field("api_base_url", &self.api_base_url)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

impl LinkedInOAuthClient {
    /// A client for one LinkedIn app.
    ///
    /// # Errors
    ///
    /// [`HttpClientConfigError`], with Python's message, when a URL is blank
    /// or the timeout is not a finite number above zero.
    pub fn new(options: LinkedInOAuthClientOptions) -> Result<Self, HttpClientConfigError> {
        let auth_url: &str = filled(
            &options.auth_url,
            "LinkedIn auth_url must be a non-empty URL",
        )?;
        let token_url: &str = filled(
            &options.token_url,
            "LinkedIn token_url must be a non-empty URL",
        )?;
        let api_base_url: &str = filled(
            strip(&options.api_base_url).trim_end_matches('/'),
            "LinkedIn api_base_url must be a non-empty URL",
        )?;
        let http: HttpClient = HttpClient::new(HttpClientOptions {
            timeout: checked_timeout(options.timeout)?,
            retry_policy: options.retry_policy.unwrap_or_default(),
            default_headers: vec![("Accept".to_owned(), "application/json".to_owned())],
            ..HttpClientOptions::default()
        })?;
        Ok(Self {
            client_id: strip(&options.client_id).to_owned(),
            client_secret: strip(&options.client_secret).to_owned(),
            auth_url: auth_url.to_owned(),
            token_url: token_url.to_owned(),
            api_base_url: api_base_url.to_owned(),
            enabled: options.enabled,
            http,
        })
    }

    /// The consent page to send the browser to.
    ///
    /// Asks only for the personal scopes unless told otherwise; pass
    /// [`LINKEDIN_ORGANIZATION_SCOPES`](super::LINKEDIN_ORGANIZATION_SCOPES)
    /// to post as a company page.
    ///
    /// # Errors
    ///
    /// [`LinkedInError::Disabled`] when the integration is off;
    /// [`LinkedInError::Invalid`] when the client id, the redirect, the state
    /// or a scope is blank, or there is no scope.
    pub fn authorization_url(
        &self,
        options: &AuthorizationUrlOptions,
    ) -> Result<String, LinkedInError> {
        ensure_enabled(self.enabled)?;
        let client_id: &str = required(&self.client_id, "LinkedIn client_id must be non-empty")?;
        let redirect_uri: &str = required(
            &options.redirect_uri,
            "LinkedIn redirect_uri must be a non-empty URL",
        )?;
        let state: &str = required(
            &options.state,
            "LinkedIn OAuth state must be a non-empty string",
        )?;
        let mut scopes: Vec<&str> = Vec::with_capacity(options.scopes.len());
        for scope in &options.scopes {
            let scope: &str = required(scope, "LinkedIn OAuth scopes cannot contain empty values")?;
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        if scopes.is_empty() {
            return Err(invalid("LinkedIn OAuth requires at least one scope"));
        }
        let query: Vec<(String, String)> = [
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("state", state),
            ("scope", &scopes.join(" ")),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec();
        Ok(format!("{}?{}", self.auth_url, urlencode(&query)))
    }

    /// Exchange the callback's `code` for the member's token. `redirect_uri`
    /// is the one the consent URL had.
    ///
    /// # Errors
    ///
    /// [`LinkedInError::Disabled`] when the integration is off;
    /// [`LinkedInError::Invalid`] when a credential, the code or the redirect
    /// is blank, before anything is sent; the other variants when LinkedIn
    /// refuses the code, cannot be reached or answers something else.
    pub async fn exchange_code(
        &self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<LinkedInTokenSchema, LinkedInError> {
        ensure_enabled(self.enabled)?;
        let client_id: &str = required(&self.client_id, "LinkedIn client_id must be non-empty")?;
        let client_secret: &str = required(
            &self.client_secret,
            "LinkedIn client_secret must be non-empty",
        )?;
        let code: &str = required(code, "LinkedIn authorization code must be non-empty")?;
        let redirect_uri: &str = required(
            redirect_uri,
            "LinkedIn redirect_uri must be a non-empty URL",
        )?;
        let form: Vec<(String, String)> = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("client_secret", client_secret),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec();
        let answered: Result<HttpResponse, HttpClientError> = self
            .http
            .post(
                &self.token_url,
                RequestOptions {
                    body: Some(RequestBody::Form(form)),
                    ..RequestOptions::default()
                },
            )
            .await;
        read(answered, "OAuth token", "token")
    }

    /// The member an access token belongs to. Needs the `openid` and
    /// `profile` scopes.
    ///
    /// # Errors
    ///
    /// [`LinkedInError::Disabled`] when the integration is off;
    /// [`LinkedInError::Invalid`] when the token is blank, before anything is
    /// sent; the other variants when LinkedIn refuses the token, cannot be
    /// reached or answers something else.
    pub async fn get_userinfo(
        &self,
        access_token: &str,
    ) -> Result<LinkedInUserInfoSchema, LinkedInError> {
        ensure_enabled(self.enabled)?;
        let token: &str = required(access_token, "LinkedIn access_token must be non-empty")?;
        let answered: Result<HttpResponse, HttpClientError> = self
            .http
            .get(
                &format!("{}{LINKEDIN_USERINFO_PATH}", self.api_base_url),
                RequestOptions {
                    headers: vec![("Authorization".to_owned(), format!("Bearer {token}"))],
                    ..RequestOptions::default()
                },
            )
            .await;
        read(answered, "userinfo", "userinfo")
    }
}

/// The schema in an answer. `endpoint` and `name` go in the messages.
fn read<T: Schema>(
    answered: Result<HttpResponse, HttpClientError>,
    endpoint: &str,
    name: &str,
) -> Result<T, LinkedInError> {
    let response: HttpResponse = checked(answered.map_err(|_| {
        api_error(
            None,
            "network_error",
            &format!("Could not reach LinkedIn {endpoint} endpoint"),
        )
    })?)?;
    let unreadable =
        |message: String| api_error(Some(response.status), "invalid_response", &message);
    let payload: Value = response
        .json()
        .map_err(|_| unreadable(format!("LinkedIn {name} endpoint returned invalid JSON")))?;
    if !payload.is_object() {
        return Err(unreadable(format!(
            "LinkedIn {name} endpoint returned an unexpected JSON payload"
        )));
    }
    T::model_validate(&payload).map_err(|_| {
        unreadable(format!(
            "LinkedIn {name} response did not match the expected schema"
        ))
    })
}
