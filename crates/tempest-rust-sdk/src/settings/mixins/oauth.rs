//! `OAuthSettings`: the credentials of the bundled social-login providers.

use serde::Serialize;

use crate::settings::{SecretStr, Settings};

/// The router prefix [`OAuthRedirectOptions`] defaults to: the
/// `make_auth_router` default.
pub const DEFAULT_OAUTH_PREFIX: &str = "/auth";

/// Who the service is at each provider: the Python `OAuthSettings`. Each
/// field reads the variable of the same name in upper case.
///
/// The `AUTH_OAUTH_*` fields of [`AuthSettings`](super::AuthSettings) say
/// what the bundled router does; these say which credentials it uses, so a
/// service that reads them from a secret manager can skip this fragment.
///
/// The callback URL is derived, not declared: it must match the one
/// registered at the provider byte for byte, and it is fully determined by
/// `OAUTH_REDIRECT_BASE_URL`, the router prefix and the provider key. Take
/// it from [`oauth_redirect_uri`](Self::oauth_redirect_uri).
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct OAuthSettings {
    /// `OAUTH_REDIRECT_BASE_URL`: the public origin the provider redirects
    /// the browser back to, scheme included and no path
    /// (`https://api.example.com`). Default: `""`.
    #[settings(default)]
    pub oauth_redirect_base_url: String,
    /// `OAUTH_GOOGLE_CLIENT_ID`: the Google OAuth client id. Public: it
    /// travels in the authorize URL. Default: `""`.
    #[settings(default)]
    pub oauth_google_client_id: String,
    /// `OAUTH_GOOGLE_CLIENT_SECRET`: the matching secret, sent only
    /// server to server. Default: `""`.
    #[settings(default)]
    pub oauth_google_client_secret: SecretStr,
    /// `OAUTH_GOOGLE_EXTRA_AUDIENCES`: the project's other Google client
    /// ids (Android, iOS), as JSON, whose ID tokens the token-in-hand
    /// endpoint accepts. Every entry is an application allowed to log
    /// people in. Default: `[]`.
    #[settings(default)]
    pub oauth_google_extra_audiences: Vec<String>,
    /// `OAUTH_GITHUB_CLIENT_ID`: the GitHub OAuth app client id. Default:
    /// `""`.
    #[settings(default)]
    pub oauth_github_client_id: String,
    /// `OAUTH_GITHUB_CLIENT_SECRET`: the matching secret. Default: `""`.
    #[settings(default)]
    pub oauth_github_client_secret: SecretStr,
}

/// Options of [`OAuthSettings::oauth_redirect_uri`],
/// [`google_kwargs`](OAuthSettings::google_kwargs) and
/// [`github_kwargs`](OAuthSettings::github_kwargs): their `prefix`
/// keyword argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthRedirectOptions {
    /// The `make_auth_router` prefix. Default:
    /// [`DEFAULT_OAUTH_PREFIX`] (`/auth`).
    pub prefix: String,
}

impl Default for OAuthRedirectOptions {
    fn default() -> Self {
        Self {
            prefix: DEFAULT_OAUTH_PREFIX.to_owned(),
        }
    }
}

/// What a Google OAuth client is built from: the Python
/// `GoogleOAuthKwargs`, returned by [`OAuthSettings::google_kwargs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GoogleOAuthKwargs {
    /// `OAUTH_GOOGLE_CLIENT_ID`.
    pub client_id: String,
    /// `OAUTH_GOOGLE_CLIENT_SECRET`.
    pub client_secret: String,
    /// The derived callback URL.
    pub redirect_uri: String,
    /// `OAUTH_GOOGLE_EXTRA_AUDIENCES`: further accepted ID-token audiences.
    pub extra_audiences: Vec<String>,
}

/// What a GitHub OAuth client is built from: the Python
/// `GitHubOAuthKwargs`, returned by [`OAuthSettings::github_kwargs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GitHubOAuthKwargs {
    /// `OAUTH_GITHUB_CLIENT_ID`.
    pub client_id: String,
    /// `OAUTH_GITHUB_CLIENT_SECRET`.
    pub client_secret: String,
    /// The derived callback URL.
    pub redirect_uri: String,
}

impl OAuthSettings {
    /// The callback URL to register with `provider`:
    /// `OAUTH_REDIRECT_BASE_URL` without trailing slashes, then
    /// `{prefix}/oauth/{provider}/callback`.
    ///
    /// `provider` is the key the router routes it under (`google`,
    /// `github`, or the key of an OIDC provider of your own).
    #[must_use]
    pub fn oauth_redirect_uri(&self, provider: &str, options: &OAuthRedirectOptions) -> String {
        format!(
            "{}{}/oauth/{provider}/callback",
            self.oauth_redirect_base_url.trim_end_matches('/'),
            options.prefix
        )
    }

    /// The Google client arguments: the credentials, the derived callback
    /// and the extra audiences that let a token minted by the project's
    /// mobile clients through. Scopes are left to the client's defaults.
    #[must_use]
    pub fn google_kwargs(&self, options: &OAuthRedirectOptions) -> GoogleOAuthKwargs {
        GoogleOAuthKwargs {
            client_id: self.oauth_google_client_id.clone(),
            client_secret: self
                .oauth_google_client_secret
                .get_secret_value()
                .to_owned(),
            redirect_uri: self.oauth_redirect_uri("google", options),
            extra_audiences: self.oauth_google_extra_audiences.clone(),
        }
    }

    /// The GitHub client arguments: the credentials and the derived
    /// callback. Scopes are left to the client's defaults.
    #[must_use]
    pub fn github_kwargs(&self, options: &OAuthRedirectOptions) -> GitHubOAuthKwargs {
        GitHubOAuthKwargs {
            client_id: self.oauth_github_client_id.clone(),
            client_secret: self
                .oauth_github_client_secret
                .get_secret_value()
                .to_owned(),
            redirect_uri: self.oauth_redirect_uri("github", options),
        }
    }
}
