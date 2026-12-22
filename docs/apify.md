# Apify: scraping e perfis do Instagram

Roda qualquer actor da Apify de forma síncrona e devolve os itens do dataset.
Em cima disso, um scraper do Instagram valida perfis e lê posts em schemas
tipados. É o porte de `tempest_fastapi_sdk.integrations.scraping.apify`,
comparado com o Python v1.0.0 em `tests/apify_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "settings"] }
```

O módulo fica na feature `http`, o mesmo extra do Python. `settings` só é
preciso para o `ApifySettings`.

## Rodar um actor

`run_actor_sync_items` espera a execução terminar. O token vai no cabeçalho
`Authorization`, nunca na URL.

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

O terceiro argumento troca o prazo só daquela chamada; `None` usa o do cliente
(120 s).

!!! warning "Cada execução custa dinheiro"
    Um prazo de leitura estourado não é repetido: a Apify pode já ter começado a
    execução, e repetir pagaria outra. Conexão recusada, `429` e `5xx`
    continuam sendo repetidos. Mude isso em
    `ApifyHttpClientOptions::retry_policy`.

## Perfis e posts do Instagram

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

`validate_profile` responde `exists: false` quando o actor não acha o perfil.
O scraper recebe qualquer `ApifyClientProtocol`: nos seus testes, implemente
o trait num tipo que devolve itens fixos.

## Normalizar um @

Sem rede nenhuma, `extract_instagram_username` aceita o handle, a URL ou um
texto com a URL dentro. Caminhos do próprio Instagram (`/reel/`, `/explore/`)
não são perfis.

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

## Erros

Falha nunca vira lista vazia. `ApifyError::Request` é um `502`
`APIFY_REQUEST_FAILED`, com o status da Apify em `details`;
`ApifyError::Invalid` é um argumento recusado antes de qualquer requisição.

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

## Diferente do Python

- `max_posts` é `u32`: negativo não compila.
- `https://notinstagram.com/loja` dentro de um texto não vira perfil. O Python
  devolve `loja`.
- Uma URL com colchetes soltos devolve `None`. O Python levanta `ValueError`.
- Conexão derrubada sem resposta não é repetida, pelo mesmo motivo do prazo de
  leitura.
- `FakeApifyClient` ainda não foi portado.

## Recapitulando

- `ApifyClient` roda qualquer actor; `InstagramApifyScraper` devolve schemas.
- O token só aparece no cabeçalho.
- Uma execução que pode ter começado não é repetida.
