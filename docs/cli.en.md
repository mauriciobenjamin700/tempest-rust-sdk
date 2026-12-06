# The `tempest` CLI

Python's `tempest`, ported from `tempest_fastapi_sdk.cli` 0.385.0: it
scaffolds the service, generates and rotates secrets, checks the
configuration, tests the connections and manages users. All of it behind the
`cli` feature.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["cli"] }
```

There are **two binaries** sharing one codebase:

- the **global** one, installed with
  `cargo install tempest-rust-sdk --features cli`: it creates projects
  (`new`, `generate`), generates secrets and runs `doctor` without settings;
- the **service's own**, `src/bin/tempest.rs`, written by `tempest new`. It
  registers what Python finds by dotted path (`src.core.settings`,
  `src.db.models:UserModel`): the settings type, the user entity and the
  project's own commands. You run it with `cargo run --bin tempest -- <command>`.

!!! info "Why two"
    Python imports the project's module at runtime. Rust does not load code
    by name, so whoever knows the service's types is a binary compiled with
    them. The [`Tempest`](#the-services-binary) builder is that link (D45).

## Create a service

```bash
tempest new shop --extras auth,cache
cd shop
cp .env.example .env
cargo run --bin tempest -- secrets init
cargo run --bin tempest -- sync-schema
cargo run
```

The project follows Python's tree, in Rust:

```text
shop/
├── Cargo.toml          # tempest-rust-sdk with the chosen features
├── docker-compose.yaml # postgres + the services of the extras
├── Dockerfile          # multi-stage build, runs as a non-root user
├── .env.example
├── src/
│   ├── main.rs         # one line: calls server::run
│   ├── server.rs       # settings → database → schema → server
│   ├── core/settings.rs
│   ├── api/            # app, dependencies/, routers/
│   ├── controllers/
│   ├── services/
│   ├── schemas/
│   ├── db/             # connection, schema sync, models/
│   └── bin/tempest.rs  # this service's tempest
└── tests/smoke.rs      # /health/readiness and GET /api/ on SQLite
```

The flow is the usual one: router → controller → service → repository. The
`service_info` example (`GET /api/`) goes through the four layers; copy the
pattern for your domain.

`--extras` turns on SDK features (`auth`, `cache`, `queue`, `minio`,
`email`; `admin` brings `auth`) and decides what goes into the compose file.
With `auth` come the `users` table and the `user` command.

!!! warning "No Alembic"
    The schema comes from the entities: `sync-schema` (and the boot, with
    `DATABASE_MIGRATE_ON_STARTUP=true`) creates or alters the tables through
    SeaORM's schema sync. There is no `tempest db upgrade`/`downgrade`.

`tempest generate --docker` rewrites `docker-compose.yaml` and the
`.env.example` block from the features in `Cargo.toml`; `--dockerfile`
rewrites the `Dockerfile` and `.dockerignore`. An existing file needs
`--force`.

## Secrets

```bash
tempest secrets generate              # one 48-byte token
tempest secrets generate -k A,B --json
tempest secrets init                  # fills what .env is missing
tempest secrets rotate                # replaces and backs up to .env.bak
tempest secrets vapid                 # VAPID pair for Web Push
```

`init` only writes a key that is missing, empty or looks like a template
(`change-me`, `todo`, …); `--force` replaces the ones that have a value.
The written `.env` gets mode `0600`, and so does the backup.

!!! note "Different from Python"
    An `export Y=2` line counts as `Y` being set. Python does not recognize
    it and appends another `Y=` at the end of the file (D11).

## Check the configuration

```bash
cargo run --bin tempest -- check-config
cargo run --bin tempest -- check-config --tag deployment --fail-level warning
```

It runs the system checks ([Operations](observability.md)) over the
registered settings and exits with `1` when a message reaches `--fail-level`
(`error` by default). In the global binary, without settings, it warns and
runs the checks without a context.

## Test the connections

```bash
cargo run --bin tempest -- doctor
cargo run --bin tempest -- doctor --json --timeout 2
```

One line per dependency: `OK`, `FAIL` or `SKIP`.

```text
OK    sdk            tempest-rust-sdk 0.0.0
OK    settings       Settings
OK    database       sqlite+aiosqlite:///./app.db
SKIP  redis          no REDIS_URL
SKIP  rabbitmq       no RABBITMQ_URL
SKIP  smtp           SMTP_HOST is still the mixin default
SKIP  minio          no STORAGE_ENDPOINT
OK    config checks  no error (2 warning(s))
```

Each probe depends on its feature: without `cache`, the `redis` line says
the feature is not enabled. URL passwords are masked (`***`).

## Users

With `auth`, the service's binary gets `user`:

```bash
cargo run --bin tempest -- user create -e ana@example.com --admin
cargo run --bin tempest -- user list
cargo run --bin tempest -- user show -e ana@example.com --json
cargo run --bin tempest -- user sessions -e ana@example.com --revoke
cargo run --bin tempest -- user deactivate -e ana@example.com
cargo run --bin tempest -- user delete -e ana@example.com --yes
```

Without `--password`, the password is asked twice on the terminal and goes
through the login's password policy (`AUTH_PASSWORD_*`). `deactivate`
revokes the active refresh tokens.

!!! warning "The password shows on the terminal"
    The crate uses neither `unsafe` nor a terminal crate, so the prompt
    cannot turn echo off: it warns, as Python's `getpass` does when it
    cannot. On a shared machine, send the password through stdin (a pipe):
    `--password` stays in the shell history.

## The service's binary

The generated `src/bin/tempest.rs` is this builder. Each method wires one
piece:

```rust
use tempest_rust_sdk::cli::{CliIo, Tempest, clap};
use tempest_rust_sdk::settings::{JwtSettings, ServerSettings, Settings};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    server: ServerSettings,
    #[settings(flatten)]
    jwt: JwtSettings,
}

