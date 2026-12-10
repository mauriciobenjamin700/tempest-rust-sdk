# Login social (OAuth/OIDC)

Com `AUTH_OAUTH_ENABLED`, o `make_auth_router` monta o login por provedor
do Python: o redirecionamento para a tela de consentimento, o callback que
troca o código e abre a sessão, a rota que aceita um token que o app nativo
já tem e a lista de identidades vinculadas. Status, corpos, cookies, os
pedidos feitos ao provedor e as linhas gravadas são os do
`tempest-fastapi-sdk`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "http"] }
```

Os clientes de provedor (`GoogleOAuthClient`, `GitHubOAuthClient`,
`OidcProvider`) ficam em `api::oauth` e falam com o provedor pelo
[cliente HTTP](http-client.md) do SDK.

## O model e as tabelas

O usuário precisa de uma coluna `name`: o callback cria contas e grava o
nome que o provedor informa. As identidades ficam em
`db::user_oauth_account_model` (tabela `user_oauth_accounts`): uma linha por
par `(provider, subject)`, no máximo uma por provedor em cada usuário.

```rust
use sea_orm::{ConnectionTrait, DatabaseConnection};
use tempest_rust_sdk::db::user_oauth_account_model;

async fn create_indexes(db: &DatabaseConnection) -> Result<(), sea_orm::DbErr> {
    for index in user_oauth_account_model::unique_indexes() {
        db.execute(&index).await?;
    }
    Ok(())
}
```

`create_table_from_entity` não cria os dois `UNIQUE` compostos (o SeaORM
aceita um `unique_key` por coluna): `unique_indexes()` devolve os dois, com
os nomes do Python, para a migração rodar.

O serviço liga a tabela com `oauth_accounts: true` em
`UserAuthServiceOptions`. É o `oauth_account_model=` do Python: a tabela é
fixa, como a dos códigos de recuperação.

## Registrando provedores

`AuthRouterOptions::oauth_clients` mapeia a chave da URL para o cliente:
`"google"` serve `/auth/oauth/google/login`. Qualquer tipo que implemente
`OAuthClient` entra, inclusive um provedor que o SDK não traz. O exemplo
abaixo usa um provedor em memória para rodar sem rede.

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {
#         pub name: Option<String>,
#     }
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::Value;
use tempest_rust_sdk::api::oauth::{OAuthClient, OAuthTokens, OAuthUser};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_oauth_account_model};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

struct Demo;

impl OAuthClient for Demo {
    fn provider_name(&self) -> &str {
        "demo"
    }

    fn build_authorize_url(&self, state: &str, _extra: &[(&str, &str)]) -> String {
        format!("https://id.example.com/authorize?state={state}")
    }

    fn exchange_code<'a>(&'a self, code: &'a str) -> BoxFuture<'a, Result<OAuthTokens, AppError>> {
        Box::pin(async move { Ok(OAuthTokens::presented(&format!("at-{code}"), "Bearer")) })
    }

    fn fetch_user<'a>(&'a self, _tokens: &'a OAuthTokens) -> BoxFuture<'a, Result<OAuthUser, AppError>> {
        Box::pin(async move {
            Ok(OAuthUser {
                provider: "demo".to_owned(),
                subject: "42".to_owned(),
                email: Some("ana@example.com".to_owned()),
                email_verified: Some(true),
                name: Some("Ana".to_owned()),
                ..OAuthUser::default()
            })
        })
    }
}

async fn get(app: &Router, path: &str, header: Option<(&str, String)>) -> (u16, Vec<String>, Value) {
    let mut request = Request::get(path);
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    let response = app.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
    let status = response.status().as_u16();
    let mut headers: Vec<String> = Vec::new();
    for name in ["location", "set-cookie"] {
        if let Some(value) = response.headers().get(name) {
            headers.push(value.to_str().unwrap().to_owned());
        }
    }
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap().clone();
let schema = Schema::new(DbBackend::Sqlite);
for table in [
    schema.create_table_from_entity(user::Entity),
    schema.create_table_from_entity(user_oauth_account_model::Entity),
] {
    db.execute(&table).await.unwrap();
}
for index in user_oauth_account_model::unique_indexes() {
    db.execute(&index).await.unwrap();
}

let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([("AUTH_OAUTH_ENABLED", "true")])).unwrap(),
    JwtSettings::load_from(SettingsSources::new().with_envs([
        ("JWT_SECRET", "a-secret-with-at-least-32-bytes!!"),
    ]))
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        oauth_accounts: true,
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let mut clients: BTreeMap<String, Arc<dyn OAuthClient>> = BTreeMap::new();
clients.insert("demo".to_owned(), Arc::new(Demo));
let app: Router = make_auth_router(
    service,
    db,
    AuthRouterOptions { oauth_clients: clients, ..AuthRouterOptions::default() },
);

let (status, headers, _) = get(&app, "/auth/oauth/demo/login", None).await;
assert_eq!(status, 302);
let state = headers[0].split("state=").nth(1).unwrap().to_owned();
let cookie = headers[1].split(';').next().unwrap().to_owned();
assert_eq!(cookie, format!("oauth_state=demo:{state}"));

let callback = format!("/auth/oauth/demo/callback?code=c1&state={state}");
let (status, _, session) = get(&app, &callback, Some(("cookie", cookie))).await;
assert_eq!(status, 200);
let access = session["access_token"].as_str().unwrap();

let (status, _, accounts) = get(&app, "/auth/oauth/accounts", Some(("authorization", format!("Bearer {access}")))).await;
assert_eq!(status, 200);
assert_eq!(accounts[0]["provider"], "demo");
assert_eq!(accounts[0]["subject"], "42");
# }
```

