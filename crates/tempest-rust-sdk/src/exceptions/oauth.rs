//! Social-login refusals, one identifiable `code` each: the port of
//! `tempest_fastapi_sdk.exceptions.oauth`.
//!
//! "Sign in with your password and link the provider" and "this provider
//! never verified your address" are the same `409` to a status code but
//! opposite instructions to a person, so each refusal has its own code. The
//! fields of each struct are its `details`, in the Python order; an `Option`
//! left `None` is not sent.
//!
//! Not to be confused with `OAuthError` (the `api::oauth` transport
//! failure, `502`): these are the flow's own decisions about an exchange
//! that succeeded.

use crate::exceptions::{
    ConflictException, ForbiddenException, NotFoundException, UnauthorizedException,
    ValidationException,
};

/// 404: `{provider}` names no registered client.
///
/// The provider key is part of the path, so an unregistered one is an
/// unknown route rather than a bad request.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = NotFoundException,
    code = "OAUTH_PROVIDER_NOT_CONFIGURED",
    message = "Unknown OAuth provider",
    summary = "Raised when `{provider}` names no registered client."
)]
pub struct OAuthProviderNotConfiguredException {
    /// The `{provider}` path segment.
    pub provider: String,
    /// The registered keys, sorted.
    pub known: Vec<String>,
}

/// 401: the provider returned `error=` instead of a code.
///
/// Almost always the user declining the consent screen.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "OAUTH_PROVIDER_DENIED",
    message = "The provider did not authorize the login",
    summary = "Raised when the provider returned `error=` instead of a code."
)]
pub struct OAuthProviderDeniedException {
    /// The provider key.
    pub provider: String,
    /// The `error` the provider sent.
    pub error: String,
}

/// 401: the callback's `state` does not match the state cookie.
///
/// Either the login was not started by this browser (a forged callback) or
/// the cookie expired mid-consent: restart the flow.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "OAUTH_STATE_MISMATCH",
    message = "OAuth state mismatch — the callback was not started by this browser",
    summary = "Raised when the callback's `state` does not match the cookie."
)]
pub struct OAuthStateMismatchException {
    /// The provider key.
    pub provider: String,
}

/// 422: the callback carried neither a `code` nor an `error`.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ValidationException,
    code = "OAUTH_CODE_MISSING",
    message = "The callback carried no authorization code",
    summary = "Raised when the callback carried neither a `code` nor an `error`."
)]
pub struct OAuthCodeMissingException {
    /// The provider key.
    pub provider: String,
}

/// 422: the provider returned no e-mail address.
///
/// The user column is `NOT NULL UNIQUE`; inventing an address would create
/// an account nobody can recover.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ValidationException,
    code = "OAUTH_EMAIL_MISSING",
    message = "The identity provider returned no email address",
    summary = "Raised when the provider returned no email address."
)]
pub struct OAuthEmailMissingException {
    /// The provider key.
    pub provider: String,
}

/// 409: the e-mail already belongs to another local account.
///
/// There is a next step: sign in with the password and link the provider
/// from the account settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ConflictException,
    code = "OAUTH_EMAIL_TAKEN",
    message = "Email already registered — sign in and link the provider from your account settings",
    summary = "Raised when the email already belongs to another local account."
)]
pub struct OAuthEmailTakenException {
    /// The normalized address.
    pub email: String,
    /// The provider key.
    pub provider: String,
}

/// 409: the provider did not state it verified the address.
///
/// Distinct from [`OAuthEmailTakenException`] on purpose: nothing the user
/// can do clears it.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ConflictException,
    code = "OAUTH_EMAIL_UNVERIFIED",
    message = "The identity provider did not verify this email",
    summary = "Raised when linking by email was allowed but the provider did not verify it."
)]
pub struct OAuthEmailUnverifiedException {
    /// The normalized address.
    pub email: String,
    /// The provider key.
    pub provider: String,
}

/// 403: the identity is new and account creation is off.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ForbiddenException,
    code = "OAUTH_REGISTRATION_DISABLED",
    message = "This account does not exist and self-service registration is disabled",
    summary = "Raised when the identity is new and account creation is off."
)]
pub struct OAuthRegistrationDisabledException {
    /// The provider key.
    pub provider: String,
}

/// 401: the identity resolves to a deactivated account.
///
/// A deactivated account is not revived by arriving through the provider
/// instead of the login form. `user_id` when a link matched; `email` and
/// `provider` when the e-mail did.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "OAUTH_ACCOUNT_INACTIVE",
    message = "Account is not active",
    summary = "Raised when the identity resolves to a deactivated account."
)]
pub struct OAuthAccountInactiveException {
    /// The user behind the matched link.
    pub user_id: Option<String>,
    /// The address that matched.
    pub email: Option<String>,
    /// The provider key, with `email`.
    pub provider: Option<String>,
}

/// 404: unlinking a provider the caller never linked.
///
/// The lookup is scoped to the caller, so somebody else's link answers the
/// same: the route is not an oracle for other accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = NotFoundException,
    code = "OAUTH_ACCOUNT_NOT_LINKED",
    message = "Provider is not linked to this account",
    summary = "Raised when unlinking a provider the caller never linked."
)]
pub struct OAuthAccountNotLinkedException {
    /// The provider key asked for.
    pub provider: String,
}

/// 401: the provider refused the token the client presented.
///
/// Only the token-in-hand route reaches it: expired, revoked or invented,
/// the provider said no.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "OAUTH_TOKEN_REJECTED",
    message = "The identity provider rejected the presented token",
    summary = "Raised when the provider refuses the token the client presented."
)]
pub struct OAuthTokenRejectedException {
    /// The provider key.
    pub provider: String,
    /// The provider's HTTP status, when it answered with an error.
    pub status: Option<u16>,
    /// Why it was refused (`inactive`), when known.
    pub reason: Option<String>,
}

/// 401: the presented token was issued to a different application.
///
/// The attack the token-in-hand route exists to survive: a userinfo
/// endpoint says whose token it is, never who it was minted for.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "OAUTH_TOKEN_AUDIENCE_MISMATCH",
    message = "The presented token was issued to a different application",
    summary = "Raised when the presented token was issued to a different app.",
    details_example = r#"{"provider": "google"}"#
)]
pub struct OAuthTokenAudienceMismatchException {
    /// The provider key.
    pub provider: String,
}

/// 501: the registered client cannot check a token's audience.
///
/// A wiring fault: give the client a tokeninfo or introspection endpoint
/// (or the ids to compare against) before opening the token-in-hand route.
#[derive(Debug, Clone, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    status = 501,
    code = "OAUTH_AUDIENCE_UNVERIFIABLE",
    message = "This provider cannot verify who the token was issued to",
    summary = "Raised when the registered client cannot check a token's audience.",
    details_example = r#"{"provider": "github"}"#
)]
pub struct OAuthAudienceUnverifiableException {
    /// The provider key.
    pub provider: String,
    /// `no client id` when the client has no id to compare against.
    pub reason: Option<String>,
}
