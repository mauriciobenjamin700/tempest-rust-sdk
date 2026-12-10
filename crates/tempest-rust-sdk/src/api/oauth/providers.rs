//! The bundled provider clients: Python's `_BaseOAuthClient`,
//! `GoogleOAuthClient`, `GitHubOAuthClient` and `OIDCProvider`.

use serde_json::{Map, Value, json};

use super::{
    OAuthAudienceVerifier, OAuthClient, OAuthClientConfigError, OAuthClientOptions, OAuthError,
    OAuthProviderUnavailableException, OAuthTokens, OAuthUser, as_bool, assert_audience,
    claim_text, default_http_client, first_truthy, required_subject, unhandled,
};
use crate::core::BoxFuture;
use crate::encoding::encode_base64_standard;
use crate::exceptions::{
    AppError, Details, OAuthAudienceUnverifiableException, OAuthTokenAudienceMismatchException,
    OAuthTokenRejectedException,
};
use crate::http_client::{HttpClient, HttpResponse, RequestBody, RequestOptions};
use crate::python::str_value;
use crate::schemas::link_headers::quote_plus;

/// Google's authorize endpoint.
pub const GOOGLE_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
/// Google's token endpoint.
pub const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// Google's OIDC userinfo endpoint.
pub const GOOGLE_USERINFO_URL: &str = "https://openidconnect.googleapis.com/v1/userinfo";
/// Google's tokeninfo endpoint, which reports `aud` and `azp`.
pub const GOOGLE_TOKENINFO_URL: &str = "https://oauth2.googleapis.com/tokeninfo";
/// GitHub's authorize endpoint.
pub const GITHUB_AUTHORIZE_URL: &str = "https://github.com/login/oauth/authorize";
/// GitHub's token endpoint.
pub const GITHUB_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
/// GitHub's REST API, under which `/user`, `/user/emails` and
/// `/applications/{client_id}/token` live.
pub const GITHUB_API_URL: &str = "https://api.github.com";

/// What the provider clients share: Python's `_BaseOAuthClient`.
#[derive(Debug, Clone)]
struct Base {
    provider_name: String,
    client_id: String,
    client_secret: String,
    redirect_uri: String,
    scopes: Vec<String>,
    extra_audiences: Vec<String>,
    http: HttpClient,
}

impl Base {
    fn new(
        provider_name: &str,
        options: OAuthClientOptions,
        default_scopes: &[&str],
    ) -> Result<Self, OAuthClientConfigError> {
        let http: HttpClient = match options.http_client {
            Some(http) => http,
            None => default_http_client()?,
        };
        Ok(Self {
            provider_name: provider_name.to_owned(),
            client_id: options.client_id,
            client_secret: options.client_secret,
            redirect_uri: options.redirect_uri,
            scopes: options
                .scopes
                .filter(|scopes| !scopes.is_empty())
                .unwrap_or_else(|| {
                    default_scopes
                        .iter()
                        .map(|&scope| scope.to_owned())
                        .collect()
                }),
            extra_audiences: options.extra_audiences,
            http,
        })
    }

    fn accepted(&self) -> Vec<&str> {
        std::iter::once(self.client_id.as_str())
            .chain(self.extra_audiences.iter().map(String::as_str))
            .collect()
    }

    fn provider(&self) -> String {
        self.provider_name.clone()
    }

