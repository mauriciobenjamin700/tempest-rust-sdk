//! Apify: synchronous actor runs, and Instagram profiles and posts on top
//! of them.
//!
//! Port of `tempest_fastapi_sdk.integrations.scraping.apify`, behind the
//! `http` feature:
//!
//! - [`ApifyClient`] runs any actor and answers its dataset items. The token
//!   goes in the `Authorization` header, never in the URL, and every failure
//!   is an [`ApifyError`], never an empty list.
//! - [`InstagramApifyScraper`] runs the Instagram actors through any
//!   [`ApifyClientProtocol`] and answers typed schemas.
//! - [`extract_instagram_username`] and [`instagram_profile_url`] normalize
//!   handles and URLs with no I/O.

mod client;
mod instagram;

pub use client::{
    APIFY_BASE_URL, ApifyClient, ApifyClientProtocol, ApifyError, ApifyFuture,
    ApifyHttpClientOptions, ApifyItem, apify_http_client, normalize_actor_id,
};
pub use instagram::{
    DEFAULT_INSTAGRAM_POST_ACTOR_ID, DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID, INSTAGRAM_RESERVED_PATHS,
    InstagramApifyScraper, InstagramApifyScraperOptions, InstagramPostSchema,
    InstagramProfileSchema, ScrapeProfilePostsOptions, extract_instagram_username,
    instagram_profile_url,
};
