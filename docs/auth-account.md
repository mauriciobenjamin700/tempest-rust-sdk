# Senha e e-mail

O `make_auth_router` também monta as rotas de senha e de e-mail do Python:
redefinição por link, troca de senha logado, troca de e-mail, nova
verificação do endereço e recuperação de conta sem a caixa de entrada.
Status, corpo, `Set-Cookie`, e-mails (o HTML byte a byte) e linhas gravadas
são os do `tempest-fastapi-sdk`. Esta página parte do serviço e do router de
[Cadastro, ativação e login](auth-flows.md).

## As rotas

| Rota | Autenticação | Resposta |
| --- | --- | --- |
| `POST /auth/password-reset/request` | nenhuma | `202`, a mesma mensagem para qualquer endereço |
| `POST /auth/password-reset/confirm` | o token do link | `200` com o par (`amr` `["email"]`), ou o desafio de MFA |
| `POST /auth/password-change` | token de acesso | `200` com o par novo, ou o desafio de MFA |
| `POST /auth/email-change/request` | token de acesso | `202`; o link vai para o endereço **novo** |
| `POST /auth/email-change/confirm` | o token do link | `200`; o endereço antigo recebe um aviso |
| `POST /auth/email-verify/request` | token de acesso | `202`; o link vai para o endereço atual |
| `POST /auth/email-verify/confirm` | o token do link | `200`; a conta fica ativa |
| `POST /auth/email-recovery/request` | senha (e segundo fator) | `202`; só com `AUTH_EMAIL_RECOVERY_ENABLED` |

As rotas `request` sem autenticação respondem sempre a mesma coisa, achem a
conta ou não: endereço desconhecido, senha errada, conta que recusa link e
envio que o servidor de e-mail recusou são todos o mesmo `202`. Os tokens de
link têm pelo menos 16 caracteres; menos que isso é `422` antes de qualquer
consulta.

## Exemplo

Sem mailer e com `ENV=test`, o link volta no corpo, o que deixa o fluxo
inteiro visível num teste:

```rust
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::Value;
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_refresh_token_model, user_token_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

async fn post(app: &Router, path: &str, body: &str) -> (u16, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
manager.connect().await.unwrap();
let db: DatabaseConnection = manager.connection().unwrap().clone();
let schema = Schema::new(DbBackend::Sqlite);
for table in [
    schema.create_table_from_entity(user::Entity),
    schema.create_table_from_entity(user_token_model::Entity),
    schema.create_table_from_entity(user_refresh_token_model::Entity),
] {
    db.execute(&table).await.unwrap();
}
let service: UserAuthService<user::Entity> = UserAuthService::new(
    AuthSettings::load_from(SettingsSources::new().with_envs([("AUTH_AUTO_ACTIVATE", "true")])).unwrap(),
    JwtSettings::load_from(
        SettingsSources::new().with_envs([("JWT_SECRET", "a-secret-with-at-least-32-bytes!!")]),
    )
    .unwrap(),
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        environment: Some("test".to_owned()),
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(service, db, AuthRouterOptions::default());

post(&app, "/auth/signup", r#"{"email": "ana@example.com", "password": "Str0ng-pass!"}"#).await;
let (status, body) = post(&app, "/auth/password-reset/request", r#"{"email": "ana@example.com"}"#).await;
assert_eq!(status, 202);
let link: &str = body["reset_url"].as_str().unwrap();
let token: &str = link.split("token=").nth(1).unwrap();

let confirm = format!(r#"{{"token": "{token}", "new_password": "N3w-passw0rd!"}}"#);
let (status, body) = post(&app, "/auth/password-reset/confirm", &confirm).await;
assert_eq!(status, 200);
assert!(body["access_token"].is_string());

let (status, _) = post(&app, "/auth/password-reset/confirm", &confirm).await;
assert_eq!(status, 401);
# }
```

## O que encerra sessões

Senha e endereço são credenciais, então os fluxos que os trocam encerram as
sessões do usuário na mesma transação, como no Python:

| Fluxo | Refresh tokens e `add_session_revoker` | Passkeys ([tabela de credenciais](auth-webauthn.md) e `add_passkey_revoker`) |
| --- | --- | --- |
| `confirm_password_reset` | sim | sim: é recuperação de conta |
| `change_password` | sim, inclusive o do próprio chamador | não |
| `confirm_email_change` | sim | não |

Token de acesso já emitido vale até o fim do TTL. O `POST /auth/password-change`
devolve um par novo depois da revogação, com o `amr` do token que chamou
menos o segundo fator (ou `["pwd"]`); quem chamou com o cookie de acesso
recebe o par em cookie. Cada método de serviço aceita `false` em
`revoke_sessions` (e `revoke_passkeys`) para quem encerra as sessões de
outro jeito.

