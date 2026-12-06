# Cadastro, ativação e login

O `UserAuthService` e o `make_auth_router` montam o fluxo de conta do Python:
cadastro, ativação por link de e-mail, login, refresh com rotação por família,
logout e `GET /me`, com os tokens no corpo, em cookie ou nos dois. As
respostas, os cookies, os e-mails enviados e as linhas gravadas são os do
`tempest-fastapi-sdk`: um front-end que fala com o backend Python fala com
este sem mudar nada.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["auth", "api", "sqlite", "settings", "email"] }
```

`email` é opcional: sem ele não há `EmailUtils`, mas qualquer tipo que
implemente `AuthMailer` serve.

## O model de usuário

A tabela de usuários é sua. `#[model(..., user)]` acrescenta as colunas do
`BaseUserModel` do Python (`email` único, `hashed_password`, `is_admin`,
`last_login_at`, `email_verified_at`) às do `BaseModel`, e você declara as
suas depois:

```rust
mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel", user)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
```

Uma coluna `name` recebe o `name` do cadastro, e uma coluna `locale` escolhe
o idioma dos e-mails daquele usuário, como no Python.

As tabelas de link (`user_tokens`) e de refresh (`user_refresh_tokens`) vêm
prontas em `db::user_token_model` e `db::user_refresh_token_model`, com os
nomes padrão do Python.

## O serviço e o router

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
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::auth::router::{AuthRouterOptions, make_auth_router};
use tempest_rust_sdk::auth::service::{UserAuthService, UserAuthServiceOptions};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions, user_refresh_token_model, user_token_model};
use tempest_rust_sdk::settings::{AuthSettings, BaseAppSettings, JwtSettings, SettingsSources};
use tower::ServiceExt;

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

let auth = AuthSettings::load_from(
    SettingsSources::new().with_envs([("AUTH_AUTO_ACTIVATE", "true")]),
)
.unwrap();
let jwt = JwtSettings::load_from(
    SettingsSources::new().with_envs([("JWT_SECRET", "a-secret-with-at-least-32-bytes!!")]),
)
.unwrap();
let service: UserAuthService<user::Entity> = UserAuthService::new(
    auth,
    jwt,
    UserAuthServiceOptions {
        passwords: PasswordUtils::new(4, true),
        db: Some(db.clone()),
        refresh_tokens: true,
        ..UserAuthServiceOptions::default()
    },
)
.unwrap();
let app: Router = make_auth_router(service, db, AuthRouterOptions::default());

let response = app
    .oneshot(
        Request::post("/auth/signup")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"email": "Ana@Example.com", "password": "Str0ng-pass!"}"#))
            .unwrap(),
    )
    .await
    .unwrap();
assert_eq!(response.status(), 201);
let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
assert!(std::str::from_utf8(&body).unwrap().contains(r#""activation_required":false"#));
# }
```

`UserAuthService::new` recebe os dois fragmentos de settings e um
`UserAuthServiceOptions`, os kwargs do Python com os mesmos nomes. O que
mais muda o fluxo:

| Opção | O que faz |
| --- | --- |
| `email` | O mailer (`Arc<dyn AuthMailer>`). Sem ele, o link volta na resposta, mas só em `ENV` `development` ou `test`. |
| `refresh_tokens` | `true` grava o refresh como token opaco em `user_refresh_tokens`, de uso único, rotacionado por família e revogável. `false` mantém o JWT sem estado. É o `refresh_token_model` do Python. |
| `refuses_email_link` | Predicado por conta: quem casa não recebe nem usa link por e-mail. |
| `db` | O pool que o `GET /me` usa para carregar o usuário. |
| `clock`, `uuid_factory`, `token_factory` | Relógio, ids e tokens. O teste de contrato fixa os três; em produção ficam no padrão. |

O router recebe o serviço e a conexão: cada requisição abre a sua
`AuthSession`, uma transação que o handler confirma no fim. As rotas já
levam o `prefix` (`/auth` por padrão), então o resultado entra no app com
`merge`.

| Rota | Monta quando | Resposta |
| --- | --- | --- |
| `POST /auth/signup` | `AUTH_SIGNUP_ENABLED` (ou `allow_signup`) | `201` |
| `POST /auth/activate/{token}` | sempre | `200` com o par, ou o desafio de MFA |
| `POST /auth/activation/request` | sempre | `202`, a mesma mensagem para qualquer endereço |
| `POST /auth/login`, `POST /auth/refresh` | entrega `bearer` ou `both` | `200` |
| `POST /auth/logout` | entrega `bearer` ou `both` com `refresh_tokens` | `204` |
| `GET /auth/me` | sempre | `200` com a conta, `401`, ou `403` para conta inativa |
| `login`, `refresh`, `logout` de cookie | entrega `cookie` (mesmos paths) ou `both` (sob `/auth/cookie`) | tokens só em cookie |

!!! info "Refresh rotacionado"
    Com `refresh_tokens`, cada refresh gasta o token numa única atualização
    condicional e emite o próximo na mesma família. Apresentar um token já
    gasto revoga a família inteira, com commit antes do `401`: é o sinal de
    que o token vazou.

## Entrega dos tokens

`AUTH_TOKEN_DELIVERY` escolhe onde os tokens vão. Em `cookie`, o corpo traz
só o `user_id` e os tokens saem em `Set-Cookie` `HttpOnly`; o cookie de
refresh fica no path do router, então só chega às rotas de refresh e
logout. `apply_auth_cookies` e `clear_auth_cookies` (módulo
`auth::token_delivery`) são as funções que o router usa, para uma rota sua
que emita tokens.

## E-mail

Com o mailer, o link de ativação vai por e-mail, renderizado com os
templates do Python (`activation.html` em `pt-BR` e `en-US`) e com a marca
de `AUTH_EMAIL_BRAND_*`. O HTML sai igual ao do Jinja2 byte a byte.
`EmailUtils` implementa `AuthMailer`; para outro transporte, implemente o
trait:

```rust
use serde_json::Value;
use tempest_rust_sdk::auth::service::AuthMailer;
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::email::EmailTemplates;
use tempest_rust_sdk::exceptions::AppError;

struct LogMailer {
    templates: EmailTemplates,
}

impl AuthMailer for LogMailer {
    fn send<'a>(
        &'a self,
        to: &'a str,
        subject: &'a str,
        _body: &'a str,
        _html: &'a str,
    ) -> BoxFuture<'a, Result<(), AppError>> {
        Box::pin(async move {
            println!("para {to}: {subject}");
            Ok(())
        })
    }

    fn render_template(&self, name: &str, context: &Value, locale: Option<&str>) -> Result<String, AppError> {
        self.templates.render(name, context, locale).map_err(|_| AppError::default())
    }
}

