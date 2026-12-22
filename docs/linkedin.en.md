# LinkedIn: publish posts

Connect a member's account with OAuth 2.0 and publish posts, with a link or an
image, on their profile or on a company page. Port of
`tempest_fastapi_sdk.integrations.social.linkedin`, compared with Python v1.0.0
in `tests/linkedin_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "settings"] }
```

The module is behind the `http` feature, the same extra as Python. `settings`
is only needed for `LinkedInSettings`.

!!! info "Only want to log in with LinkedIn?"
    Use the social login of the `auth` feature. This page is about publishing
    with the member's token.

## 1. Send the member to the consent page

```rust
use tempest_rust_sdk::integrations::social::linkedin::{
    AuthorizationUrlOptions, LinkedInOAuthClient, LinkedInOAuthClientOptions,
};
use tempest_rust_sdk::settings::{BaseAppSettings, LinkedInSettings, SettingsSources};

let settings = LinkedInSettings::load_from(
    SettingsSources::new()
        .with_env("LINKEDIN_CLIENT_ID", "app-id")
        .with_env("LINKEDIN_CLIENT_SECRET", "app-secret"),
)
.unwrap();
let options: LinkedInOAuthClientOptions = settings.linkedin_oauth_kwargs().into();
let oauth = LinkedInOAuthClient::new(options).unwrap();

let url: String = oauth
    .authorization_url(&AuthorizationUrlOptions {
        redirect_uri: "https://app.example.com/linkedin/callback".to_owned(),
        state: "random-state".to_owned(),
        ..AuthorizationUrlOptions::default()
    })
    .unwrap();
assert!(url.starts_with("https://www.linkedin.com/oauth/v2/authorization?response_type=code"));
assert!(url.ends_with("scope=openid+profile+w_member_social"));
```

Make the `state` a random value (`api::oauth::generate_oauth_state`), keep it in
a cookie and compare it in the callback.

By default the URL asks only for the personal scopes. To publish on a page, pass
`LINKEDIN_ORGANIZATION_SCOPES`; your app needs the *Community Management API*
approved, otherwise LinkedIn refuses the whole consent.

## 2. Exchange the code for the token

```rust
use tempest_rust_sdk::integrations::social::linkedin::{LinkedInError, LinkedInOAuthClient};

async fn connect(
    oauth: &LinkedInOAuthClient,
    code: &str,
) -> Result<(String, String), LinkedInError> {
    let token = oauth
        .exchange_code(code, "https://app.example.com/linkedin/callback")
        .await?;
    let member = oauth.get_userinfo(&token.access_token).await?;
    Ok((token.access_token, member.person_urn()))
}
# let _ = connect;
```

Store the token encrypted, and the member's URN. The `Debug` of
`LinkedInTokenSchema` hides the tokens, but serializing it does not: do not
answer that schema from a route.

## 3. Publish

```rust
use tempest_rust_sdk::integrations::social::linkedin::{
    LinkedInClient, LinkedInClientOptions, LinkedInHttpClientOptions, LinkedInPostContent,
    PublishPostOptions, UploadImageOptions, linkedin_http_client,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let http = linkedin_http_client("access-token", LinkedInHttpClientOptions::default())?;
let client = LinkedInClient::new(http, LinkedInClientOptions::default());
let author = "urn:li:person:abc123";

let media_urn: String = client
    .upload_image(author, std::fs::read("photo.jpg")?, UploadImageOptions::default())
    .await?;
let post = client
    .publish_post(
        author,
        "Hello, LinkedIn!",
        PublishPostOptions {
            content: Some(LinkedInPostContent::Media {
                media_urn,
                alt_text: Some("The team together".to_owned()),
            }),
            ..PublishPostOptions::default()
        },
    )
    .await?;
client.delete_post(&post.post_urn).await?;
# Ok(())
# }
```

A post carries a link **or** an image, so `content` is an enum:
`LinkedInPostContent::Article` or `LinkedInPostContent::Media`. Without
`content`, the text cannot be empty.

!!! warning "A retried `POST` may publish twice"
    As in Python, the default policy retries after a read timeout or a `5xx`,
    and LinkedIn may already have published. If a duplicate post is worse than a
    failure, try only once:

```rust
use tempest_rust_sdk::integrations::social::linkedin::{
    LinkedInHttpClientOptions, linkedin_http_client,
};
use tempest_rust_sdk::retry::RetryPolicy;

let http = linkedin_http_client(
    "access-token",
    LinkedInHttpClientOptions {
        retry_policy: Some(RetryPolicy {
            max_attempts: std::num::NonZeroU32::MIN,
            ..RetryPolicy::default()
        }),
        ..LinkedInHttpClientOptions::default()
    },
)
.unwrap();
# let _ = http;
```

!!! tip "Pin the API version"
    LinkedIn retires each monthly version after about a year. Set
    `LINKEDIN_API_VERSION` (`YYYYMM`) and update it from time to time.

## Errors

```rust
use tempest_rust_sdk::integrations::social::linkedin::LinkedInError;

fn next_step(error: &LinkedInError) -> &'static str {
    match error {
        LinkedInError::Unauthorized(_) => "connect again",
        LinkedInError::Forbidden(_) => "ask for permission",
        LinkedInError::RateLimit(_) => "wait",
        LinkedInError::Disabled(_) => "integration off",
        LinkedInError::Invalid(_) | LinkedInError::Api(_) => "failed",
    }
}
assert_eq!(next_step(&LinkedInError::RateLimit(Default::default())), "wait");
```

| Variant | Answer | When |
| --- | --- | --- |
| `Unauthorized` | `502 LINKEDIN_UNAUTHORIZED` | invalid or expired token |
| `Forbidden` | `502 LINKEDIN_FORBIDDEN` | a scope or permission is missing |
| `RateLimit` | `503 LINKEDIN_RATE_LIMITED` | limit reached; see `retry_after` |
| `Api` | `502 LINKEDIN_API_ERROR` | another refusal, network or unreadable answer |
| `Disabled` | `503 INTEGRATION_DISABLED` | `LINKEDIN_ENABLED=false` |
| `Invalid` | `500` | refused argument; nothing was sent |

## Different from Python

- `article` with `media_urn`, or `alt_text` without an image, does not compile.
- A `3xx` is an error. Python takes it as a success: `delete_post` says it
  deleted, and `upload_image` answers the URN of an image that was not uploaded.
- `Retry-After: nan` or `inf` is dropped, because JSON cannot hold it.
- `FakeLinkedInClient` is not ported yet.

## Recap

- `LinkedInOAuthClient` goes from the consent to the token and the `person_urn`.
- `LinkedInClient` publishes, uploads images and deletes.
- `LinkedInError` tells what to do about each refusal.
