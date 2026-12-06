//! The router that answers a shared link: Python's `share/router.py`.
//!
//! `<prefix>/{item_id}` always answers `200` with HTML: a missing or
//! unavailable item gets the `fallback` preview, so a link shared before
//! the item was removed neither breaks nor leaks what the item was.
//! `<prefix>/{item_id}/og.png` exists only with a renderer; it checks
//! `If-None-Match` before drawing, so a crawler revalidating a card costs a
//! resolver call and no rendering. Both answer `HEAD` too.
//!
//! The public URL comes from a parameter, never from the request: behind a
//! reverse proxy that is the internal `http://` address, and the `Host`
//! header is the client's to choose.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use super::card::{OG_IMAGE_HEIGHT, OG_IMAGE_WIDTH, ShareCardRenderer, card_etag, image_version};
use super::page::{RenderSharePageOptions, render_share_page};
use super::schemas::{SharePreviewSchema, require_absolute_http_url};
use crate::AppError;
use crate::api::http_cache::is_not_modified;
use crate::python::{dumps_compact, quote, repr_str};

/// Media type of the preview image.
pub const PNG_MEDIA_TYPE: &str = "image/png";

/// The future a [`ShareResolver`] answers with.
pub type ShareResolverFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<SharePreviewSchema>, AppError>> + Send + 'a>>;

/// Looks up the preview of one item.
///
/// `Ok(None)` when the item does not exist or must not be shown (deleted,
/// private, sold out): the router answers with the fallback preview and no
/// image. An `Err` is answered as the error it is: a resolver failure is a
/// bug or an outage, not an unavailable item. Implemented for every
/// `Fn(String) -> impl Future<Output = Result<Option<SharePreviewSchema>, AppError>>`.
pub trait ShareResolver: Send + Sync + 'static {
    /// Resolve `item_id`, the path segment as sent (percent-decoded).
    fn resolve(&self, item_id: String) -> ShareResolverFuture<'_>;
}

impl<F, Fut> ShareResolver for F
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<SharePreviewSchema>, AppError>> + Send + 'static,
{
    fn resolve(&self, item_id: String) -> ShareResolverFuture<'_> {
        Box::pin(self(item_id))
    }
}

/// The optional arguments of [`make_share_router`]: Python's keyword
/// arguments with their defaults.
#[derive(Clone)]
pub struct ShareRouterOptions {
    /// Path prefix of the routes; starts with `/`.
    pub prefix: String,
    /// Draws `og.png`. Without it the image route is not registered, and
    /// only previews with an `image_url` carry an image.
    pub renderer: Option<Arc<dyn ShareCardRenderer>>,
    /// `og:site_name`, the same for every item.
    pub site_name: Option<String>,
    /// `og:locale` (`pt_BR`).
    pub locale: Option<String>,
    /// Text of the visible link a human clicks when
    /// `<meta http-equiv=refresh>` is blocked.
    pub link_text: String,
    /// `Cache-Control` of every response, the image `404` included, so a
    /// crawler that keeps asking for an unavailable card does not reach
    /// the resolver each time.
    pub cache_control: String,
}

impl Default for ShareRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/s".to_owned(),
            renderer: None,
            site_name: None,
            locale: None,
            link_text: "Open".to_owned(),
            cache_control: "public, max-age=600".to_owned(),
        }
    }
}

impl fmt::Debug for ShareRouterOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShareRouterOptions")
            .field("prefix", &self.prefix)
            .field(
                "renderer",
                &self
                    .renderer
                    .as_ref()
                    .map(|renderer| renderer.fingerprint()),
            )
            .field("site_name", &self.site_name)
            .field("locale", &self.locale)
            .field("link_text", &self.link_text)
            .field("cache_control", &self.cache_control)
            .finish()
    }
}

