# Erros do app cliente

`tempest_rust_sdk::app_errors` é o porte de `tempest_fastapi_sdk.app_errors`
da 0.385.0: o lugar onde o app mobile ou a SPA manda o erro que quebrou na
mão do usuário, e a listagem em que o time investiga.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["sqlite", "api"] }
```

Os schemas e as constantes estão em todo build. A tabela e o serviço pedem
`db`; o router, também `api`.

## Duas regras

- **Relato cortado é melhor que relato perdido.** Um campo acima do limite
  da coluna é encurtado com a marca `…[truncado]`, nunca recusado: quem
  manda acabou de quebrar e não sabe tratar um `422`.
- **`user_id` vem do token, nunca do corpo.** Se o cliente dissesse de quem
  é o erro, poderia atribuir o relato à conta de outra pessoa.
  `AppErrorReportSchema` é o que o cliente manda; `AppErrorCreateSchema`
  junta o `user_id` que o servidor resolveu.

## Cortar sem recusar

`truncate` conta caracteres, como o `len` do Python, e corta de novo no
limite quando o limite é menor que a marca:

```rust
use tempest_rust_sdk::app_errors::{APP_ERROR_CODE_MAX_LENGTH, truncate};

assert_eq!(truncate(Some("abcdefghijklmnop"), 12).as_deref(), Some("a…[truncado]"));
assert_eq!(truncate(Some("abcd"), 3).as_deref(), Some("…[t"));
assert_eq!(truncate(Some("PLAN_FAILED"), APP_ERROR_CODE_MAX_LENGTH).as_deref(), Some("PLAN_FAILED"));
```

Os limites: `code` 120 caracteres, `message` 4000 (cabe um stack trace) e
os campos do aparelho (`os_version`, `app_version`, `device_model`,
`device_id`) 200.

## A tabela

A tabela é do serviço, como no Python (que monta a classe com
`make_app_error_model`). `#[model(..., app_error)]` acrescenta `code`,
`message`, `severity` (padrão `error` na coluna), `platform`, os quatro
campos do aparelho e `user_id`; `code`, `severity`, `platform`,
`app_version` e `user_id` têm índice.

```rust
mod app_error {
    use sea_orm::entity::prelude::*;
    use tempest_rust_sdk::db::model;

    #[model(name = "AppErrorModel", app_error)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "app_errors")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::sea_query::SqliteQueryBuilder;
use tempest_rust_sdk::app_errors::app_error_created_at_index;

assert_eq!(
    app_error_created_at_index::<app_error::Entity>().to_string(SqliteQueryBuilder),
    r#"CREATE INDEX "ix_app_errors_created_at" ON "app_errors" ("created_at")"#
);
```

!!! note "Duas decisões que ficam na migração"
    O índice de `created_at` vai junto com o `CREATE TABLE`: a leitura padrão
    é a mais nova primeiro e a tabela cresce sem limite natural. A chave
    estrangeira de `user_id` é **`ON DELETE SET NULL`**, não `CASCADE`:
    apagar a conta não pode apagar a prova do bug. Declare a `Relation` para
    a sua tabela de usuários.

## O router

`make_app_error_router` monta duas rotas em `/api/app-errors`:

- `POST`: grava o relato e responde `201`. **Pública**: um erro no fluxo de
  login acontece antes de existir token. Quem chama vem do resolvedor
  `current_user_id_optional` (`None` grava todo relato como anônimo).
- `GET`: pagina os relatos, os mais novos primeiro, com os filtros `code`,
  `platform`, `app_version`, `severity`, `user_id`, `start_date` e
  `end_date`, e `page_size` até 200. **Só existe** com `admin_dependency`:
  listagem sem portão expõe stack trace e id de aparelho a qualquer um.

