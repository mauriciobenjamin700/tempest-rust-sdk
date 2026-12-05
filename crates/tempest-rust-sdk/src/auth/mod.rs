//! Password hashing, the password policy and signed JWTs.
//!
//! Port of `tempest_fastapi_sdk.utils.password` and
//! `tempest_fastapi_sdk.utils.jwt`, behind the `auth` feature, as the
//! Python `[auth]` extra.

mod jwt;
mod password;

pub use jwt::{JwtAlgorithm, JwtOptions, JwtUtils, TokenError, UnsupportedAlgorithmError};
pub use password::{
    BCRYPT_MAX_BYTES, DEFAULT_GENERATED_PASSWORD_LENGTH, PasswordPolicy, PasswordPolicyViolation,
    PasswordUtils, PasswordViolationCode, UnsatisfiablePolicyError, check_password_policy,
    generate_password,
};