    /// Python's `build_authorize_url`: `{**params, **extra}` then
    /// `urlencode`.
    fn authorize_url(&self, endpoint: &str, state: &str, extra: &[(&str, &str)]) -> String {
        let scope: String = self.scopes.join(" ");
        let mut params: Vec<(&str, &str)> = vec![
            ("client_id", self.client_id.as_str()),
            ("redirect_uri", self.redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", scope.as_str()),
            ("state", state),
        ];
        for &(key, value) in extra {
            match params.iter_mut().find(|(name, _)| *name == key) {
                Some(param) => param.1 = value,
                None => params.push((key, value)),
            }
        }
        let query: Vec<String> = params
            .iter()
            .map(|(key, value)| format!("{}={}", quote_plus(key), quote_plus(value)))
            .collect();
        format!("{endpoint}?{}", query.join("&"))
    }

    async fn send(
        &self,
        post: bool,
        url: &str,
        options: RequestOptions,
    ) -> Result<HttpResponse, AppError> {
        let sent = if post {
            self.http.post(url, options).await
        } else {
            self.http.get(url, options).await
        };
        sent.map_err(|error| {
            tracing::error!(provider = %self.provider_name, error = %error, "OAuth call failed");
            AppError::default()
        })
    }

    /// Python's `_BaseOAuthClient.exchange_code`.
    async fn exchange_code(&self, token_url: &str, code: &str) -> Result<OAuthTokens, AppError> {
        let response: HttpResponse = self
            .send(
                true,
                token_url,
                RequestOptions {
                    body: Some(RequestBody::Form(vec![
                        ("grant_type".to_owned(), "authorization_code".to_owned()),
                        ("code".to_owned(), code.to_owned()),
                        ("redirect_uri".to_owned(), self.redirect_uri.clone()),
                        ("client_id".to_owned(), self.client_id.clone()),
                        ("client_secret".to_owned(), self.client_secret.clone()),
                    ])),
                    headers: vec![("Accept".to_owned(), "application/json".to_owned())],
                    ..RequestOptions::default()
                },
            )
            .await?;
        if response.status >= 400 {
            return Err(failed("token exchange", &response));
        }
        let payload: Map<String, Value> = response
            .json()
            .map_err(|_| unhandled(&self.provider_name, "token response is not an object"))?;
        let access_token: String = payload
            .get("access_token")
            .map(str_value)
            .ok_or_else(|| unhandled(&self.provider_name, "token response has no access_token"))?;
        Ok(OAuthTokens {
            access_token,
            token_type: payload
                .get("token_type")
                .map_or_else(|| "Bearer".to_owned(), str_value),
            refresh_token: claim_text(&payload, "refresh_token"),
            id_token: claim_text(&payload, "id_token"),
            expires_in: payload.get("expires_in").and_then(Value::as_i64),
            scope: claim_text(&payload, "scope"),
            raw: payload,
        })
    }

    /// Python's `_BaseOAuthClient.fetch_user` up to the parse: the
    /// userinfo payload.
    async fn userinfo(
        &self,
        url: Option<&str>,
        tokens: &OAuthTokens,
    ) -> Result<Map<String, Value>, AppError> {
        let Some(url) = url else {
            return Err(unhandled(
                &self.provider_name,
                "userinfo endpoint not configured",
            ));
        };
        let response: HttpResponse = self
            .send(
                false,
                url,
                RequestOptions {
                    headers: vec![
                        (
                            "Authorization".to_owned(),
                            format!("{} {}", tokens.token_type, tokens.access_token),
                        ),
                        ("Accept".to_owned(), "application/json".to_owned()),
                    ],
                    ..RequestOptions::default()
                },
            )
            .await?;
        if response.status >= 400 {
            return Err(failed("userinfo", &response));
        }
        response
            .json()
            .map_err(|_| unhandled(&self.provider_name, "userinfo is not an object"))
    }

    /// Python's `_BaseOAuthClient.verify_token_audience`: Google's
    /// `GET <tokeninfo>?access_token=<token>`.
    async fn tokeninfo(&self, url: Option<&str>, tokens: &OAuthTokens) -> Result<(), AppError> {
        let Some(url) = url else {
            return Err(OAuthAudienceUnverifiableException {
                provider: self.provider(),
                reason: None,
            }
            .into());
        };
        let response: HttpResponse = self
            .send(
                false,
                url,
                RequestOptions {
                    params: Some(vec![(
                        "access_token".to_owned(),
                        tokens.access_token.clone(),
                    )]),
                    headers: vec![("Accept".to_owned(), "application/json".to_owned())],
                    ..RequestOptions::default()
                },
            )
            .await?;
        if response.status >= 400 {
            return Err(self.rejected(Some(response.status), None));
        }
        let payload: Value = response.json().map_err(|_| self.rejected(None, None))?;
        let Value::Object(payload) = payload else {
            return Err(unhandled(&self.provider_name, "tokeninfo is not an object"));
        };
        if payload.get("active") == Some(&Value::Bool(false)) {
            return Err(self.rejected(None, None));
        }
        assert_audience(&payload, &self.accepted(), &self.provider_name)
    }

    fn rejected(&self, status: Option<u16>, reason: Option<&str>) -> AppError {
        OAuthTokenRejectedException {
            provider: self.provider(),
            status,
            reason: reason.map(str::to_owned),
        }
        .into()
    }
}

/// The `502` of a refused exchange or userinfo call, with the body.
fn failed(call: &str, response: &HttpResponse) -> AppError {
    let mut details: Details = Details::new();
    details.insert("body".to_owned(), Value::from(response.text()));
    OAuthError {
        message: Some(format!("{call} failed ({})", response.status)),
        details,
    }
    .into()
}

/// The endpoints [`GoogleOAuthClient`] calls. Default: Google's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoogleEndpoints {
    /// Where the browser is sent.
    pub authorize_url: String,
    /// The code exchange.
    pub token_url: String,
    /// The profile.
    pub userinfo_url: String,
    /// The audience check of a presented token.
    pub tokeninfo_url: String,
}

