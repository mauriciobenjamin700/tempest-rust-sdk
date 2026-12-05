# Autorização

Autenticar diz **quem** chama. Autorizar diz **o que** essa pessoa pode
fazer. Esta página junta as quatro respostas que o SDK dá, da mais simples à
mais fina:

1. `JwtUser<U>`: o usuário do token, carregado pelo seu serviço.
2. `RoleToken` e `PermissionToken`: a rota exige um papel ou uma permissão
   que **o token** carrega.
3. Os guards (`require_active`, `require_admin`, `make_flag_guard`…): o
   handler confere um atributo do usuário já carregado.
4. `PermissionRegistry` e `Permitted<U>`: "este usuário pode mexer **neste**
   pedido?", uma regra por permissão.

E, à parte, o `TokenAuth`: um segredo compartilhado num header, para rota
interna.

Tudo precisa das features `auth` e `api`, menos o `PermissionRegistry` (sempre
compilado, como o `authz` do Python) e os guards (só `auth`):

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "auth"] }
```

## O usuário do token

`JwtUser<U>` é o extractor do `make_jwt_user_dependency`. Ele lê o token como
o `BearerToken` (veja [Senhas e tokens](auth.md)), pega o claim `sub` e chama o
**seu** loader com ele. O crate não conhece o seu model de usuário: o loader
é o único ponto em que o serviço transforma o `sub` num usuário.

```rust
use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Json, Router, routing::get};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::auth::{JwtOptions, JwtUser, JwtUserAuth, JwtUserOptions, JwtUtils};
use tower::ServiceExt;

#[derive(Clone)]
struct User {
    id: String,
    name: String,
}

async fn me(JwtUser(user): JwtUser<User>) -> Json<Value> {
    Json(json!({"id": user.id, "name": user.name}))
}

async fn home(user: Option<JwtUser<User>>) -> String {
    user.map_or("anônimo".to_owned(), |JwtUser(user)| user.name)
}

let users: Arc<HashMap<String, User>> = Arc::new(HashMap::from([(
    "42".to_owned(),
    User { id: "42".to_owned(), name: "Ana".to_owned() },
)]));
let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let auth: JwtUserAuth<User> = JwtUserAuth::new(
    Arc::clone(&tokens),
    move |subject: Value| {
        let users = Arc::clone(&users);
        async move { Ok(subject.as_str().and_then(|id| users.get(id)).cloned()) }
    },
    JwtUserOptions::default(),
);
let routes: Router = Router::new()
    .route("/me", get(me))
    .route("/home", get(home))
    .layer(Extension(auth));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default());

let mut claims: Map<String, Value> = Map::new();
claims.insert("sub".to_owned(), json!("42"));
claims.insert("typ".to_owned(), json!("access"));
let token: String = tokens.encode(&claims, None);
let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
let ok = runtime
    .block_on(app.clone().oneshot(
        Request::get("/me").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap(),
    ))
    .unwrap();
assert_eq!(ok.status(), StatusCode::OK);
let anonymous = runtime
    .block_on(app.oneshot(Request::get("/me").body(Body::empty()).unwrap()))
    .unwrap();
assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
```

- Sem token, token de outro tipo, sem `sub` ou com o loader devolvendo
  `Ok(None)`: `401 UNAUTHORIZED` com `error_message`. O `None` do loader é a
  forma de recusar uma conta desativada: ela perde o acesso na hora, não
  quando o token expira.
- O loader pode devolver `Err(...)` com a mensagem que quiser; o erro sai
  como está, inclusive no modo soft.
- `Option<JwtUser<U>>` é o `soft=True`: `None` em vez do `401`.
- `subject_claim` troca o claim lido; `cookie_name`, `query_param`,
  `accepted_typ`, `strict` e `legacy_claims` são os do `BearerToken`.

!!! tip "Banco de dados no loader"
    O loader é um `Fn(Value) -> Future`. Para ler do banco, capture o
    `DatabaseConnection` (é um pool, o clone é barato) e monte o repository
    dentro do `async move`. Não existe o `session_dependency` do Python: o
    SeaORM não prende a instância a uma sessão.

## Papel e permissão no token

Quando o token já carrega os papéis (`"roles": ["admin"]`) ou as permissões
(`"permissions": ["orders:write"]`), a rota exige o que precisa sem ir ao
banco. `RoleToken` é o `make_role_dependency`; `PermissionToken`, o
`make_permission_dependency`:

```rust
use std::sync::Arc;

