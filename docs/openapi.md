# OpenAPI

O FastAPI documenta a resposta de sucesso de uma rota e o `422` que ele mesmo
gera, nunca o `404` ou o `409` que o handler levanta. Quem consome a API
descobre os códigos de erro em produção ou lendo o código do serviço. O
módulo `openapi` resolve isso como o `@raises` do Python: a lista de erros de
cada rota fica no documento, agrupada por status e com um exemplo por código.

Ative a feature `openapi`, que inclui a `api`, e use o
[`utoipa`](https://docs.rs/utoipa) para descrever as rotas:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["openapi"] }
utoipa = "6"
```

## Declarar os erros de uma rota

`Raises<(A, B, ...)>` entra no `responses(...)` do `#[utoipa::path]`, ao lado
da resposta de sucesso. A lista é conferida pelo compilador: renomear uma
exceção quebra a build, não a documentação.

```rust
use tempest_rust_sdk::openapi::Raises;
use tempest_rust_sdk::{ConflictException, ErrorResponseSchema, NotFoundException};
use utoipa::OpenApi;

#[utoipa::path(
    post,
    path = "/api/products",
    responses(
        (status = 201, description = "Produto criado"),
        Raises<(NotFoundException, ConflictException)>,
    ),
)]
async fn create_product() {}

#[derive(OpenApi)]
#[openapi(paths(create_product), components(schemas(ErrorResponseSchema)))]
struct ApiDoc;

let document = ApiDoc::openapi();
let post = document.paths.paths["/api/products"].post.as_ref().expect("post");
assert!(post.responses.responses.contains_key("404"));
assert!(post.responses.responses.contains_key("409"));
```

Cada resposta aponta para o component `ErrorResponseSchema`, o envelope de
erro do SDK. Registre-o uma vez em `components(schemas(...))`.

!!! tip "Um status, vários códigos"
    O OpenAPI aceita uma resposta por status. Dois erros `404` com códigos
    diferentes viram dois exemplos da mesma resposta, e a descrição junta os
    códigos: `"NOT_FOUND | SERVICE_NOT_FOUND"`. O Swagger UI mostra um seletor.

## O que o exemplo mostra

O exemplo de cada erro sai das constantes da exceção, sem construir uma
instância: `detail` é a `MESSAGE`, `code` é o `CODE` e `field` aparece quando
há `FIELD`. Duas opções do derive completam o exemplo:

- `summary`: o título do exemplo. Por padrão é a primeira linha do doc
  comment da struct, como o Python lê a docstring. Sem doc, vale o nome do
  tipo.
- `details_example`: um `details` representativo, em JSON. O macro confere o
  JSON em tempo de compilação. Sem ele, herda o do `parent`.

```rust
use tempest_rust_sdk::openapi::ErrorDoc;
use tempest_rust_sdk::{AppException, NotFoundException};

/// Raised when the service does not exist.
#[derive(Debug, AppException)]
#[app_exception(
    parent = NotFoundException,
    code = "SERVICE_NOT_FOUND",
    message = "Service not found",
    field = "service_id",
    details_example = r#"{"service_id": "42"}"#
)]
struct ServiceNotFoundException;

let doc: ErrorDoc = ErrorDoc::of::<ServiceNotFoundException>();
assert_eq!(doc.summary, "Raised when the service does not exist.");
assert_eq!(doc.details_example["service_id"], "42");
```

## Exemplos traduzidos

O `Raises` mostra a mensagem declarada na classe, para o documento não
escolher idioma sozinho. Para traduzir os exemplos, monte as respostas com
`error_responses` e um catálogo, e acrescente-as à operação:

```rust
use std::collections::BTreeMap;

use tempest_rust_sdk::openapi::{ErrorResponsesOptions, ErrorSet, error_responses};
use tempest_rust_sdk::{ErrorResponseSchema, NotFoundException, default_message_catalog};
use utoipa::OpenApi;

#[utoipa::path(get, path = "/api/products/{id}", responses((status = 200, description = "OK")))]
async fn get_product() {}

#[derive(OpenApi)]
#[openapi(paths(get_product), components(schemas(ErrorResponseSchema)))]
struct ApiDoc;

let catalog = default_message_catalog();
let errors = error_responses(
    &<NotFoundException as ErrorSet>::error_docs(),
    &ErrorResponsesOptions {
        catalog: Some(&catalog),
        locale: Some("pt-BR"),
        descriptions: BTreeMap::from([(404, "Produto inexistente".to_owned())]),
    },
);
let mut document = ApiDoc::openapi();
let get = document
    .paths
    .paths
    .get_mut("/api/products/{id}")
    .and_then(|item| item.get.as_mut())
    .expect("get");
get.responses.responses.extend(errors);
```

`descriptions` troca a descrição gerada (`"CODE_A | CODE_B"`) de um status.

## Servir `/docs` e `/redoc`

`docs_router` serve o documento em `/openapi.json`, o Swagger UI em `/docs`
(com `/docs/oauth2-redirect`) e o ReDoc em `/redoc`. O HTML é o mesmo que o
FastAPI serve, byte a byte, e o título vem do `info.title`.

```rust
use axum::Router;
use tempest_rust_sdk::openapi::{DocsOptions, docs_router};
use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(info(title = "Products API"))]
struct ApiDoc;

let app: Router = Router::new().merge(docs_router(
    &ApiDoc::openapi(),
    &DocsOptions {
        redoc_url: None,
        ..Default::default()
    },
));
```

Cada página com `None` fica de fora. Em produção, se a documentação não deve
ser pública, não faça o `merge`.

## Diferenças do Python

- Os exemplos de um status saem em ordem alfabética do código: o `utoipa`
  guarda `examples` num `BTreeMap`. No Python, saem na ordem da declaração.
- No component `ErrorResponseSchema`, o campo `field` perde o
  `"title": "Field"`, porque o `AnyOf` do `utoipa` não tem título. O resto do
  component é o do Python.
- O `Raises` não recebe catálogo. Para exemplos traduzidos, use
  `error_responses` com `ErrorResponsesOptions`, como acima.
- O nome usado na chave repetida (`"NOT_FOUND (LegacyNotFoundException)"`) é o
  nome do tipo Rust. `MfaRequiredException` se escreve diferente do
  `MFARequiredException` do Python.

## Recapitulando

- `Raises<(...)>` no `#[utoipa::path]` documenta os erros da rota.
- O exemplo vem das constantes da exceção, mais `summary` e
  `details_example`.
- `error_responses` com catálogo gera exemplos traduzidos.
- `docs_router` serve `/openapi.json`, `/docs` e `/redoc` como o FastAPI.