impl Default for GoogleEndpoints {
    fn default() -> Self {
        Self {
            authorize_url: GOOGLE_AUTHORIZE_URL.to_owned(),
            token_url: GOOGLE_TOKEN_URL.to_owned(),
            userinfo_url: GOOGLE_USERINFO_URL.to_owned(),
            tokeninfo_url: GOOGLE_TOKENINFO_URL.to_owned(),
        }
    }
}

/// Google identity (OIDC): Python's `GoogleOAuthClient`. Provider key
/// `google`; default scopes `openid email profile`.
#[derive(Debug, Clone)]
pub struct GoogleOAuthClient {
    base: Base,
    endpoints: GoogleEndpoints,
}

impl GoogleOAuthClient {
    /// The client for `options`, on Google's endpoints.
    ///
    /// # Errors
    ///
    /// [`OAuthClientConfigError`] when the dedicated HTTP client cannot
    /// start.
    pub fn new(options: OAuthClientOptions) -> Result<Self, OAuthClientConfigError> {
        Ok(Self {
            base: Base::new("google", options, &["openid", "email", "profile"])?,
            endpoints: GoogleEndpoints::default(),
        })
    }

    /// The same client calling `endpoints` instead.
    #[must_use]
    pub fn with_endpoints(mut self, endpoints: GoogleEndpoints) -> Self {
        self.endpoints = endpoints;
        self
    }
}

impl OAuthClient for GoogleOAuthClient {
    fn provider_name(&self) -> &str {
        &self.base.provider_name
    }

    fn build_authorize_url(&self, state: &str, extra: &[(&str, &str)]) -> String {
        self.base
            .authorize_url(&self.endpoints.authorize_url, state, extra)
    }

    fn exchange_code<'a>(&'a self, code: &'a str) -> BoxFuture<'a, Result<OAuthTokens, AppError>> {
        Box::pin(self.base.exchange_code(&self.endpoints.token_url, code))
    }

    fn fetch_user<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<OAuthUser, AppError>> {
        Box::pin(async move {
            let payload: Map<String, Value> = self
                .base
                .userinfo(Some(&self.endpoints.userinfo_url), tokens)
                .await?;
            Ok(OAuthUser {
                provider: self.base.provider(),
                subject: required_subject(&payload, &["sub"], &self.base.provider_name)?,
                email: claim_text(&payload, "email"),
                email_verified: as_bool(payload.get("email_verified")),
                name: claim_text(&payload, "name"),
                picture: claim_text(&payload, "picture"),
                raw: payload,
            })
        })
    }