use axum::{Extension, Router, routing::{get, post}};
use tempest_rust_sdk::auth::{
    JwtOptions, JwtUtils, PermissionAuth, PermissionOptions, PermissionToken, RoleAuth,
    RoleOptions, RoleToken,
};

async fn reports(_: RoleToken) -> &'static str {
    "relatórios"
}

async fn create_order(_: PermissionToken) -> &'static str {
    "criado"
}

let tokens = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let staff = RoleAuth::new(Arc::clone(&tokens), ["admin", "staff"], RoleOptions::default());
let writer = PermissionAuth::new(tokens, ["orders:write"], PermissionOptions::default());
let app: Router = Router::new()
    .route("/reports", get(reports).route_layer(Extension(staff)))
    .route("/orders", post(create_order).route_layer(Extension(writer)));
```

- Token ausente ou inválido: `401`, com `unauthorized_message`.
- Token válido sem o papel: `403 FORBIDDEN`, com `forbidden_message`.
- `RoleOptions::require_all` é `false` (basta um papel); `PermissionOptions`
  começa com `true` (precisa de todas).
- O claim pode ser uma string (`"roles": "admin"`) ou uma lista; um objeto
  conta pelas chaves, como no Python.

## Guards: o atributo do usuário

Com o usuário na mão, um guard confere um atributo e devolve o usuário (já
sem o `Option`) ou um `AppError`. O usuário implementa `AuthUser`, os dois
atributos do `BaseUserModel` que a autorização lê:

```rust
use tempest_rust_sdk::auth::{FlagGuard, GuardOptions, make_flag_guard, require_active, require_admin};
use tempest_rust_sdk::authz::AuthUser;
use tempest_rust_sdk::{AppError, AppException, ForbiddenException};

struct User {
    active: bool,
    admin: bool,
    is_staff: bool,
}

impl AuthUser for User {
    fn is_active(&self) -> bool {
        self.active
    }

    fn is_admin(&self) -> bool {
        self.admin
    }
}

#[derive(Debug, AppException)]
#[app_exception(parent = ForbiddenException, code = "USER_IS_NOT_STAFF", message = "Somente equipe")]
struct UserIsNotStaffError;

fn close_month(user: Option<User>) -> Result<User, AppError> {
    let user: User = require_active(user, GuardOptions::default())?;
    require_admin(Some(user), GuardOptions::default())
}

let require_staff: FlagGuard<User> =
    make_flag_guard(|user: &User| user.is_staff, || UserIsNotStaffError.into(), None);

assert_eq!(close_month(None).err().unwrap().status_code, 401);
let member = User { active: true, admin: false, is_staff: false };
assert_eq!(require_staff(Some(member)).err().unwrap().code, "USER_IS_NOT_STAFF");
```

| Guard | Sem usuário | Atributo falso |
| --- | --- | --- |
| `require_authenticated` | `401 "Authentication required"` | — |
| `require_active` | idem | `403 "User account is inactive"` |
| `require_admin` | idem | `403 "Admin privileges required"` |
| `make_flag_guard` | idem | a sua exceção |
| `make_value_guard` | idem | a sua exceção |

`GuardOptions::exception` troca a recusa do atributo e
`GuardOptions::unauthenticated` a do usuário ausente: um serviço que declarou
`USER_IS_NOT_ADMIN` mantém o seu `code`.

## Permissão por objeto

O token não responde "a Ana pode apagar **este** pedido?": depende da linha.
O `PermissionRegistry` guarda uma regra por permissão e decide nesta ordem:

1. sem usuário, nega;
2. superusuário (`AuthUser::is_admin`, por padrão) passa;
3. com regra registrada e objeto, passa se **alguma** regra aprovar, e só;
4. sem objeto, passa se uma regra aprovar **ou** se a permissão estiver no
   conjunto estático (`AuthUser::permissions`).

A chave casa por texto exato, por `"order.*"` (prefixo com ponto) ou por
`"*"`. O `Permitted<U>` leva isso para a rota, lendo um `PermissionChecker`
da `Extension`:

```rust
use std::sync::Arc;

use axum::extract::{FromRequestParts, Path};
use axum::{Extension, Router, routing::delete};
use tempest_rust_sdk::auth::JwtUser;
use tempest_rust_sdk::authz::{
    AuthUser, PermissionChecker, PermissionCheckerOptions, PermissionObject, PermissionRegistry,
    Permitted, object_getter,
};
use tempest_rust_sdk::NotFoundException;

struct User {
    id: u32,
    admin: bool,
}

struct Order {
    owner_id: u32,
}

impl AuthUser for User {
    fn is_active(&self) -> bool {
        true
    }

