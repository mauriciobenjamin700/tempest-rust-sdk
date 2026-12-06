# Segundo fator (MFA)

Com `AUTH_MFA_ENABLED`, o `make_auth_router` monta as rotas de TOTP do
Python e o login de uma conta com MFA para no meio: responde
`mfa_required: true` e um `mfa_token`, que só vira par de tokens junto com
um código do app autenticador ou um código de recuperação. Status, corpos,
cookies, linhas gravadas e os próprios códigos são os do
`tempest-fastapi-sdk`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "mfa"] }
```

Sem a feature `mfa` nenhuma conta conta como inscrita: não há como checar
código, então o login fica em um passo, como com o kill-switch desligado.

## O model de usuário

`#[model(..., user, mfa)]` acrescenta as colunas do `MFAMixin` do Python:
`totp_secret` (coluna secreta), `totp_enabled_at` e `totp_last_step`. Os
códigos de recuperação ficam em `db::user_recovery_code_model`, com o nome
padrão `user_recovery_codes`; só o SHA-256 de cada código é gravado.

```rust
mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
```

O serviço acha as colunas pelo nome, como o `isinstance(user, MFAMixin)` do
Python: uma tabela sem elas nunca tem MFA, e `mfa_enroll` nela é um `500`.

## Inscrição, login e verificação

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user, mfa)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Value, json};
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_recovery_code_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

async fn post(app: &Router, path: &str, bearer: Option<&str>, body: Value) -> (u16, Value) {
    let mut request = Request::post(path).header("content-type", "application/json");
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
    schema.create_table_from_entity(user_recovery_code_model::Entity),
] {
    db.execute(&table).await.unwrap();
}

let now: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([
        ("AUTH_AUTO_ACTIVATE", "true"),
        ("AUTH_MFA_ENABLED", "true"),
        ("AUTH_MFA_ISSUER", "My App"),
    ]))
    .unwrap(),
    JwtSettings::load_from(SettingsSources::new().with_envs([
        ("JWT_SECRET", "a-secret-with-at-least-32-bytes!!"),
        ("JWT_ACCESS_TTL_SECONDS", "315360000"),
    ]))
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        clock: Arc::new(move || now),
        totp_secret_factory: Arc::new(|| "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".to_owned()),
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(service, db, AuthRouterOptions::default());
let account = json!({"email": "ana@example.com", "password": "Str0ng-pass!"});

let (_, signup) = post(&app, "/auth/signup", None, account.clone()).await;
let access = signup["access_token"].as_str().unwrap();

