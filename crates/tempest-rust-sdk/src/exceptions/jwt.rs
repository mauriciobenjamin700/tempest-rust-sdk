//! The 401 exceptions of a rejected JWT.

use crate::exceptions::UnauthorizedException;

/// 401: the token fails its signature or a claim check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "INVALID_TOKEN",
    message = "Invalid token",
    summary = "Raised when a JWT fails signature or claim validation."
)]
pub struct InvalidTokenException;

/// 401: the token's `exp` is in the past.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = UnauthorizedException,
    code = "TOKEN_EXPIRED",
    message = "Token expired",
    summary = "Raised when a JWT's ``exp`` claim is in the past."
)]
pub struct ExpiredTokenException;
