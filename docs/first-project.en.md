# Your first API

On this page you create a Rust project from scratch and start an API that
answers on your machine, with `tempest-rust-sdk` taking care of the errors. All
you need is `cargo` installed: [Install Rust](install-rust.md) shows how.

The commands were run, in order, in an empty folder, and the outputs are the
ones that came out.

## 1. Create the project

```bash
cargo new minha-api
cd minha-api
```

```text
    Creating binary (application) `minha-api` package
note: see more `Cargo.toml` keys and their definitions at https://doc.rust-lang.org/cargo/reference/manifest.html
```

cargo creates the folder, already with a Git repository:

```text
minha-api/
├── .git/
├── .gitignore      # ignores the target/ folder
├── Cargo.toml      # the project's name, version and dependencies
└── src/
    └── main.rs     # the program
```

`src/main.rs` is already a whole program:

```rust
fn main() {
    println!("Hello, world!");
}
```

Run it:

```bash
cargo run
```

```text
   Compiling minha-api v0.1.0 (/home/ana/projetos/minha-api)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.14s
     Running `target/debug/minha-api`
Hello, world!
```

Now there are also `Cargo.lock`, with the exact version of every dependency
(it goes into Git), and the `target/` folder, with what was compiled (it does
not).

!!! tip "Already have a folder?"
    Inside it, `cargo init` does the same as `cargo new` without creating
    another one.

## 2. Add the SDK

```bash
cargo add tempest-rust-sdk --features api
cargo add axum
cargo add serde --features derive
cargo add tokio --features macros,rt-multi-thread
```

`cargo add` writes to `Cargo.toml`:

```toml
[dependencies]
axum = "0.8.9"
serde = { version = "1.0.230", features = ["derive"] }
tempest-rust-sdk = { version = "0.3.0", features = ["api"] }
tokio = { version = "1.55.0", features = ["macros", "rt-multi-thread"] }
```

| Crate | What it does here |
| --- | --- |
| `tempest-rust-sdk` | the error shape, validation, the server |
| [`axum`](https://docs.rs/axum) | the HTTP routes |
| [`serde`](https://serde.rs) | turning a `struct` into JSON |
| [`tokio`](https://tokio.rs) | running `async` code; Rust ships no runtime of its own |

!!! info "What a feature is"
    It is an optional part of a crate, compiled only if you ask for it. The SDK
    comes lean and each capability is a feature: `api` for HTTP, `sqlite` or
    `postgres` for the database, `auth` for login. To turn on another one
    later, repeat the command: `cargo add tempest-rust-sdk --features sqlite`.

## 3. Write the API

Replace the whole content of `src/main.rs` with this:

```rust
# mod service {
use axum::extract::Path;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, ServerOptions, register_exception_handlers, run_server,
};
use tempest_rust_sdk::{AppError, NotFoundException};

#[derive(Serialize)]
struct TaskSchema {
    id: u32,
    title: String,
    done: bool,
}

fn all_tasks() -> Vec<TaskSchema> {
    vec![
        TaskSchema { id: 1, title: "Instalar o Rust".to_owned(), done: true },
        TaskSchema { id: 2, title: "Escrever meu primeiro endpoint".to_owned(), done: false },
    ]
}

async fn list_tasks() -> Json<Vec<TaskSchema>> {
    Json(all_tasks())
}

async fn get_task(Path(task_id): Path<u32>) -> Result<Json<TaskSchema>, AppError> {
    for task in all_tasks() {
        if task.id == task_id {
            return Ok(Json(task));
        }
    }
    Err(NotFoundException {
        message: Some("Tarefa não encontrada".to_owned()),
        ..Default::default()
    }
    .into())
}

fn build_app() -> Router {
    let routes: Router = Router::new()
        .route("/tasks", get(list_tasks))
        .route("/tasks/{task_id}", get(get_task));
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    println!("API em http://127.0.0.1:8000 (Ctrl+C para parar)");
    run_server(build_app(), &ServerOptions::default()).await
}
# }
```

Reading from top to bottom:

- `TaskSchema` is what the API returns. `#[derive(Serialize)]` writes, at
  compile time, the code that turns it into JSON.
- `list_tasks` and `get_task` are the *handlers*: functions that answer a
  route. `Path(task_id)` takes the number out of the URL.
- `get_task` returns a `Result`: `Ok` with the task or `Err` with the error.
  Rust has no exceptions; an error is a value the function returns.
- `build_app` puts the routes together, and `register_exception_handlers`
  makes every error come out in the same shape.
- `main` starts the server on `127.0.0.1:8000`.

## 4. Start the server

```bash
cargo run
```

```text
   Compiling proc-macro2 v1.0.107
   Compiling quote v1.0.47
   ...
   Compiling tempest-rust-sdk v0.3.0
   Compiling minha-api v0.1.0 (/home/ana/projetos/minha-api)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 29.88s
     Running `target/debug/minha-api`
API em http://127.0.0.1:8000 (Ctrl+C para parar)
```

The first time compiles every dependency, about 30 seconds on 8 cores. The next
ones only recompile what you changed.

## 5. See it working

In another terminal:

```bash
curl http://127.0.0.1:8000/tasks
```

```json
[{"id":1,"title":"Instalar o Rust","done":true},{"id":2,"title":"Escrever meu primeiro endpoint","done":false}]
```

Now a task that does not exist:

```bash
curl -i http://127.0.0.1:8000/tasks/42
```

```text
HTTP/1.1 404 Not Found
content-type: application/json
content-length: 67
date: Thu, 24 Dec 2026 14:26:02 GMT

{"detail":"Tarefa não encontrada","code":"NOT_FOUND","details":{}}
```

You only returned a `NotFoundException`. The `404` status and the JSON body came
from the SDK. Every business error comes out with these three fields, so the app
that consumes the API handles errors in a single way:

| Field | What it is |
| --- | --- |
| `detail` | the message for the person |
| `code` | the fixed identifier, for the client's code to decide what to do |
| `details` | extra data about the error, when there is any |

## If port 8000 is taken

Another program already uses port 8000:

```text
Error: Os { code: 98, kind: AddrInUse, message: "Address already in use" }
```

Stop the other program, or pick another port by replacing
`&ServerOptions::default()` with
`&ServerOptions { port: Some(8001), ..Default::default() }`.

## Recap

- `cargo new` creates the project, `cargo add` adds crates, `cargo run`
  compiles and runs.
- Each SDK capability is a *feature*, turned on in `cargo add`.
- A handler returns `Result<_, AppError>`, and the SDK turns the error into a
  response.

Next step: the **[First service](tutorial.md)** goes on with a database,
validation and a test. To generate a project already split into layers, see
the **[`tempest` CLI](cli.md)**.

## Official documentation

| Subject | Link |
| --- | --- |
| Learning Rust | <https://doc.rust-lang.org/book/> |
| The cargo book | <https://doc.rust-lang.org/cargo/> |
| axum | <https://docs.rs/axum> |
| serde | <https://serde.rs> |
| tokio | <https://tokio.rs/tokio/tutorial> |