let (status, enrollment) = post(&app, "/auth/mfa/enroll", Some(access), json!({})).await;
assert_eq!(status, 200);
assert_eq!(enrollment["recovery_codes"].as_array().unwrap().len(), 10);
assert_eq!(enrollment["secret"], "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
let code_now = "745690";

let (status, _) = post(&app, "/auth/mfa/confirm", Some(access), json!({"code": code_now})).await;
assert_eq!(status, 200);

let (_, challenge) = post(&app, "/auth/login", None, account).await;
assert_eq!(challenge["mfa_required"], true);
let mfa_token = challenge["mfa_token"].as_str().unwrap();

let (status, _) = post(&app, "/auth/mfa/verify", None, json!({"mfa_token": mfa_token, "code": code_now})).await;
assert_eq!(status, 401, "the confirming code is spent");
let recovery = enrollment["recovery_codes"][0].as_str().unwrap();
let (status, pair) = post(&app, "/auth/mfa/verify", None, json!({"mfa_token": mfa_token, "code": recovery})).await;
assert_eq!(status, 200);
assert!(pair["access_token"].is_string());
# }
```

O código é de uso único: o passo aceito vai para `totp_last_step` numa
atualização condicional, e um código do mesmo passo ou de um anterior é
recusado mesmo dentro da janela. Por isso o código que confirmou a inscrição
não abre o primeiro login.

| Rota | Autenticação | Resposta |
| --- | --- | --- |
| `POST /auth/mfa/enroll` | access token | `200` com `secret`, `provisioning_uri`, `provisioning_qr` (`null`) e `recovery_codes`; `409 MFA_ALREADY_ENROLLED` com MFA ativo |
| `POST /auth/mfa/confirm` | access token | `200` com um par novo (`amr` `["pwd", "otp"]`), em cookie quando o chamador veio por cookie; revoga as outras sessões |
| `POST /auth/mfa/verify` | `mfa_token` no corpo | `200` com o par; o `amr` é o do passo um mais `otp` |
| `POST /auth/mfa/disable` | access token, senha e código | `204` |

O login, a ativação (`["email"]`) e o reset de senha param no desafio pelo
`mfa_challenge` do router, que por padrão é o do serviço: `is_mfa_enrolled`
e `issue_mfa_token`. `AUTH_MFA_TOKEN_TTL_SECONDS` dá a vida do `mfa_token`;
`AUTH_MFA_VERIFY_WINDOW`, a tolerância de relógio em passos de 30 segundos.

!!! danger "A resposta do enroll é o segredo"
    `secret`, `provisioning_uri` e os códigos de recuperação aparecem uma vez
    só. O QR code fica com o cliente (`provisioning_qr` é sempre `null`, D21).

`POST /auth/password-change` e `POST /auth/email-recovery/request` (página
[Senha e e-mail](auth-account.md)) pedem o código de uma conta inscrita pelo
`MfaSecondFactor`, que o `make_auth_router` instala quando
`AuthRouterOptions::second_factor` é `None`: TOTP ou código de recuperação,
no mesmo orçamento do `/mfa/verify`. É o `reauthenticate` com
`recovery_code_model` e `mfa_throttle` que a rota do Python chama.

## Throttle

`mfa_throttle` (padrão: 5 erros a cada 15 minutos, em memória) conta por
conta, chave `mfa:<user_id>`, não por `mfa_token`: um login novo não devolve
o orçamento. A tentativa é reservada antes do código ser checado, e a que
passa do limite responde `429 MFA_THROTTLED` com `Retry-After`, mesmo com o
código certo; um acerto zera a conta.

## Pelo serviço

| Método | O que faz |
| --- | --- |
| `is_mfa_enrolled(user)` | Inscrito e com `AUTH_MFA_ENABLED` ligado. |
| `issue_mfa_token(user, amr)` / `second_factor_amr(token)` | O token do passo um e o `amr` da sessão que o passo dois abre. |
| `mfa_enroll`, `mfa_confirm`, `mfa_verify`, `mfa_disable` | O que as rotas chamam. |
| `reauthenticate(session, user, password, ReauthenticateOptions)` | Senha e, com MFA, código: prova nova antes de uma mudança sensível. |
| `change_password_with_mfa(...)` | Troca a senha com o código no lugar da senha atual; a política roda antes, então um código não é gasto por senha recusada. |
| `mfa_reset(session, user, MfaResetOptions)` | Desliga o MFA sem prova: caminho do operador, nunca de rota do titular. |
| `verify_mfa_code` / `claim_totp_step` | A verificação que todos usam, para um fluxo seu. |

`recovery_codes: true` em `ReauthenticateOptions` e
`ChangePasswordWithMfaOptions` é o `recovery_code_model=` do Python: aceita
também código de recuperação. A tabela é fixa, então as rotas não pedem
nada.

## Diferente do Python

- `provisioning_qr` é sempre `null`: o QR do `segno` não foi portado (D21).
- `POST /auth/mfa/disable` gasta o orçamento do `mfa_throttle`. No Python a
  rota checa o código fora dele, e quem tem o token e a senha chuta códigos
  sem limite.
- O código de recuperação é gasto numa atualização condicional
  (`used_at IS NULL`). O Python lê a linha e depois grava, e duas
  requisições com o mesmo código podem passar.
- A tabela de usuário sem as colunas do `MFAMixin` dá `500` no `mfa_enroll`,
  como o `TypeError` do Python; nos outros métodos ela só nunca tem MFA.

## Recapitulando

- `#[model(..., user, mfa)]` e `user_recovery_code_model`.
- `AUTH_MFA_ENABLED` monta `enroll`, `confirm`, `verify` e `disable` e faz o
  login parar no desafio.
- Código TOTP de uso único, códigos de recuperação de uso único, throttle
  por conta.
- `reauthenticate`, `change_password_with_mfa` e `mfa_reset` para os fluxos
  fora das rotas.
