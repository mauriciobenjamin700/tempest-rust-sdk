# tempest-rust-sdk

Shared **axum + SeaORM** building blocks: the Rust port of the conventions in
[`tempest-fastapi-sdk`](https://pypi.org/project/tempest-fastapi-sdk/).

!!! warning "Under construction"
    The crate is not published yet. What exists is documented here; the rest
    follows the 0.1 roadmap.

## The promise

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

## What exists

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
