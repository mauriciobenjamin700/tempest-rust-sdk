# API

A camada HTTP fica atrás da feature `api`:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api", "sqlite"] }
```

Ela traz o que um serviço FastAPI do `tempest-fastapi-sdk` ganha ao chamar
`register_exception_handlers`, `RequestIDMiddleware`, `make_health_router` e
`run_server`. As respostas são as mesmas do Python, byte a byte: um teste de
contrato manda as mesmas requisições para um app FastAPI real e para o app
Rust e compara status, headers e corpo.

## Montando o app

A ordem importa. O tratamento de erro fica por dentro, e o request id por
fora, para o envelope de erro enxergar o id:

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, HealthRouterOptions, RequestIdMiddleware, make_health_router,
    register_exception_handlers,
};
use tempest_rust_sdk::{AppError, NotFoundException};

async fn get_item() -> Result<String, AppError> {
    Err(NotFoundException::default().into())
}

let routes: Router = Router::new()
    .route("/api/items/{item_id}", get(get_item))
    .merge(make_health_router(HealthRouterOptions::default()).unwrap());

let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default())
    .layer(RequestIdMiddleware::default());
```

!!! tip "Erro é `Result<_, AppError>`"
    O handler devolve `Err(...)` em vez de levantar exceção. Qualquer exceção
    do SDK vira `AppError` com `.into()`, e o `?` faz a conversão sozinho.

## O envelope de erro

Toda falha sai no mesmo formato:

```json
{"detail": "Item not found", "code": "NOT_FOUND", "details": {"item_id": "7"}}
```

`register_exception_handlers` cobre quatro casos:

| Falha | Resposta |
| --- | --- |
| `AppError` devolvido pelo handler | O envelope da exceção, com `field` quando houver. |
| Pânico no handler | `500 INTERNAL_SERVER_ERROR` com `details.request_id`. A mensagem do pânico vai para o log, nunca para o cliente. |
| Status de erro sem corpo (rota inexistente, método errado, handler que devolve só `StatusCode`) | `{"detail": "Not Found"}`, com a frase do status. |
| Status 5xx sem corpo | O envelope completo, `code` `INTERNAL_SERVER_ERROR`. |

Uma resposta de erro que o próprio handler escreveu, com corpo, passa
intacta.

### Envelope também nos 4xx do framework

Por padrão, um 404 de rota inexistente responde só `{"detail": "Not Found"}`,
como o FastAPI. Com `envelope_client_errors`, ele ganha `code` e `details`:

```json
{"detail": "Not Found", "code": "NOT_FOUND", "details": {"request_id": "req-42"}}
```

O `code` vem de `STATUS_ERROR_CODES`. Status fora da tabela (400, 405)
respondem `HTTP_<status>`.

## Validação de entrada

`ValidJson<T>` lê o corpo e `ValidQuery<T>` lê a query string, os dois com
um `T` que deriva `Schema` ([Schemas](schemas.md)). Falhou, a resposta é o
`422` do FastAPI, com todos os erros:

```rust
use axum::{Json, Router, routing::post};
use serde::Serialize;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::api::{ValidJson, ValidQuery};

#[derive(Serialize, Schema)]
struct ProductCreateSchema {
    #[schema(min_length = 1)]
    name: String,
    #[schema(ge = 0)]
    price: i64,
}

#[derive(Schema)]
struct ProductQuerySchema {
    #[schema(default = 1, ge = 1)]
    page: i64,
    #[schema(default)]
    ids: Vec<i64>,
}

async fn create(
    ValidQuery(query): ValidQuery<ProductQuerySchema>,
    ValidJson(body): ValidJson<ProductCreateSchema>,
) -> Json<ProductCreateSchema> {
    let _ = (query.page, query.ids);
    Json(body)
}

let app: Router = Router::new().route("/api/products", post(create));
```

Um `POST` com `{"price": -1}` responde:

```json
{"detail": [
  {"type": "missing", "loc": ["body", "name"], "msg": "Field required", "input": {"price": -1}},
  {"type": "greater_than_equal", "loc": ["body", "price"], "msg": "Input should be greater than or equal to 0", "input": -1, "ctx": {"ge": 0}}
]}
```

As regras do corpo são as do FastAPI: corpo vazio é `missing` em `["body"]`,
e um `Content-Type` que não é JSON (`application/json` ou
`application/*+json`) faz o corpo ser validado como texto. Na query, um
`Vec` recebe todos os valores de `?ids=1&ids=2`; os outros campos ficam com o
último.

Com `envelope_validation_errors` (ou `envelope_client_errors`), o `422` vem
no envelope do SDK, com a mensagem de cada erro traduzida pelo catálogo:

```json
{"detail": "Erro de validação", "code": "VALIDATION_ERROR",
 "details": {"errors": [{"loc": ["body", "name"], "type": "missing", "msg": "Campo obrigatório"}],
             "request_id": "req-42"}}
```

## Mensagens traduzidas

Com um catálogo, o `detail` sai no idioma da requisição:

```rust
use std::sync::Arc;

use tempest_rust_sdk::api::{ExceptionHandlerOptions, LocaleResolverOptions, make_locale_resolver};
use tempest_rust_sdk::default_message_catalog;

let catalog = Arc::new(default_message_catalog());
let options = ExceptionHandlerOptions {
    locale_resolver: Some(make_locale_resolver(
        &LocaleResolverOptions::default(),
        Some(Arc::clone(&catalog)),
    )),
    catalog: Some(catalog),
    envelope_client_errors: true,
    ..ExceptionHandlerOptions::default()
};
```

O idioma é escolhido nesta ordem:

1. o parâmetro `?lang=` da URL;
2. a extensão `RequestLocale`, que um layer seu coloca na requisição;
3. o header `Accept-Language`;
4. `default_locale` (`pt-BR`).

Uma tag que o catálogo não tem é ignorada e a próxima fonte responde.

!!! warning "O idioma é decidido antes do handler"
    O resolver lê a requisição **antes** de ela chegar ao handler. Um
    `RequestLocale` precisa vir de um layer **por fora** do
    `register_exception_handlers`, não do handler.

## Banco por requisição

`Db` é o `Depends(db.session_dependency)` do Python: a `DatabaseConnection`
do estado do router. `Inject<T>` é o `Depends(get_controller)`: monta um `T`
que implementa `FromConnection` a partir dela. `BaseRepository`,
`BaseService` e `BaseController` já implementam, com a conexão própria
(`BaseRepository::owned`). O estado pode ser a própria `DatabaseConnection`
ou qualquer estado com `FromRef<Estado> for DatabaseConnection`.

```rust
use axum::{Router, routing::get};
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::api::Db;

async fn ping(Db(db): Db) -> &'static str {
    if db.ping().await.is_ok() { "up" } else { "down" }
}

fn app(db: DatabaseConnection) -> Router {
    Router::new().route("/ping", get(ping)).with_state(db)
}
```

O controller do seu domínio, com `Inject`, está no
[Primeiro serviço](tutorial.md).

## Request id

`RequestIdMiddleware` lê o `X-Request-ID` da requisição e devolve o mesmo
valor na resposta. Quando o header falta ou é inválido, gera um UUID v4.

Válido é o que o Python aceita: de 1 a 128 caracteres entre letras ASCII,
dígitos e `._-:+/=`. Espaço, quebra de linha e acento ficam de fora, então o
id não forja linha de log nem header.

O handler lê o id pela extensão `RequestId`, e qualquer código da mesma
requisição pelo `get_request_id()`:

```rust
use axum::Extension;
use tempest_rust_sdk::api::{RequestId, get_request_id};

async fn show(Extension(RequestId(id)): Extension<RequestId>) -> String {
    assert_eq!(get_request_id().as_deref(), Some(id.as_str()));
    id
}
```

## Access log

`AccessLogMiddleware` escreve **uma linha por requisição**, com campos
estruturados, no target `tempest.access`:

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{AccessLogMiddleware, AccessLogOptions, RequestIdMiddleware};

let app: Router = Router::new()
    .route("/api/items/{item_id}", get(|| async { "ok" }))
    .layer(AccessLogMiddleware::new(AccessLogOptions {
        exempt_paths: vec!["/health".to_owned()],
        exempt_prefixes: vec!["/api/sse".to_owned()],
        trusted_ip_header: Some("x-real-ip".to_owned()),
        ..AccessLogOptions::default()
    }))
    .layer(RequestIdMiddleware::default());
```

Com o [`configure_logging`](core.md), a linha é a mesma do Python:

```json
{"timestamp": "...", "level": "INFO", "logger": "tempest.access", "message": "GET /api/items/1 200 2.5ms", "request_id": "req-1", "http_method": "GET", "http_path": "/api/items/1", "http_query": "token=[REDACTED]&q=1", "http_status": 200, "duration_ms": 2.458, "client_ip": "203.0.113.9"}
```

- Status `500` ou mais sai em `ERROR`; o resto, no `level` das opções.
- O path e a query passam por `redact_capability_url`: um token de reset no
  log é uma conta tomada para quem lê o log. `redact_capability_urls: false`
  desliga; `redact` acrescenta a sua função depois dela.
- `exempt_paths` compara por igualdade, `exempt_prefixes` por prefixo.
- O `request_id` vem do contexto quando o access log está por dentro do
  `RequestIdMiddleware`, e do header da resposta quando está por fora: a
  ordem não importa.
- Um pânico sai com status `500` e `"error": "panic"`, e continua subindo.

Um teste de contrato compara a linha de 18 requisições com a do
`AccessLogMiddleware` Python (só `timestamp` e `duration_ms` variam).

## IP do cliente

`get_client_ip_from_scope` resolve o IP a partir dos headers e das extensões
da requisição. Ele confia num **único** header que o proxy de borda
escreve, e cai para o par TCP do `ConnectInfo` quando o header falta ou não
é um IP:

```rust
use std::net::SocketAddr;
use axum::extract::ConnectInfo;
use axum::http::Request;
use tempest_rust_sdk::api::get_client_ip_from_scope;