## E-mails

Com mailer, cada link sai renderizado com o template do Python
(`password_reset.html`, `email_change.html`, `email_verification.html` e,
para o aviso ao endereço antigo, `email_changed_notice.html`), no idioma do
usuário e com o `?lang=` no link. O aviso de troca vai com
`AUTH_EMAIL_CHANGE_NOTIFY_OLD` (ligado por padrão); se ele não pode sair, a
troca não é gravada e o mesmo link funciona depois.

Um envio recusado na troca de e-mail ou na nova verificação responde `503
EMAIL_UNAVAILABLE` e não grava o token: quem chamou está autenticado, não há
o que enumerar. Na redefinição de senha, o mesmo envio recusado vira o `202`
de sempre.

!!! info "Link na resposta só fora de produção"
    Sem mailer, ou com `AUTH_RETURN_TOKEN_IN_RESPONSE`, os links voltam no
    corpo (`reset_url`, `confirm_url`). Fora de `ENV=development` ou
    `ENV=test` essas rotas respondem `503 INTEGRATION_DISABLED` antes de
    procurar a conta. Link que só volta na resposta não prova a caixa de
    entrada, então não grava `email_verified_at`.

## Recuperação de e-mail e segundo fator

`POST /auth/email-recovery/request` move uma conta cujo dono perdeu a caixa
de entrada: ele prova a senha e, se tiver MFA, o código. A senha gasta os
mesmos limites do `/auth/login` (por e-mail e, com `login_ip_throttle`, por
IP), então a rota não é um atalho em volta deles.

O segundo fator entra pelo trait `SecondFactor`, em
`AuthRouterOptions::second_factor`. É o mesmo ponto que o
`POST /auth/password-change` usa: conta com MFA sem `code` troca a senha e
recebe o desafio do `/login` (pelo `mfa_challenge`); com `code` errado,
`401` e nada muda; com o certo, o par sai com `amr` `["pwd", "otp"]`. Sem
`second_factor`, o router usa o `MfaSecondFactor` do serviço (TOTP ou código
de recuperação sob o `mfa_throttle`, ver [Segundo fator (MFA)](auth-mfa.md));
sem a feature `mfa`, nenhuma conta tem MFA e os campos `code` e `mfa_code`
são ignorados. O trait serve para trocar o MFA por outro:

```rust
use tempest_rust_sdk::auth::service::{AuthSession, SecondFactor};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::exceptions::AppError;

struct Account {
    totp_enabled: bool,
}

struct Totp;

impl SecondFactor<Account> for Totp {
    fn is_enrolled(&self, user: &Account) -> bool {
        user.totp_enabled
    }

    fn verify<'a>(
        &'a self,
        _session: &'a mut AuthSession,
        _user: &'a Account,
        code: &'a str,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(async move { Ok(code == "123456") })
    }
}

assert!(Totp.is_enrolled(&Account { totp_enabled: true }));
```

`verify` gasta o código (o passo TOTP ou o código de recuperação) sob o
limite por conta e responde `429 MFA_THROTTLED` quando ele acabou; na
recuperação, isso vira o mesmo `202` das outras falhas.

## Pelo serviço

As rotas são finas: cada uma chama um método do `UserAuthService` e confirma
a `AuthSession`. Para um fluxo seu (uma página, um job), chame direto:

| Método | Python |
| --- | --- |
| `request_password_reset(session, email)` | `request_password_reset` |
| `confirm_password_reset(session, token, new_password, revoke_sessions, revoke_passkeys)` | `confirm_password_reset` |
| `change_password(session, user, current_password, new_password, revoke_sessions)` | `change_password` |
| `request_email_change(session, user, current_password, new_email)` | `request_email_change` |
| `confirm_email_change(session, token, revoke_sessions)` | `confirm_email_change` |
| `request_email_verification(session, user)` | `request_email_verification` |
| `confirm_email_verification(session, token)` | `confirm_email_verification` |
| `request_email_recovery(session, email, new_email, current_password, EmailRecoveryOptions)` | `request_email_recovery` |
| `verify_current_password(user, password)` | o `401` que todos repetem |

O que o Python recebe como `recovery_code_model` e `mfa_throttle` vem no
`second_factor` de `EmailRecoveryOptions`.

## Recapitulando

- Redefinição, troca de senha, troca e verificação de e-mail e recuperação
  saem do mesmo router, com as respostas do Python.
- Trocar senha ou endereço encerra as sessões; a redefinição também apaga as
  passkeys.
- Os e-mails saem dos templates do Python, byte a byte.
- O MFA entra por `SecondFactor` e `mfa_challenge`; o padrão de ambos é o
  do serviço, e sem a feature `mfa` ninguém tem segundo fator.
