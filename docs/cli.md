# CLI `tempest`

O `tempest` do Python, portado do `tempest_fastapi_sdk.cli` 1.0.0: cria o
serviço, gera e roda segredos, confere a configuração, testa as conexões e
mexe nos usuários. Tudo atrás da feature `cli`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["cli"] }
```

São **dois binários** com o mesmo código:

- o **global**, instalado com `cargo install tempest-rust-sdk --features cli`:
  cria projetos (`new`, `generate`), gera segredos e roda o `doctor` sem
  settings;
- o **do serviço**, `src/bin/tempest.rs`, que o `tempest new` escreve. Ele
  registra o que o Python acha por caminho pontuado (`src.core.settings`,
  `src.db.models:UserModel`): o tipo dos settings, a entidade de usuário e
  os comandos do próprio projeto. Você o roda com
  `cargo run --bin tempest -- <comando>`.

!!! info "Por que dois"
    O Python importa o módulo do projeto em tempo de execução. Rust não
    carrega código pelo nome, então quem conhece os tipos do serviço é um
    binário compilado com eles. O builder [`Tempest`](#o-binario-do-servico)
    é essa ligação (D45).

## Criar um serviço

```bash
tempest new loja --extras auth,cache
cd loja
cp .env.example .env
cargo run --bin tempest -- secrets init
cargo run --bin tempest -- sync-schema
cargo run
```

O projeto segue a mesma árvore do Python, em Rust:

```text
loja/
├── Cargo.toml          # tempest-rust-sdk com as features escolhidas
├── docker-compose.yaml # postgres + os serviços dos extras
├── Dockerfile          # build multi-stage, roda como usuário sem root
├── .env.example
├── src/
│   ├── main.rs         # uma linha: chama server::run
│   ├── server.rs       # settings → banco → schema → servidor
│   ├── core/settings.rs
│   ├── api/            # app, dependencies/, routers/
│   ├── controllers/
│   ├── services/
│   ├── schemas/
│   ├── db/             # conexão, sync do schema, models/
│   └── bin/tempest.rs  # o tempest deste serviço
└── tests/smoke.rs      # /health/readiness e GET /api/ em SQLite
```

O fluxo é o de sempre: router → controller → service → repository. O
exemplo `service_info` (`GET /api/`) passa pelas quatro camadas; copie o
padrão para o seu domínio.

`--extras` liga as features do SDK (`auth`, `cache`, `queue`, `s3`,
`email`; `admin` traz `auth`) e decide o que entra no compose. Com `auth`
vem a tabela `users` e o comando `user`.

!!! warning "Sem Alembic"
    O schema vem das entidades: `sync-schema` (e o boot, com
    `DATABASE_MIGRATE_ON_STARTUP=true`) cria ou altera as tabelas pelo
    *schema sync* do SeaORM. Não há `tempest db upgrade`/`downgrade`.

`tempest generate --docker` refaz o `docker-compose.yaml` e o bloco do
`.env.example` a partir das features do `Cargo.toml`; `--dockerfile` refaz o
`Dockerfile` e o `.dockerignore`. Arquivo existente pede `--force`.

## Segredos

```bash
tempest secrets generate              # um token de 48 bytes
tempest secrets generate -k A,B --json
tempest secrets init                  # preenche o que falta no .env
tempest secrets rotate                # troca e faz backup em .env.bak
tempest secrets vapid                 # par VAPID para Web Push
```

`init` só escreve chave ausente, vazia ou com cara de exemplo
(`change-me`, `todo`, …); `--force` troca as que já têm valor. O `.env`
escrito fica com modo `0600`, e o backup também.
Uma linha `export Y=2` conta como `Y` definido.

## Conferir a configuração

```bash
cargo run --bin tempest -- check-config
cargo run --bin tempest -- check-config --tag deployment --fail-level warning
```

Roda os system checks ([Operação](observability.md)) sobre os settings
registrados e sai com `1` quando alguma mensagem chega ao `--fail-level`
(`error` por padrão). No binário global, sem settings, ele avisa e roda os
checks sem contexto.

## Testar as conexões

```bash
cargo run --bin tempest -- doctor
cargo run --bin tempest -- doctor --json --timeout 2
```

Uma linha por dependência: `OK`, `FAIL` ou `SKIP`.

```text
OK    sdk            tempest-rust-sdk 0.0.0
OK    settings       Settings
OK    database       sqlite+aiosqlite:///./app.db
SKIP  redis          no REDIS_URL
SKIP  rabbitmq       no RABBITMQ_URL
SKIP  smtp           SMTP_HOST is still the mixin default
SKIP  s3             no STORAGE_ENDPOINT
OK    config checks  no error (2 warning(s))
```

Cada sonda depende da feature: sem `cache`, a linha `redis` diz que a
feature não está ligada. `REDIS_URL`, `RABBITMQ_URL`, `SMTP_HOST` e
`STORAGE_ENDPOINT` ainda no default do mixin, sem variável definida, saem
`SKIP`: a sonda não responde por um serviço que o projeto não configurou. A senha das URLs sai mascarada (`***`).

## Usuários

Com `auth`, o binário do serviço ganha `user`:

```bash
cargo run --bin tempest -- user create -e ana@example.com --admin
cargo run --bin tempest -- user list
cargo run --bin tempest -- user show -e ana@example.com --json
cargo run --bin tempest -- user sessions -e ana@example.com --revoke
cargo run --bin tempest -- user deactivate -e ana@example.com
cargo run --bin tempest -- user delete -e ana@example.com --yes
```

Sem `--password`, a senha é pedida duas vezes no terminal com o eco
desligado (`rpassword`, como o `getpass` do Python — fora de um terminal,
lê pelo stdin com o mesmo aviso) e passa pela mesma política de senha do
login (`AUTH_PASSWORD_*`). `deactivate` revoga os refresh tokens ativos.

## Mercado Pago

Com `mercado-pago`, `tempest mercado-pago simulate-webhook` assina uma entrega
e a manda para o serviço local. Veja
[Mercado Pago](mercado-pago.md#7-simular-uma-entrega). Com `api` e `testing`,
`tempest mercado-pago fake-api` serve a
[API de Orders simulada](mercado-pago-adapter.md#mais-de-um-processo).

## O binário do serviço

O `src/bin/tempest.rs` gerado é este builder. Cada método liga um pedaço:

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
    io.echo("olá");
    0
}

let tempest: Tempest = Tempest::new()
    .settings::<AppSettings>()
    .command(clap::Command::new("hello").about("Diz olá."), hello);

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
assert_eq!(String::from_utf8(out).unwrap(), "olá\n");
```

