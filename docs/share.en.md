# Link previews (share)

Whoever pastes `https://api.example.com/s/42` into WhatsApp, Telegram or X
sees a card with title, description and image; whoever clicks lands in the
app. `make_share_router` serves both: an HTML page with the Open Graph and
Twitter Card tags, which sends the browser to the app, and (with a renderer)
the card's `og.png` image, with `ETag` and `304`. It is the port of
`tempest_fastapi_sdk.share`; every page and every header is compared byte
for byte with Python.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["share"] }
```

## The preview

`SharePreviewSchema` is what the messenger's crawler reads. Every URL in
it must be an absolute `http`/`https` URL with a host, read as Python's
`urlsplit` reads it: a `javascript:` in `redirect_url` does not pass. In
`ShareCardSchema`, the content of the image, every text becomes a single
line (repeated spaces and line breaks collapse).

```rust
use serde_json::json;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::share::{ShareCardSchema, SharePreviewSchema, require_absolute_http_url};

let card = ShareCardSchema::model_validate(&json!({
    "title": "Carona  Teresina\n→ Fortaleza",
    "chips": ["R$ 80", "  "],
}))
.unwrap();
assert_eq!(card.title, "Carona Teresina → Fortaleza");
assert_eq!(card.chips, ["R$ 80"]);

assert!(SharePreviewSchema::model_validate(&json!({
    "title": "T",
    "description": "D",
    "redirect_url": "javascript:alert(1)",
}))
.is_err());
assert_eq!(
    require_absolute_http_url("ftp://example.com").unwrap_err(),
    "must be an absolute http(s) URL with a host, got 'ftp://example.com'"
);
```

## The router

The resolver gets the id from the path and answers `Ok(Some(preview))`, or
`Ok(None)` when the item does not exist or must not be shown: the page then
goes out with the `fallback` preview, without an image. An `Err` is
answered as the error it is.

```rust
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use tempest_rust_sdk::share::{SharePreviewSchema, ShareRouterOptions, make_share_router};
use tower::ServiceExt;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let app = make_share_router(
    |item_id: String| async move {
        Ok((item_id == "1").then(|| {
            SharePreviewSchema::new(
                "Carona Teresina → Fortaleza",
                "Sexta, 18h",
                "https://app.example.com/caronas/1",
            )
        }))
    },
    "https://api.example.com",
    SharePreviewSchema::new("BusCar", "Caronas entre cidades", "https://app.example.com"),
    ShareRouterOptions {
        site_name: Some("BusCar".to_owned()),
        link_text: "Abrir".to_owned(),
        ..ShareRouterOptions::default()
    },
)
.unwrap();

let response = app
    .oneshot(Request::get("/s/1").body(Body::empty()).unwrap())
    .await
    .unwrap();
assert_eq!(response.status(), StatusCode::OK);
assert_eq!(response.headers()["cache-control"], "public, max-age=600");
let html = String::from_utf8(to_bytes(response.into_body(), usize::MAX).await.unwrap().to_vec())
    .unwrap();
assert!(html.contains(r#"<meta property="og:title" content="Carona Teresina → Fortaleza">"#));
assert!(html.contains(r#"<link rel="canonical" href="https://api.example.com/s/1">"#));
assert!(html.contains(r#"<meta http-equiv="refresh" content="0; url=https://app.example.com/caronas/1">"#));
# });
```

`public_url` is the API's public origin, because the crawler needs an
absolute URL and the request's `Host` cannot be trusted behind a proxy.
Every text is escaped as Python's `html.escape` does. `HEAD` is served too
(some messengers' crawlers ask before downloading).

## The card image

With `ShareRouterOptions::renderer`, a preview carrying a `card` gets
`<prefix>/<id>/og.png`. The drawing is yours: `ShareCardRenderer` asks for
the PNG and a `fingerprint` of everything that changes the pixels (colors,
font, logo). The router calls `render` on a blocking thread, answers with a
weak `ETag` (`card_etag`) and returns `304` for a matching
`If-None-Match`. The image URL carries `?v=`, which changes when the item,
the `version` or the `fingerprint` change, so the messenger's cache renews
itself.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::share::{OG_IMAGE_HEIGHT, OG_IMAGE_WIDTH, ShareCardRenderer, ShareCardSchema, card_etag};

struct Flat;

impl ShareCardRenderer for Flat {
    fn fingerprint(&self) -> &str {
        "brand-v1"
    }

    fn render(&self, card: &ShareCardSchema) -> Result<Vec<u8>, AppError> {
        Ok(card.title.as_bytes().to_vec())
    }
}

assert_eq!((OG_IMAGE_WIDTH, OG_IMAGE_HEIGHT), (1200, 630));
assert!(card_etag(&Flat, "2026-11-23", "42").starts_with("W/\""));
```

`render_share_page` writes the same page outside the router, for whoever
serves the HTML some other way.

## Different from Python

- The Pillow drawing (the concrete `ShareCardRenderer`, `ShareFrameRenderer`,
  `render_qr`, `LAYOUTS`, `MAX_PHOTO_PIXELS`, the QR constants and the
  `image` extra) is not ported: it needs image, font and QR crates, and
  pixels do not compare byte for byte with Python (D50). `ShareCardRenderer`
  is the trait the router reads; `ShareFrameSchema` and
  `ShareFrameLayoutEnum` are here for whoever draws.
- `make_share_router` has no `tags`, `dependencies` or
  `include_in_schema`: use `route_layer` on the returned `Router`.
- A preview or fallback built as a literal with an invalid URL is refused:
  the fallback in `make_share_router` (`ShareRouterError::Fallback`), the
  resolver's preview with a `500`. Python writes the page with it.
- An id with `%2F` is served as `a/b`; Python answers `404`. An id with a
  byte that is not UTF-8 (`%FF`) is a `400`; Python reads it as `U+FFFD`.

## Recap

- `SharePreviewSchema` and `ShareCardSchema`: URLs and texts checked as Python does.
- `make_share_router`: an Open Graph page at `<prefix>/<id>`, with fallback.
- `ShareCardRenderer`: `og.png` with `ETag`, `304` and a `?v=` that renews.
