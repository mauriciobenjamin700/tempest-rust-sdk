//! Instagram on top of Apify: the port of
//! `tempest_fastapi_sdk.integrations.scraping.apify.instagram`.

use std::fmt;
use std::sync::{Arc, LazyLock};

use chrono::{DateTime, Datelike, Utc};
use fancy_regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::client::{ApifyClientProtocol, ApifyError, ApifyItem, normalize_actor_id};
use crate::python::{is_python_whitespace, repr_str, strip};
use crate::schemas::input::{FromInput, InputErrors};
use crate::schemas::utc_datetime;

/// The actor [`InstagramApifyScraper::scrape_profile_posts`] runs by default.
pub const DEFAULT_INSTAGRAM_POST_ACTOR_ID: &str = "apify~instagram-scraper";

/// The actor [`InstagramApifyScraper::validate_profile`] runs by default.
pub const DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID: &str = "apify~instagram-profile-scraper";

/// First path segments of an Instagram URL that are not a profile, sorted.
pub const INSTAGRAM_RESERVED_PATHS: [&str; 48] = [
    "about",
    "accounts",
    "api",
    "ar",
    "blog",
    "call",
    "challenge",
    "channel",
    "create",
    "developer",
    "developers",
    "direct",
    "directory",
    "download",
    "emails",
    "explore",
    "graphql",
    "help",
    "jobs",
    "legal",
    "lite",
    "locations",
    "login",
    "logout",
    "nametag",
    "notifications",
    "oauth",
    "p",
    "press",
    "privacy",
    "reel",
    "reels",
    "safety",
    "security",
    "session",
    "settings",
    "shop",
    "shopping",
    "signup",
    "static",
    "store",
    "stories",
    "support",
    "tags",
    "terms",
    "tv",
    "web",
    "your_activity",
];

const INSTAGRAM_HOSTS: [&str; 2] = ["instagram.com", "instagr.am"];

/// Schemes whose last path segment may carry `;params`, which
/// `urllib.parse.urlparse` takes off the path.
const SCHEMES_WITH_PARAMS: [&str; 14] = [
    "", "ftp", "hdl", "prospero", "http", "https", "shttp", "rtsp", "rtsps", "sip", "sips", "mms",
    "sftp", "tel",
];

const MAX_USERNAME_LENGTH: usize = 30;

/// Instagram URLs inside a text. The look-behind is not Python's: without
/// it, `notinstagram.com/x` reads as `instagram.com/x`.
static EMBEDDED_INSTAGRAM_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?<![a-z0-9_-])(?:https?://)?(?:[a-z0-9-]+\.)*(?:instagram\.com|instagr\.am)/[^\s\x1c-\x1f"'<>)\]]+"#,
    )
    .expect("a valid pattern")
});

/// The username, when `candidate` (lowercase, no `@`) is a valid one that is
/// not a route.
fn checked_username(candidate: &str) -> Option<String> {
    let word = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_';
    let bytes: &[u8] = candidate.as_bytes();
    let valid: bool = (1..=MAX_USERNAME_LENGTH).contains(&bytes.len())
        && bytes.iter().all(|&byte| word(byte) || byte == b'.')
        && !candidate.starts_with('.')
        && !candidate.ends_with('.')
        && !candidate.contains("..")
        && !INSTAGRAM_RESERVED_PATHS.contains(&candidate);
    valid.then(|| candidate.to_owned())
}

