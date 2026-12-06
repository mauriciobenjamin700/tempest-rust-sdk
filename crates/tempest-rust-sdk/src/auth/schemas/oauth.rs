//! Bodies of the social-login routes: the port of `OAuthAccountSchema`,
//! `OAuthUnlinkSchema` and `OAuthTokenLoginSchema`.

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::db::user_oauth_account_model::Model as AccountModel;
use crate::schemas::utc_datetime;

/// One linked identity, as `GET /auth/oauth/accounts` lists it.
///
/// Leaves out the raw provider payload: it is not part of any contract and
/// is the field most likely to echo something the owner did not expect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OAuthAccountSchema {
    /// Provider key: the value the unlink route takes.
    pub provider: String,
    /// The provider's stable id for this person.
    pub subject: String,
    /// E-mail the provider reported at the last login.
    pub email: Option<String>,
    /// Whether the provider stated it verified that address.
    pub email_verified: Option<bool>,
    /// Display name the provider reported.
    pub name: Option<String>,
    /// Avatar URL the provider reported.
    pub picture: Option<String>,
    /// When the identity was linked.
    #[serde(with = "utc_datetime")]
    pub created_at: DateTime<Utc>,
    /// Last login through this link.
    #[serde(with = "utc_datetime::option")]
    pub last_login_at: Option<DateTime<Utc>>,
}

impl From<AccountModel> for OAuthAccountSchema {
    fn from(account: AccountModel) -> Self {
        Self {
            provider: account.provider,
            subject: account.subject,
            email: account.email,
            email_verified: account.email_verified,
            name: account.name,
            picture: account.picture,
            created_at: account.created_at,
            last_login_at: account.last_login_at,
        }
    }
}

/// `POST /auth/oauth/accounts/unlink`: the provider to detach.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct OAuthUnlinkSchema {
    /// Provider key, as the listing reported it.
    #[schema(min_length = 1)]
    pub provider: String,
}

/// `POST /auth/oauth/{provider}/token`: a provider access token a native
/// client obtained with the provider's own SDK.
///
/// The token travels in the body, never in the URL: it is a live
/// credential at the provider.
#[derive(Debug, Clone, PartialEq, Eq, crate::Schema)]
pub struct OAuthTokenLoginSchema {
    /// The provider's `OAuth2` access token.
    #[schema(min_length = 1)]
    pub access_token: String,
    /// Scheme of the `Authorization` header sent to the provider.
    #[schema(min_length = 1, default = "Bearer")]
    pub token_type: String,
}