    fn audience_verifier(&self) -> Option<&dyn OAuthAudienceVerifier> {
        Some(self)
    }
}

impl OAuthAudienceVerifier for GoogleOAuthClient {
    fn verify_token_audience<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(
            self.base
                .tokeninfo(Some(&self.endpoints.tokeninfo_url), tokens),
        )
    }
}

/// The endpoints [`GitHubOAuthClient`] calls. Default: GitHub's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubEndpoints {
    /// Where the browser is sent.
    pub authorize_url: String,
    /// The code exchange.
    pub token_url: String,
    /// The REST API root: `/user`, `/user/emails` and
    /// `/applications/{client_id}/token` are under it.
    pub api_url: String,
}

impl Default for GitHubEndpoints {
    fn default() -> Self {
        Self {
            authorize_url: GITHUB_AUTHORIZE_URL.to_owned(),
            token_url: GITHUB_TOKEN_URL.to_owned(),
            api_url: GITHUB_API_URL.to_owned(),
        }
    }
}

/// GitHub OAuth: Python's `GitHubOAuthClient`. Provider key `github`;
/// default scopes `read:user user:email`.
///
/// GitHub issues no ID token: the identity is `GET /user`, and the e-mail
/// is the primary verified one of `GET /user/emails`.
#[derive(Debug, Clone)]
pub struct GitHubOAuthClient {
    base: Base,
    endpoints: GitHubEndpoints,
}

impl GitHubOAuthClient {
    /// The client for `options`, on GitHub's endpoints.
    ///
    /// # Errors
    ///
    /// [`OAuthClientConfigError`] when the dedicated HTTP client cannot
    /// start.
    pub fn new(options: OAuthClientOptions) -> Result<Self, OAuthClientConfigError> {
        Ok(Self {
            base: Base::new("github", options, &["read:user", "user:email"])?,
            endpoints: GitHubEndpoints::default(),
        })
    }

    /// The same client calling `endpoints` instead.
    #[must_use]
    pub fn with_endpoints(mut self, endpoints: GitHubEndpoints) -> Self {
        self.endpoints = endpoints;
        self
    }

    fn github_headers(tokens: &OAuthTokens) -> Vec<(String, String)> {
        vec![
            (
                "Authorization".to_owned(),
                format!("{} {}", tokens.token_type, tokens.access_token),
            ),
            (
                "Accept".to_owned(),
                "application/vnd.github+json".to_owned(),
            ),
        ]
    }
}

/// Python's `_with_verified_github_email`: the primary verified address of
/// `GET /user/emails`, else GitHub's flag for the profile address.
fn with_verified_github_email(mut profile: OAuthUser, entries: &Value) -> OAuthUser {
    let Value::Array(entries) = entries else {
        return profile;
    };
    let mut statuses: Vec<(String, bool)> = Vec::new();
    let mut primary: Option<String> = None;
    for entry in entries {
        let Value::Object(entry) = entry else {
            continue;
        };
        let Some(Value::String(address)) = entry.get("email") else {
            continue;
        };
        if address.is_empty() {
            continue;
        }
        let verified: bool = entry.get("verified") == Some(&Value::Bool(true));
        let key: String = address.trim().to_lowercase();
        match statuses.iter_mut().find(|(known, _)| *known == key) {
            Some(status) => status.1 = verified,
            None => statuses.push((key, verified)),
        }
        if entry.get("primary") == Some(&Value::Bool(true)) && verified {
            primary = Some(address.clone());
        }
    }
    if let Some(primary) = primary {
        profile.email = Some(primary);
        profile.email_verified = Some(true);
        return profile;
    }
    let Some(email) = profile.email.as_deref() else {
        return profile;
    };
    let key: String = email.trim().to_lowercase();
    profile.email_verified = statuses
        .iter()
        .find(|(known, _)| *known == key)
        .map(|(_, verified)| *verified);
    profile
}