/// The lowercase host and the path of a URL, as `urllib.parse.urlparse`
/// splits it. `None` without a host, or with a bracketed one.
fn host_and_path(url: &str) -> Option<(String, &str)> {
    let url: &str = url.trim_start_matches(|character: char| character <= ' ');
    let (scheme, rest): (&str, &str) = url
        .split_once(':')
        .filter(|(scheme, _)| {
            scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
        })
        .unwrap_or(("", url));
    let rest: &str = rest.strip_prefix("//")?;
    let (netloc, tail): (&str, &str) =
        rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if netloc.contains(['[', ']']) {
        return None;
    }
    let path: &str = tail.split(['?', '#']).next().unwrap_or_default();
    let last_segment: usize = path.rfind('/').unwrap_or_default();
    let path: &str = match path[last_segment..].find(';') {
        Some(at) if SCHEMES_WITH_PARAMS.contains(&scheme.to_ascii_lowercase().as_str()) => {
            &path[..last_segment + at]
        }
        _ => path,
    };
    let address: &str = netloc.rsplit('@').next().unwrap_or_default();
    let host: &str = address.split(':').next().unwrap_or_default();
    Some((host.to_lowercase(), path))
}

/// The username an Instagram URL, with or without a scheme, points to.
fn username_of_url(raw_url: &str) -> Option<String> {
    let url: String = if raw_url.contains("://") {
        raw_url.to_owned()
    } else {
        format!("https://{}", raw_url.trim_start_matches('/'))
    };
    let (host, path): (String, &str) = host_and_path(&url)?;
    let on_instagram: bool = INSTAGRAM_HOSTS.iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
    });
    if !on_instagram {
        return None;
    }
    let first: &str = path.split('/').find(|segment| !segment.is_empty())?;
    checked_username(&first.trim_start_matches('@').to_lowercase())
}

/// The Instagram username in a URL, an `@handle`, a plain handle or a text
/// with an Instagram URL in it, lowercase.
///
/// `None` for a route that is not a profile (`/p/`, `/reel/`, `/explore/`),
/// another site, an e-mail, or a handle Instagram would not accept.
///
/// ```
/// use tempest_rust_sdk::integrations::scraping::apify::extract_instagram_username;
///
/// let found = |text: &str| extract_instagram_username(text);
/// assert_eq!(found("@Padaria.Central").as_deref(), Some("padaria.central"));
/// assert_eq!(found("veja https://instagr.am/loja_1/ hoje").as_deref(), Some("loja_1"));
/// assert_eq!(found("https://www.instagram.com/reel/Cx1/"), None);
/// assert_eq!(found("contato@example.com"), None);
/// ```
#[must_use]
pub fn extract_instagram_username(text: &str) -> Option<String> {
    let text: &str = strip(text);
    if text.contains(is_python_whitespace) {
        return EMBEDDED_INSTAGRAM_URL
            .find_iter(text)
            .filter_map(Result::ok)
            .find_map(|found| {
                username_of_url(
                    found
                        .as_str()
                        .trim_end_matches(['.', ',', ';', ':', '!', '?']),
                )
            });
    }
    let lowered: String = text.to_lowercase();
    let schemeless: bool = [
        "instagram.com/",
        "www.instagram.com/",
        "m.instagram.com/",
        "instagr.am/",
        "www.instagr.am/",
    ]
    .iter()
    .any(|prefix| lowered.starts_with(prefix));
    if schemeless || text.contains("://") {
        return username_of_url(text);
    }
    checked_username(lowered.strip_prefix('@').unwrap_or(&lowered))
}

fn required_username(username: &str) -> Result<String, ApifyError> {
    extract_instagram_username(username).ok_or_else(|| {
        ApifyError::Invalid(format!(
            "invalid Instagram username: {}",
            repr_str(username)
        ))
    })
}

/// `https://www.instagram.com/<username>/` for any input
/// [`extract_instagram_username`] reads.
///
/// # Errors
///
/// [`ApifyError::Invalid`] when there is no valid username in it.
pub fn instagram_profile_url(username: &str) -> Result<String, ApifyError> {
    required_username(username).map(|username| format!("https://www.instagram.com/{username}/"))
}

