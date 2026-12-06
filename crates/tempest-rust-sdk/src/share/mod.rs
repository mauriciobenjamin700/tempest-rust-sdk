//! Link previews for shared items: the Open Graph page and its card image,
//! behind the `share` feature. Python's `share`.
//!
//! A link shared on WhatsApp, Telegram, Instagram or X becomes a preview
//! built from the Open Graph tags of the HTML the URL returns, fetched by a
//! crawler that runs no JavaScript. [`make_share_router`] serves that HTML
//! per item, from a resolver the service writes, and, with a
//! [`ShareCardRenderer`], the 1200x630 PNG the preview shows.
//!
//! The Pillow drawing of Python's `ShareCardRenderer`, `ShareFrameRenderer`
//! and `render_qr` is not ported (D50): the renderer is a trait the
//! service implements.

mod card;
mod page;
mod router;
mod schemas;

pub use card::{OG_IMAGE_HEIGHT, OG_IMAGE_WIDTH, ShareCardRenderer, card_etag};
pub use page::{RenderSharePageOptions, render_share_page};
pub use router::{
    PNG_MEDIA_TYPE, ShareResolver, ShareResolverFuture, ShareRouterError, ShareRouterOptions,
    make_share_router,
};
pub use schemas::{
    ALLOWED_URL_SCHEMES, ShareCardLineSchema, ShareCardSchema, ShareFrameLayoutEnum,
    ShareFrameSchema, SharePreviewSchema, collapse_whitespace, require_absolute_http_url,
};
