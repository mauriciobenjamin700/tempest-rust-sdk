# Painel admin

O `admin` é o painel server-rendered do `make_admin_router` do Python: login
com senha (e TOTP, quando a conta tem MFA), dashboard, busca global e, para
cada model registrado, a lista com busca, filtros, ordenação, paginação e
ações em massa, o detalhe, a criação, a edição e a exclusão. As páginas são
os templates Jinja do Python, renderizados pelo `minijinja` byte a byte, com
o mesmo CSS e o mesmo cookie de sessão.

Esta é a primeira fatia do módulo (D51). O que ainda não chegou está no fim
da página.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["admin", "sqlite"] }
```

A feature `admin` liga `api`, `auth`, `mfa`, `db` e `settings`.

## Registrar os models

Cada tabela entra no painel por um `AdminModel`, construído sobre a entidade
do `#[model]` com as opções do `AdminModel(...)` do Python. Um `AdminSite`
junta os models, o título, o tema e o idioma:

```rust
mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(32))", unique)]
        pub sku: String,
        #[sea_orm(default_value = 0.0)]
        pub price: f64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminSite, AdminSiteOptions};

let products = AdminModel::new::<product::Entity>(AdminModelOptions {
    search_fields: vec!["name".to_owned(), "sku".to_owned()],
    list_filter: vec!["sku".to_owned()],
    ordering: Some("-price".to_owned()),
    page_size: 50,
    ..AdminModelOptions::default()
})
.expect("valid options");
let mut site = AdminSite::new("Loja", AdminSiteOptions {
    locale: "pt-BR".to_owned(),
    ..AdminSiteOptions::default()
})
.expect("valid site");
site.register(products).expect("registered once");
assert_eq!(site.get("products").expect("slug").get_verbose_name_plural(), "Products");
```

- O slug da URL é o nome da tabela (`/admin/m/products/`); o rótulo vem do
  nome do model (`ProductModel` vira `Product`), ou de `verbose_name`.
- `list_display` escolhe as colunas da lista; sem ele, entram todas as
  visíveis, como no Python.
- `search_fields` e `list_filter` são conferidos na construção: coluna que
  não existe é `AdminConfigError`.
- Coluna de data ou timestamp em `list_filter` vira um par "de/até"
  (`filter_<campo>_from` e `filter_<campo>_to`, `YYYY-MM-DD`) com cinco
  atalhos: hoje, 7 dias, 30 dias, este mês e mês passado. Num timestamp o
  "até" vai até a meia-noite seguinte, exclusiva; data inválida é
  ignorada. O dia é lido no `display_timezone` (UTC sem ele).
- `readonly_fields` some do formulário; `exclude_fields` some do painel.
- `can_create`, `can_edit`, `can_delete` e `can_toggle_active` desligam a
  ação, a rota e o botão.
- `count_strategy: AdminCountStrategy::None` pula o `COUNT(*)` numa tabela
  grande: a paginação vira "próxima página existe?".
- `hashed_password` e as `secret_columns` do `#[model]` (o `totp_secret` do
  MFA entre elas) nunca aparecem.

## Montar o router

`make_admin_router` devolve um `axum::Router` com as rotas sob `/admin`. O
login usa um `AdminAuthBackend`; o `UserModelAuthBackend` é o do Python:
entra a conta ativa com `is_admin`, pela senha do `PasswordUtils`, e o
segundo fator pede o código TOTP quando a conta tem MFA ativo.

```rust
mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use sea_orm::{ConnectionTrait, DbBackend, Schema};
use tempest_rust_sdk::admin::{
    AdminModel, AdminModelOptions, AdminRouterOptions, AdminSite, AdminSiteOptions,
    UserModelAuthBackend, make_admin_router,
};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tower::ServiceExt;

let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
runtime.block_on(async {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db = manager.connection().expect("connected");
    let table = Schema::new(DbBackend::Sqlite).create_table_from_entity(user::Entity);
    db.execute(&table).await.expect("creates the table");

    let mut site = AdminSite::new("Loja", AdminSiteOptions::default()).expect("valid site");
    site.register(AdminModel::new::<user::Entity>(AdminModelOptions::default()).expect("valid"))
        .expect("registered");
    let options = AdminRouterOptions::new(
        db,
        UserModelAuthBackend::<user::Entity>::new("Loja"),
        "admin-secret-with-at-least-32-bytes!!",
    );
    let app = make_admin_router(site, options).expect("valid router");

    let login = app
        .clone()
        .oneshot(Request::get("/admin/login").header("host", "loja.example").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let page = to_bytes(login.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&page).contains("name=\"csrf_token\""));

    let anonymous = app
        .oneshot(Request::get("/admin/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(anonymous.status(), StatusCode::SEE_OTHER);
    assert_eq!(anonymous.headers()["location"], "/admin/login");
});
```

- `secret_key` assina o cookie de sessão e o CSRF do login; menos de 32
  bytes é `AdminRouterError`. O cookie é o do `itsdangerous` do Python: um
  painel Rust e um Python com a mesma chave aceitam a sessão um do outro.
- A sessão dura `ADMIN_SESSION_MAX_AGE_SECONDS` (8 horas). Trocar a senha ou
  o segredo do MFA derruba as sessões abertas da conta; o logout revoga a
  sessão.
- `prefix` muda o `/admin`; `cookie_secure: false` só em desenvolvimento
  local, sem HTTPS.
- O login tem dois limites: `login_throttle` (por identificador, 5 em 15
  minutos) e `login_ip_throttle` (por IP, 20 em 15 minutos, ligado só com
  `trusted_ip_header`, porque atrás de proxy todo mundo tem o IP do proxy).
  `AdminThrottle::Custom` troca o backend (Redis, por exemplo);
  `AdminThrottle::Disabled` desliga. O TOTP tem o `mfa_throttle`.
- Toda escrita confere o token CSRF da sessão; a edição manda a versão
  (`updated_at`) que abriu o formulário e responde `409` se outra gravação
  chegou antes.

## Exportar a lista

Os botões "Export CSV", "Export JSON" e "Export XLSX" da lista chamam
`GET /admin/m/<slug>/export.csv`, `.../export.json` e `.../export.xlsx`, com a mesma busca
(`q`), os mesmos filtros (`filter_<campo>`) e a mesma ordenação
(`sort`/`dir`) da página aberta. A resposta é um anexo
(`content-disposition: attachment; filename="<slug>.csv"`) com as colunas de
`list_display`, em `text/csv; charset=utf-8` ou
`application/json; charset=utf-8` ou o tipo do `.xlsx`.

- Exige sessão e a permissão `View` do model: sem sessão é `303` para o
  login, sem permissão é `403`. Model desconhecido e formato fora de
  `csv`/`json`/`xlsx` respondem `404`.
- Uma exportação escreve no máximo `export_max_rows` linhas
  (`ADMIN_EXPORT_MAX_ROWS`, 5000, como no Python); o resto é cortado sem
  aviso, também como no Python. Zero é `AdminRouterError`.
- O CSV é o do módulo `csv` do Python (`\r\n`, aspas só onde precisa).
  Célula de texto que começa com `=`, `+`, `-`, `@`, tab ou `\r` sai com
  um `'` na frente, para a planilha mostrar o texto em vez de executar a
  fórmula; número negativo continua número. O JSON não muda nada: nenhuma
  planilha o executa.
- `None` é célula vazia no CSV e `null` no JSON; data e hora saem em ISO
  8601 (`2025-06-01T08:30:00.123456+00:00`); UUID, data e coluna JSON com
  objeto ou lista saem como texto (o `str()` do Python); booleano e número
  mantêm o tipo no JSON.
- O `.xlsx` precisa da feature `spreadsheet` (o extra `[spreadsheet]` do
  Python). É uma aba com o nome do slug (sem os caracteres que o Excel
  recusa, até 31), cabeçalho no estilo do `SheetWriter` e congelado, e as
  mesmas células do CSV, sem o `'` (célula de texto de `.xlsx` não é
  executada); `Numeric` é número. Sem a feature, o painel responde como o
  Python sem o extra: `303` de volta para a lista com a mensagem de erro do
  catálogo, e a lista não mostra o botão (D81).

## Quem pode o quê