/// One Instagram post read from an actor's dataset: `InstagramPostSchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct InstagramPostSchema {
    /// Identifier of the post, or its shortcode when the actor sent no id.
    #[schema(title = "Post ID")]
    pub post_id: String,
    /// The segment after `/p/` or `/reel/` in the post's URL.
    #[schema(title = "Shortcode")]
    pub shortcode: Option<String>,
    /// Text of the post.
    #[schema(title = "Caption")]
    pub caption: Option<String>,
    /// Main image or video.
    #[schema(title = "Media URL")]
    pub media_url: Option<String>,
    /// When it was published.
    #[schema(title = "Posted at")]
    #[serde(with = "utc_datetime::option")]
    pub posted_at: Option<DateTime<Utc>>,
    /// Public URL of the post.
    #[schema(title = "Post URL")]
    pub post_url: Option<String>,
    /// Likes; `None` when absent or hidden (Apify sends `-1`).
    #[schema(title = "Likes count")]
    pub likes_count: Option<u64>,
    /// Comments; `None` when absent.
    #[schema(title = "Comments count")]
    pub comments_count: Option<u64>,
}

/// What Apify says about one Instagram profile: `InstagramProfileSchema`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, crate::Schema)]
pub struct InstagramProfileSchema {
    /// The username, lowercase.
    #[schema(title = "Username")]
    pub username: String,
    /// Whether the profile exists.
    #[schema(title = "Exists")]
    pub exists: bool,
    /// Whether the profile is private.
    #[schema(title = "Is private", default)]
    pub is_private: bool,
    /// Followers, when the actor reports them.
    #[schema(title = "Followers count")]
    pub followers_count: Option<u64>,
    /// Posts, when the actor reports them.
    #[schema(title = "Posts count")]
    pub posts_count: Option<u64>,
    /// What the actor reported as errors, empty on a clean answer.
    #[schema(title = "Errors", default)]
    pub errors: Vec<String>,
}

/// The first of `keys` that holds a string that is not blank, stripped.
fn first_str(item: &ApifyItem, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|key| item.get(*key)?.as_str())
        .map(strip)
        .find(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The first of `keys` that holds a whole number, `None` when it is
/// negative.
fn first_count(item: &ApifyItem, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .filter_map(|key| item.get(*key)?.as_number())
        .find(|number| {
            !number.is_f64() || number.as_f64().is_some_and(|float| float.fract() == 0.0)
        })
        .and_then(|number| number.as_u64().or_else(|| whole_count(number.as_f64()?)))
}

/// A float with no fraction as a count.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "the range is checked first"
)]
fn whole_count(float: f64) -> Option<u64> {
    (0.0..u64::MAX as f64)
        .contains(&float)
        .then_some(float as u64)
}

/// Python's `datetime.fromtimestamp(seconds, UTC)`: the microsecond rounded
/// half to even, `None` outside years 1 to 9999.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the cast saturates, and a saturated value is out of range"
)]
fn from_timestamp(seconds: f64) -> Option<DateTime<Utc>> {
    let whole: f64 = seconds.trunc();
    let micros: f64 = ((seconds - whole) * 1e6).round_ties_even();
    let micros: i64 = (whole as i64)
        .checked_mul(1_000_000)?
        .checked_add(micros as i64)?;
    DateTime::from_timestamp_micros(micros).filter(|at| (1..=9999).contains(&at.year()))
}

/// An ISO-8601 text or a Unix timestamp in seconds. Text with no offset is
/// UTC.
fn timestamp(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::Number(number) => from_timestamp(number.as_f64()?),
        Value::String(text) => {
            let text: &str = strip(text);
            if text.as_bytes().get(4) != Some(&b'-') {
                return None;
            }
            DateTime::<Utc>::from_input(&Value::from(text), &[], &mut InputErrors::default())
        }
        _ => None,
    }
}

/// The value of the first of `keys` that is present and not `null`.
fn first_present<'a>(item: &'a ApifyItem, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|key| item.get(*key))
        .find(|value| !value.is_null())
}

