# tempest-rust-sdk

`tempest-rust-sdk` is a library for building **web APIs in Rust**. It works
with [axum](https://docs.rs/axum), which handles the HTTP routes, and
[SeaORM](https://www.sea-ql.org/SeaORM/), which handles the database, and
brings ready what almost every API needs around them: validation of incoming
data, errors always in the same shape, pagination, login, cache,
queues, file upload and payments.

You write the rules of your business. The rest comes from the SDK, already
tested.

!!! tip "Never used Rust?"
    Start with **[Install Rust](install-rust.md)** and go on to
    **[Your first API](first-project.md)**: creating the project with `cargo`
    and answering the first request, one command at a time.

## What the code looks like

A route that receives a product. The rules live in the `struct` itself: a name
with at least one character and a price that is not negative.

```rust
use axum::routing::post;
use axum::{Json, Router};
use serde::Serialize;
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, ValidJson, register_exception_handlers};

#[derive(Serialize, Schema)]
struct ProductSchema {
    #[schema(min_length = 1)]
    name: String,
    #[schema(ge = 0)]
    price: i64,
}

async fn create_product(ValidJson(product): ValidJson<ProductSchema>) -> Json<ProductSchema> {
    Json(product)
}

pub fn build_app() -> Router {
    let routes: Router = Router::new().route("/products", post(create_product));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}
```

Send a wrong product, `{"price": -1}`. The `create_product` function is not even
called, and the answer is a `422` that says everything that is wrong:

```json
{"detail": [
  {"type": "missing", "loc": ["body", "name"], "msg": "Field required", "input": {"price": -1}},
  {"type": "greater_than_equal", "loc": ["body", "price"], "msg": "Input should be greater than or equal to 0", "input": -1, "ctx": {"ge": 0}}
]}
```

## What ships ready

| You need | Use | Page |
| --- | --- | --- |
| to refuse invalid data and answer errors in one shape | `Schema`, `ValidJson`, `AppError` | [API](api.md), [Exceptions](exceptions.md) |
| tables, filters and pagination | `#[model]`, `BaseRepository` | [Database](db.md), [Schemas](schemas.md) |
| service layers without repeated code | `BaseService`, `BaseController` | [Services and controllers](services.md) |
| signup, login and permissions | `UserAuthService`, `make_auth_router` | [Signup and login](auth-flows.md), [Authorization](authz.md) |
| settings from environment variables | `#[derive(Settings)]` | [Settings](settings.md) |
| a Redis cache | `cached` | [Cache](cache.md) |
| background tasks and messages | `MessageBroker` | [Queue](queue.md), [Tasks](tasks.md) |
| to receive files | local or S3 storage | [Storage](storage.md), [S3](storage-s3.md) |
| to charge through Pix and cards | `PixProvider`, `CardProvider` | [Payments](payment.md) |
| logs, metrics and tracing | `configure_logging`, `Timed` | [Logging](core.md), [Operations](observability.md), [OpenTelemetry](otel.md) |
| to test the whole app | `make_test_database` | [Testing](testing.md) |

The menu has every page, and the reference of each item is on
[docs.rs](https://docs.rs/tempest-rust-sdk).

## Installation

Inside a project created with `cargo new`, with Rust 1.94 or newer:

```bash
cargo add tempest-rust-sdk --features api,sqlite
```

The base crate is lean. Each capability is a Cargo *feature* you turn on when
you need it, such as `api`, `sqlite`, `postgres`, `auth`, `cache` or `email`.
Every page says which one is its own. In `Cargo.toml`:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.3", features = ["api", "sqlite"] }
```

## Where to go next

1. [Install Rust](install-rust.md): the compiler and `cargo`.
2. [Your first API](first-project.md): creating the project and answering the
   first request.
3. [First service](tutorial.md): database, validation, layers and tests, in a
   whole service.
4. [The `tempest` CLI](cli.md): generating a project already split into layers.

## If you know tempest-fastapi-sdk

This crate is the Rust version of
[`tempest-fastapi-sdk`](https://pypi.org/project/tempest-fastapi-sdk/), the
Python SDK of the same family. You do not need to know it to use this one.

**Same names, same semantics and the same HTTP contract** as the Python
SDK, translated into Rust's type system. A React client cannot tell which of
the two SDKs answers: error envelope, pagination and status codes are
identical. Every page proves it with a contract test against Python.

| In Python | In Rust |
| --- | --- |
| generic base class | trait with associated types |
| `filters: dict` | the same dictionary in JSON, checked against the columns |
| optional kwargs | struct with `Default` and the same field names |
| extra (`[auth]`) | Cargo feature with the same name |

Every Cargo feature has the name of the Python extra it ports.

## Module by module

- [Core](core.md): JSON logging identical to Python's, secret redaction and
  the request id on every line.
- [Exceptions](exceptions.md): the error envelope, the ready-made
  exceptions, the derive for your own and the PT-BR/EN-US message catalog.
- [Schemas](schemas.md): page, cursor and sync pagination, search, response
  fields, UTC dates in the Pydantic format and the Link header.
- [Database](db.md): the connection, `#[model]` with the `BaseModel`
  columns, filters with the Python conventions, `Q` and `BaseRepository`.
- [Services and controllers](services.md): `BaseService` and
  `BaseController`, with the response mapped by `From<Model>`.
- [API](api.md): the error envelope for every failure, translated messages,
  request id, access log, client IP, health routes and `run_server`.
- [Settings](settings.md): `#[derive(Settings)]` reading the environment and
  `.env` as `pydantic-settings` does, the server, database, CORS and log
  fragments, the production guard and renamed variables.
- [Cache and Redis stores](cache.md): `cached` with namespace and tag
  invalidation, and the Redis stores of the rate limit, the honeypot,
  idempotency and the throttle, with Python's keys.
- [Feature flags](flags.md): `FeatureFlags` over memory, environment, Redis
  and layered backends, and the `make_flag_dependency` route guard.
- [Payments](payment.md): the contract for Pix, cards and payouts, with
  [Stripe](stripe.md), [OpenPix](openpix.md) and
  [Mercado Pago](mercado-pago.md), and a
  [simulator](mercado-pago-adapter.md) to test without credentials.