Sem `access_policy`, toda conta que entrou pode tudo. Com ela, cada página
pergunta à política, que recebe o principal, o model e a permissão
(`View`, `Create`, `Edit`, `Delete`):

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{AdminAccessPolicy, AdminModel, AdminPermission};

#[derive(Clone)]
struct Staff {
    superuser: bool,
}

let policy: AdminAccessPolicy<Staff> = Arc::new(|staff: &Staff, admin: &AdminModel, action: AdminPermission| {
    staff.superuser || (admin.get_slug() != "payments" && action != AdminPermission::Delete)
});
assert!(!policy(&Staff { superuser: false }, &sample(), AdminPermission::Delete));
# fn sample() -> AdminModel {
#     mod product {
#         use sea_orm::entity::prelude::*;
#         #[tempest_rust_sdk::db::model(name = "ProductModel")]
#         #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#         #[sea_orm(table_name = "products")]
#         pub struct Model { pub name: String }
#         #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
#         pub enum Relation {}
#     }
#     AdminModel::new::<product::Entity>(Default::default()).unwrap()
# }
```

Model sem `View` some do menu, do dashboard e da busca, e a URL responde
`403`. Ação sem permissão some da página e a rota responde `403`.

## Só as linhas de cada um: `row_scope`

A política decide o que o principal pode fazer com o model; o
`row_scope` decide **quais linhas** ele alcança. É uma função do
principal e do model que devolve uma `Condition` do `SeaORM`, ou `None`
para deixar o model sem restrição:

```rust
use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{AdminModel, AdminRowScope};

mod ticket {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TicketModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tickets")]
    pub struct Model {
        pub title: String,
        pub company_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

#[derive(Clone)]
struct Staff {
    superuser: bool,
    company_id: Option<uuid::Uuid>,
}

let scope: AdminRowScope<Staff> = Arc::new(|staff: &Staff, admin: &AdminModel| {
    if admin.get_slug() != "tickets" || staff.superuser {
        return None;
    }
    Some(match staff.company_id {
        Some(company) => Condition::all().add(ticket::Column::CompanyId.eq(company)),
        None => Condition::any(),
    })
});
# let admin = AdminModel::new::<ticket::Entity>(Default::default()).unwrap();
# assert!(scope(&Staff { superuser: true, company_id: None }, &admin).is_none());
```

A condição entra com `AND` em toda consulta do model: lista, contagem,
export, busca global, contagem do dashboard, detalhe, edição, exclusão e
ações em massa. Linha fora do escopo responde `404`, igual a uma que não
existe, então a resposta nunca confirma que ela está lá. Criar ou editar
uma linha que sairia do escopo desfaz a escrita e mostra
`error.out_of_scope` no formulário; ativar ou desativar em massa idem, com
o aviso na lista. `Condition::any()` vazia não casa nada;
`Condition::all()` vazia casa tudo.

## Chaves estrangeiras e autocomplete

Toda coluna cujo `Relation` declara `belongs_to` (sem `skip_fk`) expõe a
tabela e a coluna de destino em `AdminColumn::foreign_key`. Quando a tabela
alvo está registrada no `AdminSite` e o principal tem `View` nela:

- No formulário de criação e edição, o campo vira um `<select>` com até
  `FK_OPTION_CAP` (1000) opções `(id, fk_label)` na ordem de armazenamento,
  filtradas pelo `row_scope` do alvo. Se o registro já aponta para um valor
  fora das opções (por exemplo, fora do escopo do operador), o `<select>`
  mantém uma opção extra com o próprio valor para o navegador não sobrescrever
  a referência.
- Em `list_filter`, a coluna vira filtro `select` com as mesmas opções.
- Colunas listadas em `AdminModelOptions::autocomplete_fields` viram caixas
  HTMX que consultam `GET /admin/m/<slug>/autocomplete/<campo>?q=...` (até
  `ADMIN_AUTOCOMPLETE_LIMIT` = 20 linhas, `ILIKE` literal sobre os
  `search_fields` do alvo + `row_scope`, exigindo `View` nos dois models).
- Ao salvar criação ou edição, se o alvo tem `row_scope` (`Some(cond)`), o
  valor submetido precisa alcançar uma linha naquele escopo — senão volta como
  erro de campo `form.error.fk_missing`, sem distinguir linha inexistente de
  linha fora do escopo. Na edição, manter o valor já gravado é sempre aceito.

```rust
mod team {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TeamModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "teams")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod item {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ItemModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        pub title: String,
        pub team_id: Uuid,
        pub reviewer_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::team::Entity",
            from = "Column::TeamId",
            to = "super::team::Column::Id"
        )]
        Team,
        #[sea_orm(
            belongs_to = "super::team::Entity",
            from = "Column::ReviewerId",
            to = "super::team::Column::Id"
        )]
        Reviewer,
    }
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, fk_fields};

