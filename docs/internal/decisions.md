# Decisões

Registro das decisões que moldam o crate. Proposta que contraria uma delas
precisa reabrir a decisão aqui, com o motivo, antes de virar código.

## D1 — axum como framework web (2026-12-03)

**Decisão:** axum 0.8 sobre tokio + tower.

**Por quê:** é o equivalente mais próximo do par FastAPI + Starlette.

- Extractor tipado (`FromRequestParts`) faz o papel do `Depends`.
- `tower::Layer` faz o papel do middleware ASGI.
- `State<T>` faz o papel do `app.state`.

O ecossistema tower (`tower-http`: CORS, compressão, timeout, trace,
request-id) cobre boa parte de `api/middleware` sem código nosso.

**Rejeitado:** actix-web (runtime e middleware próprios, fora do tower);
poem-openapi (o OpenAPI sai mais perto do FastAPI, mas o ecossistema é bem
menor e o lock-in é alto).

## D2 — SeaORM como camada de banco (2026-12-03)

**Decisão:** SeaORM 2.x (async; Postgres e SQLite por feature) e
`sea-orm-migration` no lugar do Alembic.

**Por quê:** o `BaseRepository[ModelType, ResponseT, PrimaryKeyT]` do Python é
genérico sobre o model. O `EntityTrait` do SeaORM carrega `Column`,
`PrimaryKey` e `Model` como tipos associados, então dá para escrever um
repository genérico de verdade, com `get`, `list`, `paginate` e o resto, sem
macro por entidade. O `ActiveModel` dá o update parcial que o
`UserUpdateSchema` pede.

**Rejeitado:** sqlx puro (sem entidade, o repository genérico vira macro e
cada entidade repete SQL); diesel-async (DSL pesada, migration fora do Rust).

## D3 — Regras de tradução da interface Python → Rust (2026-12-03)

"Mesma interface" quer dizer **mesmos nomes, mesmos conceitos, mesma
semântica e o mesmo contrato HTTP**. Não quer dizer mesma sintaxe. Onde o
Python é dinâmico, o Rust fecha o tipo. Cada regra abaixo vale para o crate
inteiro.

| Python | Rust | Exemplo |
| --- | --- | --- |
| classe base genérica + herança (`BaseRepository[M, R, PK]`) | trait com tipos associados e métodos *provided*; o consumidor implementa o trait e sobrescreve o que precisar | `impl BaseRepository for UserRepository { type Entity = user::Entity; type Response = UserResponseSchema; fn db(&self) -> &DatabaseConnection { … } }` |
| `filters: dict[str, Any]` com `coluna__op` | `Filters<E>` tipado sobre `E::Column`, com os mesmos operadores (`eq`, `gte`, `in_`, `is_null`…) | `Filters::new().eq(user::Column::IsActive, true).gte(user::Column::Price, 10)` |
| filtro vindo da query string (chave textual) | `Filters::<E>::from_query(&params, &allowlist)`: chave desconhecida vira `UnknownFilterKeyException`, como hoje | — |
| `Q` / `WhereClause` | `Q::all([...])`, `Q::any([...])`, `Q::not(...)`, um *wrapper* fino sobre `sea_query::Condition` | — |
| kwargs opcionais com default | struct `<Método>Options` com `Default` e os **mesmos nomes de campo** dos kwargs | `repo.list(filters, ListOptions { ascending: false, ..Default::default() })` |
| argumento posicional obrigatório | continua posicional | `repo.get_by_id(id)` |
| `AppException` com `code` e `status_code` no corpo da classe | trait `AppException` com `const CODE` e `const STATUS_CODE`, mais `#[derive(AppException)]`; o tipo apagado `AppError` carrega qualquer um via `?` | `#[app_exception(code = "CATEGORY_IN_USE", status = 409)] struct CategoryInUseException { category_id: Uuid }` |
| `raise X(...)` | `return Err(X { .. }.into())` | — |
| envelope `{"detail", "code"}` | **idêntico byte a byte**: um cliente React não distingue o backend | — |
| `BaseSchema` (Pydantic, `extra="ignore"`, `str_strip_whitespace`, `from_attributes`) | atributo `#[tempest::schema]` que deriva `Serialize`, `Deserialize`, `Validate` (D10) e `utoipa::ToSchema` a partir de **uma** declaração, e aplica o trim de string | — |
| mixin de schema (`TimestampSchemaMixin`) | struct embutido com `#[serde(flatten)]`, ou flag do atributo: `#[tempest::schema(timestamps)]` | — |
| `map_to_response` / `from_attributes` | `impl From<user::Model> for UserResponseSchema` | — |
| mixin de model (`UUIDPrimaryKeyMixin`, `TimestampMixin`, `ActiveFlagMixin`, `SoftDeleteMixin`) | atributo `#[tempest::model(uuid_pk, timestamps, active_flag, soft_delete)]`, que injeta as colunas e o `ActiveModelBehavior` que mantém o `updated_at` | — |
| `Depends(make_jwt_user_dependency(...))` | extractor: `JwtUser<U>` em `FromRequestParts` | `async fn me(user: JwtUser<UserModel>) -> …` |
| middleware Starlette | `tower::Layer` + `Service` | `RequestIdLayer` |
| `BaseSettings` + mixins por herança | struct com `#[serde(flatten)]` por fragmento + `#[derive(Settings)]` (prefixo, alias, `.env`) | `struct AppSettings { #[serde(flatten)] db: DatabaseSettings, … }` |
| extra opcional (`[auth]`) | Cargo feature com o mesmo nome | `tempest-rust-sdk = { version = "0.1", features = ["auth"] }` |
| `async def` | `async fn` sobre tokio | — |

