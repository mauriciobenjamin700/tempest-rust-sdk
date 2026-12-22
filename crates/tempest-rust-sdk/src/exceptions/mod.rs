//! Application exceptions and the error envelope.
//!
//! Port of `tempest_fastapi_sdk.exceptions`. Every exception answers the
//! same envelope as the Python SDK, so a client cannot tell the two
//! backends apart:
//!
//! ```json
//! {"detail":"Resource not found","code":"NOT_FOUND","details":{}}
//! ```
//!
//! Declare a domain exception with the derive; `code` is required:
//!
//! ```
//! use tempest_rust_sdk::{AppError, AppException, ConflictException};
//!
//! #[derive(Debug, AppException)]
//! #[app_exception(parent = ConflictException, code = "CATEGORY_IN_USE")]
//! struct CategoryInUseException {
//!     category_id: String,
//! }
//!
//! let error: AppError = CategoryInUseException { category_id: "7".to_owned() }.into();
//! assert_eq!(error.status_code, 409);
//! assert_eq!(
//!     error.envelope(),
//!     r#"{"detail":"Resource conflict","code":"CATEGORY_IN_USE","details":{"category_id":"7"}}"#,
//! );
//! ```
//!
//! An exception without its own `code` does not compile. The Python SDK
//! only warns (`InheritedErrorCodeWarning`) and ships the generic code:
//!
//! ```compile_fail
//! use tempest_rust_sdk::{AppException, ConflictException};
//!
//! #[derive(Debug, AppException)]
//! #[app_exception(parent = ConflictException)]
//! struct CategoryInUseException;
//! ```

mod apify;
mod base;
mod eventsourcing;
mod http;
mod i18n;
mod integration;
mod jwt;
mod linkedin;
mod oauth;
mod payment;
mod signed_url;
mod spreadsheet;
mod storage;
mod too_many_requests;
mod tus;
mod validation;
mod wallet;

pub use apify::ApifyRequestException;
#[cfg(feature = "api")]
pub(crate) use base::missing_extension;
pub use base::{AppError, AppException, Details, MessageParams};
pub use eventsourcing::{ExpectedVersionLabel, WrongExpectedVersionException};
pub use http::{
    ConflictException, ForbiddenException, MISSING_TOKEN_MESSAGE, MfaRequiredException,
    NotFoundException, UnauthorizedException, ValidationException,
};
pub use i18n::{
    DEFAULT_LOCALE, MessageCatalog, NegotiateOptions, VALIDATION_KEY_PREFIX,
    default_message_catalog, parse_accept_language,
};
pub use integration::{
    EmailDeliveryException, GmapsScraperJobError, GoogleDriveException,
    GoogleDriveFolderNotFoundException, GooglePlacesException, IntegrationDisabledException,
    ZapSendFailedException,
};
pub use jwt::{ExpiredTokenException, InvalidTokenException};
pub use linkedin::{
    LinkedInApiException, LinkedInForbiddenException, LinkedInRateLimitException,
    LinkedInUnauthorizedException,
};
pub use oauth::{
    OAuthAccountInactiveException, OAuthAccountNotLinkedException,
    OAuthAudienceUnverifiableException, OAuthCodeMissingException, OAuthEmailMissingException,
    OAuthEmailTakenException, OAuthEmailUnverifiedException, OAuthProviderDeniedException,
    OAuthProviderNotConfiguredException, OAuthRegistrationDisabledException,
    OAuthStateMismatchException, OAuthTokenAudienceMismatchException, OAuthTokenRejectedException,
};
pub use payment::{PixRefundExceedsBalanceException, PixRefundReferenceConflictException};
pub use signed_url::{ExpiredSignedUrlException, InvalidSignedUrlException};
pub use spreadsheet::{
    GoogleSheetAccessError, GoogleSheetRowError, InvalidSpreadsheetError, SheetNotFoundError,
    SpreadsheetRowError, SpreadsheetTooLargeError,
};
pub use storage::{
    FileTooLargeException, FileTooSmallException, InvalidFileTypeException,
    PresignedUrlUnsupportedException, StorageException, StorageIntegrityException,
    StorageObjectNotFoundException, StorageUnavailableException, UploadTooLargeException,
};
pub use tempest_rust_sdk_macros::AppException;
pub use too_many_requests::TooManyRequestsException;
pub use tus::{
    TusBodyTimeoutException, TusChunkTooSmallException, TusContentTypeException,
    TusIdempotencyKeyReusedException, TusInvalidHeaderException, TusOffsetMismatchException,
    TusQuotaExceededException, TusUploadCompletedException, TusUploadExpiredException,
    TusUploadLockedException, TusUploadNotFoundException, TusUploadTooLargeException,
    TusVersionException,
};
pub use validation::{
    InvalidFilterValueException, OrderByNotAllowedException, PageSizeTooLargeException,
    PushEndpointNotPublicException, UnknownFilterKeyException, VALUE_RENDER_CAP,
};
pub use wallet::{
    InsufficientBalanceException, ManualPayoutNotFoundException, ManualPayoutNotPendingException,
    ManualPayoutReceiptMissingException, PayoutRejectedException, PayoutUncertainException,
};