let mut request: Request<()> = Request::builder().header("x-real-ip", "2001:0db8::1").body(()).unwrap();
request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 5000))));
assert_eq!(get_client_ip_from_scope(request.headers(), request.extensions(), Some("x-real-ip")), "2001:db8::1");
```

!!! danger "Nunca `X-Forwarded-For`"
    O cliente escreve o que quiser nesse header. Use o header de um salto
    só que a borda sobrescreve (`X-Real-IP`, `CF-Connecting-IP`).

Sem `ConnectInfo` (o router servido sem
`into_make_service_with_connect_info`), o par é `"unknown"`.

## Health

`make_health_router` cria duas rotas sob `/health`:

- `GET /health/liveness`: sempre `200 {"status": "ok"}`;
- `GET /health/readiness`: roda as verificações ao mesmo tempo e responde
  `200 {"status": "ready", ...}` ou `503 {"status": "not_ready", ...}`.

```rust
use std::time::Duration;

use tempest_rust_sdk::api::{HealthRouterOptions, health_check, make_health_router};

let options = HealthRouterOptions {
    checks: [("cache".to_owned(), health_check(|| async { true }))]
        .into_iter()
        .collect(),
    version: Some("1.2.3".to_owned()),
    timeout: Some(Duration::from_secs(2)),
    ..HealthRouterOptions::default()
};
let health: axum::Router = make_health_router(options).unwrap();
```

A resposta de readiness fica assim:

```json
{"status": "ready", "checks": {"cache": true}, "version": "1.2.3"}
```

Uma verificação que entra em pânico ou passa do `timeout` (3 s por padrão)
conta como `false`. Com a feature `db`, `db: Some(manager)` adiciona a
verificação `database` antes das outras.

!!! tip "Esconda os nomes de um balanceador público"
    `expose_checks: false` tira `checks` da resposta. O status continua
    dizendo se está pronto.

## Tamanho do corpo

`BodySizeLimitMiddleware` é o do Python: corta o corpo grande antes de o app
pagar por ele. Um teste de contrato manda 10 corpos, declarados e em
streaming, para os dois apps e compara status, `content-type` e corpo.

```rust
use axum::{Router, routing::post};
use tempest_rust_sdk::api::BodySizeLimitMiddleware;

let app: Router = Router::new()
    .route("/api/items", post(|body: String| async move { body }))
    .route("/uploads/avatar", post(|| async { "stored" }))
    .layer(BodySizeLimitMiddleware::new(1_048_576).exclude_prefixes(["/uploads"]));
```

- `Content-Length` acima do limite responde `413` na hora, sem ler um byte.
- Corpo em chunks (ou com `Content-Length` mentiroso) é contado enquanto o
  app lê; passou do limite, a resposta do app vira o `413`. Handler que não
  lê o corpo mantém a resposta dele.
- O `413` é o envelope do SDK:
  `{"detail":"Request body too large.","code":"REQUEST_BODY_TOO_LARGE","details":{"max_bytes":N}}`.
- `exclude_prefixes` compara por prefixo de texto: `/uploads` cobre
  `/uploads-legacy` também. `0` desliga o limite; não use em produção.

## CORS

`CorsLayer` é o `apply_cors` do Python: o mesmo `CORSMiddleware` do
Starlette, com as mesmas respostas. Um teste de contrato manda 17 requisições
contra 5 configurações para os dois apps e compara status, corpo e headers.

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{CorsLayer, CorsOptions};

let app: Router = Router::new()
    .route("/api/items", get(|| async { "ok" }))
    .layer(
        CorsLayer::new(CorsOptions {
            origins: vec!["https://app.example.com".to_owned()],
            origin_regex: Some(r"https://[a-z0-9-]+\.preview\.example\.com".to_owned()),
            allow_credentials: true,
            ..CorsOptions::default()
        })
        .unwrap(),
    );
```

- O padrão de `CorsOptions` é o do `CORSSettings`: toda origem, todo método,
  todo header, sem credenciais, `X-Request-ID` exposto, preflight cacheado
  por 600 s.
