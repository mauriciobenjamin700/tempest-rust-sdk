# Idempotência, URL assinada e cookies

Três peças de segurança HTTP da feature `api`, cada uma com a mesma resposta
do `tempest-fastapi-sdk`:

- `IdempotencyMiddleware`: o retry de um `POST` não cria a linha duas vezes.
- `sign_path` e o extractor `SignedPath`: um link do próprio backend que o
  `<img src>` abre sem header `Authorization`.
- `set_cookie` e `clear_cookie`: o cookie de token com `HttpOnly`, `Secure`
  e `SameSite` ligados por padrão.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api"] }
```

## Idempotency-Key

O cliente manda um `POST` (ou `PUT`, `PATCH`, `DELETE`) com um header
`Idempotency-Key` único. O servidor processa uma vez e guarda a resposta; o
retry com a mesma chave recebe a resposta guardada, sem chamar o handler de
novo. É o padrão do Stripe, da AWS e do GitHub.

```rust
use std::sync::Arc;
use axum::{Router, routing::post};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, IdempotencyMiddleware, IdempotencyOptions, MemoryIdempotencyStore,
    register_exception_handlers,
};

let routes: Router = Router::new().route("/api/orders", post(|| async { "created" }));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default()).layer(
    IdempotencyMiddleware::new(
        Arc::new(MemoryIdempotencyStore::new()),
        IdempotencyOptions {
            ttl_seconds: 24 * 3600,
            ..IdempotencyOptions::default()
        },
    )
    .unwrap(),
);
```

O que entra na regra:

- **Só quem pede.** Requisição sem o header, com o header vazio ou de
  leitura (`GET`) passa direto, sem cache.
- **A chave é do chamador.** A entrada fica sob `(chamador, método, path,
  chave)`. O chamador é um digest dos headers de credencial
  (`Authorization`, `Cookie`, `X-Token`, `X-API-Key`; troque com
  `credential_headers`). Dois clientes que escolhem a mesma chave não veem a
  resposta um do outro.
- **Sem credencial, sem cache.** O login leva o segredo no corpo e devolve
  tokens: um escopo anônimo compartilhado entregaria os tokens de um ao
  outro. `allow_anonymous: true` liga o escopo anônimo, para mutações
  anônimas que podem ser repetidas entre clientes.
- **A chave é do pedido.** A entrada guarda um digest de método, path, query
  e corpo. A mesma chave com outro corpo responde `422`:
  `{"detail":"Idempotency-Key was already used for a different request","code":"IDEMPOTENCY_KEY_REUSED","details":{}}`.
- **Concorrência.** Duas requisições simultâneas com a mesma chave são
  serializadas no processo: a segunda espera e recebe a resposta da
  primeira; o handler roda uma vez.
- **O que não é guardado.** `Set-Cookie` nunca é repetido (seria a sessão de
  outro). `5xx` não é guardado, para o retry chegar ao handler
  (`cache_server_errors: true` muda isso). Corpo que pode não terminar
  (`text/event-stream`, ou sem tamanho conhecido) passa sem ser lido.

!!! warning "Por fora dos exception handlers"
    Adicione o `IdempotencyMiddleware` depois do
    `register_exception_handlers`, como no exemplo: a resposta guardada é o
    envelope final, traduzido, como no Python.

### Identidade própria

Quando a identidade não está nos headers de credencial (um id de API key,
por exemplo), passe um `principal_resolver`. Ele roda **antes** de qualquer
extractor, então derive o valor de uma credencial que ele mesmo verifica:
um header comum do cliente não isola nada. `""` é anônimo.

```rust
use std::sync::Arc;
use axum::http::request::Parts;
use tempest_rust_sdk::api::{IdempotencyOptions, PrincipalResolver};

let resolver: PrincipalResolver = Arc::new(|parts: &Parts| {
    parts
        .headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(|key| key.chars().take(8).collect())
        .unwrap_or_default()
});
let options: IdempotencyOptions = IdempotencyOptions {
    principal_resolver: Some(resolver),
    ..IdempotencyOptions::default()
};
```

### Store

`MemoryIdempotencyStore` serve para uma réplica. Com mais de uma, as
réplicas precisam ver as entradas umas das outras: implemente o trait
`IdempotencyStore` (`get` e `set`) sobre o seu Redis. Um `Err` do store vira
a resposta de erro dele.

```rust
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::api::{CachedResponse, IdempotencyStore, StoreFuture};

struct NoStore;

impl IdempotencyStore for NoStore {
    fn get<'a>(&'a self, _key: &'a str) -> StoreFuture<'a, Option<CachedResponse>> {
        Box::pin(async { Ok(None) })
    }

    fn set<'a>(&'a self, _key: &'a str, _response: CachedResponse, _ttl_seconds: u64) -> StoreFuture<'a, ()> {
        Box::pin(async { Err(AppError::default()) })
    }
}
```

## URL assinada

O `<img src>`, o `<video src>` e o link de download não mandam
`Authorization`. Quem já autorizou o chamador (o mapper que monta a resposta)
devolve um link do próprio backend com validade curta:
`/files/<chave>?expires=<ts>&signature=<mac>`. A rota confere a assinatura
antes de servir.

```rust
use axum::extract::Path;
use axum::{Extension, Router, routing::get};
use chrono::TimeDelta;
use tempest_rust_sdk::api::{SignedPath, SignedPathAuth, sign_path};

