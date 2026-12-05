# OpenAPI

FastAPI documents a route's success response and the `422` it generates
itself, never the `404` or `409` the handler raises. API consumers find the
error codes in production or by reading the service's code. The `openapi`
module closes that gap as Python's `@raises` does: each route's error list
goes into the document, grouped by status with one example per code.

Enable the `openapi` feature, which includes `api`, and describe the routes
with [`utoipa`](https://docs.rs/utoipa):

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["openapi"] }
utoipa = "6"
```

## Declare a route's errors

`Raises<(A, B, ...)>` goes into the `responses(...)` of `#[utoipa::path]`,
next to the success response. The compiler checks the list: renaming an
exception breaks the build, not the documentation.

```rust
use tempest_rust_sdk::openapi::Raises;
use tempest_rust_sdk::{ConflictException, ErrorResponseSchema, NotFoundException};
use utoipa::OpenApi;

#[utoipa::path(
    post,
    path = "/api/products",
    responses(
        (status = 201, description = "Product created"),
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

Every response references the `ErrorResponseSchema` component, the SDK's
error envelope. Register it once in `components(schemas(...))`.

!!! tip "One status, several codes"
    OpenAPI takes one response per status. Two `404` errors with different
    codes become two examples of the same response, and the description joins
    the codes: `"NOT_FOUND | SERVICE_NOT_FOUND"`. Swagger UI shows a selector.

## What the example shows

Each error's example comes from the exception's constants, without building
an instance: `detail` is `MESSAGE`, `code` is `CODE`, and `field` appears when
there is a `FIELD`. Two derive options complete the example:

- `summary`: the example's title. By default, the first line of the struct's
  doc comment, as Python reads the docstring. Without a doc, the type name.
- `details_example`: a representative `details`, as JSON. The macro checks
  the JSON at compile time. Without it, the `parent`'s is inherited.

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

## Translated examples

`Raises` shows the message declared on the class, so the document never
picks a language on its own. To translate the examples, build the responses
with `error_responses` and a catalog, and add them to the operation:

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
        locale: Some("en"),
        descriptions: BTreeMap::from([(404, "Unknown product".to_owned())]),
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

`descriptions` replaces a status's generated description (`"CODE_A | CODE_B"`).

## Serve `/docs` and `/redoc`

`docs_router` serves the document at `/openapi.json`, Swagger UI at `/docs`
(with `/docs/oauth2-redirect`) and ReDoc at `/redoc`. The HTML is the one
FastAPI serves, byte for byte, and the title comes from `info.title`.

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

A page set to `None` is left out. In production, if the documentation must
not be public, skip the `merge`.

## Differences from Python

- A status's examples come in alphabetical order of the code: `utoipa` keeps
  `examples` in a `BTreeMap`. Python keeps the declaration order.
- In the `ErrorResponseSchema` component, the `field` property loses
  `"title": "Field"`, because `utoipa`'s `AnyOf` has no title. The rest of the
  component is Python's.
- `Raises` takes no catalog. For translated examples, use `error_responses`
  with `ErrorResponsesOptions`, as above.
- The name in a repeated key (`"NOT_FOUND (LegacyNotFoundException)"`) is the
  Rust type name. `MfaRequiredException` is spelled differently from Python's
  `MFARequiredException`.

## Recap

- `Raises<(...)>` in `#[utoipa::path]` documents the route's errors.
- The example comes from the exception's constants, plus `summary` and
  `details_example`.
- `error_responses` with a catalog produces translated examples.
- `docs_router` serves `/openapi.json`, `/docs` and `/redoc` as FastAPI does.
