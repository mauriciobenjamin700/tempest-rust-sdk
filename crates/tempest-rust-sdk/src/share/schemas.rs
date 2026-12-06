//! Schemas describing one shareable item: Python's `share/schemas.py`.
//!
//! Every URL field is validated as an absolute `http`/`https` URL: escaping
//! text does not make a `javascript:` URL inert inside `href` or
//! `<meta http-equiv=refresh>`, so the scheme is refused before any HTML is
//! written.

use serde::Serialize;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::Loc;
use crate::python::{is_python_whitespace, repr_str};
use crate::schemas::input::{FromInput, InputErrors, enum_member};

/// Schemes accepted in every URL a share page writes.
pub const ALLOWED_URL_SCHEMES: [&str; 2] = ["http", "https"];

/// What `urllib.parse.urlsplit` reads of a URL: the lowercased scheme and
/// the network location.
struct SplitUrl {
    scheme: String,
    netloc: String,
}

/// The scheme and network location of `value`, as Python 3.13's `urlsplit`.
///
/// Leading C0 controls and spaces are dropped and `\t`, `\r`, `\n` removed
/// anywhere; a bracket that does not close, a bracketed host that is not an
/// IPv6 (or `vX.` future) address, and a non-ASCII host that NFKC turns
/// into a URL delimiter are refused with Python's message.
fn urlsplit(value: &str) -> Result<SplitUrl, String> {
    let url: String = value
        .trim_start_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\r' | '\n'))
        .collect();
    let mut scheme: String = String::new();
    let mut rest: &str = &url;
    if let Some(colon) = url.find(':') {
        let candidate: &str = &url[..colon];
        let starts_with_letter: bool = candidate
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic());
        if colon > 0
            && starts_with_letter
            && candidate
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character))
        {
            scheme = candidate.to_ascii_lowercase();
            rest = &url[colon + 1..];
        }
    }
    let mut netloc: String = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let end: usize = after.find(['/', '?', '#']).unwrap_or(after.len());
        after[..end].clone_into(&mut netloc);
        let (open, close): (bool, bool) = (netloc.contains('['), netloc.contains(']'));
        if open != close {
            return Err("Invalid IPv6 URL".to_owned());
        }
        if open {
            let inside: &str = netloc.split_once('[').map_or("", |(_, tail)| {
                tail.split_once(']').map_or(tail, |(host, _)| host)
            });
            check_bracketed_host(inside)?;
        }
    }
    check_netloc(&netloc)?;
    Ok(SplitUrl { scheme, netloc })
}

/// Python's `urllib.parse._check_bracketed_host`.
fn check_bracketed_host(host: &str) -> Result<(), String> {
    if let Some(future) = host.strip_prefix('v') {
        let valid: bool = future.split_once('.').is_some_and(|(version, address)| {
            !version.is_empty()
                && version.chars().all(|digit| digit.is_ascii_hexdigit())
                && !address.is_empty()
                && !address.contains('\n')
        });
        return if valid {
            Ok(())
        } else {
            Err("IPvFuture address is invalid".to_owned())
        };
    }
    let address: &str = host.split_once('%').map_or(host, |(address, _)| address);
    if address.parse::<std::net::Ipv6Addr>().is_ok() {
        return Ok(());
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return Err("An IPv4 address cannot be in brackets".to_owned());
    }
    Err(format!(
        "{} does not appear to be an IPv4 or IPv6 address",
        repr_str(host)
    ))
}

/// Python's `urllib.parse._checknetloc`: a non-ASCII host whose NFKC form
/// holds a delimiter the original did not is refused.
fn check_netloc(netloc: &str) -> Result<(), String> {
    if netloc.is_ascii() {
        return Ok(());
    }
    let stripped: String = netloc.replace(['@', ':', '#', '?'], "");
    let normalized: String = stripped.nfkc().collect();
    if normalized == stripped {
        return Ok(());
    }
    if normalized.contains(['/', '?', '#', '@', ':']) {
        return Err(format!(
            "netloc {} contains invalid characters under NFKC normalization",
            repr_str(netloc)
        ));
    }
    Ok(())
}

