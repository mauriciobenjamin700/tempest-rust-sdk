//! Column limits and the truncation marker of app error reports: the port
//! of `tempest_fastapi_sdk.app_errors.constants`.
//!
//! Each value is a decision about what a crashed client can still deliver,
//! not an arbitrary size.

/// Maximum persisted length of an error code, in characters.
///
/// Codes are short, stable identifiers (`AUTH_TOKEN_EXPIRED`,
/// `PLAN_ACTIVATION_FAILED`): 120 characters cover any namespace an app may
/// use and still leave the column indexable.
pub const APP_ERROR_CODE_MAX_LENGTH: usize = 120;

/// Maximum persisted length of an error message, in characters.
///
/// Generous enough to hold a mobile stack trace, which is what makes the
/// report useful, and small enough that a client stuck in an error loop
/// cannot fill the table with a single row.
pub const APP_ERROR_MESSAGE_MAX_LENGTH: usize = 4000;

/// Maximum length of the descriptive device fields, in characters.
///
/// Covers `os_version`, `app_version`, `device_model` and `device_id`:
/// identifiers emitted by the operating system or by the build, not free
/// text.
pub const APP_ERROR_TEXT_FIELD_MAX_LENGTH: usize = 200;

/// Device fields subject to [`APP_ERROR_TEXT_FIELD_MAX_LENGTH`].
///
/// Listed rather than derived from the schema because the set encodes a
/// sanitization rule: `code` and `message` have limits of their own.
pub const APP_ERROR_DEVICE_TEXT_FIELDS: [&str; 4] =
    ["os_version", "app_version", "device_model", "device_id"];

/// Mark appended to a value cut for exceeding its column limit.
///
/// **A truncated report beats a lost report**: a payload above the limit
/// does not become a `422`, because the sender is an app that has just
/// crashed and cannot handle the refusal. The suffix tells whoever reads
/// the listing that content is missing. It stays in PT-BR, as in Python:
/// it is stored data the team reads, not documentation.
pub const APP_ERROR_TRUNCATION_SUFFIX: &str = "…[truncado]";