Sem cliente registrado, sem `oauth_accounts` ou sem a coluna `name`, o
`make_auth_router` entra em pânico na montagem, com a frase do
`RuntimeError` do Python.

## As rotas

| Rota | Autenticação | Resposta |
| --- | --- | --- |
| `GET /auth/oauth/{provider}/login` | nenhuma | `302` para o provedor, com o cookie de state (`<provider>:<state>`, `HttpOnly`, `SameSite=Lax`, `Path` do prefixo) |
| `GET /auth/oauth/{provider}/callback` | cookie de state | `200` com a sessão (ou o desafio do MFA); apaga o cookie de state |
| `POST /auth/oauth/{provider}/token` | token do provedor no corpo | `200` com a sessão, depois de conferir para quem o token foi emitido |
| `GET /auth/oauth/accounts` | access token | as identidades do usuário, da mais antiga para a mais nova; `[]` sem nenhuma |
| `POST /auth/oauth/accounts/unlink` | access token | `204`; `404 OAUTH_ACCOUNT_NOT_LINKED` quando o provedor não está vinculado |

O callback confere, nesta ordem: provedor registrado (`404
OAUTH_PROVIDER_NOT_CONFIGURED`), `error` do provedor (`401
OAUTH_PROVIDER_DENIED`), `state` igual ao do cookie em tempo constante
(`401 OAUTH_STATE_MISMATCH`) e `code` presente (`422 OAUTH_CODE_MISSING`).
Depois troca o código, lê o perfil e abre a sessão com `amr` `["ext"]`. Uma
conta com MFA recebe `mfa_required: true` e o `mfa_token`, como no
[login com senha](auth-mfa.md). `AUTH_OAUTH_STATE_COOKIE_NAME` e
`AUTH_OAUTH_STATE_TTL_SECONDS` dão o nome e a vida do cookie.

A rota de token só aceita provedor que sabe dizer para quem o token foi
emitido (`OAuthClient::audience_verifier`). Os três clientes do SDK sabem;
um `OidcProvider` sem `tokeninfo_url` nem `introspection_url` responde
`501 OAUTH_AUDIENCE_UNVERIFIABLE`. Aceitar sem conferir deixaria um token
emitido para qualquer outro app abrir sessão aqui.

