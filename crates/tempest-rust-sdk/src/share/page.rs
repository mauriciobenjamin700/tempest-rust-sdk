//! The HTML a social crawler reads to build a link preview: Python's
//! `share/page.py`.
//!
//! WhatsApp, Telegram, Instagram and X fetch the shared URL without running
//! JavaScript and read the Open Graph tags from the HTML they get back, so
//! an SPA needs the backend to answer that URL with the tags already in
//! place. Every interpolated value goes through [`escape`] (Python's
//! `html.escape(..., quote=True)`), the URLs included.

use std::fmt::Write;

use super::schemas::SharePreviewSchema;

/// Delay of the `<meta http-equiv=refresh>` that sends a human onward.
const REDIRECT_DELAY_SECONDS: u32 = 0;

/// Python's `html.escape(value, quote=True)`: `&`, `<`, `>`, `"` and `'`.
pub(crate) fn escape(value: &str) -> String {
    let mut escaped: String = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn meta(attribute: &str, name: &str, content: &str) -> String {
    format!(
        r#"<meta {attribute}="{name}" content="{}">"#,
        escape(content)
    )
}

/// The optional arguments of [`render_share_page`]: Python's keyword
/// arguments with their defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderSharePageOptions {
    /// `og:image:width`, when known.
    pub image_width: Option<u32>,
    /// `og:image:height`, when known.
    pub image_height: Option<u32>,
    /// `og:site_name`.
    pub site_name: Option<String>,
    /// `og:locale` (`pt_BR`); its language also goes into `<html lang>`.
    pub locale: Option<String>,
    /// Text of the visible link to `redirect_url`.
    pub link_text: String,
}

impl Default for RenderSharePageOptions {
    fn default() -> Self {
        Self {
            image_width: None,
            image_height: None,
            site_name: None,
            locale: None,
            link_text: "Open".to_owned(),
        }
    }
}

/// Write the share page of one item.
///
/// A crawler reads the tags; a human is sent to `preview.redirect_url` by
/// `<meta http-equiv=refresh>` and, where refresh is blocked, by the
/// visible link. `url` is the canonical URL (`og:url`); `image_url` the
/// absolute `og:image`, or `None` for a page without image
/// (`twitter:card` becomes `summary`).
///
/// ```
/// use tempest_rust_sdk::share::{RenderSharePageOptions, SharePreviewSchema, render_share_page};
///
/// let preview = SharePreviewSchema::new("<b>Promo</b>", "Hoje", "https://app.example.com/p/1");
/// let page: String = render_share_page(
///     &preview,
///     "https://api.example.com/s/1",
///     None,
///     &RenderSharePageOptions::default(),
/// );
/// assert!(!page.contains("<b>Promo</b>"));
/// ```
#[must_use]
pub fn render_share_page(
    preview: &SharePreviewSchema,
    url: &str,
    image_url: Option<&str>,
    options: &RenderSharePageOptions,
) -> String {
    let redirect: String = escape(&preview.redirect_url);
    let title: String = escape(&preview.title);
    let mut tags: Vec<String> = vec![
        meta("property", "og:type", "website"),
        meta("property", "og:title", &preview.title),
        meta("property", "og:description", &preview.description),
        meta("property", "og:url", url),
    ];
    if let Some(site_name) = &options.site_name {
        tags.push(meta("property", "og:site_name", site_name));
    }
    if let Some(locale) = &options.locale {
        tags.push(meta("property", "og:locale", locale));
    }
    if let Some(image_url) = image_url {
        tags.push(meta("property", "og:image", image_url));
        if let (Some(width), Some(height)) = (options.image_width, options.image_height) {
            tags.push(meta("property", "og:image:width", &width.to_string()));
            tags.push(meta("property", "og:image:height", &height.to_string()));
        }
        let alt: &str = preview
            .image_alt
            .as_deref()
            .filter(|alt| !alt.is_empty())
            .unwrap_or(&preview.title);
        tags.push(meta("property", "og:image:alt", alt));
        tags.push(meta("name", "twitter:card", "summary_large_image"));
        tags.push(meta("name", "twitter:image", image_url));
    } else {
        tags.push(meta("name", "twitter:card", "summary"));
    }
    tags.push(meta("name", "twitter:title", &preview.title));
    tags.push(meta("name", "twitter:description", &preview.description));
    tags.push(meta("name", "description", &preview.description));
    let locale: String = options.locale.as_deref().unwrap_or("en").replace('-', "_");
    let lang: String = escape(locale.split('_').next().unwrap_or_default());
    let head: String = tags.join("\n    ");
    let mut page: String = String::new();
    let _ = write!(
        page,
        "<!doctype html>\n\
         <html lang=\"{lang}\">\n  \
         <head>\n    \
         <meta charset=\"utf-8\">\n    \
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n    \
         <title>{title}</title>\n    \
         <link rel=\"canonical\" href=\"{canonical}\">\n    \
         {head}\n    \
         <meta http-equiv=\"refresh\" content=\"{REDIRECT_DELAY_SECONDS}; url={redirect}\">\n  \
         </head>\n  \
         <body>\n    \
         <h1>{title}</h1>\n    \
         <p>{description}</p>\n    \
         <p><a href=\"{redirect}\">{link_text}</a></p>\n  \
         </body>\n\
         </html>\n",
        canonical = escape(url),
        description = escape(&preview.description),
        link_text = escape(&options.link_text),
    );
    page
}