/// The strings of a JSON list that are not blank, stripped.
fn texts(value: Option<&Value>) -> impl Iterator<Item = &str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(strip)
        .filter(|text| !text.is_empty())
}

/// One dataset item as a post, `None` without an id or a shortcode.
fn post_of(item: &ApifyItem) -> Option<InstagramPostSchema> {
    let shortcode: Option<String> = first_str(item, &["shortCode", "shortcode"]);
    let post_id: String = match item.get("id") {
        Some(Value::Number(id)) if !id.is_f64() => Some(id.to_string()),
        _ => first_str(item, &["id", "postId", "post_id"]),
    }
    .or_else(|| shortcode.clone())?;
    Some(InstagramPostSchema {
        post_id,
        caption: first_str(item, &["caption"]),
        media_url: first_str(
            item,
            &[
                "displayUrl",
                "mediaUrl",
                "media_url",
                "videoUrl",
                "video_url",
            ],
        )
        .or_else(|| texts(item.get("images")).next().map(str::to_owned)),
        posted_at: first_present(
            item,
            &["timestamp", "takenAtTimestamp", "postedAt", "posted_at"],
        )
        .and_then(timestamp),
        post_url: first_str(item, &["url", "postUrl", "post_url"]).or_else(|| {
            shortcode
                .as_ref()
                .map(|shortcode| format!("https://www.instagram.com/p/{shortcode}/"))
        }),
        likes_count: first_count(item, &["likesCount", "likes_count"]),
        comments_count: first_count(item, &["commentsCount", "comments_count"]),
        shortcode,
    })
}

/// The distinct errors of a profile item, in order.
fn errors_of(item: &ApifyItem) -> Vec<String> {
    let mut collected: Vec<String> = Vec::new();
    let single: Vec<String> = ["error", "errorDescription"]
        .iter()
        .filter_map(|key| first_str(item, &[key]))
        .collect();
    for text in single
        .iter()
        .map(String::as_str)
        .chain(texts(item.get("errors")))
    {
        if !collected.iter().any(|known| known == text) {
            collected.push(text.to_owned());
        }
    }
    collected
}

/// The profile one dataset item describes; `requested` names it when the
/// item does not.
fn profile_of(item: &ApifyItem, requested: String) -> InstagramProfileSchema {
    let errors: Vec<String> = errors_of(item);
    let described: bool = first_present(
        item,
        &[
            "id",
            "followersCount",
            "followers_count",
            "postsCount",
            "posts_count",
            "private",
            "isPrivate",
            "is_private",
        ],
    )
    .is_some();
    InstagramProfileSchema {
        username: first_str(item, &["username"]).map_or(requested, |username| {
            username.trim_start_matches('@').to_lowercase()
        }),
        exists: item
            .get("exists")
            .and_then(Value::as_bool)
            .unwrap_or(errors.is_empty() || described),
        is_private: first_present(item, &["private", "isPrivate", "is_private"])
            .and_then(Value::as_bool)
            .unwrap_or_default(),
        followers_count: first_count(item, &["followersCount", "followers_count"]),
        posts_count: first_count(item, &["postsCount", "posts_count"]),
        errors,
    }
}

/// The actors [`InstagramApifyScraper`] runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstagramApifyScraperOptions {
    /// Actor of [`InstagramApifyScraper::scrape_profile_posts`].
    pub post_actor_id: String,
    /// Actor of [`InstagramApifyScraper::validate_profile`].
    pub profile_actor_id: String,
}

impl Default for InstagramApifyScraperOptions {
    fn default() -> Self {
        Self {
            post_actor_id: DEFAULT_INSTAGRAM_POST_ACTOR_ID.to_owned(),
            profile_actor_id: DEFAULT_INSTAGRAM_PROFILE_ACTOR_ID.to_owned(),
        }
    }
}