impl OAuthClient for GitHubOAuthClient {
    fn provider_name(&self) -> &str {
        &self.base.provider_name
    }

    fn build_authorize_url(&self, state: &str, extra: &[(&str, &str)]) -> String {
        self.base
            .authorize_url(&self.endpoints.authorize_url, state, extra)
    }

    fn exchange_code<'a>(&'a self, code: &'a str) -> BoxFuture<'a, Result<OAuthTokens, AppError>> {
        Box::pin(self.base.exchange_code(&self.endpoints.token_url, code))
    }

    fn fetch_user<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<OAuthUser, AppError>> {
        Box::pin(async move {
            let api: &str = self.endpoints.api_url.trim_end_matches('/');
            let payload: Map<String, Value> = self
                .base
                .userinfo(Some(&format!("{api}/user")), tokens)
                .await?;
            let profile: OAuthUser = OAuthUser {
                provider: self.base.provider(),
                subject: required_subject(&payload, &["id"], &self.base.provider_name)?,
                email: claim_text(&payload, "email"),
                email_verified: None,
                name: first_truthy(&payload, &["name", "login"]),
                picture: claim_text(&payload, "avatar_url"),
                raw: payload,
            };
            let response: HttpResponse = self
                .base
                .send(
                    false,
                    &format!("{api}/user/emails"),
                    RequestOptions {
                        headers: Self::github_headers(tokens),
                        ..RequestOptions::default()
                    },
                )
                .await?;
            if response.status >= 400 {
                return Ok(profile);
            }
            let Ok(entries) = response.json::<Value>() else {
                return Ok(profile);
            };
            Ok(with_verified_github_email(profile, &entries))
        })
    }

    fn audience_verifier(&self) -> Option<&dyn OAuthAudienceVerifier> {
        Some(self)
    }
}

impl OAuthAudienceVerifier for GitHubOAuthClient {
    /// `POST /applications/{client_id}/token` with the app's own basic
    /// credentials: `200` only for a token this app issued, `404` for any
    /// other.
    fn verify_token_audience<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            let base: &Base = &self.base;
            let credentials: String = encode_base64_standard(
                format!("{}:{}", base.client_id, base.client_secret).as_bytes(),
            );
            let response: HttpResponse = base
                .send(
                    true,
                    &format!(
                        "{}/applications/{}/token",
                        self.endpoints.api_url.trim_end_matches('/'),
                        base.client_id
                    ),
                    RequestOptions {
                        body: Some(RequestBody::Json(
                            json!({"access_token": tokens.access_token}),
                        )),
                        headers: vec![
                            (
                                "Accept".to_owned(),
                                "application/vnd.github+json".to_owned(),
                            ),
                            ("Authorization".to_owned(), format!("Basic {credentials}")),
                        ],
                        ..RequestOptions::default()
                    },
                )
                .await?;
            if response.status == 404 {
                return Err(OAuthTokenAudienceMismatchException {
                    provider: base.provider(),
                }
                .into());
            }
            if response.status >= 400 {
                return Err(base.rejected(Some(response.status), None));
            }
            Ok(())
        })
    }
}

/// The constructor arguments of [`OidcProvider`] beyond the shared ones.
#[derive(Debug, Clone, Default)]
pub struct OidcProviderOptions {
    /// The shared arguments.
    pub client: OAuthClientOptions,
    /// The `IdP`'s authorize endpoint.
    pub authorize_url: String,
    /// The `IdP`'s token endpoint.
    pub token_url: String,
    /// The userinfo endpoint. `None`: `fetch_user` is a `500`.
    pub userinfo_url: Option<String>,
    /// A Google-shaped `GET <url>?access_token=<token>` audience check.
    pub tokeninfo_url: Option<String>,
    /// The RFC 7662 introspection endpoint (`POST token=<token>` with the
    /// client credentials in the form).
    pub introspection_url: Option<String>,
    /// The provider key. Default (`None`): `oidc`.
    pub provider_name: Option<String>,
    /// Verify the access token offline against the realm's JWK Set: the
    /// audience check and `fetch_user` then read the verified claims, with
    /// no request per login.
    #[cfg(feature = "oidc")]
    pub token_verifier: Option<std::sync::Arc<super::OidcTokenVerifier>>,
}

