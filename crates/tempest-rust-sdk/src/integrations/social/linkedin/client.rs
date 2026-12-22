//! The Posts and Images API client: the port of `linkedin/client.py`.

use axum::body::Bytes;
use serde_json::{Value, json};

use super::environment::LINKEDIN_RESTLI_ID_HEADER;
use super::errors::{LinkedInError, api_error, checked, ensure_enabled, invalid};
use super::schemas::{
    LinkedInArticleContentSchema, LinkedInFeedDistributionEnum, LinkedInLifecycleStateEnum,
    LinkedInMediaUploadSchema, LinkedInPostCreateSchema, LinkedInPostResultSchema,
    LinkedInVisibilityEnum, validate_author_urn, validate_post_urn,
};
use crate::http_client::{HttpClient, HttpResponse, RequestBody, RequestContent, RequestOptions};
use crate::python::{quote, strip};
use crate::schemas::input::{Schema, parse_input};

/// The keyword arguments of [`LinkedInClient::new`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkedInClientOptions {
    /// `LINKEDIN_ENABLED`: when `false`, every call answers
    /// [`LinkedInError::Disabled`].
    pub enabled: bool,
}

impl Default for LinkedInClientOptions {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// What a post carries besides its text. LinkedIn takes one kind per post,
/// so Python's refusals of `article` with `media_urn`, and of `alt_text`
/// without an image, do not compile here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkedInPostContent {
    /// A link card.
    Article(LinkedInArticleContentSchema),
    /// An uploaded image.
    Media {
        /// What [`LinkedInClient::upload_image`] answered.
        media_urn: String,
        /// Alternative text of the image.
        alt_text: Option<String>,
    },
}

/// The keyword arguments of [`LinkedInClient::publish_post`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishPostOptions {
    /// Who sees the post.
    pub visibility: LinkedInVisibilityEnum,
    /// Where it is distributed.
    pub distribution: LinkedInFeedDistributionEnum,
    /// Published or draft.
    pub lifecycle_state: LinkedInLifecycleStateEnum,
    /// A link card or an image; `None` posts only the text.
    pub content: Option<LinkedInPostContent>,
}

impl Default for PublishPostOptions {
    fn default() -> Self {
        Self {
            visibility: LinkedInVisibilityEnum::Public,
            distribution: LinkedInFeedDistributionEnum::MainFeed,
            lifecycle_state: LinkedInLifecycleStateEnum::Published,
            content: None,
        }
    }
}

/// The keyword arguments of [`LinkedInClient::upload_image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadImageOptions {
    /// MIME type of the bytes.
    pub content_type: String,
}

impl Default for UploadImageOptions {
    fn default() -> Self {
        Self {
            content_type: "image/jpeg".to_owned(),
        }
    }
}

/// Publishes posts and images on LinkedIn: Python's `LinkedInClient`.
///
/// ```no_run
/// use tempest_rust_sdk::integrations::social::linkedin::{
///     LinkedInClient, LinkedInClientOptions, LinkedInHttpClientOptions, PublishPostOptions,
///     linkedin_http_client,
/// };
///
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// let http = linkedin_http_client("access-token", LinkedInHttpClientOptions::default())?;
/// let client = LinkedInClient::new(http, LinkedInClientOptions::default());
/// let post = client
///     .publish_post("urn:li:person:abc123", "Hello", PublishPostOptions::default())
///     .await?;
/// client.delete_post(&post.post_urn).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct LinkedInClient {
    http: HttpClient,
    enabled: bool,
}

impl LinkedInClient {
    /// Wrap a client built by
    /// [`linkedin_http_client`](super::linkedin_http_client).
    #[must_use]
    pub const fn new(http: HttpClient, options: LinkedInClientOptions) -> Self {
        Self {
            http,
            enabled: options.enabled,
        }
    }