async fn download(Path(key): Path<String>, _: SignedPath) -> String {
    format!("bytes of {key}")
}

let url: String = sign_path("/files/relatório 2026.pdf", "s3cret", TimeDelta::minutes(5), "files").unwrap();
assert!(url.starts_with("/files/relat%C3%B3rio%202026.pdf?expires="));

let app: Router = Router::new()
    .route("/files/{*key}", get(download))
    .layer(Extension(SignedPathAuth::new("s3cret", "files").unwrap()));
```

- **A URL é a do Python, byte a byte.** Uma URL assinada por um SDK é aceita
  pelo outro. A chave do MAC é derivada do segredo e do `purpose`, então
  reaproveitar o segredo do JWT é seguro, e uma URL de `"files"` não vale
  para `"email-link"`.
- **O path assinado é o decodificado**, o mesmo que a rota casa:
  `/files/a%2Fb` e `/files/a/b` dividem a assinatura. Passe a `sign_path` o
  path como a rota vai ver, nunca já codificado.
- **Dois `403` distintos.** `SIGNED_URL_INVALID` para assinatura errada,
  parâmetro ausente ou `expires` que não é número;
  `SIGNED_URL_EXPIRED` para assinatura autêntica vencida. O cliente pede uma
  URL nova no segundo caso. `403` e não `401`: a URL é uma capacidade, não um
  login, e o `401` dispararia o "sessão expirou" do frontend.
- A assinatura é conferida antes da validade, então um `expires` forjado é
  inválido, não vencido. A URL deixa de valer no segundo do `expires`.
- `SignedPath` lê o `SignedPathAuth` das extensões; um grupo de rotas com
  outro `purpose` usa `.route_layer(Extension(...))`. Sem a extensão, `500`.
  Atrás de `nest`, o path conferido é o original, não o cortado.

`verify_path` faz a conferência sem extractor, e `sign_path_at` /
`verify_path_at` recebem o instante (para teste).

## Cookies

`set_cookie` escreve o `Set-Cookie` que o `Response.set_cookie` do Starlette
escreveria, com os padrões endurecidos do SDK: `HttpOnly`, `Secure`,
`SameSite=lax`, path `/`.

```rust
use axum::http::HeaderMap;
use tempest_rust_sdk::api::{ClearCookieOptions, SetCookieOptions, clear_cookie, set_cookie};

let mut headers: HeaderMap = HeaderMap::new();
set_cookie(&mut headers, "access_token", "abc", &SetCookieOptions {
    max_age: Some(900),
    ..SetCookieOptions::default()
})
.unwrap();
set_cookie(&mut headers, "refresh_token", "r.t-1", &SetCookieOptions {
    max_age: Some(1_209_600),
    path: "/api/auth".to_owned(),
    ..SetCookieOptions::default()
})
.unwrap();
assert_eq!(
    headers.get_all("set-cookie").iter().next().unwrap(),
    "access_token=abc; HttpOnly; Max-Age=900; Path=/; SameSite=lax; Secure",
);

let mut logout: HeaderMap = HeaderMap::new();
clear_cookie(&mut logout, "refresh_token", &ClearCookieOptions {
    path: "/api/auth".to_owned(),
    ..ClearCookieOptions::default()
})
.unwrap();
```

- `max_age` `None` ou `Some(0)` é cookie de sessão. Espelhe o TTL do token.
- Restrinja o refresh ao endpoint dele (`path`): ele não vai junto nas outras
  chamadas.
- `clear_cookie` precisa das mesmas opções do `set_cookie`, senão o browser
  ignora a remoção.
- Valor com caractere fora do alfabeto do cookie sai entre aspas, com o
  escape do `http.cookies` (`"a\054b"`). Nome reservado (`Path`) ou ilegal
  (`a b`) é `CookieError`, com a mensagem do Python.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `IdempotencyMiddleware`: header repetido | A resposta é remontada a partir de um `dict` dos headers: só o último valor de cada nome fica, **também na primeira resposta**. Login que põe dois `Set-Cookie` entrega um. | Os headers repetidos ficam, em ordem, na resposta e na repetição (`Set-Cookie` segue fora da repetição). |
| `IdempotencyMiddleware`: corpo sem fim | `Content-Length` ausente ou mídia de stream. | O mesmo, com "tamanho conhecido" = `Content-Length` ou `size_hint` exato do body (o axum não põe `Content-Length` na resposta). |
| `RedisIdempotencyStore` | Embutido. | Ainda não: implemente `IdempotencyStore` (vem com a feature `cache`, 0.3). |
| `CachedResponse.media_type` | Campo guardado (sempre `None` no middleware). | Não existe. |
| `set_cookie`: caractere de controle no `path`/`domain` | Escreve o header, que o servidor recusa depois. | `CookieError::InvalidHeaderValue`, sem escrever nada. |
| `set_cookie`: alvo | Recebe a `Response`. | Recebe o `HeaderMap` (`response.headers_mut()`). |
| `make_signed_path_dependency` | Fábrica de dependência. | `SignedPath` + `Extension(SignedPathAuth)`, como o `BearerToken`. |

## Recapitulando

- `IdempotencyMiddleware` por fora dos exception handlers; a entrada é do
  chamador e do pedido, e chave reusada com outro corpo é `422`.
- `sign_path` no mapper, `SignedPath` na rota; a URL é a mesma do Python.
- `set_cookie` / `clear_cookie` com as mesmas opções nas duas pontas.
