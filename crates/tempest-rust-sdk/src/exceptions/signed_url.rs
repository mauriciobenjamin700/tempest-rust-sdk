//! The 403 exceptions of a rejected signed URL.
//!
//! Both are `403`, not `401`: a signed URL is a capability, not a login, so
//! no credential the client could send would fix it, and a `401` would trip
//! the "session expired" interceptor of the frontend. The two codes stay
//! distinct so the client can tell "ask for a fresh URL" (expired) from
//! "this link was tampered with" (invalid).

use crate::exceptions::ForbiddenException;

/// 403: the signed URL is missing its parameters or fails the MAC.
///
/// Covers every way the signature can be wrong (absent or malformed
/// `expires`/`signature`, a tampered path or `expires`, another purpose or
/// secret), deliberately without telling them apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ForbiddenException,
    code = "SIGNED_URL_INVALID",
    message = "Invalid signed URL",
    summary = "Raised when a signed URL is missing its parameters or fails the MAC."
)]
pub struct InvalidSignedUrlException;

/// 403: an authentic signed URL is past its `expires` instant.
///
/// Only raised after the signature verified, so a forged `expires` is
/// [`InvalidSignedUrlException`], never this one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, crate::AppException)]
#[app_exception(
    parent = ForbiddenException,
    code = "SIGNED_URL_EXPIRED",
    message = "Signed URL has expired",
    summary = "Raised when an authentic signed URL is past its ``expires`` instant."
)]
pub struct ExpiredSignedUrlException;