```rust
# mod app_error {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "AppErrorModel", app_error)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "app_errors")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use tempest_rust_sdk::ForbiddenException;
use tempest_rust_sdk::api::route_dependency;
use tempest_rust_sdk::app_errors::{AppErrorRouterOptions, AppErrorService, make_app_error_router};
use tempest_rust_sdk::db::BaseRepository;

fn routes(db: DatabaseConnection) -> axum::Router {
    make_app_error_router::<app_error::Entity, ()>(
        Arc::new(move || AppErrorService::new(BaseRepository::owned(db.clone()))),
        None,
        Some(route_dependency(|parts| {
            let admin: bool = parts.headers.get("x-role").is_some_and(|role| role == "admin");
            async move {
                if admin { Ok(()) } else { Err(ForbiddenException::default().into()) }
            }
        })),
        &AppErrorRouterOptions::default(),
    )
}
```

As datas são dias **UTC** e o intervalo é semiaberto sobre a própria coluna
(`created_at >= início` e `< fim + 1 dia`): função na coluna descartaria o
índice. `start_date` depois de `end_date` é `422` com
`"end_date must not be earlier than start_date."`. O portão do admin roda
antes da validação da query, como uma dependência de rota do FastAPI.

!!! warning "O teto por hora não está aqui"
    A escrita é pública e precisa de rate limit, mas ele é do middleware de
    rate limit configurado para o prefixo, e o store dele precisa **falhar
    aberto**: perder relato de erro é pior que aceitar tráfego acima do
    teto, e o momento em que o store adoece é o momento em que os erros
    disparam.

## Alertar o time

Com um `AlertNotifier`, o serviço avisa os admins quando um relato chega na
severidade mínima (`fatal` por padrão). O alerta sai pelo `dispatch`, então
o app recebe o `201` sem esperar o e-mail, e é montado do relato **gravado**
(cortado, com id), sem `user_id` nem `device_id`.

```rust
# mod app_error {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "AppErrorModel", app_error)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "app_errors")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
# mod user {
#     use sea_orm::entity::prelude::*;
#     #[tempest_rust_sdk::db::model(name = "UserModel", user)]
#     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#     #[sea_orm(table_name = "users")]
#     pub struct Model {}
#     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#     pub enum Relation {}
# }
use sea_orm::DatabaseConnection;
use tempest_rust_sdk::alerts::{AlertNotifier, AlertRecipientsProvider, admin_recipients};
use tempest_rust_sdk::app_errors::{AppErrorService, AppErrorServiceOptions, AppErrorSeverityEnum};
use tempest_rust_sdk::db::BaseRepository;

fn recipients(db: DatabaseConnection) -> AlertRecipientsProvider {
    admin_recipients::<user::Entity, &str>(db, &["oncall@example.com"])
}

fn service(db: DatabaseConnection, notifier: AlertNotifier) -> AppErrorService<'static, app_error::Entity> {
    AppErrorService::with_options(
        BaseRepository::owned(db),
        AppErrorServiceOptions {
            notifier: Some(notifier),
            alert_min_severity: AppErrorSeverityEnum::Error,
        },
    )
}
```

`app_error_alert` agrupa por plataforma + código + versão do app (um defeito
num build) e passa a mensagem pela `RedactionPolicy`. Quem recebe pode vir
de `admin_recipients`: todo admin ativo da tabela de usuários, consultado a
cada entrega (admin promovido passa a receber sem reiniciar), seguido dos
endereços fixos (`ALERT_EMAILS`), sem repetir. Veja
[Alertas](alerts.md).

## O que ficou diferente

- `tags` e `docs_locale` não existem: as rotas ainda não entram no OpenAPI.
- `make_app_error_model` não existe: a entidade é um tipo, declarado com
  `#[model(..., app_error)]`, e o índice de `created_at` e a chave
  estrangeira vão na migração.

## Recapitulando

- `POST /api/app-errors` é público, corta em vez de recusar e pega o
  `user_id` do token.
- `GET` só existe com `admin_dependency`; datas em UTC, intervalo
  semiaberto.
- O alerta sai acima da severidade mínima, sem dado do usuário, para os
  admins ativos e os endereços fixos.
