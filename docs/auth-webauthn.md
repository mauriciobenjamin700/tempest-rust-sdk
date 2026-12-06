# Passkeys (WebAuthn)

Com `AUTH_WEBAUTHN_ENABLED`, o `make_auth_router` monta as rotas de passkey
do Python: registrar um autenticador (chave de segurança, Touch ID, Windows
Hello, passkey sincronizada) numa conta logada e entrar com ele sem senha.
Status, corpos, opções entregues ao navegador e linhas gravadas são os do
`tempest-fastapi-sdk`, e uma credencial que um lado gravou verifica no
outro.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "webauthn"] }
```

As duas cerimônias têm duas requisições cada. O *begin* devolve as opções
que o front passa a `navigator.credentials.create()` ou `.get()` e um
`challenge_id`; o *complete* recebe o que o autenticador produziu
(`PublicKeyCredential.toJSON()`) e o mesmo `challenge_id`. O estado entre as
duas fica no servidor e é consumido no primeiro *complete*: uma resposta
capturada não serve duas vezes.

## A tabela e a configuração

As credenciais ficam em `db::user_webauthn_credential_model` (tabela
`user_webauthn_credentials`): o id da credencial (único), a chave pública
no formato do `fido2`, o contador de assinaturas, o nome dado pelo usuário,
os transportes, o AAGUID e se a passkey é sincronizada.

| Variável | Padrão | O que faz |
| --- | --- | --- |
| `AUTH_WEBAUTHN_ENABLED` | `false` | Monta as seis rotas. |
| `AUTH_WEBAUTHN_RP_ID` | `""` | O domínio a que a credencial fica presa (`example.com`). Obrigatório. |
| `AUTH_WEBAUTHN_RP_NAME` | `"Tempest"` | O nome que o navegador mostra. |
| `AUTH_WEBAUTHN_ALLOWED_ORIGINS` | `[]` | Origens aceitas, comparadas como texto. Vazia: `https://` no `RP_ID` ou num subdomínio dele, e `http://localhost`. |
| `AUTH_WEBAUTHN_USER_VERIFICATION` | `preferred` | `required` recusa a cerimônia sem PIN ou biometria. |
| `AUTH_WEBAUTHN_RESIDENT_KEY` | `preferred` | `required` pede uma passkey descoberta, que dispensa o e-mail no login. |
| `AUTH_WEBAUTHN_CHALLENGE_TTL_SECONDS` | `300` | Quanto tempo o *complete* tem depois do *begin*. |

O `RP_ID` vazio derruba o `make_auth_router` com a mensagem do
`ValueError` do Python: a resistência a phishing inteira está nele.

## Registro e login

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
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Value, json};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::auth::webauthn::WebAuthnServiceOptions;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_webauthn_credential_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

async fn send(app: &Router, method: &str, path: &str, bearer: Option<&str>, body: Value) -> (u16, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap().clone();
let schema = Schema::new(DbBackend::Sqlite);
for table in [
    schema.create_table_from_entity(user::Entity),
    schema.create_table_from_entity(user_webauthn_credential_model::Entity),
] {
    db.execute(&table).await.unwrap();
}

let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([
        ("AUTH_AUTO_ACTIVATE", "true"),
        ("AUTH_WEBAUTHN_ENABLED", "true"),
        ("AUTH_WEBAUTHN_RP_ID", "example.com"),
        ("AUTH_WEBAUTHN_RP_NAME", "My App"),
    ]))
    .unwrap(),
    JwtSettings::load_from(SettingsSources::new().with_envs([(
        "JWT_SECRET",
        "a-secret-with-at-least-32-bytes!!",
    )]))
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(
    service,
    db,
    AuthRouterOptions {
        webauthn: Some(WebAuthnServiceOptions::default()),
        ..AuthRouterOptions::default()
    },
);

let (_, signup) = send(&app, "POST", "/auth/signup", None,
    json!({"email": "ana@example.com", "password": "Str0ng-pass!", "name": "Ana"})).await;
let access = signup["access_token"].as_str().unwrap();

let (status, _) = send(&app, "POST", "/auth/webauthn/register/begin", Some(access),
    json!({"current_password": "wrong"})).await;
assert_eq!(status, 401, "the token alone does not register a passkey");

let (status, begun) = send(&app, "POST", "/auth/webauthn/register/begin", Some(access),
    json!({"current_password": "Str0ng-pass!"})).await;
assert_eq!(status, 200);
let options = &begun["options"]["publicKey"];
assert_eq!(options["rp"], json!({"name": "My App", "id": "example.com"}));
assert_eq!(options["user"]["displayName"], "Ana");
assert_eq!(options["pubKeyCredParams"].as_array().unwrap().len(), 3);

let (status, login) = send(&app, "POST", "/auth/webauthn/authenticate/begin", None, json!({})).await;
assert_eq!(status, 200);
assert_eq!(login["options"]["publicKey"]["allowCredentials"], json!([]));

let (status, refused) = send(&app, "POST", "/auth/webauthn/authenticate/complete", None,
    json!({"challenge_id": "unknown", "credential": {}})).await;
