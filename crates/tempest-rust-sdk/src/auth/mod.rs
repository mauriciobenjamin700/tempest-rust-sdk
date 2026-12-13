//! Password hashing, the password policy, signed JWTs, the token-type
//! vocabulary, opaque tokens hashed at rest, the user guards, with the `mfa`
//! feature TOTP and, with the `api` feature, the bearer, user, role and
//! permission extractors.
//!
//! Port of `tempest_fastapi_sdk.utils.password`,
//! `tempest_fastapi_sdk.utils.jwt`, `tempest_fastapi_sdk.utils.token_types`,
//! `tempest_fastapi_sdk.utils.opaque_token`, `tempest_fastapi_sdk.utils.totp`,
//! `tempest_fastapi_sdk.auth.guards` and the JWT dependencies of
//! `tempest_fastapi_sdk.api.dependencies.auth`, behind the `auth` feature,
//! as the Python `[auth]` extra.

#[cfg(all(feature = "api", feature = "db", feature = "settings"))]
mod account_schemas;
#[cfg(feature = "api")]
mod bearer;
#[cfg(all(feature = "api", feature = "db", feature = "settings"))]
pub mod exceptions;
#[cfg(feature = "firebase")]
pub mod firebase;
#[cfg(feature = "firebase")]
mod firebase_jwt;
#[cfg(feature = "firebase")]
mod firebase_revocation;
#[cfg(feature = "api")]
pub mod form_csrf;
#[cfg(feature = "firebase")]
pub(crate) mod google_account;
mod guards;
#[cfg(all(feature = "api", feature = "http"))]
pub mod introspection;
mod jwt;
#[cfg(all(feature = "api", feature = "db", feature = "settings"))]
pub mod locale;
#[cfg(all(feature = "api", feature = "db", feature = "settings"))]
pub mod login_flow;
mod opaque_token;
#[cfg(all(
    feature = "api",
    feature = "db",
    feature = "settings",
    feature = "email"
))]
mod page_support;
#[cfg(all(feature = "sessions", feature = "email", feature = "db"))]
pub mod pages;
mod password;
#[cfg(feature = "api")]
mod roles;
#[cfg(all(feature = "api", feature = "db", feature = "settings"))]
pub mod router;
#[cfg(all(feature = "api", feature = "db", feature = "settings"))]
pub mod schemas;
#[cfg(all(feature = "api", feature = "db", feature = "settings"))]
pub mod service;
#[cfg(feature = "api")]
pub mod token_delivery;
mod token_types;
#[cfg(feature = "mfa")]
mod totp;
#[cfg(feature = "api")]
mod user;
#[cfg(all(
    feature = "webauthn",
    feature = "api",
    feature = "db",
    feature = "settings"
))]
pub mod webauthn;

#[cfg(feature = "api")]
pub use bearer::{
    BearerToken, BearerTokenAuth, BearerTokenOptions, MfaRequiredAuth, MfaRequiredOptions, MfaToken,
};
pub use guards::{
    FlagGuard, GuardException, GuardOptions, make_flag_guard, make_value_guard, require_active,
    require_admin, require_authenticated,
};
pub use jwt::{JwtAlgorithm, JwtOptions, JwtUtils, TokenError, UnsupportedAlgorithmError};
pub use opaque_token::{
    DEFAULT_OPAQUE_TOKEN_BYTES, generate_opaque_token, hash_opaque_token, verify_opaque_token,
};
pub use password::{
    BCRYPT_MAX_BYTES, DEFAULT_GENERATED_PASSWORD_LENGTH, PasswordPolicy, PasswordPolicyViolation,
    PasswordUtils, PasswordViolationCode, UnsatisfiablePolicyError, check_password_policy,
    generate_password,
};
#[cfg(feature = "api")]
pub use roles::{
    PermissionAuth, PermissionOptions, PermissionToken, RoleAuth, RoleOptions, RoleToken,
};
pub use token_types::{
    ACCESS_TOKEN_TYPE, ACT_CLAIM, AMR_CLAIM, AMR_EMAIL_LINK, AMR_EXTERNAL, AMR_HARDWARE_KEY,
    AMR_OTP, AMR_PASSWORD, DEFAULT_LEGACY_TYPE_CLAIMS, MFA_AMR, MFA_AMR_METHODS, MFA_TOKEN_TYPE,
    PASSWORD_AMR, REFRESH_TOKEN_TYPE, STREAM_TOKEN_TYPE, TokenTypeOptions, token_actor, token_amr,
    token_type_allowed,
};
#[cfg(feature = "mfa")]
pub use totp::{
    TOTP_DIGITS, TOTP_INTERVAL, TOTP_SECRET_LENGTH, TotpError, TotpHelper, TotpVerifyOptions,
};
#[cfg(feature = "api")]
pub use user::{JwtUser, JwtUserAuth, JwtUserOptions, UserLoader};