/// Why [`make_share_router`] refused its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareRouterError {
    /// `public_url` is not an absolute `http(s)` URL; Python's message.
    PublicUrl(String),
    /// `prefix` does not start with `/` (or is `/` alone, as in Python).
    Prefix(String),
    /// A URL of the fallback preview is not absolute `http(s)`: a preview
    /// built as a struct literal skips the schema's validation.
    Fallback(String),
}

impl fmt::Display for ShareRouterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PublicUrl(message) | Self::Fallback(message) => formatter.write_str(message),
            Self::Prefix(prefix) => write!(
                formatter,
                "prefix must start with '/', got {}",
                repr_str(prefix)
            ),
        }
    }
}

impl std::error::Error for ShareRouterError {}

struct Config {
    resolver: Arc<dyn ShareResolver>,
    origin: String,
    prefix: String,
    fallback: SharePreviewSchema,
    renderer: Option<Arc<dyn ShareCardRenderer>>,
    page: RenderSharePageOptions,
    cache_control: HeaderValue,
}

impl Config {
    fn page_url(&self, item_id: &str) -> String {
        format!("{}{}/{}", self.origin, self.prefix, quote(item_id, b""))
    }

    fn image_version(&self, preview: &SharePreviewSchema) -> String {
        let source: String = match (&preview.version, &preview.card) {
            (Some(version), _) => version.clone(),
            (None, Some(card)) => serde_json::to_value(card)
                .map(|value| dumps_compact(&value, false))
                .unwrap_or_default(),
            (None, None) => "None".to_owned(),
        };
        let fingerprint: &str = self
            .renderer
            .as_ref()
            .map_or("", |renderer| renderer.fingerprint());
        image_version(&source, fingerprint)
    }

    async fn resolve(&self, item_id: String) -> Result<Option<SharePreviewSchema>, AppError> {
        let preview: Option<SharePreviewSchema> = self.resolver.resolve(item_id).await?;
        if let Some(preview) = &preview {
            preview.check_urls().map_err(|message| {
                tracing::error!(target: "tempest.share", "resolver answered a bad URL: {message}");
                AppError::default()
            })?;
        }
        Ok(preview)
    }
}

/// Build the share page and preview image routes.
///
/// `resolver` answers each item's preview; `public_url` is the absolute
/// `http(s)` origin the links are served from (`https://api.example.com`),
/// without the prefix: `og:url` and the generated `og:image` are built on
/// it. `fallback` is served when the resolver answers `None`; its `card`
/// and `version` are ignored, its `image_url` kept (a static brand image).
///
/// Crawlers send no credentials: an auth layer on this router makes every
/// preview the error page. A rate limit goes on with `Router::route_layer`.
///
/// # Errors
///
/// [`ShareRouterError`] when `public_url` is not absolute `http(s)`,
/// `prefix` does not start with `/`, or a fallback URL is not absolute
/// `http(s)`.
///
/// ```
/// use axum::Router;
/// use tempest_rust_sdk::share::{SharePreviewSchema, ShareRouterOptions, make_share_router};
///
/// let router: Router = make_share_router(
///     |_item_id: String| async move { Ok(None) },
///     "https://api.example.com",
///     SharePreviewSchema::new("BusCar", "Caronas entre cidades", "https://app.example.com"),
///     ShareRouterOptions::default(),
/// )
/// .unwrap();
/// ```
pub fn make_share_router(
    resolver: impl ShareResolver,
    public_url: &str,
    fallback: SharePreviewSchema,
    options: ShareRouterOptions,
) -> Result<Router, ShareRouterError> {
    let origin: String = require_absolute_http_url(public_url.trim_end_matches('/'))
        .map_err(ShareRouterError::PublicUrl)?;
    let prefix: String = options.prefix.trim_end_matches('/').to_owned();
    if !prefix.starts_with('/') {
        return Err(ShareRouterError::Prefix(options.prefix));
    }
    fallback.check_urls().map_err(ShareRouterError::Fallback)?;
    let cache_control: HeaderValue = HeaderValue::try_from(options.cache_control.as_str())
        .unwrap_or_else(|_| HeaderValue::from_static("no-store"));
    let has_renderer: bool = options.renderer.is_some();
    let config: Arc<Config> = Arc::new(Config {
        resolver: Arc::new(resolver),
        origin,
        prefix: prefix.clone(),
        fallback,
        renderer: options.renderer,
        page: RenderSharePageOptions {
            site_name: options.site_name,
            locale: options.locale,
            link_text: options.link_text,
            ..RenderSharePageOptions::default()
        },
        cache_control,
    });
    let for_page: Arc<Config> = Arc::clone(&config);
    let mut router: Router = Router::new().route(
        &format!("{prefix}/{{item_id}}"),
        get(move |Path(item_id): Path<String>| share_page(Arc::clone(&for_page), item_id)),
    );
    if has_renderer {
        router = router.route(
            &format!("{prefix}/{{item_id}}/og.png"),
            get(move |Path(item_id): Path<String>, headers: HeaderMap| {
                share_image(Arc::clone(&config), item_id, headers)
            }),
        );
    }
    Ok(router)
}