assert_eq!(status, 401);
assert_eq!(refused["detail"], "WebAuthn challenge is unknown or expired");

let (status, listed) = send(&app, "GET", "/auth/webauthn/credentials", Some(access), Value::Null).await;
assert_eq!((status, listed), (200, json!([])));
# }
```

O *complete* de cada cerimônia leva o `credential` como o navegador o
serializou; o front faz `navigator.credentials.create({publicKey:
options.publicKey})` (ou `.get`) e manda `credential.toJSON()` junto com o
`challenge_id`.

| Rota | Autenticação | Resposta |
| --- | --- | --- |
| `POST /auth/webauthn/register/begin` | access token, `current_password` e, com MFA, `code` | `200` com `challenge_id` e `options` |
| `POST /auth/webauthn/register/complete` | access token | `200` com a credencial gravada; `422` para um autenticador já registrado |
| `POST /auth/webauthn/authenticate/begin` | nenhuma; `email` opcional | `200`; um e-mail desconhecido recebe a mesma lista vazia |
| `POST /auth/webauthn/authenticate/complete` | a assinatura | `200` com o par de tokens, `amr` `["hwk"]`, sem desafio de MFA |
| `GET /auth/webauthn/credentials` | access token | `200` com a lista, vazia quando não há |
| `POST /auth/webauthn/credentials/delete` | access token e `credential_id` (base64url) | `204`; `404` para uma credencial de outra conta |

O registro pede a senha, e o segundo fator de uma conta com MFA, antes de
emitir o desafio: uma passkey entra sem senha e sem MFA, então um access
token vazado não pode virar uma credencial que sobrevive a ele. O código é
gasto e o gasto é commitado ali, no mesmo orçamento `mfa:<id>` do
`/mfa/verify`.

Um contador de assinaturas que não avançou é o sinal de autenticador
clonado e recusa o login; autenticadores que sempre mandam `0` (a maioria
das passkeys sincronizadas) ficam de fora da regra.

## Recuperação de conta

Construir o `WebAuthnService` liga `webauthn_credentials` no serviço, e
`revoke_user_passkeys(session, user_id)` passa a apagar as linhas da tabela
na sessão do chamador, antes dos `add_passkey_revoker`. O reset de senha e o
`mfa_reset` chamam isso por padrão: quem recupera a conta tira as passkeys
que outra pessoa pode ter registrado enquanto a tinha.

## O estado das cerimônias

`WebAuthnServiceOptions::challenge_store` é onde o estado espera. O padrão,
`MemoryWebAuthnChallengeStore`, vale para um processo só. Com réplicas, use
`RedisWebAuthnChallengeStore` (feature `cache`): `SET` com `EX` e `GETDEL`,
o mesmo JSON do Python, de modo que uma cerimônia começada num serviço
Python termina num Rust pelo mesmo Redis.

```rust
# #[cfg(feature = "cache")]
# fn build(redis: tempest_rust_sdk::cache::RedisClient) {
use std::sync::Arc;

use tempest_rust_sdk::auth::webauthn::{RedisWebAuthnChallengeStore, WebAuthnServiceOptions};

let options = WebAuthnServiceOptions {
    challenge_store: Some(Arc::new(RedisWebAuthnChallengeStore::new(redis, "webauthn"))),
    ..WebAuthnServiceOptions::default()
};
# let _ = options;
# }
```

## Pelo serviço

`WebAuthnService::new(service, options)` dá as mesmas operações fora do
router: `register_begin`, `register_complete`, `authenticate_begin`,
`authenticate_complete`, `list_credentials` e `delete_credential`, cada uma
recebendo a `AuthSession` do chamador, que faz o commit.

## Diferente do Python

- As opções de registro oferecem ES256 (`-7`), EdDSA (`-8`) e RS256
  (`-257`), os três que este crate verifica (D41). O Python oferece também
  ES384, ES512, PS256 e ML-DSA, tudo o que o `cryptography` instalado
  verifica.
- Uma chave de outro algoritmo é recusada no registro (`401 "invalid
  WebAuthn registration"`). O `fido2` a grava e só falha no login, quando o
  usuário já não tem como escolher outro autenticador.
- RSA aceita módulo de 1024 a 16384 bits; o `cryptography` não tem teto.
- Um campo binário da resposta do navegador que não é string base64url
  (um número, uma lista) é recusado. O `fido2` converte esses valores em
  bytes.
- O nome exibido no navegador vem de qualquer coluna `name` do usuário; no
  Python, só com `NameMixin`.
- O `make_auth_router` recebe `WebAuthnServiceOptions` e constrói o serviço
  sobre o seu `UserAuthService`, em vez de um `WebAuthnService` pronto; o
  efeito sobre `revoke_user_passkeys` é o mesmo.

## Recapitulando

- `user_webauthn_credential_model` e `AUTH_WEBAUTHN_*`, com `RP_ID`
  obrigatório.
- `AuthRouterOptions::webauthn` monta seis rotas; registrar pede senha e
  MFA, logar devolve o par com `amr` `["hwk"]`.
- `revoke_user_passkeys` apaga as passkeys na recuperação de conta.
- Estado em memória para um processo, em Redis para vários.