/// Validate that `value` is an absolute `http`/`https` URL with a host.
///
/// Social crawlers resolve nothing relative to the page (`og:image` and
/// `og:url` must carry scheme and host), and a `javascript:` or `data:`
/// URL inside `href` survives HTML escaping intact. The URL is read as
/// Python's `urllib.parse.urlsplit` reads it.
///
/// # Errors
///
/// Python's `ValueError` message: `must be an absolute http(s) URL with a
/// host, got '<value>'`, or the `urlsplit` refusal (`Invalid IPv6 URL`).
///
/// ```
/// use tempest_rust_sdk::share::require_absolute_http_url;
///
/// assert!(require_absolute_http_url("https://app.example.com/p/1").is_ok());
/// assert!(require_absolute_http_url("javascript:alert(1)").is_err());
/// ```
pub fn require_absolute_http_url(value: &str) -> Result<String, String> {
    let parts: SplitUrl = urlsplit(value)?;
    if !ALLOWED_URL_SCHEMES.contains(&parts.scheme.as_str()) || parts.netloc.is_empty() {
        return Err(format!(
            "must be an absolute http(s) URL with a host, got {}",
            repr_str(value)
        ));
    }
    Ok(value.to_owned())
}

/// Turn every run of whitespace into one space, without leading or
/// trailing spaces: Python's `" ".join(value.split())`.
///
/// The card draws each text on one line, so a description typed with line
/// breaks is collapsed before it reaches the renderer.
#[must_use]
pub fn collapse_whitespace(value: &str) -> String {
    value
        .split(is_python_whitespace)
        .filter(|word| !word.is_empty())
        .collect::<Vec<&str>>()
        .join(" ")
}

#[expect(
    clippy::unnecessary_wraps,
    clippy::needless_pass_by_value,
    reason = "the `validate` hook of `#[derive(Schema)]` takes the value and returns a `Result`"
)]
fn one_line(value: String) -> Result<String, String> {
    Ok(collapse_whitespace(&value))
}

#[expect(
    clippy::unnecessary_wraps,
    clippy::needless_pass_by_value,
    reason = "the `validate` hook of `#[derive(Schema)]` takes the value and returns a `Result`"
)]
fn one_line_optional(value: Option<String>) -> Result<Option<String>, String> {
    Ok(value.as_deref().map(collapse_whitespace))
}

#[expect(
    clippy::unnecessary_wraps,
    clippy::needless_pass_by_value,
    reason = "the `validate` hook of `#[derive(Schema)]` takes the value and returns a `Result`"
)]
fn one_line_chips(value: Vec<String>) -> Result<Vec<String>, String> {
    Ok(value
        .iter()
        .map(|chip| collapse_whitespace(chip))
        .filter(|chip| !chip.is_empty())
        .collect())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the `validate` hook of `#[derive(Schema)]` takes the value"
)]
fn absolute_http_url(value: String) -> Result<String, String> {
    require_absolute_http_url(&value)
}

fn absolute_http_url_optional(value: Option<String>) -> Result<Option<String>, String> {
    value.map(absolute_http_url).transpose()
}

/// One information line on the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct ShareCardLineSchema {
    /// The line's text, shrunk and then cut with `…` when it does not fit.
    #[schema(validate = one_line)]
    pub text: String,
    /// A short glyph drawn before the text in the accent color (`"→"`,
    /// `"★"`, `"✓"`), at most 4 characters.
    #[schema(max_length = 4, validate = one_line_optional)]
    pub icon: Option<String>,
}

/// Content of the 1200x630 preview image.
///
/// Every text is collapsed to one line (line breaks and repeated spaces
/// become one space); empty chips are dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct ShareCardSchema {
    /// The headline.
    #[schema(validate = one_line)]
    pub title: String,
    /// Small text at the top left, in the accent color (the product name).
    #[schema(validate = one_line_optional)]
    pub brand: Option<String>,
    /// Muted line under the brand.
    #[schema(validate = one_line_optional)]
    pub kicker: Option<String>,
    /// Information lines under the title.
    #[schema(default)]
    pub lines: Vec<ShareCardLineSchema>,
    /// Rounded labels near the bottom, left to right.
    #[schema(default, validate = one_line_chips)]
    pub chips: Vec<String>,
    /// Muted line at the bottom.
    #[schema(validate = one_line_optional)]
    pub footer: Option<String>,
}

