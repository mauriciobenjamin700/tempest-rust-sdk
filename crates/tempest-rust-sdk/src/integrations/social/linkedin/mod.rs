//! LinkedIn: OAuth 2.0, and posts and images through the versioned REST
//! APIs.
//!
//! Port of `tempest_fastapi_sdk.integrations.social.linkedin`, behind the
//! `http` feature:
//!
//! - [`LinkedInOAuthClient`] builds the consent URL, exchanges the code and
//!   reads the member, whose [`person_urn`](LinkedInUserInfoSchema::person_urn)
//!   is the author of a personal post.
//! - [`linkedin_http_client`] sets the headers those APIs require, and
//!   [`LinkedInClient`] publishes, uploads images and deletes.
//! - Every refusal is a [`LinkedInError`], whose variants tell an expired
//!   token, a missing scope and the rate limit apart.
//!
//! To *log in* with LinkedIn, use the social login of the `auth` feature;
//! this module is about publishing with the member's token.

mod client;
mod environment;
mod errors;
mod oauth;
mod schemas;

pub use client::{
    LinkedInClient, LinkedInClientOptions, LinkedInPostContent, PublishPostOptions,
    UploadImageOptions,
};
pub use environment::{
    LINKEDIN_API_VERSION, LINKEDIN_AUTH_URL, LINKEDIN_BASE_URL, LINKEDIN_ORGANIZATION_SCOPES,
    LINKEDIN_PERSONAL_SCOPES, LINKEDIN_RESTLI_ID_HEADER, LINKEDIN_RESTLI_PROTOCOL_HEADER,
    LINKEDIN_RESTLI_PROTOCOL_VERSION, LINKEDIN_TOKEN_URL, LINKEDIN_USERINFO_PATH,
    LINKEDIN_VERSION_HEADER, LinkedInHttpClientOptions, linkedin_http_client,
    validate_linkedin_api_version,
};
pub use errors::LinkedInError;
pub use oauth::{AuthorizationUrlOptions, LinkedInOAuthClient, LinkedInOAuthClientOptions};
pub use schemas::{
    LinkedInArticleContentSchema, LinkedInFeedDistributionEnum, LinkedInLifecycleStateEnum,
    LinkedInLocale, LinkedInMediaUploadSchema, LinkedInPostCreateSchema, LinkedInPostResultSchema,
    LinkedInTokenSchema, LinkedInUserInfoSchema, LinkedInVisibilityEnum,
};
