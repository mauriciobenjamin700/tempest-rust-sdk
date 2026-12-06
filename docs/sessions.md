# Sessões no servidor

A feature `sessions` é a alternativa ao fluxo de JWT: o cookie leva só um id
opaco, e a sessão (usuário, validade, IP, `User-Agent`, um saco de dados da
aplicação) mora num store. Revogar é apagar a linha: o usuário sai de todos os
lugares na hora, sem esperar o access token vencer. É o porte do
`tempest_fastapi_sdk.sessions`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["sessions"] }
```

A feature liga `api`, `auth`, `cache` e `settings`: o router usa o HTTP, o
id é um token opaco do `auth`, o store de produção é Redis e a configuração
vem do `SessionSettings`.

!!! tip "Um Redis, dois SDKs"
    O `RedisSessionStore` grava a mesma chave, o mesmo JSON e o mesmo TTL que
    o store do Python. Um serviço Python e um Rust dividem o mesmo Redis: a
    sessão aberta num é lida, renovada e revogada no outro. O teste de
    contrato roda o mesmo roteiro (login, leitura, renovação, rotação do id,
    revogação de uma e de todas, expiração) nos dois SDKs contra um Redis de
    verdade, com o relógio e os ids fixados, e compara resposta e Redis a
    cada passo.

## O store

O store guarda a `Session` pela **hash SHA-256** do cookie; o texto do cookie
não fica em lugar nenhum. Um vazamento do store não dá sessão utilizável.

```rust
use std::sync::Arc;
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::sessions::{
    MemorySessionStore, RedisSessionStore, RedisSessionStoreOptions, SessionStore,
};

let dev: Arc<dyn SessionStore> = Arc::new(MemorySessionStore::new());

let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
let production: Arc<dyn SessionStore> = Arc::new(RedisSessionStore::new(
    redis.client_proxy(),
    RedisSessionStoreOptions::default(),
));
# let _ = (dev, production);
```

- `MemorySessionStore` serve para desenvolvimento, teste e uma réplica só.
- `RedisSessionStore` recebe o `client_proxy()`, então pode ser montado antes
  do `connect` (veja [Cache e stores Redis](cache.md)).
- Sessão vencida é apagada quando lida; no Redis, o próprio TTL a derruba.

| Chave | Tipo | Conteúdo |
| --- | --- | --- |
| `tempest:sess:<hash>` | string, `EX` = segundos até `expires_at` (mínimo 1) | o JSON da `Session`, no `json.dumps` do Python |
| `tempest:user:<user_id>` | set | as hashes das sessões do usuário |

O prefixo `tempest:` muda em `RedisSessionStoreOptions::prefix`.

## O serviço

`SessionAuth` conduz o ciclo de vida. Ele confere a senha contra a **sua**
tabela de usuários por um `SessionUserLoader`: o crate não conhece o seu
model (D20, D33).

```rust
use std::sync::Arc;
use chrono::{DateTime, Utc};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::sessions::{
    LoginOptions, MemorySessionStore, SessionAuth, SessionLoginUser, SessionUserLoader,
};
use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};
use uuid::Uuid;

struct Users {
    ana: SessionLoginUser,
}

impl SessionUserLoader for Users {
    fn find_by_email<'a>(
        &'a self,
        email: &'a str,
    ) -> BoxFuture<'a, Result<Option<SessionLoginUser>, AppError>> {
        Box::pin(async move { Ok((email == "ana@example.com").then(|| self.ana.clone())) })
    }

    fn record_login(&self, _user_id: Uuid, _at: DateTime<Utc>) -> BoxFuture<'_, Result<(), AppError>> {
        Box::pin(async { Ok(()) })
    }
}

# tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap().block_on(async {
let users: Users = Users {
    ana: SessionLoginUser {
        id: Uuid::nil(),
        hashed_password: "$2b$04$abcdefghijklmnopqrstuujydOTSfIH/d5oUHpsygqV5X9xJLQc6e".to_owned(),
        is_active: true,
    },
};
let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
let auth: SessionAuth =
    SessionAuth::with_users(Arc::new(users), Arc::new(MemorySessionStore::new()), settings);

let user: SessionLoginUser = auth.authenticate(" Ana@Example.com ", "correct horse").await.unwrap();
let (session, cookie) = auth.login(user.id, LoginOptions::default()).await.unwrap();

let resolved = auth.resolve(&cookie).await.unwrap().unwrap();
assert_eq!(resolved.session_id, session.session_id);