/// A generic discovery-driven OIDC provider (Auth0, Keycloak, Okta,
/// Entra, Cognito): Python's `OIDCProvider`. Default scopes
/// `openid email profile`.
#[derive(Debug, Clone)]
pub struct OidcProvider {
    base: Base,
    authorize_url: String,
    token_url: String,
    userinfo_url: Option<String>,
    tokeninfo_url: Option<String>,
    introspection_url: Option<String>,
    #[cfg(feature = "oidc")]
    token_verifier: Option<std::sync::Arc<super::OidcTokenVerifier>>,
}

impl OidcProvider {
    /// The provider for `options`.
    ///
    /// # Errors
    ///
    /// [`OAuthClientConfigError`] when both `tokeninfo_url` and
    /// `introspection_url` are given (two ways to ask the same question),
    /// or the dedicated HTTP client cannot start.
    pub fn new(options: OidcProviderOptions) -> Result<Self, OAuthClientConfigError> {
        if options.tokeninfo_url.is_some() && options.introspection_url.is_some() {
            return Err(OAuthClientConfigError(
                "pass tokeninfo_url or introspection_url, not both".to_owned(),
            ));
        }
        let name: String = options.provider_name.unwrap_or_else(|| "oidc".to_owned());
        Ok(Self {
            base: Base::new(&name, options.client, &["openid", "email", "profile"])?,
            authorize_url: options.authorize_url,
            token_url: options.token_url,
            userinfo_url: options.userinfo_url,
            tokeninfo_url: options.tokeninfo_url,
            introspection_url: options.introspection_url,
            #[cfg(feature = "oidc")]
            token_verifier: options.token_verifier,
        })
    }

    /// Python's `_parse_user`: the identity in a userinfo payload or in the
    /// verified claims.
    fn parse_user(&self, payload: Map<String, Value>) -> Result<OAuthUser, AppError> {
        Ok(OAuthUser {
            provider: self.base.provider(),
            subject: required_subject(&payload, &["sub", "id"], &self.base.provider_name)?,
            email: claim_text(&payload, "email"),
            email_verified: as_bool(payload.get("email_verified")),
            name: first_truthy(&payload, &["name", "preferred_username"]),
            picture: claim_text(&payload, "picture"),
            raw: payload,
        })
    }

    /// Python's `_verified_claims`: the token checked by the verifier,
    /// against the client id and the extra audiences.
    #[cfg(feature = "oidc")]
    async fn verified_claims(
        &self,
        tokens: &OAuthTokens,
        verifier: &super::OidcTokenVerifier,
    ) -> Result<Map<String, Value>, AppError> {
        verifier
            .verify(&tokens.access_token, &self.base.accepted())
            .await
    }

    fn unavailable(&self, reason: &str) -> AppError {
        OAuthProviderUnavailableException {
            provider: self.base.provider(),
            reason: reason.to_owned(),
        }
        .into()
    }