- Preflight (`OPTIONS` com `Origin` e `Access-Control-Request-Method`) nunca
  chega no app: responde `200 OK` ou `400 Disallowed CORS origin, method,
  headers, private-network`, com o que falhou.
- `origin_regex` precisa casar com a origem inteira, como o `re.fullmatch`:
  `https://pr1.preview.example.com.evil.net` não passa no padrão acima.
- Com a feature `settings`, `CorsOptions::from(&cors_settings)` monta as
  opções a partir do `CorsSettings`; `CORS_ORIGIN_REGEX` vazio desliga o
  padrão.

!!! warning "Fica por fora de tudo"
    Adicione o `CorsLayer` por último, depois do `RequestIdMiddleware`: assim
    o preflight não passa pelas outras camadas e a resposta de erro também
    leva os headers.

O guard de produção do `CorsSettings` compila `CORS_ORIGIN_REGEX` com o mesmo
motor do `CorsLayer` (`fancy-regex`, com look-around como o `re`): o padrão que
o layer aceita é o padrão que o guard julga.

## Subindo o servidor

```rust
use axum::Router;
use tempest_rust_sdk::api::{ServerOptions, run_server};

async fn serve(app: Router) -> std::io::Result<()> {
    run_server(app, &ServerOptions::default()).await
}
```

`run_server` escuta em `127.0.0.1:8000` por padrão. `0.0.0.0` só quando
outra máquina precisa alcançar o serviço. No Ctrl+C ele para de aceitar
conexões e termina as requisições em andamento.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `HEAD` numa rota `GET` | `405`, `Allow: GET`. | O axum responde o `HEAD`, como pede a RFC 9110; o `405` de outro método traz `Allow: GET,HEAD`. |
| Falha não tratada | Exceção Python. | Pânico. O envelope é o mesmo. |
| Idioma pelo usuário logado | `make_locale_resolver` lê `request.state.user.locale`. | Ainda não: vem com a camada `auth` (0.2). Use `RequestLocale`. |
| JSON malformado | `ctx.error` (e a mensagem traduzida) vem do módulo `json` do Python: `Expecting property name enclosed in double quotes`. | Vem do `serde_json`: `key must be a string`. Posição, tipo e formato são os mesmos. |
| `run_server` | Recebe `settings` e `reload`. | Só `host` e `port`; `settings` chega com a camada de configuração, e `reload` não existe em binário compilado. |
| `AccessLogMiddleware`: falha | O nome da classe da exceção (`"error": "RuntimeError"`). | `"panic"` para pânico; o nome do tipo de erro para um `Err` do serviço interno. |
| `AccessLogMiddleware`: `logger_name` | O logger dos registros, que o `logging` roteia. | O valor da chave `logger`. O target do `tracing` é fixo (`tempest.access`), e é por ele que o `configure_logging` filtra. |
| `AccessLogMiddleware`: WebSocket | O escopo `websocket` não passa por ele. | A requisição com `Upgrade: websocket` não gera linha. |
| `BodySizeLimitMiddleware`: corpo em streaming estourado | O handler que lê o corpo recebe `ClientDisconnect`, que sai no log como exceção não tratada ([tempest-fastapi-sdk#973](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/973)). | O corpo termina em erro e a resposta vira o `413`, sem log de erro. |
| `CorsLayer`: regex inválida | Erro do `re.compile` quando o Starlette monta a pilha. | `InvalidOriginRegex` no `CorsLayer::new`. |
| `CorsLayer`: motor da regex | `re` do Python. | `fancy-regex`: look-around e backreference iguais; sintaxe exclusiva de um dos dois não compila no outro. |
| `CorsLayer`: WebSocket | O escopo `websocket` não passa por ele. | O handshake com `Upgrade: websocket` passa intocado. |

## O que ainda não veio

- `on_server_error`, `envelope_builder`, `redact_exception` e
  `include_traceback`.
- `include_layer_timings` do `AccessLogMiddleware` (vem com `core/timing`).

## Recapitulando

- `register_exception_handlers` por dentro, `RequestIdMiddleware` por fora.
- Handler devolve `Result<_, AppError>`; pânico vira 500 sem vazar detalhe.
- `ValidJson` e `ValidQuery` dão o `422` do FastAPI, com todos os erros.
- Com catálogo, o `detail` sai traduzido por `?lang=`, `RequestLocale` ou
  `Accept-Language`.
- `BodySizeLimitMiddleware` corta corpo grande com `413`.
- `CorsLayer` por fora de tudo, com as respostas do `CORSMiddleware`.
- `make_health_router` dá liveness e readiness; `run_server` sobe em
  `127.0.0.1:8000`.
- `AccessLogMiddleware` dá uma linha por requisição, com path e query
  redigidos; `get_client_ip_from_scope` confia num header só.