auth.revoke(&cookie).await.unwrap();
assert!(auth.resolve(&cookie).await.unwrap().is_none());
# });
```

- `authenticate` tira os espaços, passa o e-mail para minúsculas e paga uma
  verificação bcrypt em **toda** recusa (usuário que não existe, senha
  errada, conta inativa): nenhuma resposta sai mais rápido que a outra, e
  todas dizem `401 invalid email or password`. No sucesso, chama
  `record_login`, o `last_login_at` do Python.
- `login` abre a sessão e devolve a linha e o **texto** do id, que vai no
  `Set-Cookie` e não é guardado. Com `SESSION_ROTATE_ON_LOGIN` (padrão), o
  cookie que a requisição já trazia (`previous_session_id`) é revogado antes:
  fecha a fixação de sessão.
- `resolve` acha a sessão do cookie e renova `last_seen_at` e, com
  `SESSION_SLIDING` (padrão), `expires_at`. A renovação passa por
  `SessionStore::touch`, que só escreve se a sessão ainda existe: uma
  revogação no meio da requisição ganha.
- `revoke`, `revoke_all(user_id)`, `list_sessions` e `revoke_by_public_id`
  completam o ciclo.

### Sem tabela de usuários

Para um painel guardado por uma credencial do ambiente, `from_credentials`
aceita um par fixo, comparado em tempo constante pelo
`StaticCredentialAuthenticator`. O `user_id` padrão é
`uuid5(STATIC_CREDENTIAL_NAMESPACE, username)`, o mesmo do Python.

```rust
use std::sync::Arc;
use tempest_rust_sdk::sessions::{LoginOptions, MemorySessionStore, SessionAuth};
use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
let auth: SessionAuth =
    SessionAuth::from_credentials("root", "s3cret", Arc::new(MemorySessionStore::new()), settings, None)
        .unwrap();
let refused = auth
    .login_with_credentials("root", "wrong", LoginOptions::default())
    .await
    .unwrap_err();
assert_eq!(refused.message, "invalid username or password");
# });
```

Para outra fonte (LDAP, uma API), implemente `SessionAuthenticator` e use
`SessionAuth::with_authenticator`.

## O middleware e os extractors

`SessionMiddleware` resolve o cookie uma vez por requisição e deixa um
`RequestSession` nas extensões. Os extractors leem dali:

```rust
use std::sync::Arc;
use axum::response::Json;
use axum::routing::get;
use axum::{Extension, Router};
use serde_json::{Value, json};
use tempest_rust_sdk::sessions::{
    CurrentSession, DEFAULT_REDIRECT_STATUS, MemorySessionStore, SessionAuth, SessionDependency,
    SessionMiddleware, redirect_to_login,
};
use tempest_rust_sdk::settings::{BaseAppSettings, SessionSettings, SettingsSources};

async fn me(CurrentSession(session): CurrentSession) -> Json<Value> {
    Json(json!({"user_id": session.user_id}))
}

async fn home(session: Option<CurrentSession>) -> Json<Value> {
    Json(json!({"logged_in": session.is_some()}))
}

let settings: SessionSettings = SessionSettings::load_from(SettingsSources::new()).unwrap();
let auth: SessionAuth =
    SessionAuth::from_credentials("root", "s3cret", Arc::new(MemorySessionStore::new()), settings, None)
        .unwrap();
let to_login: SessionDependency = SessionDependency::new()
    .on_missing(redirect_to_login("/login", DEFAULT_REDIRECT_STATUS).unwrap());
let app: Router = Router::new()
    .route("/api/me", get(me))
    .route("/", get(home))
    .route("/painel", get(me).layer(Extension(to_login)))
    .layer(SessionMiddleware::new(auth));