/// The keyword arguments of [`InstagramApifyScraper::scrape_profile_posts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrapeProfilePostsOptions {
    /// The most posts to ask for and to answer.
    pub max_posts: u32,
}

impl Default for ScrapeProfilePostsOptions {
    fn default() -> Self {
        Self { max_posts: 12 }
    }
}

/// Reads Instagram profiles and posts through Apify actors: Python's
/// `InstagramApifyScraper`.
///
/// Failures of the client come out as they are.
#[derive(Clone)]
pub struct InstagramApifyScraper {
    client: Arc<dyn ApifyClientProtocol>,
    post_actor_id: String,
    profile_actor_id: String,
}

impl fmt::Debug for InstagramApifyScraper {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InstagramApifyScraper")
            .field("post_actor_id", &self.post_actor_id)
            .field("profile_actor_id", &self.profile_actor_id)
            .finish_non_exhaustive()
    }
}

impl InstagramApifyScraper {
    /// A scraper that runs its actors through `client`.
    ///
    /// # Errors
    ///
    /// [`ApifyError::Invalid`] when an actor id is malformed.
    pub fn new(
        client: Arc<dyn ApifyClientProtocol>,
        options: &InstagramApifyScraperOptions,
    ) -> Result<Self, ApifyError> {
        Ok(Self {
            client,
            post_actor_id: normalize_actor_id(&options.post_actor_id)?,
            profile_actor_id: normalize_actor_id(&options.profile_actor_id)?,
        })
    }

    /// The normalized actor that lists posts.
    #[must_use]
    pub fn post_actor_id(&self) -> &str {
        &self.post_actor_id
    }

    /// The normalized actor that reads a profile.
    #[must_use]
    pub fn profile_actor_id(&self) -> &str {
        &self.profile_actor_id
    }

    /// The recent posts of a profile, given by handle or URL; empty when the
    /// actor finds none.
    ///
    /// # Errors
    ///
    /// [`ApifyError::Invalid`] when `max_posts` is `0` or the username is not
    /// valid; [`ApifyError::Request`] from the client.
    pub async fn scrape_profile_posts(
        &self,
        username: &str,
        options: ScrapeProfilePostsOptions,
    ) -> Result<Vec<InstagramPostSchema>, ApifyError> {
        if options.max_posts == 0 {
            return Err(ApifyError::Invalid("max_posts must be positive".to_owned()));
        }
        let run_input: Map<String, Value> = Map::from_iter([
            (
                "directUrls".to_owned(),
                json!([instagram_profile_url(username)?]),
            ),
            ("resultsType".to_owned(), json!("posts")),
            ("resultsLimit".to_owned(), json!(options.max_posts)),
        ]);
        let items: Vec<ApifyItem> = self
            .client
            .run_actor_sync_items(&self.post_actor_id, &run_input, None)
            .await?;
        let limit: usize = usize::try_from(options.max_posts).unwrap_or(usize::MAX);
        Ok(items.iter().filter_map(post_of).take(limit).collect())
    }

    /// Whether a profile, given by handle or URL, exists, and what the actor
    /// says about it. An empty dataset, or an item with nothing but errors,
    /// is a profile that does not exist.
    ///
    /// # Errors
    ///
    /// [`ApifyError::Invalid`] when the username is not valid;
    /// [`ApifyError::Request`] from the client.
    pub async fn validate_profile(
        &self,
        username: &str,
    ) -> Result<InstagramProfileSchema, ApifyError> {
        let username: String = required_username(username)?;
        let run_input: Map<String, Value> =
            Map::from_iter([("usernames".to_owned(), json!([username]))]);
        let items: Vec<ApifyItem> = self
            .client
            .run_actor_sync_items(&self.profile_actor_id, &run_input, None)
            .await?;
        Ok(match items.first() {
            Some(item) => profile_of(item, username),
            None => InstagramProfileSchema {
                username,
                ..InstagramProfileSchema::default()
            },
        })
    }
}
