//! The enums and schemas of LinkedIn's OAuth and Posts APIs: the port of
//! `linkedin/schemas.py`.

use std::fmt;

use indexmap::IndexMap;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::locations::str_enum;
use crate::python::{is_python_whitespace, repr_str, strip};
use crate::schemas::constraints::validation_result;
use crate::schemas::input::{FromInput, InputErrors, enum_member};
use crate::schemas::{Loc, Validate, ValidateError, ValidationErrorItem};

/// The kind and the id of `urn:li:<kind>:<id>`, both well formed.
fn urn_parts(urn: &str) -> Option<(&str, &str)> {
    let (kind, id): (&str, &str) = urn.strip_prefix("urn:li:")?.split_once(':')?;
    let valid: bool = kind.starts_with(|first: char| first.is_ascii_alphabetic())
        && kind.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && !id.is_empty()
        && !id.contains(|character: char| {
            is_python_whitespace(character) || matches!(character, '/' | '?' | '#')
        })
        && !urn.contains("..");
    valid.then_some((kind, id))
}

/// `value` stripped, when it is a URN of one of `kinds` (any kind when
/// empty).
fn checked_urn(value: &str, kinds: &[&str], refusal: &str) -> Result<String, String> {
    let urn: &str = strip(value);
    match urn_parts(urn) {
        Some((kind, _)) if kinds.is_empty() || kinds.contains(&kind) => Ok(urn.to_owned()),
        _ => Err(refusal.replacen("{}", &repr_str(value), 1)),
    }
}

/// Python's `_validate_author_urn`.
pub(super) fn validate_author_urn(value: &str) -> Result<String, String> {
    checked_urn(
        value,
        &["person", "organization"],
        "invalid LinkedIn author URN {}: expected 'urn:li:person:<id>' or \
         'urn:li:organization:<id>'",
    )
}

/// Python's `_validate_post_urn`.
pub(super) fn validate_post_urn(value: &str) -> Result<String, String> {
    checked_urn(
        value,
        &[],
        "invalid LinkedIn post URN {}: expected 'urn:li:<type>:<id>'",
    )
}

/// Python's `_validate_image_urn`.
fn validate_image_urn(value: &str) -> Result<String, String> {
    checked_urn(
        value,
        &["image"],
        "invalid LinkedIn image URN {}: expected 'urn:li:image:<id>'",
    )
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature a `validate =` of the derive takes"
)]
fn author_urn(value: String) -> Result<String, String> {
    validate_author_urn(&value)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature a `validate =` of the derive takes"
)]
fn optional_image_urn(value: Option<String>) -> Result<Option<String>, String> {
    value.as_deref().map(validate_image_urn).transpose()
}

str_enum! {
    /// Who sees a post: `LinkedInVisibilityEnum`.
    LinkedInVisibilityEnum {
        /// Anyone, on or off LinkedIn.
        Public => "PUBLIC",
        /// Only the author's connections.
        Connections => "CONNECTIONS",
    }
}

str_enum! {
    /// Where a post is distributed: `LinkedInFeedDistributionEnum`.
    LinkedInFeedDistributionEnum {
        /// The main feed.
        MainFeed => "MAIN_FEED",
        /// No feed.
        None => "NONE",
    }
}

str_enum! {
    /// The state a post is created in: `LinkedInLifecycleStateEnum`.
    LinkedInLifecycleStateEnum {
        /// Published at once.
        Published => "PUBLISHED",
        /// Kept as a draft.
        Draft => "DRAFT",
    }
}

/// The link card of a post: `LinkedInArticleContentSchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct LinkedInArticleContentSchema {
    /// URL the card opens.
    #[schema(min_length = 1)]
    pub source: String,
    /// Headline of the card.
    #[schema(min_length = 1)]
    pub title: String,
    /// Summary under the headline.
    pub description: Option<String>,
    /// URN (`urn:li:image:...`) of an uploaded image.
    #[schema(validate = optional_image_urn)]
    pub thumbnail: Option<String>,
}

impl LinkedInArticleContentSchema {
    /// The `content.article` object of `POST /rest/posts`, without the
    /// absent keys.
    #[must_use]
    pub fn to_linkedin_payload(&self) -> Map<String, Value> {
        [
            ("source", Some(&self.source)),
            ("title", Some(&self.title)),
            ("description", self.description.as_ref()),
            ("thumbnail", self.thumbnail.as_ref()),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((key.to_owned(), json!(value?))))
        .collect()
    }
}