**Casing:** os nomes seguem o Python, com a convenção de casing do Rust (RFC
430, `clippy::upper_case_acronyms`). `RequestIDMiddleware` vira
`RequestIdMiddleware`, `JWTSettings` vira `JwtSettings`, `CORSSettings` vira
`CorsSettings`. Fora o casing, o nome não muda. Tabela de equivalência dos
renomes em `parity-map.md`.

**Coleção vazia é sucesso**, como no Python: `list`, `search` e `paginate`
devolvem `Vec` vazio, nunca `NotFoundException`.

## D4 — Validação: garde (2026-12-03) — **substituída pela D10**

**Decisão:** `garde` para validar schemas.

**Por quê:** o garde valida com contexto (regra que depende de settings) e
valida campo aninhado. O atributo `#[tempest::schema]` gera o `Validate`, então trocar de lib depois
fica atrás da macro. O `validator` tem mais downloads, mas a API de contexto
é mais fraca.

**O erro de validação usa o mesmo envelope do Python**: o 422 com a lista de
campos, igual ao do FastAPI, porque o React SDK já sabe ler esse formato.

## D5 — Settings sem figment (2026-12-03)

**Decisão:** `#[derive(Settings)]` próprio sobre `serde`, com parser de
`.env` próprio.

**Por quê:** o que o `BaseAppSettings` faz e o `config`/`figment` não fazem é
semântica nossa: alias de env depreciado (`DeprecatedEnvAliasesSettingsSource`),
conflito entre alias (`reject_conflicting_env_aliases`) e
`production_violations()`, que derruba o boot com `ENV=production` e valores
de dev. Ler env para struct é pouco código. O `figment` (2024-05) e o
`dotenvy` (2023-03) não passam na regra de suporte (D9). Pelas regras de
dependência, esse é o caso de implementar em vez de depender.

## D6 — Workspace com crate de macros (2026-12-03)

**Decisão:** workspace Cargo. `crates/tempest-rust-sdk` é a fachada com as
features. `crates/tempest-rust-sdk-macros` (proc-macro) **entra na 0.1**,
junto com o primeiro derive. Não existe antes, porque pacote placeholder é
proibido.

Proc-macro precisa de crate próprio: é limitação do compilador, não escolha
de layout. Os módulos de domínio ficam como módulos do crate fachada
atrás de feature, igual ao pacote único com extras do Python. Separar em
crates (`tempest-db`, `tempest-auth`…) só se o tempo de compilação medido
pedir.

## D7 — Sem CI; gate e release locais (2026-12-03)

O repositório é pessoal, fora da org `7rc`, então **não existe GitHub
Actions**: nenhum workflow em `.github/workflows/`. O gate é `make check`
(fmt, clippy `-D warnings`, test, rustdoc `-D warnings`). A partir da
primeira feature entra o `cargo hack --each-feature`, porque feature que só
compila junto com as outras é bug que o `--all-features` esconde. Publicar é
`cargo publish` local, por target do `Makefile`.