## De perfil a usuário

`login_with_oauth` (e `authenticate_oauth`, que não emite tokens) resolve a
identidade nesta ordem:

1. o par `(provider, subject)` já vinculado: a única busca que autentica;
2. com `AUTH_OAUTH_LINK_BY_VERIFIED_EMAIL`, uma conta com o mesmo e-mail,
   só se o provedor afirma que verificou o endereço **e** a conta já o
   provou aqui (`email_verified_at`). Sem as duas provas, `409
   OAUTH_EMAIL_TAKEN` ou `409 OAUTH_EMAIL_UNVERIFIED`;
3. uma conta nova, ativa e verificada, quando a criação é permitida
   (`AUTH_OAUTH_ALLOW_ACCOUNT_CREATION`, que por padrão segue
   `AUTH_SIGNUP_ENABLED`) e o provedor verificou o e-mail. Sem criação,
   `403 OAUTH_REGISTRATION_DISABLED`. A senha é aleatória; o nome é o do
   provedor ou `"Você"` / `"You"`.

Em todo login a linha da identidade é atualizada com o perfil e as duas
`last_login_at` são carimbadas. Conta inativa responde `401
OAUTH_ACCOUNT_INACTIVE`.

## Os clientes do SDK

| Cliente | Troca de código | Perfil | Conferência do token |
| --- | --- | --- | --- |
| `GoogleOAuthClient` | `oauth2.googleapis.com/token` | `openidconnect.googleapis.com/v1/userinfo` | `tokeninfo` (`aud`, `azp`, `client_id`) |
| `GitHubOAuthClient` | `github.com/login/oauth/access_token` | `GET /user` e `GET /user/emails` (o e-mail primário verificado) | `POST /applications/{client_id}/token` com Basic auth |
| `OidcProvider` | `token_url` | `userinfo_url` (`sub`, senão `id`) | `tokeninfo_url` **ou** `introspection_url` (RFC 7662) |

`extra_audiences` aceita os outros `client_id` do mesmo app (o Android de um
app web, por exemplo). `with_endpoints` troca as URLs do Google e do GitHub,
para um ambiente de teste. `OidcProvider::new` recusa `tokeninfo_url` e
`introspection_url` juntos.

Falha do provedor é `502 OAUTH_ERROR` (troca ou perfil recusados) ou `502
OAUTH_PROVIDER_UNAVAILABLE` (introspecção fora do ar, com `reason`); token
recusado é `401 OAUTH_TOKEN_REJECTED`, token de outro app `401
OAUTH_TOKEN_AUDIENCE_MISMATCH`.

## Verificação offline: `OidcTokenVerifier`

Com a feature `oidc`, o `OidcProvider` confere o token de acesso **sem ir ao
provedor**: o realm assina o token com a chave privada e publica a metade
pública num JWK Set; o `OidcTokenVerifier` busca o set uma vez, guarda em
cache e confere assinatura, `iss`, `exp`/`nbf`/`iat` e o público (`aud`,
`azp` ou `client_id`) localmente.

```rust
use std::sync::Arc;
use tempest_rust_sdk::api::oauth::{
    OAuthClientOptions, OidcProvider, OidcProviderOptions, OidcTokenVerifier,
    OidcTokenVerifierOptions,
};

let realm: &str = "https://sso.example.com/realms/main";
let verifier = OidcTokenVerifier::new(
    realm,
    format!("{realm}/protocol/openid-connect/certs"),
    OidcTokenVerifierOptions {
        algorithms: vec!["RS256".to_owned(), "ES256".to_owned()],
        leeway: 30.0,
        ..OidcTokenVerifierOptions::default()
    },
)
.unwrap();
let keycloak = OidcProvider::new(OidcProviderOptions {
    client: OAuthClientOptions {
        client_id: "web".to_owned(),
        client_secret: "secret".to_owned(),
        redirect_uri: "https://app.example.com/auth/oauth/keycloak/callback".to_owned(),
        extra_audiences: vec!["mobile".to_owned()],
        ..OAuthClientOptions::default()
    },
    authorize_url: format!("{realm}/protocol/openid-connect/auth"),
    token_url: format!("{realm}/protocol/openid-connect/token"),
    provider_name: Some("oidc:keycloak".to_owned()),
    token_verifier: Some(Arc::new(verifier)),
    ..OidcProviderOptions::default()
})
.unwrap();
# let _ = keycloak;
```