    /// `POST /rest/posts`: publish `commentary`, with an optional link card
    /// or image, as `author_urn` (`urn:li:person:<id>` or
    /// `urn:li:organization:<id>`).
    ///
    /// # Errors
    ///
    /// [`LinkedInError::Disabled`] when the integration is off;
    /// [`LinkedInError::Invalid`] when a URN is malformed or the post has
    /// neither text nor content, before anything is sent; the other variants
    /// when LinkedIn refuses the call, cannot be reached, or answers without
    /// the post's URN.
    pub async fn publish_post(
        &self,
        author_urn: &str,
        commentary: &str,
        options: PublishPostOptions,
    ) -> Result<LinkedInPostResultSchema, LinkedInError> {
        ensure_enabled(self.enabled)?;
        let (article, media_urn, alt_text): (
            Option<LinkedInArticleContentSchema>,
            Option<String>,
            Option<String>,
        ) = match options.content {
            Some(LinkedInPostContent::Article(article)) => (Some(article), None, None),
            Some(LinkedInPostContent::Media {
                media_urn,
                alt_text,
            }) => (None, Some(media_urn), alt_text),
            None => (None, None, None),
        };
        let post: LinkedInPostCreateSchema =
            LinkedInPostCreateSchema::model_validate(&json!(LinkedInPostCreateSchema {
                author_urn: author_urn.to_owned(),
                commentary: commentary.to_owned(),
                visibility: options.visibility,
                distribution: options.distribution,
                lifecycle_state: options.lifecycle_state,
                article,
                media_urn,
                alt_text,
            }))?;
        let response: HttpResponse = self
            .http
            .post(
                "/rest/posts",
                RequestOptions {
                    body: Some(RequestBody::Json(Value::Object(post.to_linkedin_payload()))),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|_| api_error(None, "network_error", "Could not reach LinkedIn Posts API"))?;
        let response: HttpResponse = checked(response)?;
        let post_urn: String = response
            .headers
            .get(LINKEDIN_RESTLI_ID_HEADER)
            .map(|urn| strip(&String::from_utf8_lossy(urn.as_bytes())).to_owned())
            .filter(|urn| !urn.is_empty())
            .ok_or_else(|| {
                api_error(
                    Some(response.status),
                    "missing_post_id",
                    "LinkedIn created the post without an x-restli-id header",
                )
            })?;
        Ok(LinkedInPostResultSchema {
            post_urn,
            author_urn: post.author_urn,
            visibility: post.visibility,
            lifecycle_state: post.lifecycle_state,
        })
    }

    /// Upload an image and answer its URN, for
    /// [`LinkedInPostContent::Media`].
    ///
    /// Two calls: `POST /rest/images?action=initializeUpload`, then the
    /// bytes in a `PUT` to the URL it answers. `owner_urn` must be the author
    /// of the post.
    ///
    /// # Errors
    ///
    /// [`LinkedInError::Disabled`] when the integration is off;
    /// [`LinkedInError::Invalid`] when the URN is malformed, `data` is empty
    /// or the MIME type is blank, before anything is sent; the other
    /// variants when either call is refused or fails.
    pub async fn upload_image(
        &self,
        owner_urn: &str,
        data: impl Into<Bytes>,
        options: UploadImageOptions,
    ) -> Result<String, LinkedInError> {
        ensure_enabled(self.enabled)?;
        let owner: String = validate_author_urn(owner_urn).map_err(LinkedInError::Invalid)?;
        let data: Bytes = data.into();
        if data.is_empty() {
            return Err(invalid("LinkedIn image upload data must be non-empty"));
        }
        let content_type: &str = strip(&options.content_type);
        if content_type.is_empty() {
            return Err(invalid("LinkedIn image content_type must be non-empty"));
        }
        let upload: LinkedInMediaUploadSchema = self.initialize_upload(&owner).await?;
        let response: HttpResponse = self
            .http
            .put(
                &upload.upload_url,
                RequestOptions {
                    body: Some(RequestBody::Content(RequestContent::Bytes(data))),
                    headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|_| {
                api_error(
                    None,
                    "network_error",
                    "Could not upload image binary to LinkedIn uploadUrl",
                )
            })?;
        checked(response)?;
        Ok(upload.image_urn)
    }

    /// Ask LinkedIn where to upload an image of `owner`.
    async fn initialize_upload(
        &self,
        owner: &str,
    ) -> Result<LinkedInMediaUploadSchema, LinkedInError> {
        let response: HttpResponse = self
            .http
            .post(
                "/rest/images",
                RequestOptions {
                    params: Some(vec![("action".to_owned(), "initializeUpload".to_owned())]),
                    body: Some(RequestBody::Json(
                        json!({"initializeUploadRequest": {"owner": owner}}),
                    )),
                    ..RequestOptions::default()
                },
            )
            .await
            .map_err(|_| api_error(None, "network_error", "Could not reach LinkedIn Images API"))?;
        let response: HttpResponse = checked(response)?;
        let unreadable =
            |message: &str| api_error(Some(response.status), "invalid_response", message);
        let body: Value = response
            .json()
            .map_err(|_| unreadable("LinkedIn initializeUpload returned invalid JSON"))?;
        let value: &Value = body
            .get("value")
            .filter(|value| value.is_object())
            .ok_or_else(|| {
                unreadable("LinkedIn initializeUpload payload missing 'value' object")
            })?;
        parse_input(value, &[])
            .map_err(|_| unreadable("LinkedIn initializeUpload payload missing uploadUrl or image"))
    }

    /// `DELETE /rest/posts/{post_urn}`, the URN percent-encoded.
    ///
    /// # Errors
    ///
    /// [`LinkedInError::Disabled`] when the integration is off;
    /// [`LinkedInError::Invalid`] when the URN is malformed, before anything
    /// is sent; the other variants when LinkedIn refuses the call or cannot
    /// be reached.
    pub async fn delete_post(&self, post_urn: &str) -> Result<(), LinkedInError> {
        ensure_enabled(self.enabled)?;
        let post_urn: String = validate_post_urn(post_urn).map_err(LinkedInError::Invalid)?;
        let response: HttpResponse = self
            .http
            .delete(
                &format!("/rest/posts/{}", quote(&post_urn, b"")),
                RequestOptions::default(),
            )
            .await
            .map_err(|_| api_error(None, "network_error", "Could not reach LinkedIn Posts API"))?;
        checked(response)?;
        Ok(())
    }
}