    fn is_admin(&self) -> bool {
        self.admin
    }
}

let mut registry: PermissionRegistry<User> = PermissionRegistry::new();
registry.register("order.delete", |user: &User, order: Option<&PermissionObject>| {
    order
        .and_then(|order| order.downcast_ref::<Order>())
        .is_some_and(|order| order.owner_id == user.id)
});

let get_order = object_getter(|parts| {
    Box::pin(async move {
        let Path(id): Path<u32> = Path::from_request_parts(parts, &())
            .await
            .map_err(|_| NotFoundException::default())?;
        Ok(Some(Box::new(Order { owner_id: id }) as Box<PermissionObject>))
    })
});
let checker: PermissionChecker<User> = PermissionChecker::new(
    "order.delete",
    JwtUser::getter(),
    Arc::new(registry),
    PermissionCheckerOptions { get_object: Some(get_order), ..Default::default() },
);

async fn delete_order(Permitted(user): Permitted<User>) -> String {
    format!("apagado por {}", user.id)
}

let app: Router<()> = Router::new()
    .route("/orders/{id}", delete(delete_order).route_layer(Extension(checker)));
```

- `JwtUser::getter()` responde `401` sem usuário; `JwtUser::soft_getter()`
  deixa o anônimo chegar à regra, que nega com `403`.
- O `get_object` roda depois do usuário: o `404` dele só aparece para quem
  tem token.
- Fora da rota, use o registry direto: `registry.has_perm(Some(&user),
  "order.delete", Some(&order)).await` ou `check_permission(...)`, que devolve
  o `403` (`"Permission denied: order.delete"`).
- Regra assíncrona entra com `register_async`; um conjunto estático vindo do
  banco, com `with_permission_resolver`.

## Segredo compartilhado

`TokenAuth` é o `make_token_dependency`: compara um header (`X-Token`, por
padrão) com o segredo, em tempo constante. É um `Layer`, porque além de
barrar ele marca a resposta da rota com `Cache-Control: no-store`, para um
cache na frente do app nunca servir a resposta protegida a quem não mostrou
o segredo:

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{RequireXTokenOptions, TokenAuth, TokenOptions, require_x_token};

let gate = TokenAuth::new("shared-secret", TokenOptions::default()).expect("segredo");
let app: Router = Router::new().route("/internal", get(|| async { "ok" }).route_layer(gate));

assert!(require_x_token("shared-secret", "shared-secret", &RequireXTokenOptions::default()).is_ok());
assert!(TokenAuth::new("", TokenOptions::default()).is_err());
```

Segredo vazio é recusado na montagem (`EmptySecretError`): um `TOKEN_SECRET`
esquecido no `.env` não vira rota pública. Para rodar localmente sem o
segredo, `allow_unauthenticated: true`.

## Diferenças do Python

- Não existe registry global (`default_registry`), nem o decorador
  `@permission`, nem o `PermissionMixin`: o registry é um valor montado no
  startup e compartilhado com `Arc` (D17).
- O `@requires` e o seu aparato (`Guard`, `GuardContractWarning`,
  `TempestPermissionError`, `declared_guards`) não existem: guard é função que
  devolve `Result`, encadeada com `?`, e os erros de contrato que o `@requires`
  pega na importação aqui não compilam (D17).
- `make_flag_guard` e `make_value_guard` recebem uma função que lê o campo, não
  o nome do atributo: erro de digitação é erro de compilação.
- `make_jwt_user_dependency` não tem `session_dependency` nem
  `bearer_scheme`; o loader recebe o claim como `serde_json::Value`.
- `make_permission_checker` recebe o `get_user` como `UserGetter`
  (`JwtUser::getter()`), e o extractor devolve o usuário.
- `TokenAuth` com um header que não é ASCII responde `401`; o Python responde
  `500`, porque `hmac.compare_digest` não aceita texto não-ASCII.
- `TokenAuth` marca `no-store` também quando o handler devolve uma resposta
  montada à mão; no Python o header só entra quando o handler devolve dados.

## Recapitulando

- `JwtUser<U>` carrega o usuário com o seu loader; `Option<JwtUser<U>>` é o
  modo soft.
- `RoleToken` e `PermissionToken` barram pela claim do token: `401` sem token,
  `403` sem o papel.
- Os guards conferem o usuário carregado e aceitam a sua exceção.
- `PermissionRegistry` decide por objeto; `Permitted<U>` leva a decisão para a
  rota.
- `TokenAuth` protege rota interna com um segredo e `no-store`.