Com o `token_verifier`, `verify_token_audience` e `fetch_user` leem os
claims verificados (o `fetch_user` só tem `email`/`name` se o realm os puser
no token de acesso). Sem ele, vale a introspecção ou o tokeninfo, como antes.

A falha diz de quem é a culpa:

| Caso | Resposta | `details.reason` |
| --- | --- | --- |
| Não é JWT, `alg` fora da lista, sem `kid` | `401 OAUTH_TOKEN_REJECTED` | `malformed`, `algorithm`, `no kid` |
| `kid` que o set não tem | `401 OAUTH_TOKEN_REJECTED` | `unknown kid` |
| Assinatura, `iss`, `exp`, claim faltando | `401 OAUTH_TOKEN_REJECTED` | o nome da exceção do PyJWT (`ExpiredSignatureError`) |
| Token de outro cliente | `401 OAUTH_TOKEN_AUDIENCE_MISMATCH` | `audience` |
| Set fora do ar, não-2xx ou inválido | `502 OAUTH_PROVIDER_UNAVAILABLE` | `unreachable`, `status 503`, `not json`, `no signing key` |

`details.issuer` acompanha toda recusa. O set vale `lifespan` (300 s); um
`kid` desconhecido força nova busca, mas no máximo uma a cada
`min_refresh_interval` (60 s), e uma falha de busca se repete sem nova
requisição até esse intervalo passar. `ALWAYS_REQUIRED_CLAIMS` (`exp`,
`iss`, `sub`) entra sempre; `required_claims` acrescenta outros.

!!! note "Algoritmos"
    O crate verifica `RS256`/`RS384`/`RS512`, `PS256`/`PS384`/`PS512`,
    `ES256` e `EdDSA` (Ed25519). Outro nome em `algorithms` (`ES384`,
    `HS256`) é recusado no `new`; uma chave dessas no JWK Set é guardada e
    recusa com `InvalidKeyError` o token que apontar para ela.

## Diferente do Python

- A tabela de identidades é fixa e se liga com `oauth_accounts: true`, no
  lugar do `oauth_account_model=`.
- Falta de configuração é pânico no `make_auth_router`, não `RuntimeError`;
  `OidcProvider::new` devolve `Err` no lugar do `ValueError`.
- Um claim de texto que não é string (`"email": 42`) vira o `str()` do
  Python (`"42"`). No Python o valor segue cru e quebra no `strip()` do
  e-mail.
- O `OidcTokenVerifier` verifica só os algoritmos da nota acima, e recusa
  os outros no `new`; o PyJWT aceita também `ES384`, `ES512`, `ES256K` e
  `HS*`. Chave RSA abaixo de 1024 bits é pulada no JWK Set (o PyJWT só
  avisa). `new` devolve `Err(OAuthClientConfigError)` no lugar do
  `ValueError`, e o relógio do cache entra por `with_clock` (D69).

## Recapitulando

- Coluna `name` no usuário, `user_oauth_account_model` com
  `unique_indexes()` e `oauth_accounts: true`.
- `AUTH_OAUTH_ENABLED` e `oauth_clients` montam login, callback, token,
  listagem e desvínculo.
- Vínculo por e-mail só com as duas provas; conta nova só com e-mail
  verificado e criação permitida.
- Google, GitHub e OIDC prontos; qualquer outro provedor entra pelo trait
  `OAuthClient`.
- `token_verifier` (feature `oidc`) confere o token de acesso offline
  contra o JWK Set do realm.