/// What the share page says about one item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct SharePreviewSchema {
    /// `og:title` and the page `<title>`.
    pub title: String,
    /// `og:description`.
    pub description: String,
    /// Where a human lands: the app screen of the item. Absolute
    /// `http`/`https`.
    #[schema(validate = absolute_http_url)]
    pub redirect_url: String,
    /// `og:url` and `<link rel=canonical>`; `None` uses the share page's
    /// own public URL.
    #[schema(validate = absolute_http_url_optional)]
    pub canonical_url: Option<String>,
    /// `og:image`; `None` uses the router's own `og.png` when it has a
    /// renderer and the preview has a `card`.
    #[schema(validate = absolute_http_url_optional)]
    pub image_url: Option<String>,
    /// `og:image:alt`; `None` reuses the title.
    pub image_alt: Option<String>,
    /// Changes whenever the item's preview changes (an `updated_at`).
    /// Goes into the image `ETag` and into `?v=` on the generated
    /// `og:image`: crawlers cache the image by URL.
    pub version: Option<String>,
    /// Content of the generated image.
    pub card: Option<ShareCardSchema>,
}

impl SharePreviewSchema {
    /// A preview with the three required fields and nothing else.
    #[must_use]
    pub fn new(
        title: impl Into<String>,
        description: impl Into<String>,
        redirect_url: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            description: description.into(),
            redirect_url: redirect_url.into(),
            canonical_url: None,
            image_url: None,
            image_alt: None,
            version: None,
            card: None,
        }
    }

    /// Check the three URL fields, for a preview built as a struct literal
    /// rather than parsed: the router refuses to write a page from one
    /// that fails.
    ///
    /// # Errors
    ///
    /// The message of [`require_absolute_http_url`] for the first URL that
    /// is not absolute `http`/`https`.
    pub fn check_urls(&self) -> Result<(), String> {
        require_absolute_http_url(&self.redirect_url)?;
        for url in [&self.canonical_url, &self.image_url].into_iter().flatten() {
            require_absolute_http_url(url)?;
        }
        Ok(())
    }
}

/// Shape of the shareable frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ShareFrameLayoutEnum {
    /// 1080x1920, the status/story format.
    Story,
    /// 1080x1080, for a chat or a group.
    Square,
}

const LAYOUT_CHOICES: [(&str, ShareFrameLayoutEnum); 2] = [
    ("story", ShareFrameLayoutEnum::Story),
    ("square", ShareFrameLayoutEnum::Square),
];

impl ShareFrameLayoutEnum {
    /// The member's value: `"story"` or `"square"`.
    #[must_use]
    pub fn value(self) -> &'static str {
        match self {
            Self::Story => "story",
            Self::Square => "square",
        }
    }
}

impl FromInput for ShareFrameLayoutEnum {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        enum_member(input, &LAYOUT_CHOICES, loc, errors)
    }
}

/// Content of the shareable frame: a QR code with who and what around it.
///
/// Every text is collapsed to one line, as on the card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, crate::Schema)]
pub struct ShareFrameSchema {
    /// Absolute `http`/`https` URL the QR code encodes.
    #[schema(validate = absolute_http_url)]
    pub url: String,
    /// Main line, usually the person's name.
    #[schema(validate = one_line)]
    pub title: String,
    /// Muted line under the title (the route).
    #[schema(validate = one_line_optional)]
    pub subtitle: Option<String>,
    /// Product name next to the logo, in the accent color.
    #[schema(validate = one_line_optional)]
    pub brand: Option<String>,
    /// Call to action under the link.
    #[schema(validate = one_line_optional)]
    pub caption: Option<String>,
    /// Write the URL under the QR code, for whoever cannot scan.
    #[schema(default = true)]
    pub show_url: bool,
}