/// A post to create: `LinkedInPostCreateSchema`.
///
/// Parsed from input, the URNs must be well formed, `article` and
/// `media_urn` exclude each other, `alt_text` needs `media_urn`, and a post
/// with neither needs a `commentary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
#[schema(validate)]
pub struct LinkedInPostCreateSchema {
    /// Who posts: `urn:li:person:<id>` or `urn:li:organization:<id>`.
    #[schema(validate = author_urn)]
    pub author_urn: String,
    /// Text of the post.
    pub commentary: String,
    /// Who sees it.
    #[schema(default = LinkedInVisibilityEnum::Public)]
    pub visibility: LinkedInVisibilityEnum,
    /// Where it is distributed.
    #[schema(default = LinkedInFeedDistributionEnum::MainFeed)]
    pub distribution: LinkedInFeedDistributionEnum,
    /// Published or draft.
    #[schema(default = LinkedInLifecycleStateEnum::Published)]
    pub lifecycle_state: LinkedInLifecycleStateEnum,
    /// Link card.
    pub article: Option<LinkedInArticleContentSchema>,
    /// Image, by the URN of its upload.
    #[schema(validate = optional_image_urn)]
    pub media_urn: Option<String>,
    /// Alternative text of the image.
    pub alt_text: Option<String>,
}

impl Validate for LinkedInPostCreateSchema {
    fn validate(&self) -> Result<(), ValidateError> {
        let refusal: &str = if self.article.is_some() && self.media_urn.is_some() {
            "article and media_urn are mutually exclusive in LinkedIn Posts API"
        } else if self.alt_text.is_some() && self.media_urn.is_none() {
            "alt_text requires media_urn to be set"
        } else if self.commentary.is_empty() && self.article.is_none() && self.media_urn.is_none() {
            "commentary must be non-empty when neither article nor media_urn is set"
        } else {
            return Ok(());
        };
        validation_result(vec![ValidationErrorItem {
            error_type: "value_error".to_owned(),
            loc: Vec::new(),
            msg: format!("Value error, {refusal}"),
            input: json!(self),
            ctx: Some(Map::from_iter([("error".to_owned(), json!({}))])),
        }])
    }
}

impl LinkedInPostCreateSchema {
    /// The body of `POST /rest/posts`.
    #[must_use]
    pub fn to_linkedin_payload(&self) -> Map<String, Value> {
        let mut payload: Map<String, Value> = Map::from_iter([
            ("author".to_owned(), json!(self.author_urn)),
            ("commentary".to_owned(), json!(self.commentary)),
            ("visibility".to_owned(), json!(self.visibility)),
            (
                "distribution".to_owned(),
                json!({
                    "feedDistribution": self.distribution,
                    "targetEntities": [],
                    "thirdPartyDistributionChannels": [],
                }),
            ),
            ("lifecycleState".to_owned(), json!(self.lifecycle_state)),
            ("isReshareDisabledByAuthor".to_owned(), json!(false)),
        ]);
        let content: Option<Value> = match (&self.article, &self.media_urn, &self.alt_text) {
            (Some(article), _, _) => Some(json!({"article": article.to_linkedin_payload()})),
            (None, Some(id), Some(alt_text)) => {
                Some(json!({"media": {"id": id, "altText": alt_text}}))
            }
            (None, Some(id), None) => Some(json!({"media": {"id": id}})),
            (None, None, _) => None,
        };
        if let Some(content) = content {
            payload.insert("content".to_owned(), content);
        }
        payload
    }
}

/// A post LinkedIn created: `LinkedInPostResultSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct LinkedInPostResultSchema {
    /// URN of the post, from the `x-restli-id` header.
    #[schema(min_length = 1)]
    pub post_urn: String,
    /// Who posted.
    #[schema(min_length = 1)]
    pub author_urn: String,
    /// The visibility asked for.
    pub visibility: LinkedInVisibilityEnum,
    /// The state asked for.
    pub lifecycle_state: LinkedInLifecycleStateEnum,
}

#[expect(
    non_snake_case,
    reason = "LinkedIn's keys, and the derive has no alias"
)]
mod wire {
    /// `LinkedInMediaUploadSchema` under LinkedIn's own keys.
    #[derive(crate::Schema)]
    pub(super) struct MediaUpload {
        #[schema(min_length = 1)]
        pub uploadUrl: String,
        #[schema(min_length = 1, validate = super::image_urn)]
        pub image: String,
        pub uploadUrlExpiresAt: Option<i64>,
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the signature a `validate =` of the derive takes"
)]
fn image_urn(value: String) -> Result<String, String> {
    validate_image_urn(&value)
}