async fn share_page(config: Arc<Config>, item_id: String) -> Result<Response, AppError> {
    let preview: Option<SharePreviewSchema> = config.resolve(item_id.clone()).await?;
    let mut page: RenderSharePageOptions = config.page.clone();
    let (shown, url, image_url): (&SharePreviewSchema, String, Option<String>) = match &preview {
        None => (
            &config.fallback,
            config.page_url(&item_id),
            config.fallback.image_url.clone(),
        ),
        Some(preview) => {
            let url: String = preview
                .canonical_url
                .clone()
                .unwrap_or_else(|| config.page_url(&item_id));
            let mut image_url: Option<String> = preview.image_url.clone();
            if image_url.is_none() && config.renderer.is_some() && preview.card.is_some() {
                image_url = Some(format!(
                    "{}/og.png?v={}",
                    config.page_url(&item_id),
                    config.image_version(preview)
                ));
                page.image_width = Some(OG_IMAGE_WIDTH);
                page.image_height = Some(OG_IMAGE_HEIGHT);
            }
            (preview, url, image_url)
        }
    };
    let html: String = render_share_page(shown, &url, image_url.as_deref(), &page);
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (header::CACHE_CONTROL, config.cache_control.clone()),
        ],
        html,
    )
        .into_response())
}

async fn share_image(
    config: Arc<Config>,
    item_id: String,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let preview: Option<SharePreviewSchema> = config.resolve(item_id.clone()).await?;
    let (Some(preview), Some(renderer)) = (preview, config.renderer.clone()) else {
        return Ok(not_found(&config));
    };
    let Some(card) = preview.card.clone() else {
        return Ok(not_found(&config));
    };
    let etag: String = card_etag(renderer.as_ref(), &config.image_version(&preview), &item_id);
    let etag_value: HeaderValue =
        HeaderValue::try_from(etag.as_str()).map_err(|_| AppError::default())?;
    let if_none_match: Option<&str> = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if is_not_modified(if_none_match, None, Some(&etag), None) {
        let mut response: Response = StatusCode::NOT_MODIFIED.into_response();
        let response_headers: &mut HeaderMap = response.headers_mut();
        response_headers.insert(header::ETAG, etag_value);
        response_headers.insert(header::CACHE_CONTROL, config.cache_control.clone());
        return Ok(response);
    }
    let png: Vec<u8> = tokio::task::spawn_blocking(move || renderer.render(&card))
        .await
        .map_err(|_| AppError::default())??;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(PNG_MEDIA_TYPE),
            ),
            (header::ETAG, etag_value),
            (header::CACHE_CONTROL, config.cache_control.clone()),
        ],
        Body::from(png),
    )
        .into_response())
}

fn not_found(config: &Config) -> Response {
    (
        StatusCode::NOT_FOUND,
        [(header::CACHE_CONTROL, config.cache_control.clone())],
    )
        .into_response()
}