- `settings::<S>()` lê `S` do ambiente e do `.env` do diretório: é o que
  `check-config`, `doctor` e `user` usam.
- `users::<U>(UserCommandOptions { refresh_tokens: true, .. })` liga o
  `user` sobre a entidade `#[model(user)]` (feature `auth` com `db` e `api`).
- `command(clap::Command, handler)` acrescenta um comando do projeto; nome
  que colide com um comando do SDK é ignorado com aviso.
- No `main`, `.run()` lê os argumentos e o terminal do processo. Em teste,
  `run_with` recebe um `CliIo` montado à mão e devolve o código de saída.

## O que ficou de fora

- `tempest db` (Alembic): o schema vem do `sync-schema`.
- `permissions` (lê o `@requires` pela AST do Python, D20), `lint`,
  `openapi`, `serve`, `routes`, `shell`.
- `user set-password`, `mfa-reset`, `--set`, `--require-mfa`,
  `--audit-model`; `generate --src` / `--standard`.
- `--settings` / `--model` / `--import`: no Rust, o binário do serviço
  registra os tipos.

## Recap

- `tempest new` gera um serviço axum em camadas que compila e passa no
  próprio teste;
- `secrets`, `check-config` e `doctor` respondem como no Python, com os
  desvios da D11;
- o `src/bin/tempest.rs` do serviço é o `tempest` que conhece os seus tipos.
