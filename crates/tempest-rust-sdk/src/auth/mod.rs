//! Password hashing, the password policy, signed JWTs, the token-type
//! vocabulary, opaque tokens hashed at rest, with the `mfa` feature TOTP
//! and, with the `api` feature, the bearer-token extractors.
//!
//! Port of `tempest_fastapi_sdk.utils.password`,
//! `tempest_fastapi_sdk.utils.jwt`, `tempest_fastapi_sdk.utils.token_types`,
//! `tempest_fastapi_sdk.utils.opaque_token`, `tempest_fastapi_sdk.utils.totp`
//! and the bearer/MFA dependencies of
//! `tempest_fastapi_sdk.api.dependencies.auth`, behind the `auth` feature,
//! as the Python `[auth]` extra.

#[cfg(feature = "api")]
mod bearer;
mod jwt;
mod opaque_token;
mod password;
mod token_types;
#[cfg(feature = "mfa")]
mod totp;

#[cfg(feature = "api")]
pub use bearer::{
    BearerToken, BearerTokenAuth, BearerTokenOptions, MfaRequiredAuth, MfaRequiredOptions, MfaToken,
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
pub use token_types::{
    ACCESS_TOKEN_TYPE, ACT_CLAIM, AMR_CLAIM, AMR_EMAIL_LINK, AMR_EXTERNAL, AMR_HARDWARE_KEY,
    AMR_OTP, AMR_PASSWORD, MFA_AMR, MFA_AMR_METHODS, MFA_TOKEN_TYPE, PASSWORD_AMR,
    REFRESH_TOKEN_TYPE, STREAM_TOKEN_TYPE, TokenTypeOptions, token_actor, token_amr,
    token_type_allowed,
};
#[cfg(feature = "mfa")]
pub use totp::{
    TOTP_DIGITS, TOTP_INTERVAL, TOTP_SECRET_LENGTH, TotpError, TotpHelper, TotpVerifyOptions,
};
