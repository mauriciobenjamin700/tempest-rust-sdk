# Páginas de login no servidor

O `make_auth_router` fala JSON com um frontend separado. Um serviço que
serve o próprio HTML precisa dos mesmos fluxos como páginas: o navegador
recebe um formulário, envia sem JavaScript, e a sessão é um cookie. O
`make_auth_pages_router` monta essas páginas sobre o mesmo
`UserAuthService` e uma sessão opaca e revogável (`SessionAuth`, de
[Sessões no servidor](sessions.md)). O HTML é o do `tempest-fastapi-sdk`,
byte a byte: os templates são os mesmos arquivos, renderizados pelo
`EmailTemplates`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sessions", "email", "sqlite"] }
```

## As rotas

Sob `AUTH_PAGES_PREFIX` (vazio por padrão: a raiz do site):

| Rota | O que faz |
| --- | --- |
| `GET`/`POST /login` | Entra com e-mail e senha. Com MFA ligado, segue para `/login/mfa`. |
| `GET`/`POST /login/mfa` | O segundo fator, com o passo pendente num cookie `HttpOnly` (`tempest_auth_mfa`), nunca na URL. |
| `GET`/`POST /signup` | Cadastro, quando `AUTH_SIGNUP_ENABLED` (ou `allow_signup`) deixa. |
| `GET /activate/{token}` | Consome o link de ativação. |
| `GET`/`POST /activation/request` | Reenvia o link; a resposta é a mesma com ou sem conta. |
| `POST /logout` | Revoga a sessão no store. |

Toda regra das rotas JSON vale aqui, porque as duas chamam o mesmo código:
o orçamento de login, a recusa genérica para senha errada, o anti-replay do
segundo fator, o *kill-switch* do cadastro. O que as páginas acrescentam é o
que HTML pede: um campo CSRF em todo formulário (login incluído), um `next`
que só aponta para dentro do site e o passo de MFA num cookie.

## Montando

```rust
# #[cfg(all(feature = "sessions", feature = "email", feature = "sqlite"))]
# mod example {
use axum::Router;
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::auth::pages::{AuthPagesOptions, make_auth_pages_router};
use tempest_rust_sdk::auth::service::{AuthUserModel, UserAuthService};
use tempest_rust_sdk::sessions::SessionAuth;

pub fn pages<U: AuthUserModel>(
    service: UserAuthService<U>,
    db: DatabaseConnection,
    sessions: SessionAuth,
) -> Router {
    make_auth_pages_router(service, db, sessions, AuthPagesOptions::default())
}
# }
```

O `make_auth_pages_router` registra `sessions.revoke_all` no serviço: trocar
a senha, resetar ou desativar a conta derruba as sessões das páginas
também.

`AuthPagesOptions` traz os argumentos do Python: `template_dir` (seus
templates no lugar dos embutidos, com os mesmos nomes), `allow_signup`,
`signup_schema` e `signup_fields`, `on_signup`, os cinco *throttles*
(login por e-mail e por IP, cadastro, MFA, reenvio de ativação),
`trusted_ip_header` e `csrf_token_factory`.

## CSRF dos formulários

`FormCsrf` é o *double-submit* do Python: `issue` reusa o token do cookie
ou cria um, `attach` grava o cookie (`__Host-tempest_auth_csrf` quando o
cookie de sessão é `Secure`), `verify` compara o campo `csrf_token` com o
cookie em tempo constante. Todo `POST` sem o par certo recebe o formulário
de novo com `403`, antes de qualquer outra coisa.

## Os links do e-mail no backend

Com `AUTH_BACKEND_LINKS`, o `make_auth_router` (rotas JSON) monta também as
páginas que os links do e-mail abrem: `/activate/{token}`,
`/password-reset/{token}` (formulário e envio), `/email-change/{token}` e
`/email-verify/{token}`. Pede a feature `email`; sem ela, o router recusa a
configuração na montagem.

## Diferente do Python

- O cadastro não lê os campos do schema: o Rust não introspecta struct.
  Um `signup_schema` com campos além de `email`, `password` e `name` lista
  os campos em `signup_fields` (`SignupFormField`).
- Um formulário `multipart/form-data` chega sem campos (o Python lê os dois
  formatos). Os formulários das páginas são `application/x-www-form-urlencoded`.
- `render_auth_page` não tem função própria: é `EmailTemplates::render`
  com o idioma da página, a mesma busca de template.
- `FormCSRF` vira `FormCsrf`.
- O Python não tem página de passkey: as passkeys continuam nas rotas JSON
  de [Passkeys](auth-webauthn.md).

## Recapitulando

- `make_auth_pages_router(service, db, sessions, options)` monta login,
  MFA, cadastro, ativação, reenvio e logout em HTML.
- `FormCsrf` protege todo `POST`; `next` só aponta para dentro do site.
- `AUTH_BACKEND_LINKS` põe as páginas dos links do e-mail no
  `make_auth_router`.