```

- `CurrentSession` sem sessão responde `401 session required`; com um
  `SessionDependency` na rota, responde o que o `on_missing` montar.
  `redirect_to_login("/login", 303)` manda o navegador para
  `/login?next=/painel`; `redirect_to(url, status)` não leva o `next`.
- `Option<CurrentSession>` é o `required=False`: `None` sem sessão.
- `SessionDependency::session_auth(auth)` resolve o cookie no próprio
  extractor, para rota sem o middleware.
- `SessionUser<U>`, com um `SessionUserAuth<U>` na rota, devolve a **conta**:
  recarrega o usuário a cada requisição, então uma conta desativada perde o
  acesso no clique seguinte. `require_mfa(true)` exige `otp` em
  `Session::amr` (`403 this action requires MFA`).

## O router

`make_session_router` monta as cinco rotas do Python sob
`/auth/session`:

| Rota | Faz |
| --- | --- |
| `POST /login` | confere e-mail e senha, abre a sessão, escreve o cookie |
| `POST /logout` | revoga a sessão atual e apaga o cookie; sempre `204` |
| `GET /me` | a sessão atual |
| `GET /list` | as sessões do usuário, `is_current` na atual |
| `DELETE /{public_id}` | revoga uma delas; a própria apaga o cookie também |

```rust
use std::sync::Arc;
use axum::Router;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::sessions::{
    SessionAuth, SessionMiddleware, SessionRouterOptions, SessionStore, SessionUserLoader,
    make_session_router,
};
use tempest_rust_sdk::settings::SessionSettings;

fn app(users: Arc<dyn SessionUserLoader>, store: Arc<dyn SessionStore>, settings: SessionSettings) -> Router {
    let auth: SessionAuth = SessionAuth::with_users(users, store, settings);
    let routes: Router = make_session_router(auth.clone(), &SessionRouterOptions::default()).unwrap();
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
        .layer(SessionMiddleware::new(auth))
}
```

O cookie sai com os atributos do `SessionSettings`
(`SESSION_COOKIE_NAME`, `_PATH`, `_DOMAIN`, `_SECURE`, `_HTTPONLY`,
`_SAMESITE`) e `Max-Age` = `SESSION_TTL_SECONDS`; o logout apaga com os mesmos
atributos, senão o navegador ignora. Um `SessionAuth` de `from_credentials`
não tem tabela e o router recusa (`SessionRouterError`): escreva a rota de
login com `login_with_credentials`.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `SessionAuth(user_model=...)` | Model SQLAlchemy e a sessão do banco; `authenticate` grava `last_login_at` e dá `commit`. | `SessionUserLoader` (`find_by_email`, `record_login`): o crate não conhece o seu model (D33). |
| "exatamente um de `user_model=` e `authenticator=`" | `ValueError` no construtor. | Construtores separados (`with_users`, `with_authenticator`, `from_credentials`). |
| Store sem `touch` | `resolve` cai no `set` e emite `DeprecationWarning`. | `touch` é obrigatório no trait. |
| `SessionMiddleware(settings=...)` | Recebe as settings à parte. | Lê o nome do cookie do `SessionAuth`. |
| `make_session_dependency` | Factory com `required`, `session_auth`, `on_missing`; `on_missing` com `required=False` é `ValueError`. | `CurrentSession` / `Option<CurrentSession>` + `SessionDependency` na rota; o `Option` nunca chama o `on_missing`. |
| `SessionAuthFactory` | `session_auth` pode ser uma função da requisição. | Não portado: o `SessionAuth` entra na extensão quando o app é montado. |
| `make_session_user_dependency` | Model + `session_factory`. | `SessionUserAuth<U>` com um loader `Fn(Uuid) -> futuro`; `U: AuthUser`. |
| `tags`, `docs_locale` do router | Documentam as rotas no OpenAPI. | Ainda não. |
| `EmailStr` do login | Todo o `email-validator`. | Só as primeiras regras (tem `@`, algo antes e depois, ponto no domínio), com o mesmo item de erro; o resto cai no `401` do login. |
| TTL do índice do usuário no Redis | Cada `set`/`touch` grava o TTL da sessão escrita, mesmo menor: sem `SESSION_SLIDING`, renovar uma sessão antiga deixa o índice com segundos enquanto uma nova vive horas, e depois `revoke_all` e a lista não a veem mais. | O TTL do índice só cresce (`EXPIRE NX` + `EXPIRE GT`, Redis 7). Chave, valor e TTL das sessões são os mesmos. |
| bcrypt no login | Na thread do event loop. | Em `spawn_blocking`. |

## Recapitulando

- `MemorySessionStore` ou `RedisSessionStore` guardam a sessão pela hash do
  cookie; o Redis é compartilhável com o Python.
- `SessionAuth::with_users` (sua tabela, por `SessionUserLoader`) ou
  `from_credentials` (um par fixo) conduzem login, `resolve`, rotação e
  revogação.
- `SessionMiddleware` + `CurrentSession`, `Option<CurrentSession>` e
  `SessionUser<U>` entregam a sessão ao handler; `redirect_to_login` serve as
  páginas HTML.
- `make_session_router` monta login, logout, `me`, lista e revogação.
