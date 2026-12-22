# LinkedIn: publicar posts

Conecta a conta de um membro por OAuth 2.0 e publica posts, com link ou imagem,
no perfil dele ou numa página de empresa. É o porte de
`tempest_fastapi_sdk.integrations.social.linkedin`, comparado com o Python
v1.0.0 em `tests/linkedin_contract.rs`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1.0", features = ["http", "settings"] }
```

O módulo fica na feature `http`, o mesmo extra do Python. `settings` só é
preciso para o `LinkedInSettings`.

!!! info "Quer só fazer login com o LinkedIn?"
    Use o login social da feature `auth`. Esta página é sobre publicar com o
    token do membro.

## 1. Mandar o membro para o consentimento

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

Gere o `state` com um valor aleatório (`api::oauth::generate_oauth_state`),
guarde num cookie e compare no callback.

Por padrão a URL pede só os escopos pessoais. Para publicar numa página, passe
`LINKEDIN_ORGANIZATION_SCOPES`; o seu app precisa ter a *Community Management
API* aprovada, senão o LinkedIn recusa o consentimento inteiro.

## 2. Trocar o código pelo token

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

Guarde o token cifrado e o URN do membro. O `Debug` de `LinkedInTokenSchema`
não mostra os tokens, mas a serialização mostra: não devolva esse schema numa
rota.

## 3. Publicar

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
        "Olá, LinkedIn!",
        PublishPostOptions {
            content: Some(LinkedInPostContent::Media {
                media_urn,
                alt_text: Some("Equipe reunida".to_owned()),
            }),
            ..PublishPostOptions::default()
        },
    )
    .await?;
client.delete_post(&post.post_urn).await?;
# Ok(())
# }
```

Um post leva um link **ou** uma imagem, então `content` é um enum:
`LinkedInPostContent::Article` ou `LinkedInPostContent::Media`. Sem `content`,
o texto não pode ser vazio.

!!! warning "Um `POST` repetido pode publicar duas vezes"
    Como no Python, a política padrão repete depois de um prazo de leitura
    estourado ou de um `5xx`, e o LinkedIn pode já ter publicado. Se um post
    duplicado é pior que uma falha, tente uma vez só:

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

!!! tip "Fixe a versão da API"
    O LinkedIn aposenta cada versão mensal depois de cerca de um ano. Defina
    `LINKEDIN_API_VERSION` (`YYYYMM`) e atualize de tempos em tempos.

## Erros

```rust
use tempest_rust_sdk::integrations::social::linkedin::LinkedInError;

fn next_step(error: &LinkedInError) -> &'static str {
    match error {
        LinkedInError::Unauthorized(_) => "conectar de novo",
        LinkedInError::Forbidden(_) => "pedir permissão",
        LinkedInError::RateLimit(_) => "esperar",
        LinkedInError::Disabled(_) => "integração desligada",
        LinkedInError::Invalid(_) | LinkedInError::Api(_) => "falhou",
    }
}
assert_eq!(next_step(&LinkedInError::RateLimit(Default::default())), "esperar");
```

| Variante | Resposta | Quando |
| --- | --- | --- |
| `Unauthorized` | `502 LINKEDIN_UNAUTHORIZED` | token inválido ou expirado |
| `Forbidden` | `502 LINKEDIN_FORBIDDEN` | falta escopo ou permissão |
| `RateLimit` | `503 LINKEDIN_RATE_LIMITED` | limite atingido; veja `retry_after` |
| `Api` | `502 LINKEDIN_API_ERROR` | outra recusa, rede ou resposta ilegível |
| `Disabled` | `503 INTEGRATION_DISABLED` | `LINKEDIN_ENABLED=false` |
| `Invalid` | `500` | argumento recusado; nada foi enviado |

## Diferente do Python

- `article` com `media_urn`, ou `alt_text` sem imagem, não compila.
- Um `3xx` é erro. O Python trata como sucesso: `delete_post` diz que apagou e
  `upload_image` devolve o URN de uma imagem que não subiu.
- `Retry-After: nan` ou `inf` é descartado, porque não cabe em JSON.
- `FakeLinkedInClient` ainda não foi portado.

## Recapitulando

- `LinkedInOAuthClient` leva do consentimento ao token e ao `person_urn`.
- `LinkedInClient` publica, sobe imagem e apaga.
- `LinkedInError` separa o que fazer em cada recusa.