fn main() {
    let items = AdminModel::new::<item::Entity>(AdminModelOptions {
        list_filter: vec!["team_id".to_owned()],
        autocomplete_fields: vec!["reviewer_id".to_owned()],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    let fks = fk_fields(&items);
    assert_eq!(fks.get("team_id").map(String::as_str), Some("teams"));
    assert_eq!(fks.get("reviewer_id").map(String::as_str), Some("teams"));
}
```

## Valores fixos: `choices`

Uma coluna de texto que guarda um enum, ou um vocabulário que o painel
deve restringir, entra em `AdminModelOptions::choices` com seus pares
`(valor, rótulo)`, na ordem:

- o formulário mostra um `<select>` com os pares (uma chave estrangeira
  continua com as opções dela);
- valor enviado fora da lista volta como erro de campo `form.error.choice`;
  vazio segue a regra de sempre (obrigatório ou `None`);
- se a coluna também está em `list_filter`, o filtro é o mesmo `<select>`.

Coluna que o model não tem, ou lista vazia, é `AdminConfigError`.

```rust
mod ticket {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TicketModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tickets")]
    pub struct Model {
        pub title: String,
        pub status: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};

fn main() {
    let tickets = AdminModel::new::<ticket::Entity>(AdminModelOptions {
        list_filter: vec!["status".to_owned()],
        choices: vec![(
            "status".to_owned(),
            vec![
                ("open".to_owned(), "Aberto".to_owned()),
                ("closed".to_owned(), "Fechado".to_owned()),
            ],
        )],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(tickets.choices_for("status").map(<[_]>::len), Some(2));
}
```

## Travas por linha: `readonly_fields_for` e `validate_edit`

Uma regra que depende do estado da linha não cabe em `readonly_fields`:

- `readonly_fields_for` recebe a linha gravada quando o formulário de
  edição é desenhado e quando é enviado; as colunas que ele devolve ficam
  travadas para aquela linha como `readonly_fields` (fora do formulário,
  valor enviado ignorado, muitos-para-muitos incluído). Vale para o
  formulário da própria linha, não para o formset de inline.
- `validate_edit` recebe a linha gravada e o formulário enviado; um mapa
  `{campo: mensagem}` não vazio recusa o salvamento com esses erros.

```rust
mod payout {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PayoutModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "payouts")]
    pub struct Model {
        pub status: String,
        pub reason: Option<String>,
        pub receipt: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use indexmap::IndexMap;
use tempest_rust_sdk::admin::{
    AdminEditValidator, AdminModel, AdminModelOptions, AdminReadonlyFieldsFor, AdminRow,
    AdminValue,
};

fn is_final(row: &AdminRow) -> bool {
    row.get("status") != Some(&AdminValue::Text("pending".to_owned()))
}

fn main() {
    let payouts = AdminModel::new::<payout::Entity>(AdminModelOptions {
        readonly_fields_for: Some(AdminReadonlyFieldsFor::new(|row| {
            if is_final(row) { vec!["reason".to_owned()] } else { Vec::new() }
        })),
        validate_edit: Some(AdminEditValidator::new(|row, form| {
            let mut errors = IndexMap::new();
            if is_final(row) && form.get("receipt").is_some_and(|value| !value.is_empty()) {
                errors.insert("receipt".to_owned(), "O comprovante não muda mais.".to_owned());
            }
            errors
        })),
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    let mut row = AdminRow::new();
    row.insert("status".to_owned(), AdminValue::Text("completed".to_owned()));
    assert!(!payouts.editable_field_names_for(&row).contains(&"reason".to_owned()));
}
```

## Duplicar um registro

Com `can_duplicate: true` (e `can_create`), o detalhe mostra o botão
"Duplicar" para quem tem `Create`, que abre
`GET /admin/m/<slug>/<id>/duplicate`: o formulário de criação preenchido
com os valores da linha (`duplicate_values`), sem a identidade, as colunas
`unique`, as secretas e as de auditoria, mais os muitos-para-muitos que o
principal alcança. O envio é uma criação comum, com todas as checagens.
Linha fora do escopo ou inexistente é `404`, como o model sem a opção.
`can_duplicate` sem `can_create` é `AdminConfigError`.

## Contagem de filhos na listagem: `related_counts`

`AdminRelatedCount::new::<Filho>("fk")` no admin do **pai** acrescenta uma
coluna à listagem com quantas linhas do filho apontam para cada linha.
As contagens de uma página saem de **uma** consulta
`SELECT fk, COUNT(*) ... WHERE fk IN (...) GROUP BY fk` por coluna, com o
`row_scope` do filho: o número cobre só os filhos que o principal alcança.

- Filho com admin registrado: a contagem vira link para a lista dele
  filtrada pelo pai (`?filter_<fk>=<id>`), que a lista do filho aceita
  mesmo fora do `list_filter`, com um chip "Filtrado por" e o link de
  limpar. O export respeita o mesmo filtro.
- Filho sem admin: a contagem aparece sem link, julgada por um admin
  descartável, como no `AdminInline`.
- Principal sem `View` no filho: a coluna some.
- Cabeçalho: `with_label`, senão o plural do model filho.

```rust
mod owner {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "Owner")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "owners")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod task {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "Task")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tasks")]
    pub struct Model {
        pub title: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::owner::Entity",
            from = "Column::OwnerId",
            to = "super::owner::Column::Id"
        )]
        Owner,
    }
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminRelatedCount};

fn main() {
    let owners = AdminModel::new::<owner::Entity>(AdminModelOptions {
        related_counts: vec![
            AdminRelatedCount::new::<task::Entity>("owner_id")
                .expect("owner_id references owners")
                .with_label("Tarefas"),
        ],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(owners.options.related_counts[0].key(), "tasks.owner_id");
}
```

Uma coluna sem chave estrangeira, ou que aponta para outra tabela, ou a
mesma coluna duas vezes, é `AdminConfigError`.

## Abas de filtro salvo: `lenses`

Uma `AdminLens` junta filtros e uma ordenação sob um nome e vira aba
acima da listagem (`?lens=<slug>`), com a aba "Todos" na frente:

```rust
use serde_json::json;
use tempest_rust_sdk::admin::AdminLens;

let triage = AdminLens::new("Fila de suporte")
    .with_filter("status", json!("open"))
    .with_filter("priority__gte", json!(3))
    .with_order_by("-priority")
    .with_label("Triagem");
assert_eq!(triage.slug(), "fila-de-suporte");
```

- Os filtros seguem as convenções do `BaseRepository` (lista é `IN`,
  `null` é `IS NULL`, `<coluna>__<op>` aplica operador) e somam com a busca
  e os filtros do usuário; na mesma chave, o filtro do usuário vence.
- A ordenação da lens vale enquanto o usuário não clica numa coluna.
- `?lens=` desconhecido mostra a listagem comum.
- Chave de filtro com coluna ou operador desconhecido é
  `AdminConfigError` na construção.

## Edição em massa: `bulk_edit_fields`

Com `bulk_edit_fields: vec!["status".into(), "owner_id".into()]` (e
`can_edit`), a ação em massa "Editar campo" da listagem grava um valor em
todas as linhas marcadas, em três passos no mesmo `POST .../bulk`: qual
coluna (pulado quando só há uma), o valor no widget da própria coluna
(select de FK e autocomplete inclusos) e a gravação.

- O valor passa pelas regras do formulário de edição (`choices`,
  obrigatório), a FK pelo escopo do alvo, e uma coluna que
  `readonly_fields_for` trava em qualquer linha marcada recusa a edição
  inteira; `validate_edit` é perguntado linha a linha.
- A gravação é um `UPDATE ... WHERE id IN (...)` só nas linhas do
  escopo, numa transação desfeita quando o valor tira uma linha do escopo
  ou o banco recusa (chave única, FK). `updated_at` anda, então um
  formulário de edição aberto antes acusa o conflito.
- O passo do valor leva um nonce de uso único: reenviar o mesmo
  formulário não grava de novo.
- Coluna fora do formulário de edição, ou `bulk_edit_fields` sem
  `can_edit`, é `AdminConfigError`.

## Senhas: `password_fields`

Uma coluna em `password_fields` vira caixa de senha nos formulários:
recebe o texto puro e grava o hash bcrypt. Sem isso nenhum usuário
(`hashed_password` é `NOT NULL`) poderia ser criado pelo painel.

```rust
mod operator {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "Operator")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "operators")]
    pub struct Model {
        pub email: String,
        pub hashed_password: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};
use tempest_rust_sdk::auth::PasswordPolicy;

fn main() {
    let operators = AdminModel::new::<operator::Entity>(AdminModelOptions {
        password_fields: vec!["hashed_password".to_owned()],
        password_policy: Some(PasswordPolicy {
            min_length: 12,
            ..PasswordPolicy::default()
        }),
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert!(operators.hidden_field_names().contains("hashed_password"));
    assert!(operators.editable_field_names(true).contains(&"hashed_password".to_owned()));
}
```

- Na criação, coluna `NOT NULL` em branco é "obrigatório"; na edição,
  em branco mantém o hash gravado.
- O texto passa pela `password_policy` (`PasswordPolicy::default()`
  quando `None`) e a violação mostra a mensagem da política.
- O hash roda fora do runtime async (`spawn_blocking`), com o custo
  padrão do `PasswordUtils`.
- A coluna some de toda leitura (lista, export, detalhe, inline), mesmo
  num `list_display` explícito; o rótulo tira o prefixo `hashed_`.
- Coluna inexistente é `AdminConfigError`, e `bulk_edit_fields` não aceita
  coluna de senha.

## Entrar como: `impersonate`

`AdminRouterOptions::impersonate` liga um handler a um slug: o detalhe da
linha ganha o botão "Log in as", que abre uma confirmação e, no envio,
redireciona para a URL que o handler devolve.

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{
    ADMIN_IMPERSONATION_TTL, AdminImpersonateHandlers, make_jwt_impersonation_handler,
};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};

let jwt = Arc::new(JwtUtils::new(
    "the-secret-your-app-verifies-tokens-with",
    JwtOptions::default(),
));
let mut impersonate: AdminImpersonateHandlers<String> = AdminImpersonateHandlers::new();
impersonate.insert(
    "customers".to_owned(),
    make_jwt_impersonation_handler(
        jwt,
        "https://app.example.com/enter#token={token}",
        ADMIN_IMPERSONATION_TTL,
    )
    .expect("valid template"),
);
assert!(impersonate.contains_key("customers"));
```

- Precisa da permissão `AdminPermission::Impersonate`, que nenhum admin
  tem sem `access_policy`.
- Linha com `is_admin` verdadeiro, ou cujo `id` é de um admin
  (`AdminAuthBackend::is_admin_identity`), é recusada com `403`.
- O formulário leva um nonce de uso único: recarregar o envio não chama o
  handler de novo.
- `Err(AppError)` do handler redesenha a confirmação com a mensagem
  (`400`). A URL não é logada: costuma levar credencial.
- `make_jwt_impersonation_handler` assina um token de acesso de 15 minutos
  com `sub` (o `id` da linha), `email` e `act = {"sub": <operador>}`.

!!! note "Diferente do Python"
    O handler fica no `AdminRouterOptions`, por slug, e não no
    `AdminModel`: é ele que conhece o tipo do principal. Sem
    `impersonate_account`, a conta é sempre a própria linha; sem
    `audit_model`, nada é gravado em tabela de auditoria (o log fica no
    `tracing`).

## Quem mudou: `created_by` e `updated_by`

Model com as colunas `created_by` e `updated_by` (o `AuditMixin` do
Python: duas colunas `Uuid` anuláveis) ganha o carimbo do operador em
toda escrita do painel: a criação grava as duas, a edição, a edição em
massa e o formset do inline gravam `updated_by` (a linha nova do formset,
as duas). Principal cujo id não é UUID não carimba nada.

O painel "Auditoria" do detalhe mostra o nome do autor
(`AdminAuthBackend::display_name`), ou o id quando:

- o backend não carrega mais esse principal (inativo, sem acesso ao
  admin);
- o model dos principais está registrado e o `row_scope` esconde esse
  autor do operador (ou a política nega `View`), para o painel não
  vazar usuário de outro tenant.

O model dos principais vem de `AdminAuthBackend::principal_model_name`,
que o `UserModelAuthBackend` responde com o `MODEL_NAME` da entidade.

## Histórico: `audit_model`

Com `audit_model`, o detalhe ganha a linha do tempo da linha, lida da
tabela de auditoria (`#[model(..., audit_log)]`) por `entity` = nome do
model e `entity_id` = id da linha, da mais nova para a mais velha, até
`ADMIN_AUDIT_HISTORY_LIMIT` (50). Quem grava é o serviço, pelo próprio
repositório auditado, como no Python.

```rust
mod item {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ItemModel", audit_redact = ["secret"])]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        pub title: String,
        pub secret: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod audit_log {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuditLogModel", audit_log)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "audit_log")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminAuditLog, AdminModel, AdminModelOptions};

fn main() {
    let items = AdminModel::new::<item::Entity>(AdminModelOptions {
        exclude_fields: vec!["secret".to_owned()],
        audit_model: Some(AdminAuditLog::new::<audit_log::Entity>()),
        ..AdminModelOptions::default()
    })
    .expect("secret is redacted, so hiding it is fine");
    assert!(items.options.audit_model.is_some());
}
```

- Cada entrada mostra a ação (criação, edição, exclusão, "entrou como" ou
  o nome do evento), a hora, o autor (como em [Quem mudou](#quem-mudou-created_by-e-updated_by))
  e a tabela antes/depois, sem as colunas escondidas.
- Edição que trocou colunas que o formulário de edição aceita ganha
  "Restaurar": abre a edição já preenchida com os valores de antes. Valor
  redigido (`[redacted]`) não volta; nada muda até salvar.
- `exclude_fields` num model auditado só aceita coluna em
  `audit_redact`: senão a auditoria guardaria o valor que o painel
  esconde (`AdminConfigError`).

O painel grava a auditoria sozinho em dois casos, como o Python:

- a **edição em massa** escreve uma entrada `update` por linha, na mesma
  transação da escrita, com o diff (coluna em `audit_redact` vira
  `[redacted]`);
- o **"entrar como"** escreve o evento `admin.impersonate` antes de chamar
  o handler (sem registro, não há credencial) e, se o handler recusa,
  `admin.impersonate.failed` com o motivo em `context["reason"]`.

## Inlines: os filhos no detalhe

`AdminModelOptions::inlines` é o `Inline` do Python (o `TabularInline` do
Django): o detalhe do pai lista, como tabela, as linhas do filho cuja
`fk_field` guarda o `id` do pai.

- As linhas respeitam o `row_scope` do filho; o cabeçalho mostra o total e a
  tabela para nas primeiras `ADMIN_INLINE_ROW_LIMIT` (50), avisando quantas
  existem.
- As colunas são o `list_display` do inline, senão o do admin do filho (ou
  todas), sempre sem as escondidas (`hashed_password`, segredos,
  `exclude_fields`).
- Filho registrado no `AdminSite`: cada linha leva o link "Ver" e o bloco
  ganha "Adicionar" (`/m/<filho>/new?<fk_field>=<id do pai>`) quando o admin
  dele tem `can_create` e o principal tem `Create`.
- Filho sem admin registrado: as linhas aparecem sem link nem
  "Adicionar", julgadas por um `AdminModel` descartável do filho.
- Principal sem `View` no filho não vê o bloco.
- `fk_field` que não é coluna do filho é recusado na construção, com
  `AdminConfigError`.

```rust
mod author {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AuthorModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "authors")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod book {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "BookModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "books")]
    pub struct Model {
        pub title: String,
        pub author_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{ADMIN_INLINE_ROW_LIMIT, AdminInline, AdminModel, AdminModelOptions};

fn main() {
    let books = AdminInline::new::<book::Entity>("author_id")
        .expect("books has author_id")
        .with_list_display(["title", "is_active"])
        .with_label("Livros");
    assert_eq!(books.get_slug(), "books");
    let authors = AdminModel::new::<author::Entity>(AdminModelOptions {
        inlines: vec![books],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(authors.options.inlines[0].get_label(), "Livros");
    assert_eq!(ADMIN_INLINE_ROW_LIMIT, 50);
    assert!(AdminInline::new::<book::Entity>("writer_id").is_err());
}
```

### Editar no próprio detalhe

`with_editable(true)` troca a tabela por um formset: uma linha de inputs
por filho, uma linha em branco para adicionar e, com `with_can_delete(true)`,
uma caixa "Excluir" por linha. O botão posta em
`POST /admin/m/<pai>/<identidade>/inlines/<filho>`.

- Precisa do admin do filho registrado com `can_edit` e de `Edit` nele;
  senão o bloco continua só leitura.
- Os campos são os editáveis do filho, sem a chave do pai (vem da URL, nunca
  do formulário) e sem os `autocomplete_fields`, que ficam no formulário
  próprio do filho.
- A linha em branco só aparece com `can_create` e `Create` no filho; linha
  nova preenchida sem essa permissão responde `403`. A caixa de excluir
  exige o `can_delete` do inline e do admin do filho, e `Delete`.
- Linha de outro pai, ou fora do `row_scope` do filho, é ignorada; linha
  nova toda em branco também.
- Cada linha grava sozinha, como no Python: se alguma falha, as outras
  ficam salvas e o detalhe volta com `400`, mostrando o que foi digitado
  com o erro de cada campo.

## Muitos-para-muitos

`AdminModelOptions::m2m_fields` é o `m2m_fields` do Python
(`relationship(..., secondary=...)`). O `SeaORM` não guarda o `secondary`
num formato que o painel leia de um model apagado, então a junção é
nomeada: `AdminManyToMany::new::<Alvo>(nome, tabela_de_junção,
coluna_do_model, coluna_do_alvo)`. A junção não precisa de model próprio.

- O formulário de criação e de edição ganha um `<select multiple>` com até
  `FK_OPTION_CAP` linhas do alvo, por `created_at` e `id`, dentro do
  `row_scope` do alvo. Sem `View` no alvo, o campo some e os vínculos dele
  ficam como estão.
- Salvar troca o conjunto inteiro na mesma transação da linha. Vínculo que
  o operador não enxerga (fora do escopo) é mantido; id fora das opções é
  recusado com `form.error.fk_missing`.
- O detalhe lista os vínculos dentro do escopo, com link quando o alvo tem
  admin registrado.
- Campo em `readonly_fields` não aparece no formulário nem é gravado.

```rust
mod post {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PostModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod tag {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TagModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tags")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminManyToMany, AdminModel, AdminModelOptions};

fn main() {
    let tags = AdminManyToMany::new::<tag::Entity>("tags", "post_tags", "post_id", "tag_id")
        .expect("valid relation");
    let posts = AdminModel::new::<post::Entity>(AdminModelOptions {
        m2m_fields: vec![tags],
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert_eq!(posts.options.m2m_fields[0].junction(), "post_tags");
}
```

## Ações customizadas

`AdminModelOptions::actions` é o `actions=[...]` do Python: cada
`AdminAction` vira uma entrada `custom:<nome>` no menu de ações em massa,
depois das embutidas. O handler recebe um `AdminActionContext` com os ids
selecionados (só os que o `row_scope` alcança, na ordem do POST), a
transação (`ctx.txn`), o `principal_id` e `now`, o relógio do painel
para carimbar `updated_at`.

- `Ok(..)` faz commit; `Err(AppError)` faz rollback e responde o
  `AppError`.
- `AdminActionResult` sem segredos vira flash na lista; com `secrets`, a
  própria resposta do POST mostra cada valor uma vez, com
  `Cache-Control: no-store` e `Referrer-Policy: no-referrer`.
- `.dangerous()` pede a confirmação forte.
- O formulário da lista leva um nonce de uso único: reenviar o mesmo POST
  volta com "já enviado" em vez de rodar de novo.
- Sem `action_policy` no `AdminRouterOptions`, a ação pede `Edit` no model;
  com ela, `View` e a aprovação da política (`AdminActionPolicy`).
- Nome repetido no mesmo model é `AdminConfigError`.

```rust
mod order {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "OrderModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        pub status: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tempest_rust_sdk::admin::{
    AdminAction, AdminActionResult, AdminModel, AdminModelOptions, AdminSecret, AdminValue,
};
use tempest_rust_sdk::exceptions::AppError;

fn main() {
    let ship = AdminAction::new("mark_shipped", "Mark shipped", |ctx| async move {
        let ids: Vec<uuid::Uuid> = ctx
            .ids
            .iter()
            .filter_map(|id| match id {
                AdminValue::Uuid(id) => Some(*id),
                _ => None,
            })
            .collect();
        order::Entity::update_many()
            .col_expr(order::Column::Status, Expr::value("shipped"))
            .filter(order::Column::Id.is_in(ids))
            .exec(ctx.txn.as_ref())
            .await
            .map_err(AppError::from)?;
        Ok(Some(AdminActionResult::new(format!("Shipped {} order(s).", ctx.ids.len()))))
    });
    let issue = AdminAction::new("issue_key", "Issue key", |_ctx| async move {
        let secret = AdminSecret {
            label: "API key".to_owned(),
            value: "sk-123".to_owned(),
        };
        Ok(Some(AdminActionResult::new("Key issued.").with_secrets(vec![secret])))
    })
    .dangerous();
    let orders = AdminModel::new::<order::Entity>(AdminModelOptions {
        actions: vec![ship, issue],
        ..AdminModelOptions::default()
    })
    .expect("unique action names");
    assert!(orders.get_action("issue_key").is_some());
}
```

### Ação com formulário de entrada

`AdminAction::with_schema` é o `admin_action(schema=...)`: escolher a
ação na lista abre um formulário gerado de um struct com
`#[derive(Schema)]`, com os ids selecionados junto, e o handler recebe o
struct validado.

- Cada campo vira um controle pelo tipo: `bool` é checkbox, inteiro e
  float são número, `SecretStr` é senha (nunca ecoada), datas são
  seletor, o resto é texto. `#[schema(title = "...")]` é o rótulo;
  campo sem default é obrigatório; o default pré-preenche.
- Submissão inválida volta com `400` e a mensagem do Pydantic embaixo de
  cada campo; `Err` do handler faz rollback e volta com a mensagem no
  topo.
- O formulário leva nonce de uso único: sem ele é `400`; reenviado, volta
  com "já enviado".
- Enum de string: implemente `FromInput::input_kind` devolvendo
  `InputKind::Choice` para virar select.

```rust
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::admin::{AdminAction, AdminActionResult};

#[derive(Schema)]
struct Refund {
    #[schema(title = "Why", min_length = 3)]
    reason: String,
    #[schema(default = 1, ge = 1)]
    amount: i64,
}

fn main() {
    let refund = AdminAction::with_schema("refund", "Refund", |input: Refund, ctx| async move {
        Ok(Some(AdminActionResult::new(format!(
            "Refunded {} order(s) by {}: {}.",
            ctx.ids.len(),
            input.amount,
            input.reason
        ))))
    });
    assert!(refund.input_fields().is_some());
}
```

!!! note "Diferente do Python"
    O handler recebe a transação, não um repository (D79).

## Criar por handler: `create_handler`

Linha que nasce de um serviço, não digitada (uma chave de API gerada e
mostrada uma vez), usa `AdminModelOptions::create_handler`: o "+ Novo"
abre um formulário gerado do schema, e o envio válido chama o handler
com um `AdminActionContext` de `ids` vazio. A resposta é a de uma ação:
o flash na lista, ou os segredos uma vez.

- Substitui o formulário de colunas: `can_create` vira `false`, e
  `can_duplicate` junto é `AdminConfigError`.
- `with_label` troca o texto do botão e o título do formulário.
- Campo do schema com nome de coluna de chave estrangeira passa pela mesma
  checagem de `row_scope` do alvo (`form.error.fk_missing`).
- Com `row_scope`, uma linha do model gravada fora do escopo desfaz tudo
  e volta com `error.out_of_scope`.
- `Err` do handler volta ao formulário com a mensagem; nonce de uso
  único, como na ação.
- `ctx.uuid_factory` gera o `id` como o painel gera.

```rust
mod api_key {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ApiKeyModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "api_keys")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::Schema;
use tempest_rust_sdk::admin::{
    AdminActionResult, AdminCreateHandler, AdminModel, AdminModelOptions, AdminSecret,
};

#[derive(Schema)]
struct NewKey {
    #[schema(min_length = 2)]
    name: String,
}

fn main() {
    let handler = AdminCreateHandler::new(|input: NewKey, _ctx| async move {
        let secret = AdminSecret {
            label: input.name,
            value: "sk-123".to_owned(),
        };
        Ok(Some(AdminActionResult::new("Key created.").with_secrets(vec![secret])))
    })
    .with_label("New key");
    let keys = AdminModel::new::<api_key::Entity>(AdminModelOptions {
        create_handler: Some(handler),
        ..AdminModelOptions::default()
    })
    .expect("valid options");
    assert!(keys.creates());
}
```

!!! note "Diferente do Python"
    O Python confere cada linha que a sessão grava (`before_flush`); aqui
    o painel conta as linhas do model fora do escopo antes e depois do
    handler, na mesma transação (D95).

## Importar CSV: `can_import`

`can_import: true` (junto de `can_create`) põe "Importar" na lista e abre
`/m/{slug}/import`. A importação tem dois passos:

1. O upload lê o CSV (UTF-8, BOM aceito, até
   `ADMIN_IMPORT_MAX_BYTES` = 512 KiB) e valida cada linha com as regras
   do formulário de criação, a checagem de `row_scope` nas chaves
   estrangeiras e a gravação numa transação **desfeita**. A prévia mostra
   as primeiras `ADMIN_IMPORT_PREVIEW_ROWS` linhas aceitas e os erros por
   linha (contando o cabeçalho como linha 1).
2. Sem erro, a prévia traz um botão de confirmação com o arquivo num token
   assinado (válido por uma hora, preso ao model e ao operador). Confirmar
   refaz o passe e grava **tudo ou nada**.

```rust
use tempest_rust_sdk::admin::AdminModelOptions;

fn main() {
    let options = AdminModelOptions {
        can_import: true,
        ..AdminModelOptions::default()
    };
    assert!(options.can_import && options.can_create);
}
```

!!! note "Senha não se importa"
    `can_import` junto de `password_fields` é recusado no `register`: o
    arquivo traria a senha em texto puro, e a importação grava a linha sem
    senha nenhuma.

### Importar `.xlsx`

Com a feature `spreadsheet`, o mesmo upload aceita `.xlsx` (pelo nome ou
pela assinatura ZIP do arquivo). A primeira aba vira o CSV que os dois
passos acima já validam, mostram e assinam, então a planilha passa pelas
mesmas regras:

- a linha 1 é o cabeçalho; linha em branco é pulada;
- célula vazia vira `""`, booleano `true`/`false`, data e hora ISO 8601
  (`2026-01-15T00:00:00`), número inteiro gravado como float sem o `.0`
  (`3.0` vira `3`), duração como o `str()` do Python (`1 day, 2:00:00`);
- a leitura para em 32 768 linhas e 16 MiB descompactados (a mensagem
  pede para dividir o arquivo), e o CSV resultante também precisa caber
  nos 512 KiB;
- fórmula **sem valor calculado** (o que openpyxl e pandas gravam) recusa
  o arquivo nomeando as células, em vez de importar `NULL` calado; abra e
  salve no Excel ou LibreOffice antes.

Sem a feature, o `.xlsx` é recusado com a mensagem do extra de planilha,
como o Python sem `openpyxl`. O leitor é o mesmo `read_xlsx` do módulo
`spreadsheet`:

```rust
use tempest_rust_sdk::spreadsheet::{read_xlsx, Workbook, XlsxCellValue, XlsxLimits, XlsxSource};

fn main() {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write_string(0, 0, "title").expect("cell");
    sheet.write_string(0, 1, "qty").expect("cell");
    sheet.write_string(1, 0, "Alpha").expect("cell");
    sheet.write_number(1, 1, 3.0).expect("cell");
    let bytes: Vec<u8> = workbook.save_to_buffer().expect("xlsx");
    let rows = read_xlsx(&XlsxSource::Bytes(bytes), 0, &XlsxLimits::default()).expect("rows");
    assert_eq!(rows[0]["title"], XlsxCellValue::Text("Alpha".to_owned()));
    assert_eq!(rows[0]["qty"], XlsxCellValue::Int(3));
}
```

## Arquivos: `upload_fields`

`upload_fields` desenha as colunas de texto que nomeia como `<input
type="file">` e o formulário passa a `multipart/form-data`. O arquivo vai
para `upload_storage`, e a coluna guarda a chave devolvida,
`{slug}/{campo}/{uuid hex}{extensão}`. `upload_accept` restringe os tipos
de um campo: o tipo declarado precisa estar na lista e, quando a lista
tem um tipo que se reconhece pelos bytes (PDF, JPEG, PNG, GIF, BMP, WebP,
HEIC), o começo do arquivo também. Arquivo recusado é erro do campo e não
é gravado.

```rust
use std::sync::Arc;

use indexmap::IndexMap;
use tempest_rust_sdk::admin::{AdminModelOptions, LocalUploadStorage, UploadStorage};

fn main() -> std::io::Result<()> {
    let storage: Arc<dyn UploadStorage> =
        Arc::new(LocalUploadStorage::new(std::env::temp_dir().join("uploads"))?);
    let options = AdminModelOptions {
        upload_fields: vec!["receipt_key".to_owned()],
        upload_storage: Some(storage),
        upload_accept: IndexMap::from([(
            "receipt_key".to_owned(),
            vec!["application/pdf".to_owned()],
        )]),
        ..AdminModelOptions::default()
    };
    assert_eq!(options.upload_fields, ["receipt_key"]);
    Ok(())
}
```

- Sem arquivo, a edição mantém a chave guardada; na criação, coluna
  `NOT NULL` sem arquivo é campo obrigatório. O formulário de edição
  mostra a chave atual e não exige novo envio.
- Criação recusada por outro campo apaga o arquivo que já gravou; a
  edição só grava quando o resto do formulário passou. O arquivo
  substituído numa edição fica no storage, como no Python.
- O detalhe mostra "Baixar" ao lado da chave:
  `GET /m/{slug}/{id}/upload/{campo}` responde `303` para a URL
  temporária (`S3UploadStorage`, feature `s3`) ou, sem ela, para o link
  permanente (`web_view_link`); `LocalUploadStorage` serve o arquivo do
  disco como anexo, com `nosniff`.
- Outro backend implementa o trait `UploadStorage` (`write_stream`,
  `delete`, `exists`, `presigned_url`).

## Métricas: cartões e áreas

`AdminSiteOptions::dashboard_cards` põe cartões de negócio no topo do
dashboard: um `MetricCard` calcula um `CardData` a partir do banco, que é
um valor (`MetricValue`), uma comparação com o período anterior
(`MetricTrend`, com seta e percentual), uma divisão em fatias
(`MetricPartition`) ou uma série no tempo (`MetricSeries`, linha ou barras
num SVG inline, sem JavaScript). Cartão que falha some do dashboard, com o
erro no log.

`AdminSiteOptions::metrics_areas` gera páginas de indicadores em
`/metrics/{slug}`, listadas em "Métricas" na barra lateral. Uma
`MetricsArea` declara os campos (`MetricField`, um cartão por campo, com
título e descrição) e o provedor que devolve um `MetricsRecord` com um
valor por campo. Número solto vira cartão de valor com a unidade de
`units`; `thresholds` pinta o cartão de verde, amarelo ou vermelho. Com
`date_range`, a página desenha o formulário de/até no `display_timezone`
do site, valida `?start=&end=` (data inválida, fim antes do início ou
período acima de `max_days` respondem `400` com o erro na página) e passa
o `DateRange` ao provedor. Provedor que falha (ou que esquece um campo)
mostra o aviso de erro no lugar dos cartões.

```rust
use tempest_rust_sdk::admin::{
    AdminSite, AdminSiteOptions, AdminValue, DateRangeFilter, MetricCard, MetricField,
    MetricSeries, MetricSeriesKind, MetricTrend, MetricValue, MetricsArea, MetricsAreaOptions,
    MetricsRecord, SeriesLabel, Threshold,
};

fn main() {
    let orders = MetricCard::new("Orders today", |_db| async {
        Ok(MetricValue::new(AdminValue::Int(42)).with_unit("orders").into())
    });
    let revenue = MetricCard::new("Revenue", |_db| async {
        Ok(MetricTrend::new(1250.0, 1000.0).with_unit("BRL").into())
    });
    let rides = MetricsArea::new(
        "Rides",
        vec![
            MetricField::new("created").with_title("Rides created"),
            MetricField::new("per_day").with_title("Per day"),
        ],
        |_db, period| async move {
            let days: i64 = period.map_or(0, |period| period.days());
            let points: Vec<(SeriesLabel, f64)> = vec![(SeriesLabel::from("total"), 3.0)];
            Ok(MetricsRecord::from([
                ("created".to_owned(), days.into()),
                (
                    "per_day".to_owned(),
                    MetricSeries::new(points, MetricSeriesKind::Bar)
                        .expect("finite")
                        .with_total()
                        .into(),
                ),
            ]))
        },
        MetricsAreaOptions {
            thresholds: [(
                "created".to_owned(),
                Threshold::new(100.0, 40.0, false).expect("ordered"),
            )]
            .into_iter()
            .collect(),
            date_range: Some(DateRangeFilter::new(7, 90).expect("lengths")),
            ..MetricsAreaOptions::default()
        },
    )
    .expect("valid area");
    let site = AdminSite::new(
        "Shop",
        AdminSiteOptions {
            dashboard_cards: vec![orders, revenue],
            metrics_areas: vec![rides],
            ..AdminSiteOptions::default()
        },
    )
    .expect("distinct slugs");
    assert_eq!(site.metrics_areas()[0].slug, "rides");
}
```

!!! note "Quem abre as áreas"
    As áreas são a superfície `AdminSurface::Metrics`. Sem
    `access_policy`, todos abrem; com `access_policy` e sem
    `surface_policy`, ninguém abre (a página responde `403` e some da
    barra lateral). `AdminRouterOptions::surface_policy` decide por
    principal.

## Mapas de localização: `location_maps`

Com a feature `geo`, `AdminSiteOptions::location_maps` gera uma página por
`BrLocationMap` em `/maps/{slug}`, listada em "Mapas" na barra lateral: o
Brasil com cada estado num tom pela contagem de linhas e uma bolha por
cidade, a legenda, as tabelas de estados e cidades e quantas linhas não têm
localização. A contagem é a `br_location_distribution` sobre uma tabela com
`#[model(..., br_location)]`, o `BRLocationMixin` do Python (colunas
`city`, `state` e `city_ibge_code`, gravadas por
`BrLocationMixin::set_br_location`); o mapa é o `render_br_map_svg`, sem
rede.

`where_` é uma closure que monta a condição a cada request (o `where` do
Python), `city_limit` (50) corta as cidades e `value_label` ("users") é a
palavra depois de cada número. O slug sai do título sem acento
(`"Usuários por estado"` vira `usuarios-por-estado`), e dois mapas com o
mesmo slug são recusados pelo `AdminSite::new`.

```rust
use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};
use tempest_rust_sdk::admin::{AdminSite, AdminSiteOptions, BrLocationMap, BrLocationMapOptions};

mod customers {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "CustomerModel", br_location)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "customers")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn main() {
    let ativos = BrLocationMap::new::<customers::Entity>(
        "Clientes ativos",
        BrLocationMapOptions {
            where_: Some(Arc::new(|| {
                Condition::all().add(customers::Column::IsActive.eq(true))
            })),
            city_limit: 20,
            value_label: "clientes".to_owned(),
        },
    )
    .expect("título com letra");
    let site = AdminSite::new(
        "Loja",
        AdminSiteOptions {
            location_maps: vec![ativos],
            ..AdminSiteOptions::default()
        },
    )
    .expect("slugs distintos");
    assert_eq!(site.location_maps()[0].slug, "clientes-ativos");
}
```

!!! note "Quem vê o mapa"
    O mapa mostra os dados da tabela, agregados, então pede `View` dela ao
    `access_policy`: ao `AdminModel` registrado da tabela ou, quando ela não
    está registrada, a um `AdminModel` descartável sobre ela. Negado, o
    link some e a página responde `403`. Contagem que falha mostra o aviso
    no lugar do mapa, com o erro no log.

## Console SQL: `sql_shell`

A feature `admin-sql` (o extra `[admin-sql]` do Python) traz o console
SQL: `AdminRouterOptions::sql_shell` com um `SqlShellService` monta
`GET`/`POST {prefix}/sql` e o link "Console SQL" na barra lateral. Cada
comando passa pelo analisador (o `sqlparser`, onde o Python usa o
`sqlglot`) e pela `SqlShellPolicy` antes de chegar ao banco:

- **só leitura por padrão**: `capabilities` é `{Read}`, e com uma política
  só de leitura a transação é **desfeita** no fim, então um `SELECT` que
  escreve por efeito colateral não deixa nada;
- um comando por envio (`max_statements = 1`), e o comando é classificado
  pelo que ele faz por dentro: uma CTE que apaga é `Delete`, não `Read`;
- `allowed_tables` e `denied_tables` (negar ganha), `max_rows` (1000) corta
  o resultado, `require_where` recusa `UPDATE`/`DELETE` sem `WHERE`, e
  `statement_timeout_ms` vira `SET LOCAL statement_timeout` no
  PostgreSQL (o SQLite não tem equivalente);
- o POST exige o token CSRF da sessão, e toda tentativa, aceita ou
  recusada, vai para o `auditor`.

Quem abre o console é o `surface_policy`, uma função
`(principal, AdminSurface) -> bool`. Sem ela, o console abre para todos
quando não há `access_policy` e para **ninguém** quando há: quem só vê
alguns models leria qualquer tabela pelo console. Negado, a página e o
POST respondem `403` e o link some.

```rust
use std::collections::BTreeSet;
use std::sync::Arc;

use sea_orm::DatabaseConnection;
use tempest_rust_sdk::admin::{
    AdminAuthBackend, AdminRouterOptions, AdminSurface, SqlDialect, SqlShellPolicy,
    SqlShellService, SqlShellServiceOptions, analyze_sql, check_policy,
};

fn mount<B: AdminAuthBackend>(options: &mut AdminRouterOptions<B>, console_db: DatabaseConnection) {
    let policy = SqlShellPolicy {
        max_rows: 500,
        denied_tables: BTreeSet::from(["users".to_owned()]),
        ..SqlShellPolicy::default()
    };
    let shell = SqlShellService::new(
        console_db,
        SqlShellServiceOptions {
            policy,
            dialect: Some(SqlDialect::Postgres),
            ..SqlShellServiceOptions::default()
        },
    )
    .expect("policy");
    options.sql_shell = Some(shell);
    options.surface_policy = Some(Arc::new(|_principal: &B::Principal, surface: AdminSurface| {
        surface == AdminSurface::Sql
    }));
}

fn main() {
    let statements = analyze_sql("DELETE FROM orders", Some(SqlDialect::Postgres)).unwrap();
    assert_eq!(
        check_policy(&statements, &SqlShellPolicy::default()).as_deref(),
        Some("delete is not permitted; this console may: read"),
    );
}
```

!!! warning "O filtro não é a fronteira"
    O analisador é defesa em profundidade: pega o `DROP` digitado por
    engano e o `UPDATE` sem `WHERE`, mas SQL tem dialetos e funções demais
    para uma lista de permissões ser completa. A fronteira que segura é o
    **usuário do banco**: aponte o console para uma conexão cujo papel só
    tem `SELECT` nas tabelas que ele pode ler.

## Tarefas e logs: `tasks` e `show_logs`

Duas páginas que não são de um model. `show_logs: true` monta `/logs`
(lista paginada, filtro por origem e por mensagem, traceback recolhido) e
`/logs/export` (markdown ou JSON, até 500 registros), lendo os arquivos
JSON que `configure_logging` grava em `log_dir`. `tasks` monta `/tasks`
(execuções persistidas e agenda declarada), `/tasks/{job_id}` e o
cancelamento `POST /tasks/{job_id}/cancel`.

O painel lê as execuções de um `AdminJobStore`, o trait com os três
métodos do `JobStore` do Python (`list_recent`, `get`, `cancel`): o crate
não porta o `JobStore`, então você o implementa sobre a sua tabela de
jobs. Com a feature `tasks`, `TaskPanelService::from_queue` (ou
`with_queue`) mostra também a agenda que o `TaskQueue` declara.

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{
    AdminJob, AdminJobStore, AdminSurface, AdminSurfacePolicy, TaskPanelService,
};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::exceptions::AppError;
use uuid::Uuid;

struct NoJobs;

impl AdminJobStore for NoJobs {
    fn list_recent<'a>(
        &'a self,
        _status: Option<&'a str>,
        _limit: u64,
    ) -> BoxFuture<'a, Result<Vec<AdminJob>, AppError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn get(&self, _job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>> {
        Box::pin(async { Ok(None) })
    }

    fn cancel(&self, _job_id: Uuid) -> BoxFuture<'_, Result<Option<AdminJob>, AppError>> {
        Box::pin(async { Ok(None) })
    }
}

fn main() {
    let panel = TaskPanelService::from_job_store(Arc::new(NoJobs)).with_recent_limit(10);
    assert!(panel.shows_runs());
    let logs_only: AdminSurfacePolicy<String> =
        Arc::new(|_principal: &String, surface| surface == AdminSurface::Logs);
    assert!(logs_only(&"ana".to_owned(), AdminSurface::Logs));
}
```

No `AdminRouterOptions`, ligue `show_logs`, `log_dir`, `tasks` e, se
quiser, `surface_policy`. Sem nenhuma política as duas páginas abrem para
todo admin; com só `access_policy` elas ficam fechadas (`403`) até uma
`surface_policy` abri-las, como no Python. O link da barra lateral só
aparece para quem pode abrir a página.

!!! note "Cancelar é cooperativo"
    O cancelamento só troca o status da linha; o worker percebe no próximo
    ponto de checagem. A página para onde o `303` leva pode ainda dizer
    `running` por um instante.

## Storage: `storage`

Com as features `admin` e `storage`, `storage` monta um navegador de um
bucket: `/storage` lista uma "pasta" (pastas primeiro, paginado),
`/storage/object` mostra um objeto (metadados, prévia e, para texto, um
editor), `/storage/raw` entrega os bytes, e os `POST` de upload,
substituição, edição, renomeação e exclusão ficam em `/storage/...`, todos
com CSRF. Pastas não são objetos: são os prefixos `/` das chaves.

O serviço fala com qualquer `AdminStorageClient`;
`LocalObjectStorageClient` e, com `s3`, `AsyncS3Client` já implementam.

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{StorageBrowserOptions, StorageBrowserService};
use tempest_rust_sdk::storage::{LocalObjectStorageClient, LocalStorageOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = LocalObjectStorageClient::new(
        std::env::temp_dir().join("tempest-admin-storage-doc"),
        "https://api.example.com",
        "um-segredo-de-assinatura-de-32-bytes!",
        LocalStorageOptions::default(),
    )?;
    let browser = StorageBrowserService::new(
        Arc::new(store),
        StorageBrowserOptions {
            label: Some("arquivos".to_owned()),
            page_size: 50,
            ..StorageBrowserOptions::default()
        },
    )?;
    assert!(!browser.read_only());
    Ok(())
}
```

Ligue `AdminRouterOptions::storage = Some(browser)`. O acesso segue as
outras superfícies: aberto sem política, fechado (`403`) com só
`access_policy` até uma `surface_policy` liberar `AdminSurface::Storage`.
`read_only: true` mantém listagem, prévia e download e responde `403` a
toda escrita. `max_upload_bytes` (25 MiB) limita upload e substituição;
`max_text_bytes` (256 KiB) limita a prévia e o editor de texto.

!!! warning "A prévia não renderiza HTML"
    `/storage/raw` só serve `inline` os tipos de
    `INLINE_SAFE_MEDIA_TYPES` (imagem, áudio, vídeo, PDF, texto puro),
    sempre com `nosniff` e uma CSP de sandbox. HTML, SVG e JSON aparecem
    como código-fonte escapado na página e baixam como anexo.

## Fuso de exibição

`display_timezone` (no `AdminSiteOptions` ou no `AdminModelOptions`) é o
fuso IANA em que o painel mostra e lê os timestamps; o model sem fuso
próprio herda o do site no `register`. O banco continua em UTC.

- Lista, detalhe e os carimbos de criação/edição mostram a hora local com
  o offset ao lado (`-03:00`).
- O formulário de edição traz o `datetime-local` em hora local, com a dica
  "Fuso horário: … — gravado em UTC". Valor sem offset é hora local; valor
  com offset já diz o instante. Hora que não existe (início do horário de
  verão) anda para frente; hora repetida pega a primeira.
- O filtro de data e os atalhos leem o dia nesse fuso.
- Export e inlines ficam em UTC, como no Python.
- Fuso que a base tz do host não conhece é recusado na construção.

```rust
mod event {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "EventModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "events")]
    pub struct Model {
        pub starts_at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions, AdminSite, AdminSiteOptions};

fn main() {
    let mut site = AdminSite::new(
        "Shop",
        AdminSiteOptions {
            display_timezone: Some("America/Sao_Paulo".to_owned()),
            ..AdminSiteOptions::default()
        },
    )
    .expect("known zone");
    site.register(
        AdminModel::new::<event::Entity>(AdminModelOptions::default()).expect("valid options"),
    )
    .expect("free slug");
    let events = site.get("events").expect("registered");
    assert_eq!(events.options.display_timezone.as_deref(), Some("America/Sao_Paulo"));
}
```

## Preset de saque manual (`manual_payout_admin`)

Para a tabela de saques pagos manualmente (`#[model(..., manual_payout)]`),
`manual_payout_admin::<Payout>(storage, options)` entrega um `AdminModel`
pronto:

- lista filtrada por `status` (`Pendente` / `Pago` / `Cancelado` /
  `Recusado`), busca por `correlation_id`, ordenação `-created_at`, sem
  criar, sem excluir e sem ativar/desativar (`is_active` somente leitura);
- todas as colunas financeiras somente leitura;
- `receipt_key` como campo de upload somente PDF (`application/pdf` +
  bytes `%PDF-`), baixável no detalhe e bloqueado para alteração após o
  saque sair de `pending` (`validate_edit`);
- `rejection_reason` editável enquanto `pending` e bloqueado após
  finalizar (`readonly_fields_for`);
- ação "Marcar como pago" (`MARK_PAID_ACTION`) e, quando
  `ManualPayoutAdminOptions::ledger` recebe um `ManualPayoutLedger::new::<User, Entry>(...)`,
  também "Recusar e devolver" (`REJECT_ACTION`, perigosa).

```rust
use std::sync::Arc;

use tempest_rust_sdk::admin::{
    LocalUploadStorage, MARK_PAID_ACTION, ManualPayoutAdminOptions, ManualPayoutLedger,
    REJECT_ACTION, manual_payout_admin,
};
use tempest_rust_sdk::wallet::WalletLedgerOptions;

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PayoutUser", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "payout_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod entry {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "PayoutEntry", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "payout_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod payout {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ManualPayout", manual_payout)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "manual_payouts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("tempest-doc-payout-{}", uuid::Uuid::new_v4()));
    let storage = Arc::new(LocalUploadStorage::new(&dir)?);
    let admin = manual_payout_admin::<payout::Entity>(
        storage,
        ManualPayoutAdminOptions {
            ledger: Some(ManualPayoutLedger::new::<user::Entity, entry::Entity>(
                WalletLedgerOptions::default(),
            )),
            ..ManualPayoutAdminOptions::default()
        },
    )?;
    assert!(admin.get_action(MARK_PAID_ACTION).is_some());
    assert!(admin.get_action(REJECT_ACTION).is_some());
    assert_eq!(admin.get_verbose_name_plural(), "Saques manuais");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
```

## Tema e idioma

`AdminSiteOptions::theme` é o `AdminTheme` do Python (cor de destaque,
cabeçalho, raio, fonte, logo, favicon, rodapé, modo escuro, CSS extra);
`AdminTheme::validate` recusa valor que quebraria o CSS. `locale` escolhe o
catálogo (`en` ou `pt-BR`); `admin_text` e `admin_plural` leem o mesmo
catálogo fora das páginas:

```rust
use tempest_rust_sdk::admin::{admin_plural, admin_text};

assert_eq!(admin_text("pt-BR", "common.delete", &[]), "Excluir");
assert_eq!(admin_plural("en", "list.records", 1, &[]), "1 record");
```

## Testes

`AdminRouterOptions` tem três fábricas que o teste fixa: `clock` (o
`utcnow` do painel), `token_factory` (o `secrets.token_urlsafe`) e
`uuid_factory` (o id de uma linha criada). Com elas fixas, cada resposta é
determinística: é assim que `tests/admin_contract.rs` compara o painel com o
Python byte a byte.

## Diferente do Python

- Identidade que não é UUID numa coluna UUID
  (`/admin/m/products/nao-e-uuid`): o Python responde `500`, o Rust
  `404 record not found` (D11).
- O backend é o trait `AdminAuthBackend`, e a política é síncrona: o
  principal já está carregado quando ela é chamada.
- O `row_scope` é um só, no `AdminRouterOptions`, e escolhe o model pelo
  argumento; no Python cada `AdminModel` tem o seu. É síncrono e tipado:
  não existe o `AdminRowScopeError` de quem devolve algo que não é
  cláusula (D71). Na validação de FK, alvo com `None` é tratado como model
  sem `row_scope` (fica a cargo da restrição do banco); devolva
  `Some(Condition::all())` quando quiser o model marcado como escopado para
  um superusuário (D72).
- O dashboard não tem o painel de sistema (CPU, memória, disco) nem a
  atividade recente.
- `MetricsArea` recebe a lista de campos e um provedor que devolve um
  `MetricsRecord`; no Python são um schema Pydantic, uma classe de serviço
  e o nome do método (D99).
- Coluna `Numeric` é lida como `f64`, não como `Decimal`: a exportação
  CSV/JSON escreve `12.5` onde o Python escreve `12.50` (e `"12.50"` no JSON), e um
  valor negativo sai como número, sem o `'` que o Python põe na frente
  (D11).
- `export_max_rows` zero é recusado na construção do router; o Python
  aceita e responde `500` a toda exportação (D11).
- `AdminInline` com `fk_field` que não é coluna do filho é recusado na
  construção; o Python aceita e falha ao abrir o detalhe do pai (D11).
- `choices` recebe só pares `(valor, rótulo)`; o Python aceita também uma
  classe `Enum` (rótulo tirado do nome do membro) ou valores soltos, que
  aqui se escrevem como pares (D83).
- A cópia de `can_duplicate` deixa em branco as colunas `unique` da
  própria coluna; as de um índice único composto, que o Python também
  limpa, são copiadas (o SeaORM não expõe a chave composta) (D85).
- O download de `LocalUploadStorage` não manda `etag` nem `last-modified`,
  que o `FileResponse` do Starlette manda (D98).
- `BrLocationMap` recebe a tabela pelo tipo (`new::<E>`), com o
  `BrLocationMixin` como restrição: o `TypeError` do Python para um model
  sem as colunas vira erro de compilação. Estado gravado à mão que não é
  sigla do Brasil responde `500`, como no Python (D104).
- `manual_payout_admin::<E>(upload_storage, options)` recebe o ledger
  opcional por `ManualPayoutLedger::new::<U, W>(WalletLedgerOptions)` no
  lugar do `ledger_factory(session)` do Python, e `validate_edit` recebe o
  nome do arquivo enviado em `FormValues` para campos de `upload_fields`
  (D106).

## Ainda não portado

Nada do mapa da D51: os mapas de localização fecharam o painel (D104). O
que segue diferente está na seção acima.
