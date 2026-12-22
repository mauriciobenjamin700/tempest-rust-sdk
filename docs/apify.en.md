# Apify: scraping and Instagram profiles

Run any Apify actor synchronously and get its dataset items. On top of that,
an Instagram scraper checks profiles and reads posts into typed schemas. Port
of `tempest_fastapi_sdk.integrations.scraping.apify`, compared with Python
v1.0.0 in `tests/apify_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "settings"] }
```

The module is behind the `http` feature, the same extra as Python. `settings`
is only needed for `ApifySettings`.

## Run an actor

`run_actor_sync_items` waits for the run to finish. The token goes in the
`Authorization` header, never in the URL.

```rust
use serde_json::{Map, json};
use tempest_rust_sdk::integrations::scraping::apify::{ApifyClient, ApifyItem, apify_http_client};
use tempest_rust_sdk::settings::{ApifySettings, BaseAppSettings, SettingsSources};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let settings = ApifySettings::load_from(
    SettingsSources::new().with_env("APIFY_API_TOKEN", "apify_api_test"),
)?;
let kwargs = settings.apify_http_kwargs();
let client = ApifyClient::new(apify_http_client(&kwargs.api_token, (&kwargs).into())?);

let input = Map::from_iter([("startUrls".to_owned(), json!([{"url": "https://example.com"}]))]);
let items: Vec<ApifyItem> = client
    .run_actor_sync_items("apify/web-scraper", &input, Some(60.0))
    .await?;
println!("{}", items.len());
# Ok(())
# }
```

The third argument changes the timeout of that call only; `None` uses the
client's (120 s).

!!! warning "Every run costs money"
    A read timeout is not retried: Apify may already have started the run, and
    a retry would pay for another. A refused connection, `429` and `5xx` are
    still retried. Change that in `ApifyHttpClientOptions::retry_policy`.

## Instagram profiles and posts

```rust
use std::sync::Arc;

use tempest_rust_sdk::integrations::scraping::apify::{
    ApifyClient, ApifyHttpClientOptions, InstagramApifyScraper, InstagramApifyScraperOptions,
    ScrapeProfilePostsOptions, apify_http_client,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let http = apify_http_client("apify_api_test", ApifyHttpClientOptions::default())?;
let scraper = InstagramApifyScraper::new(
    Arc::new(ApifyClient::new(http)),
    &InstagramApifyScraperOptions::default(),
)?;

let profile = scraper.validate_profile("@loja").await?;
if profile.exists && !profile.is_private {
    let posts = scraper
        .scrape_profile_posts("loja", ScrapeProfilePostsOptions { max_posts: 5 })
        .await?;
    println!("{}", posts.len());
}
# Ok(())
# }
```

`validate_profile` answers `exists: false` when the actor does not find the
profile. The scraper takes any `ApifyClientProtocol`: in your tests, implement
the trait on a type that answers fixed items.

## Normalize a handle

With no network at all, `extract_instagram_username` takes the handle, the URL
or a text with the URL in it. Instagram's own paths (`/reel/`, `/explore/`) are
not profiles.

```rust
use tempest_rust_sdk::integrations::scraping::apify::{
    extract_instagram_username, instagram_profile_url,
};

assert_eq!(extract_instagram_username("@Loja.Exemplo").as_deref(), Some("loja.exemplo"));
assert_eq!(
    extract_instagram_username("https://www.instagram.com/loja/?hl=pt").as_deref(),
    Some("loja"),
);
assert_eq!(extract_instagram_username("https://www.instagram.com/reel/abc/"), None);
assert_eq!(
    instagram_profile_url("loja").unwrap(),
    "https://www.instagram.com/loja/",
);
```

## Errors

A failure is never an empty list. `ApifyError::Request` is a `502`
`APIFY_REQUEST_FAILED`, with Apify's status in `details`;
`ApifyError::Invalid` is an argument refused before any request.

```rust
use tempest_rust_sdk::exceptions::{AppError, ApifyRequestException};
use tempest_rust_sdk::integrations::scraping::apify::{ApifyError, normalize_actor_id};

assert_eq!(normalize_actor_id("apify/web-scraper").unwrap(), "apify~web-scraper");
assert!(matches!(normalize_actor_id("../users"), Err(ApifyError::Invalid(_))));

let error: AppError = ApifyRequestException {
    upstream_status: Some(402),
    ..ApifyRequestException::default()
}
.into();
assert_eq!((error.status_code, error.code.as_ref()), (502, "APIFY_REQUEST_FAILED"));
```

## Different from Python

- `max_posts` is a `u32`: a negative one does not compile.
- `https://notinstagram.com/loja` inside a text is not a profile. Python
  answers `loja`.
- A URL with stray brackets answers `None`. Python raises `ValueError`.
- A connection dropped without an answer is not retried, for the same reason
  as the read timeout.
- `FakeApifyClient` is not ported yet.

## Recap

- `ApifyClient` runs any actor; `InstagramApifyScraper` answers schemas.
- The token is only ever in the header.
- A run that may have started is not retried.