    /// Python's `OIDCProvider._introspect`: RFC 7662, with the status
    /// taxonomy of whose fault the failure is.
    async fn introspect(&self, tokens: &OAuthTokens, url: &str) -> Result<(), AppError> {
        let base: &Base = &self.base;
        let response: HttpResponse = base
            .http
            .post(
                url,
                RequestOptions {
                    body: Some(RequestBody::Form(vec![
                        ("token".to_owned(), tokens.access_token.clone()),
                        ("token_type_hint".to_owned(), "access_token".to_owned()),
                        ("client_id".to_owned(), base.client_id.clone()),
                        ("client_secret".to_owned(), base.client_secret.clone()),
                    ])),
                    headers: vec![("Accept".to_owned(), "application/json".to_owned())],
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|_| self.unavailable("unreachable"))?;
        if response.status >= 500 {
            return Err(self.unavailable(&format!("status {}", response.status)));
        }
        if response.status >= 400 {
            let mut details: Details = Details::new();
            details.insert("provider".to_owned(), Value::from(base.provider()));
            details.insert("status".to_owned(), Value::from(response.status));
            return Err(OAuthError {
                message: Some(format!(
                    "introspection refused the client ({})",
                    response.status
                )),
                details,
            }
            .into());
        }
        let payload: Value = response.json().map_err(|_| self.unavailable("not json"))?;
        let Value::Object(payload) = payload else {
            return Err(self.unavailable("not an introspection response"));
        };
        if payload.get("active") != Some(&Value::Bool(true)) {
            return Err(base.rejected(None, Some("inactive")));
        }
        assert_audience(&payload, &base.accepted(), &base.provider_name)
    }
}

impl OAuthClient for OidcProvider {
    fn provider_name(&self) -> &str {
        &self.base.provider_name
    }

    fn build_authorize_url(&self, state: &str, extra: &[(&str, &str)]) -> String {
        self.base.authorize_url(&self.authorize_url, state, extra)
    }

    fn exchange_code<'a>(&'a self, code: &'a str) -> BoxFuture<'a, Result<OAuthTokens, AppError>> {
        Box::pin(self.base.exchange_code(&self.token_url, code))
    }

    fn fetch_user<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<OAuthUser, AppError>> {
        Box::pin(async move {
            #[cfg(feature = "oidc")]
            if let Some(verifier) = &self.token_verifier {
                return self.parse_user(self.verified_claims(tokens, verifier).await?);
            }
            let payload: Map<String, Value> = self
                .base
                .userinfo(self.userinfo_url.as_deref(), tokens)
                .await?;
            self.parse_user(payload)
        })
    }

    fn audience_verifier(&self) -> Option<&dyn OAuthAudienceVerifier> {
        Some(self)
    }
}

impl OAuthAudienceVerifier for OidcProvider {
    fn verify_token_audience<'a>(
        &'a self,
        tokens: &'a OAuthTokens,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            #[cfg(feature = "oidc")]
            if let Some(verifier) = &self.token_verifier {
                self.verified_claims(tokens, verifier).await?;
                return Ok(());
            }
            if let Some(url) = &self.introspection_url {
                return self.introspect(tokens, url).await;
            }
            self.base
                .tokeninfo(self.tokeninfo_url.as_deref(), tokens)
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{OAuthUser, with_verified_github_email};

    #[test]
    fn the_primary_verified_address_wins_and_otherwise_the_flag_of_the_profile() {
        let profile: OAuthUser = OAuthUser {
            email: Some("Public@Example.com".to_owned()),
            ..OAuthUser::default()
        };
        let primary = with_verified_github_email(
            profile.clone(),
            &json!([
                {"email": "public@example.com", "primary": false, "verified": false},
                {"email": "Main@Example.com", "primary": true, "verified": true}
            ]),
        );
        assert_eq!(primary.email.as_deref(), Some("Main@Example.com"));
        assert_eq!(primary.email_verified, Some(true));
        let flagged = with_verified_github_email(
            profile.clone(),
            &json!([{"email": "public@example.com", "primary": true, "verified": false}, 3]),
        );
        assert_eq!(flagged.email_verified, Some(false));
        let unknown = with_verified_github_email(profile.clone(), &json!([]));
        assert_eq!(unknown.email_verified, None);
        assert_eq!(
            with_verified_github_email(profile.clone(), &json!({})),
            profile
        );
    }
}