/// Where to upload an image, the `value` of
/// `POST /rest/images?action=initializeUpload`: `LinkedInMediaUploadSchema`.
///
/// Read and written under LinkedIn's keys (`uploadUrl`, `image`,
/// `uploadUrlExpiresAt`). The URL is pre-signed, so `Debug` leaves it out.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct LinkedInMediaUploadSchema {
    /// Takes the binary `PUT`.
    #[serde(rename = "uploadUrl")]
    pub upload_url: String,
    /// `urn:li:image:...`, to attach to a post.
    #[serde(rename = "image")]
    pub image_urn: String,
    /// When the URL expires, in epoch milliseconds.
    #[serde(rename = "uploadUrlExpiresAt")]
    pub upload_url_expires_at: Option<i64>,
}

impl fmt::Debug for LinkedInMediaUploadSchema {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkedInMediaUploadSchema")
            .field("image_urn", &self.image_urn)
            .field("upload_url_expires_at", &self.upload_url_expires_at)
            .finish_non_exhaustive()
    }
}

impl FromInput for LinkedInMediaUploadSchema {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let wire: wire::MediaUpload = wire::MediaUpload::from_input(input, loc, errors)?;
        Some(Self {
            upload_url: wire.uploadUrl,
            image_urn: wire.image,
            upload_url_expires_at: wire.uploadUrlExpiresAt,
        })
    }
}

/// The answer of `POST /oauth/v2/accessToken`: `LinkedInTokenSchema`.
///
/// `Debug` leaves both tokens out.
#[derive(Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct LinkedInTokenSchema {
    /// Bearer token of the member.
    #[schema(min_length = 1)]
    pub access_token: String,
    /// Seconds the token lives.
    pub expires_in: u64,
    /// Kind of token.
    #[schema(default = "Bearer")]
    pub token_type: String,
    /// Sent only to LinkedIn's approved partners.
    pub refresh_token: Option<String>,
    /// Seconds the refresh token lives.
    pub refresh_token_expires_in: Option<u64>,
    /// Scopes granted, as LinkedIn writes them.
    pub scope: Option<String>,
}

impl fmt::Debug for LinkedInTokenSchema {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkedInTokenSchema")
            .field("expires_in", &self.expires_in)
            .field("token_type", &self.token_type)
            .field("refresh_token_expires_in", &self.refresh_token_expires_in)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// The `locale` of a member, in either form LinkedIn sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum LinkedInLocale {
    /// `"pt-BR"`.
    Tag(String),
    /// `{"country": "BR", "language": "pt"}`.
    Parts(IndexMap<String, String>),
}

impl FromInput for LinkedInLocale {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        let at =
            |name: &str| -> Vec<Loc> { loc.iter().cloned().chain([Loc::from(name)]).collect() };
        if let Value::String(_) = input {
            return String::from_input(input, loc, errors).map(Self::Tag);
        }
        let mut refused: InputErrors = InputErrors::default();
        String::from_input(input, &at("constrained-str"), &mut refused);
        if let Some(parts) = IndexMap::from_input(
            input,
            &at("dict[constrained-str,constrained-str]"),
            &mut refused,
        ) {
            return Some(Self::Parts(parts));
        }
        if let Err(error) = refused.finish::<()>(None) {
            errors.absorb(&[], error);
        }
        None
    }
}

/// The member of `GET /v2/userinfo`: `LinkedInUserInfoSchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct LinkedInUserInfoSchema {
    /// Stable id of the member for this app.
    #[schema(min_length = 1)]
    pub sub: String,
    /// Full name.
    pub name: Option<String>,
    /// First name.
    pub given_name: Option<String>,
    /// Last name.
    pub family_name: Option<String>,
    /// E-mail, with the `email` scope.
    pub email: Option<String>,
    /// Whether LinkedIn verified the e-mail.
    pub email_verified: Option<bool>,
    /// URL of the photo.
    pub picture: Option<String>,
    /// Language and country.
    pub locale: Option<LinkedInLocale>,
}

impl LinkedInUserInfoSchema {
    /// `urn:li:person:<sub>`, the author of a personal post.
    #[must_use]
    pub fn person_urn(&self) -> String {
        format!("urn:li:person:{}", self.sub)
    }
}