let mailer = LogMailer { templates: EmailTemplates::new(None) };
let html = mailer
    .render_template(
        "activation.html",
        &serde_json::json!({"user": {"email": "ana@example.com"}, "activation_url": "https://app.io/a?t=1", "expires_at_str": "x"}),
        Some("pt-BR"),
    )
    .unwrap();
assert!(html.contains("https://app.io/a?t=1"));
```

Com `AUTH_SEND_EMAILS_IN_BACKGROUND`, o envio sai depois da resposta, como
o `BackgroundTasks` do FastAPI: o router guarda os envios do handler e só os
dispara se ele respondeu com sucesso. Falha nesse envio vai para o log com o
domínio do destinatário, nunca o endereço.

!!! warning "Link na resposta só fora de produção"
    Sem mailer, ou com `AUTH_RETURN_TOKEN_IN_RESPONSE`, o link volta no
    corpo. Fora de `ENV=development` ou `ENV=test`, o cadastro e o reenvio
    respondem `503 INTEGRATION_DISABLED` em vez disso: um link de ativação
    na resposta é a conta de qualquer um.

## Throttles

O login conta falhas por e-mail (5 a cada 15 minutos por padrão, em memória)
e, com `login_ip_throttle`, tentativas em andamento por IP; o cadastro conta
por IP com `signup_throttle`. Passou do limite, `429` com `Retry-After`,
`LOGIN_THROTTLED` ou `SIGNUP_THROTTLED`. `LoginThrottleOption::Disabled`
desliga o de e-mail, como `login_throttle=False`.

## Pontos de extensão

- `signup_schema::<S>()` troca o corpo do cadastro por um schema seu que
  implemente `SignupPayload`; os campos extras que são colunas do usuário
  entram no insert.
- `on_signup` roda depois do insert e antes do commit, na mesma transação.
- `mfa_challenge` decide se o login para num segundo fator. Sem ele vale o
  do serviço (`is_mfa_enrolled`, depois `issue_mfa_token`): veja
  [Segundo fator (MFA)](auth-mfa.md).
- `add_session_revoker` e `add_passkey_revoker` registram onde mais uma
  sessão ou uma passkey vivem, para `revoke_user_sessions` e
  `admin_set_password` encerrarem tudo.
- `issue_token`, `consume_token`, `peek_token`, `send_email` e
  `render_email` são públicos: redefinição de senha e troca de e-mail
  ([Senha e e-mail](auth-account.md)) usam as mesmas peças.

## Diferenças do Python

- `GET /me` com um token válido cujo `sub` não é UUID responde `401`. No
  Python o loader do router faz `UUID(sub)` e responde `500`.
- O e-mail do cadastro é validado como o `email-validator` faz no caminho
  ASCII. Endereço com caractere não ASCII é aceito como veio: sem a
  normalização NFC (`jose` + acento combinante continua decomposto; o Python
  o compõe em `josé`) e sem a checagem IDNA do domínio.
- `fields` com `null` deixa a coluna no padrão do banco em vez de gravar
  `NULL` explícito.
- Sobrescrever `issue_token_pair` numa subclasse não existe: o desafio de
  MFA entra por `mfa_challenge` (o do serviço, por padrão) e o `amr` é
  sempre repassado.
- `require_authenticated`, `require_active` e `require_admin` do serviço são
  as funções de `auth` (`require_active(user, options)`); o serviço tem
  `require_active_user`, com o erro de conta inativa dele.

## Recapitulando

- `#[model(..., user)]` declara a tabela de usuários; as de token vêm
  prontas.
- `UserAuthService` faz cadastro, ativação, login, refresh com rotação e
  revogação, com os mesmos erros e mensagens do Python.
- `make_auth_router` monta as rotas, com tokens no corpo, em cookie ou nos
  dois, e os throttles de login e cadastro.
- Os e-mails saem iguais aos do Python, agora ou depois da resposta.
