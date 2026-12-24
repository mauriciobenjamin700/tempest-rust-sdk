# Sua primeira API

Nesta página você cria um projeto Rust do zero e sobe uma API que responde na
sua máquina, com o `tempest-rust-sdk` cuidando dos erros. Precisa só do `cargo`
instalado: [Instale o Rust](install-rust.md) mostra como.

Os comandos foram executados, na ordem, numa pasta vazia, e as saídas são as que
apareceram.

## 1. Crie o projeto

```bash
cargo new minha-api
cd minha-api
```

```text
    Creating binary (application) `minha-api` package
note: see more `Cargo.toml` keys and their definitions at https://doc.rust-lang.org/cargo/reference/manifest.html
```

O cargo cria a pasta, já com um repositório Git:

```text
minha-api/
├── .git/
├── .gitignore      # ignora a pasta target/
├── Cargo.toml      # nome, versão e dependências do projeto
└── src/
    └── main.rs     # o programa
```

O `src/main.rs` já é um programa completo:

```rust
fn main() {
    println!("Hello, world!");
}
```

Rode:

```bash
cargo run
```

```text
   Compiling minha-api v0.1.0 (/home/ana/projetos/minha-api)
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.14s
     Running `target/debug/minha-api`
Hello, world!
```

Agora existem também o `Cargo.lock`, com a versão exata de cada dependência
(vai para o Git), e a pasta `target/`, com o que foi compilado (não vai).

!!! tip "Já tem uma pasta?"
    Dentro dela, `cargo init` faz o mesmo que o `cargo new`, sem criar outra.

## 2. Adicione o SDK

```bash
cargo add tempest-rust-sdk --features api
cargo add axum
cargo add serde --features derive
cargo add tokio --features macros,rt-multi-thread
```

O `cargo add` escreve no `Cargo.toml`:

```toml
[dependencies]
axum = "0.8.9"
serde = { version = "1.0.230", features = ["derive"] }
tempest-rust-sdk = { version = "0.3.0", features = ["api"] }
tokio = { version = "1.55.0", features = ["macros", "rt-multi-thread"] }
```

| Crate | Para que serve aqui |
| --- | --- |
| `tempest-rust-sdk` | o formato dos erros, a validação, o servidor |
| [`axum`](https://docs.rs/axum) | as rotas HTTP |
| [`serde`](https://serde.rs) | transformar uma `struct` em JSON |
| [`tokio`](https://tokio.rs) | executar código `async`; o Rust não traz um executor de fábrica |

!!! info "O que é uma feature"
    É uma parte opcional de um crate, que só compila se você pedir. O SDK vem
    enxuto e cada recurso é uma feature: `api` para HTTP, `sqlite` ou
    `postgres` para banco, `auth` para login. Para ligar outra depois, repita
    o comando: `cargo add tempest-rust-sdk --features sqlite`.

## 3. Escreva a API

Troque todo o conteúdo de `src/main.rs` por este:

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

Lendo de cima para baixo:

- `TaskSchema` é o que a API devolve. O `#[derive(Serialize)]` escreve, na
  compilação, o código que a transforma em JSON.
- `list_tasks` e `get_task` são os *handlers*: funções que respondem a uma
  rota. O `Path(task_id)` pega o número da URL.
- `get_task` devolve um `Result`: `Ok` com a tarefa ou `Err` com o erro. No
  Rust não há exceção; o erro é um valor que a função devolve.
- `build_app` junta as rotas, e o `register_exception_handlers` faz todo erro
  sair no mesmo formato.
- `main` sobe o servidor em `127.0.0.1:8000`.

## 4. Suba o servidor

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

A primeira vez compila todas as dependências, cerca de 30 segundos em 8
núcleos. As próximas só recompilam o que você mudou.

## 5. Veja funcionando

Em outro terminal:

```bash
curl http://127.0.0.1:8000/tasks
```

```json
[{"id":1,"title":"Instalar o Rust","done":true},{"id":2,"title":"Escrever meu primeiro endpoint","done":false}]
```

Agora uma tarefa que não existe:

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

Você só devolveu um `NotFoundException`. O status `404` e o corpo em JSON
vieram do SDK. Todo erro de negócio sai com esses três campos, então o
aplicativo que consome a API trata erro de um jeito só:

| Campo | O que é |
| --- | --- |
| `detail` | a mensagem para a pessoa |
| `code` | o identificador fixo, para o código do cliente decidir o que fazer |
| `details` | dados extras do erro, quando houver |

## Se a porta 8000 estiver ocupada

Outro programa já usa a porta 8000:

```text
Error: Os { code: 98, kind: AddrInUse, message: "Address already in use" }
```

Pare o outro programa, ou escolha outra porta trocando
`&ServerOptions::default()` por
`&ServerOptions { port: Some(8001), ..Default::default() }`.

## Recapitulando

- `cargo new` cria o projeto, `cargo add` adiciona crates, `cargo run`
  compila e roda.
- Cada recurso do SDK é uma *feature*, ligada no `cargo add`.
- Um handler devolve `Result<_, AppError>`, e o SDK transforma o erro em
  resposta.

Próximo passo: o **[Primeiro serviço](tutorial.md)** continua com banco de
dados, validação e teste. Para gerar um projeto já dividido em camadas, veja
a **[CLI `tempest`](cli.md)**.

## Documentação oficial

| Assunto | Link |
| --- | --- |
| Aprender Rust, em português | <https://rust-br.github.io/rust-book-pt-br/> |
| O livro do cargo | <https://doc.rust-lang.org/cargo/> |
| axum | <https://docs.rs/axum> |
| serde | <https://serde.rs> |
| tokio | <https://tokio.rs/tokio/tutorial> |
