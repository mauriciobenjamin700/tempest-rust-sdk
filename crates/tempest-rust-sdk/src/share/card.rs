//! The preview image of a share page: Python's `share/card.py`, minus the
//! Pillow drawing (D50).
//!
//! The router needs two things of a renderer: a fingerprint of everything
//! that changes the pixels (colors, fonts, logo), which enters the image
//! `ETag` and `?v=`, and the PNG bytes of a card. [`ShareCardRenderer`] is
//! that contract; the service brings the drawing.

use super::schemas::ShareCardSchema;
use crate::AppError;
use crate::encoding::sha256_hex;

/// Width Open Graph recommends for `summary_large_image` previews.
pub const OG_IMAGE_WIDTH: u32 = 1200;

/// Height Open Graph recommends for `summary_large_image` previews.
pub const OG_IMAGE_HEIGHT: u32 = 630;

/// Draws share cards as [`OG_IMAGE_WIDTH`] x [`OG_IMAGE_HEIGHT`] PNG.
///
/// Python's `ShareCardRenderer` is a Pillow class; here it is the contract
/// the router reads, and the drawing is the implementor's. Rendering is
/// CPU-bound and synchronous: the router calls [`render`](Self::render) on
/// a blocking thread.
pub trait ShareCardRenderer: Send + Sync + 'static {
    /// Hash of everything that changes the pixels (colors, fonts, logo).
    ///
    /// Enters the image `ETag` and `?v=`, so changing the brand
    /// invalidates cached cards even when the item did not change.
    fn fingerprint(&self) -> &str;

    /// Draw `card` as a PNG.
    ///
    /// # Errors
    ///
    /// Any failure; the router answers it as the error it is (a `500` for
    /// the default [`AppError`]).
    fn render(&self, card: &ShareCardSchema) -> Result<Vec<u8>, AppError>;
}

/// The weak `ETag` of a card: `W/"<32 hex>"` of the renderer's
/// fingerprint, the item and the version.
///
/// Weak because two replicas with different font rasterizers can draw
/// different bytes for the same card: the tag says "same content", not
/// "same bytes".
///
/// ```
/// use tempest_rust_sdk::share::{ShareCardRenderer, ShareCardSchema, card_etag};
/// use tempest_rust_sdk::AppError;
///
/// struct Flat;
///
/// impl ShareCardRenderer for Flat {
///     fn fingerprint(&self) -> &str {
///         "brand-v1"
///     }
///
///     fn render(&self, _card: &ShareCardSchema) -> Result<Vec<u8>, AppError> {
///         Ok(Vec::new())
///     }
/// }
///
/// assert!(card_etag(&Flat, "2026-11-23", "42").starts_with("W/\""));
/// ```
#[must_use]
pub fn card_etag(renderer: &dyn ShareCardRenderer, version: &str, item_id: &str) -> String {
    let digest: String = sha256_hex(&[renderer.fingerprint(), item_id, version].join("\0"));
    format!("W/\"{}\"", &digest[..32])
}

/// The value of `?v=` on the generated image URL: 16 hex of the version
/// (or of the card's JSON when there is none) and of the renderer.
pub(crate) fn image_version(source: &str, fingerprint: &str) -> String {
    sha256_hex(&format!("{source}\0{fingerprint}"))[..16].to_owned()
}