fn hello(_matches: &clap::ArgMatches, io: &mut CliIo<'_>) -> i32 {
    io.echo("hello");
    0
}

let tempest: Tempest = Tempest::new()
    .settings::<AppSettings>()
    .command(clap::Command::new("hello").about("Says hello."), hello);

let mut stdin: &[u8] = b"";
let (mut out, mut err): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
let mut io = CliIo {
    cwd: std::env::temp_dir(),
    env: Default::default(),
    stdin: &mut stdin,
    stdin_interactive: false,
    stdout: &mut out,
    stderr: &mut err,
};
assert_eq!(tempest.run_with(["tempest", "hello"], &mut io), 0);
assert_eq!(String::from_utf8(out).unwrap(), "hello\n");
```

- `settings::<S>()` reads `S` from the environment and the directory's
  `.env`: it is what `check-config`, `doctor` and `user` use.
- `users::<U>(UserCommandOptions { refresh_tokens: true, .. })` enables
  `user` over the `#[model(user)]` entity (`auth` feature with `db` and
  `api`).
- `command(clap::Command, handler)` adds a project command; a name that
  collides with an SDK command is skipped with a warning.
- In `main`, `.run()` reads the process's arguments and terminal. In a
  test, `run_with` takes a hand-built `CliIo` and returns the exit code.

## What was left out

- `tempest db` (Alembic): the schema comes from `sync-schema`.
- `permissions` (reads `@requires` through Python's AST, D20), `lint`,
  `openapi`, `serve`, `routes`, `shell`.
- `user set-password`, `mfa-reset`, `--set`, `--require-mfa`,
  `--audit-model`; `generate --src` / `--standard`.
- `--settings` / `--model` / `--import`: in Rust, the service's binary
  registers the types.

## Recap

- `tempest new` generates a layered axum service that compiles and passes
  its own test;
- `secrets`, `check-config` and `doctor` answer as in Python, with the D11
  deviations;
- the service's `src/bin/tempest.rs` is the `tempest` that knows its types.