## D8 — Documentação (2026-12-03)

- **rustdoc em inglês** em todo item público (`missing_docs = "deny"`). Com
  isso o docs.rs sai completo.
- **Site MkDocs bilíngue** (PT-BR default + EN-US) no GitHub Pages, padrão
  tiangolo, como os outros SDKs. Entra na 0.1, junto com a primeira
  superfície pública.
- Zero comentário inline explicativo. O porquê vai na doc do item.

## D9 — Regra de suporte de dependência (2026-12-03)

**Decisão:** só entra no plano a crate que tem **versão estável** (nem
pre-release, nem yanked), com **release nos últimos 12 meses**, e cujo
repositório não está arquivado. O módulo que depende de uma crate reprovada
sai do roadmap, a não ser que exista substituta aprovada ou que a
implementação própria seja pequena. A checagem é
`make audit-crates` (`scripts/audit_crates.py`), e crate nova entra na lista
`PLANNED_CRATES` antes de entrar no `Cargo.toml`.

**Auditoria de 2026-12-03:** 48 de 48 crates planejadas aprovadas.

**Crates reprovadas e o que aconteceu com quem dependia delas:**

| Crate | Motivo | Destino |
| --- | --- | --- |
| `ort` | só versão RC | `vision` e `faces` removidos |
| `web-push` | última release em 2025-02 | `webpush` removido |
| `prometheus` | última release em 2025-03 | trocada por `prometheus-client` (org prometheus) |
| `dotenvy` | última release em 2023-03 | parser `.env` próprio (D5) |
| `figment` | última release em 2024-05 | settings próprio (D5) |

**Módulos removidos por falta de crate madura ou de par em Rust:** `pdf`
(HTML → PDF), `slides` (pptx), `ui` e `ssr` (componentes Python → HTML),
`openapi` (codegen de cliente Python), `modelops` (tooling Python), a
inferência local do `genai` (HuggingFace, Coqui, diarização) e `hostbridge`
(sem caso de uso).

Removido não é proibido para sempre. Para reabrir, a crate tem que passar na
regra, e a decisão nova entra aqui.

## D10 — Validação própria, no formato do Pydantic (2026-12-05)

**Substitui a D4.** O 422 do `tempest-fastapi-sdk` lista erros com `type`,
`loc`, `msg`, `input` e `ctx` exatos do Pydantic
(`{"type":"greater_than_equal","msg":"Input should be greater than or equal to 1","ctx":{"ge":1}}`),
e o React SDK decide pelo `type`. O `garde` devolve só uma mensagem por erro,
sem `type` nem `ctx`, então teríamos de traduzir mensagem de volta para tipo.

**Decisão:** trait `Validate` próprio, que devolve `ValidationErrorItem` no
formato do Pydantic. As restrições (`ge`, `le`, `min_length`, `max_length`)
geram as mesmas mensagens, comparadas com fixtures gravadas do Pydantic.
Validador que levanta `AppException` interrompe a validação e descarta os
erros já coletados, como o Pydantic faz. O `garde` sai do plano.

## D11 — Desvios conscientes do Python (2026-12-05)

Paridade não inclui bug. Cada desvio tem teste que fixa o comportamento do
Rust e mostra o do Python.

| Onde | Python | Rust |
| --- | --- | --- |
| `build_pagination_link_header` | Codifica de novo o query que já vinha na URL: `q=a%20b` vira `q=a%2520b`, e o link `next` manda o literal `a%20b`. `+` e acento também quebram ([tempest-fastapi-sdk#943](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/943)). | Decodifica o query existente antes de recodificar: `q=a+b`. |
| `input` de erro de string | O valor cru: `q="   "` reporta `"   "`, embora o tamanho seja medido depois do strip. | O valor já sem espaço (`""`): o strip acontece na desserialização. `type`, `msg` e `ctx` são iguais. |
| `to_dict` | `exclude_unset`: campo com default que o cliente não mandou fica de fora. | Rust não sabe o que foi "mandado". Fica só o `exclude_none`. Campo de filtro deve ser `Option`, porque um default vira filtro. |
