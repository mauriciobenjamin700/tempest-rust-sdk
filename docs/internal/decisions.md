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
| classe base genérica + herança (`BaseRepository[M, R, PK]`) | **revisto na D13** para o repository: struct genérico sobre a entidade e a conexão; o repository do domínio o embute e acrescenta métodos. Vale também para `BaseService` e `BaseController` | `struct ProductRepository<'c> { base: BaseRepository<'c, product::Entity> }` |
| `filters: dict[str, Any]` com `coluna__op` | **revisto na D12**: `Filters`, o mesmo dicionário em JSON (`serde_json::Map`), validado contra as colunas de `E` | `json!({"is_active": true, "price__gte": 10})` |
| `Q` / `WhereClause` | **revisto na D12**: `Q` com `&`, `\|` e `!`; `Where` aceita `Q` ou um `sea_query::Condition` tipado | `Q::new(json!({"status": "open"})) \| Q::new(json!({"status": "pending"}))` |
| kwargs opcionais com default | struct `<Método>Options` com `Default` e os **mesmos nomes de campo** dos kwargs | `repo.list(filters, ListOptions { ascending: false, ..Default::default() })` |
| argumento posicional obrigatório | continua posicional | `repo.get_by_id(id)` |
| `AppException` com `code` e `status_code` no corpo da classe | trait `AppException` com `const CODE` e `const STATUS_CODE`, mais `#[derive(AppException)]`; o tipo apagado `AppError` carrega qualquer um via `?` | `#[app_exception(code = "CATEGORY_IN_USE", status = 409)] struct CategoryInUseException { category_id: Uuid }` |
| `raise X(...)` | `return Err(X { .. }.into())` | — |
| envelope `{"detail", "code"}` | **idêntico byte a byte**: um cliente React não distingue o backend | — |
| `BaseSchema` (Pydantic, `extra="ignore"`, `str_strip_whitespace`, `from_attributes`) | atributo `#[tempest::schema]` que deriva `Serialize`, `Deserialize`, `Validate` (D10) e `utoipa::ToSchema` a partir de **uma** declaração, e aplica o trim de string | — |
| mixin de schema (`TimestampSchemaMixin`) | struct embutido com `#[serde(flatten)]`, ou flag do atributo: `#[tempest::schema(timestamps)]` | — |
| `map_to_response` / `from_attributes` | `impl From<user::Model> for UserResponseSchema` | — |
| mixin de model (`UUIDPrimaryKeyMixin`, `TimestampMixin`, `ActiveFlagMixin`, `SoftDeleteMixin`) | atributo `#[model(name = "...")]` (o `BaseModel` inteiro), com `integer_pk`, `soft_delete` e `custom_behavior`; injeta as colunas e o `ActiveModelBehavior` que preenche os padrões e mantém o `updated_at` (D12) | `#[model(name = "ProductModel", soft_delete)]` |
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
| `web-push` | última release em 2025-02 | `webpush` removido; reaberto com VAPID e `aes128gcm` próprios (D47) |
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
| `input` de erro de string | O valor cru: `q="   "` reporta `"   "`, embora o tamanho seja medido depois do strip. | Nos schemas com `Validate` à mão (paginação, busca), o valor já sem espaço (`""`): o strip acontece na desserialização. `type`, `msg` e `ctx` são iguais. Com `#[derive(Schema)]` o `input` é o cru, como no Python. |
| inteiro de schema | Sem limite. | O tamanho do tipo Rust; fora dele, `int_parsing_size`. |
| `T \| None` / `Option<T>` sem default | Obrigatório. | Opcional, vale `None`. |
| JSON malformado no corpo | `ctx.error` do `json` do Python. | `ctx.error` do `serde_json`. Posição, `type` e formato iguais; o teste de contrato troca só o texto. |
| `to_dict` | `exclude_unset`: campo com default que o cliente não mandou fica de fora. | Rust não sabe o que foi "mandado". Fica só o `exclude_none`. Campo de filtro deve ser `Option`, porque um default vira filtro. |
| valor de filtro fora do tipo da coluna | Vai para o banco: `{"price__between": ["x", 1]}` numa coluna inteira devolve `[]` no SQLite e `ProgrammingError` (500) no PostgreSQL ([tempest-fastapi-sdk#944](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/944)). | `422 INVALID_FILTER_VALUE` antes de montar a consulta: o valor é convertido para o tipo da coluna. |
| `ilike` e afins no SQLite | `lower(col) LIKE lower(?)`: o `lower()` do SQLite só conhece ASCII, então a busca `"CAFÉ"` não acha a linha `"café"`. No PostgreSQL acha ([tempest-fastapi-sdk#945](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/945)). | O **padrão** vai para minúsculas no Rust, com Unicode: a busca `"CAFÉ"` acha `"café"`. A **coluna** continua no `lower()` do SQLite, então a linha `"CAFÉ"` ainda não é achada por `"café"`. A correção completa é registrar um `lower` Unicode na conexão; o `sqlx` só faz isso por FFI `unsafe`, que o crate proíbe. Fica junto com a #945. No PostgreSQL as linhas são as mesmas. |
| cursor inválido em `cursor_paginate` | `ValueError`, sem handler: **500** ([tempest-fastapi-sdk#946](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/946)). | `422 VALIDATION_ERROR`, mensagem `"Invalid cursor"`, `field` `cursor`. |
| `HEAD` numa rota `GET` | `405`, `Allow: GET`. | O axum serve o `HEAD` (RFC 9110); o `405` de outro método traz `Allow: GET,HEAD`. O teste de contrato fixa a troca. |
| locale de erro | O resolver lê `request.state` depois do handler, inclusive `state.user.locale`. | O resolver roda antes do handler: só vê o que um layer de fora pôs na requisição (`RequestLocale`). O usuário logado entra com o `auth` (0.2). |
| ordem dos exemplos de erro no OpenAPI | Ordem da declaração no `@raises`. | Alfabética pelo código: o `Content.examples` do `utoipa` é `BTreeMap`. Mesmo conteúdo. |
| `ErrorResponseSchema.field` no OpenAPI | `anyOf` com `"title": "Field"`. | Sem o `title`: o `AnyOf` do `utoipa` não tem o campo. |
| catálogo no `@raises` | `raises(..., catalog=, locale=)`. | `Raises<...>` é um tipo e não leva valor: exemplo traduzido sai de `error_responses` com `ErrorResponsesOptions`. |
| `/docs` | Swagger UI do FastAPI. | O mesmo HTML, byte a byte (`docs_router`). Sem `utoipa-scalar`: ele era só um template de HTML, e a paridade pede o Swagger. |
| `seq` | `template.format(n=...)`: `{{` vira `{`, outro campo levanta `KeyError`. | Troca só `{n}`; o resto do texto fica como está. |
| `PasswordUtils.hash` acima de 72 bytes | `ValueError`, 500 se o chamador não checou ([tempest-fastapi-sdk#967](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/967)). | `Err(PASSWORD_TOO_LONG)`, que vira 422. |
| `JWTUtils.encode(ttl=timedelta(0))` | `ttl or default`: zero vira o TTL padrão ([tempest-fastapi-sdk#968](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/968)). | `Some(TimeDelta::zero())` gera `exp == iat`, já expirado. |
| algoritmos de JWT | Qualquer um do `PyJWT`. | Só HMAC (`HS256/384/512`), sobre `hmac` + `sha2`. O `jsonwebtoken` com `rust_crypto` traz o `rsa` (RUSTSEC-2023-0071, sem correção); RSA/ECDSA ficam para quando houver necessidade. Desde a D41 o `rsa` 0.10 corrige a advisory e entra só na feature `webauthn`, para verificar assinatura; o JWT continua só HMAC. |
| classes de caractere da política | `str.islower/isupper/isdigit/isalnum`. | `char::is_lowercase/is_uppercase/is_numeric/is_alphanumeric`: `½` é dígito no Rust e não no Python. |
| `replacement` de `RedactionPolicy` e `redact_capability_url` | Vai para o `re.sub` como modelo: `replacement=r"\o/"` levanta `PatternError`, e `"x\\ny"` vira quebra de linha nos padrões mas fica literal nos pares `chave=valor` ([tempest-fastapi-sdk#963](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/963)). | Literal (`NoExpand`). |
| níveis de log | `CRITICAL`; não existe `TRACE`. | `WARN` do `tracing` sai `"WARNING"`; `TRACE` sai `"TRACE"`; `LogLevel::Critical` só num `LogRecord` montado à mão. |
| `set_request_id` / `clear_request_id` | `ContextVar` com token. | `with_request_id(id, futuro)`: task-local do tokio só existe em escopo, e `tokio::spawn` não herda. |
| `error` do `AccessLogMiddleware` | Nome da classe da exceção (`RuntimeError`). | `"panic"` num pânico; o nome do tipo de `S::Error` num `Err`. O teste fixa o pânico. |
| `logger_name` do `AccessLogMiddleware` | Nome do logger, que o `logging` roteia e filtra. | Valor da chave `logger`; o target do `tracing` é estático (`tempest.access`), e o `configure_logging` filtra por ele. |
| `\w`, `\s`, `\b` nos padrões de redação | Os do `re`. | Os padrões do SDK escrevem as classes do Python por extenso (`[\p{L}\p{N}_]`, `\s` + `\x1c-\x1f`, `\b` como *lookbehind*). Padrão do usuário compila no `fancy-regex`. |
| padrão que estoura o *backtracking* | Trava a thread. | O `fancy-regex` desiste e o texto inteiro vira o `replacement` (falha fechada). |
| WebSocket no `AccessLogMiddleware` | Escopo `websocket` não é logado. | Requisição com `Upgrade: websocket` não gera linha. |
| `str(ValidationError)` de settings | Cada item termina com `For further information visit https://errors.pydantic.dev/...`. | O `Display` de `SettingsError` é o mesmo texto sem essa linha. O contrato compara com a linha removida. |
| `BodySizeLimitMiddleware` com corpo em streaming acima do limite | O `receive` devolve `http.disconnect`; o handler que lê o corpo levanta `ClientDisconnect`, logado como exceção não tratada a cada requisição ([tempest-fastapi-sdk#973](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/973)). | O corpo termina em erro, a resposta do app é trocada pelo `413` e nada é logado como erro. O cliente vê o mesmo `413` (contrato). |
| `@timed` / `instrument_layer` | Decorator que envolve função ou todo método público de uma classe, com span do OpenTelemetry quando o extra `[otel]` existe. | `Timed::run` em volta de cada futuro (sem decorator de classe em Rust) e `Timed::record` para tempo medido fora; o span vem com a feature `otel` (D22), e `run` exige `E: Display` para o `exception.message`. `Timed::record` não abre span. `error` é o nome do tipo do `Err`. |
| `CORS_ORIGIN_REGEX` inválido | O `re.compile` do Starlette falha quando monta a pilha de middleware. | `CorsLayer::new` devolve `InvalidOriginRegex`; o guard de produção ignora o padrão que não compila, como o Python. |
| motor do `CORS_ORIGIN_REGEX` | `re`, no guard e no `CORSMiddleware`. | `fancy-regex`, no guard e no `CorsLayer`: look-around e backreference compilam. Um só motor para os dois, para o guard julgar o padrão que o layer usa. |
| `make_rate_limit_dependency` e `Response` próprio | O handler que devolve `Response` descarta os `RateLimit-*` da dependência. | O layer escreve os headers em toda resposta que não é envelope de erro (`AppError` ou `422`). O teste de contrato fixa a troca (`/own-response`). |
| JSON malformado em rota com `make_rate_limit_dependency` | O FastAPI responde `422` antes de resolver a dependência: a requisição não conta. | O layer roda antes do handler: conta, e o `422` sai sem `RateLimit-*`. O teste de contrato fixa a troca. |
| `window_seconds` `NaN` no rate limit | Aceito (`NaN <= 0` é falso); a janela nunca expira. | `RateLimitConfigError("window_seconds must be > 0")`. |
| `key_by_body_field` com `NaN`/`Infinity` | `json.loads` aceita; vira a chave `"nan"`. | `serde_json` recusa: sem chave. |
| `CorsLayer` e WebSocket | O `CORSMiddleware` ignora o escopo `websocket`. | O handshake com `Upgrade: websocket` passa sem header de CORS. |
| `CSRFMiddleware` com token não ASCII | `hmac.compare_digest(str, str)` levanta `TypeError` quando cookie ou header (Latin-1) tem caractere fora do ASCII: `500 Internal Server Error`. | Compara os bytes em tempo constante: `403 CSRF token mismatch.`, ou passa quando iguais. |
| `HoneypotBanMiddleware` com `%3F` no path | Monta `f"{path}?{query}"` com o path **decodificado** e separa no primeiro `?`: `/a%3F/.env` escapa do ban (servido por rota catch-all) e `/foo%3F-d+x` é banido por "query" `-d+x`. | Compara path decodificado e query crua separados. |
| `HoneypotBanMiddleware` sem IP | `get_client_ip_from_scope` devolve `"unknown"` e o ban cai nele: uma sonda bane todo cliente sem IP por 24 h. | Recusa a sonda, não consulta nem grava ban, e loga `WARN`. O `run_server` passa a entregar `ConnectInfo` (D17), então isso só acontece com `axum::serve` sem connect info. |
| `IGNORECASE` dos padrões do honeypot | `re` usa o minúsculo simples: `İ` (U+0130) casa com `i`. | `fancy-regex`/`regex` usam a dobra simples do Unicode, sem entrada para U+0130. O resto da fixture (112 alvos, com `ſ`, marca combinante e `\n` final) é igual. |
| `HoneypotBanMiddleware`: WebSocket | O escopo `websocket` não passa por ele. | Requisição com `Upgrade: websocket` passa intocada. |
| JSON de env com `NaN` / `Infinity` | `json.loads` aceita (`{"a": NaN}` vira `null` no dump). | `serde_json` segue a RFC 8259 e recusa: `SettingsError::Source` com a mensagem do `pydantic-settings`. |
| `IdempotencyMiddleware` e header repetido | A resposta (a primeira e a repetida) é remontada de um `dict`: só o último valor de cada nome fica. Login com dois `Set-Cookie` entrega um. | Headers repetidos ficam, em ordem; `Set-Cookie` segue fora da repetição. `tests/idempotency_contract.rs` fixa os dois. |
| `IdempotencyMiddleware`: corpo sem fim | Sem `Content-Length` ou mídia de stream. | Sem `Content-Length` **e** sem `size_hint` exato (o axum não põe `Content-Length` na resposta), ou mídia de stream. |
| `set_cookie` com controle em `path`/`domain` | Escreve o header; o servidor recusa depois. | `CookieError::InvalidHeaderValue`, nada escrito. |
| `.env` que não é UTF-8 | `UnicodeDecodeError`, fora do `SettingsError`. | `SettingsError::Source("error reading <path>: ...")`. |
| `default_registry`, `@permission`, `PermissionMixin` | Registry global do processo, preenchido por decorador na importação; `clear()` existe para o teste não vazar regra. | Não existem: `PermissionRegistry<U>` é um valor montado no startup e compartilhado com `Arc` (D20). |
| `@requires` | Decorador que introspecta a assinatura, acha o parâmetro do usuário e avisa (`GuardContractWarning`) quando o guard devolve `False` ou levanta fora de `AppException`. | Não portado: guard é `fn(Option<U>) -> Result<U, AppError>` encadeado com `?`; os erros que o decorador pega não compilam (D20). |
| `make_flag_guard` / `make_value_guard` | Nome do atributo (`getattr`), enum comparado por `.value`. | Função que lê o campo (`Fn(&U) -> bool` / `Fn(&U) -> Option<V>`); o tipo fecha a comparação. |
| `make_jwt_user_dependency(session_dependency=...)` | Loader recebe a sessão do request para o usuário não ficar *detached*. | Sem o parâmetro: o loader captura a conexão; o SeaORM não prende instância a sessão. |
| `make_token_dependency` com header não-ASCII | `hmac.compare_digest` levanta `TypeError`: **500**. Segredo não-ASCII dá 500 em toda requisição. | Compara bytes: `401` (ou `200` se os bytes forem iguais). O contrato pula o caso e um teste fixa o `401`. |
| `Cache-Control: no-store` do `make_token_dependency` | Só entra quando o handler devolve dados; handler que devolve um `Response` próprio sai **sem** `no-store`. | `TokenAuth` é `Layer`: marca toda resposta da rota que não é `AppError`. |
| código TOTP com dígito não ASCII | `"١٢٣٤٥٦"` passa no `str.isdigit` e o `hmac.compare_digest` levanta `TypeError`: 500. | `matching_step` devolve `Ok(None)`: só seis dígitos ASCII são código. |
| `verify_opaque_token` com hash não ASCII | `TypeError` do `hmac.compare_digest`. | `false`. |
| nome de exibição não ASCII no e-mail | Contra servidor sem `SMTPUTF8`, o `aiosmtplib` recusa (`utf8_required`) e o `send` responde `503`. | O `lettre` codifica o nome (RFC 2047) e envia. Cenário `non_ascii_display_name` do contrato. |
| endereço que não se lê | Vai ao servidor como veio; quem recusa é o servidor. | O `lettre` recusa antes: `send` responde `503 EMAIL_UNAVAILABLE`, `send_many` põe o endereço em `permanent` com `501 5.1.3 Bad recipient address syntax`. |
| nível de log do `503` de e-mail | `WARNING`. | `ERROR`: o handler loga todo `5xx` assim. Código, status e envelope iguais. |
| tipo de anexo adivinhado | `mimetypes` com a tabela embutida **e** o `/etc/mime.types` da máquina. | Só a tabela embutida do CPython 3.13 (`TYPES_MAP`): a resposta não depende da máquina. O contrato grava o Python com a tabela embutida. |
| `batch_size` / `max_concurrency` zero | `ValueError`. | `NonZeroUsize`: não compila. |
| anexo por caminho | `EmailAttachment(path=Path(...))`. | Sempre bytes; `EmailAttachment::from_path` lê o arquivo. |
| `set[str]` de settings no `model_dump` | Ordem do `set`, que depende do hash de string (sal por processo): `UPLOAD_ALLOWED_EXTENSIONS` muda de ordem entre execuções. | `BTreeSet<String>`: ordem alfabética. A fixture grava o dump do Python ordenado, a única forma determinística. |
| `JWTSettings.jwt_kwargs()` com `JWT_ALGORITHM` fora de HMAC | Monta o `JWTUtils` com qualquer algoritmo do `PyJWT`. | `jwt_options()` devolve `UnsupportedAlgorithmError`; o build aceita qualquer texto, como o Python. Segue a linha "algoritmos de JWT" acima. |
| link de e-mail que o `urlsplit` não lê (`AuthSettings`) | `https://[::1`, `https://[zz]/`, `https://[1.2.3.4]/`: o `ValueError` sai de dentro do `production_violations` e o build de produção falha só com ele (`Value error, Invalid IPv6 URL`), escondendo as outras violações; fora do guard, `production_violations()` levanta. | O hook não levanta: o template entra na lista como `e-mailed link points at a local or reserved host`, junto com as outras. `tests/settings_auth_contract.rs` fixa os 11 templates. |
| netloc não ASCII no link de e-mail | O `urlsplit` normaliza com NFKC e levanta quando surge `/?#@:` (`https://ac℀me.io/`). | Sem a checagem (seria depender de `unicode-normalization` para um caso de borda): o host é julgado como está escrito. |
| `EMAIL_ENABLED` e os links do `AuthSettings` | `getattr(self, "EMAIL_ENABLED", True) is False`. | `"email"` em `disabled_integrations()` da struct de fora (D25), que é o que o `EmailSettings` declara quando desligado. |
| `on_server_error` | `Callable[[Request, Exception], Awaitable[None]]`, como `BackgroundTask`. | `ServerErrorCallback` recebe um `ServerError` (método, path, template da rota, status, tipo, mensagem, request id) e roda num `tokio::spawn` depois da resposta; `Err` vai para o log (D23). |
| `kind` do alerta de `5xx` (`exception` e *fingerprint*) | `dotted_type_name(exc)`: `builtins.RuntimeError`, `app.errors.PaymentError`. | `"panic"`, o `code` do `AppError` ou `"HTTPException"`; a mensagem repete o `str(exc)` (`"502: Gateway down"`, `"503: Service Unavailable"`). O *fingerprint* de um mesmo defeito difere entre os SDKs. `tests/server_error_alerts.rs` fixa os três. |
| `traceback` do alerta, `frames_of`, `ALERT_TRACEBACK_MAX_FRAMES` | Até 20 frames do traceback. | Não existem: pânico não traz traceback utilizável; o alerta sai com `traceback` vazio. |
| `redact_exception` de `server_error_alert` | Troca o texto de erro de banco (`DBAPIError`) antes de ler a mensagem. | Não existe: o handler só vê `AppError` (mensagem pública) e pânico. |
| `AlertNotifier(window_seconds<0)` | `ValueError`. | `window_seconds: u64`: não compila; `0` dá `AlertConfigError` com a mensagem do Python. |
| `AlertNotifier.dispatch` fora de loop | `RuntimeError`. | `Err(TryCurrentError)` fora de um runtime tokio. |
| `make_sentry_before_send` | Genérico em `Mapping`; `tuple`, `set`, `bytes` mantêm o tipo. | Sobre `serde_json::Value`; `SentryBeforeSend::redact` faz a ida e volta por JSON de qualquer tipo `serde` (o `Event` do crate `sentry`) e devolve `Err` em vez de evento sem redação. |
| `setup_tracing` | Recebe o `app`, instrumenta no lugar e devolve o `TracerProvider`; o chamador acrescenta processor depois (`add_span_processor`). Chamado do lifespan, emite `RuntimeWarning` e o app cai na telemetria própria do FastAPI. | `setup_tracing(Router, TracingOptions) -> (Router, SdkTracerProvider)`; o provider do Rust fecha ao ser montado, então o processor extra entra antes, por `configure_provider`. O router é um valor: não existe "tarde demais", nem o aviso. |
| spans `<rota> http send` / `http receive` | A instrumentação ASGI abre um span `INTERNAL` por evento de envio (dois por resposta). | Não existem: o tower não tem eventos ASGI. A fixture conta os do Python (`asgi_event_spans`) e o contrato afirma que o Rust não os emite. |
| fim do span da requisição | Depois do último pedaço do corpo. | Quando a resposta (cabeçalho) volta do serviço interno: corpo em streaming fica fora da duração. |
| propagador da requisição | O global (`OTEL_PROPAGATORS`, padrão `tracecontext,baggage`). | Sempre o `traceparent` W3C com a regex e as recusas do propagador Python (`extract_traceparent`); `baggage` não é lido. O `TraceContextPropagator` do SDK Rust aceitaria id curto (`00-abc-...`), por isso a extração é nossa. |
| evento `exception` | `exception.stacktrace`; `exception.type` com o módulo fora dos builtins. | Sem stacktrace; o tipo é o nome curto do tipo Rust. Pânico que atravessa o `OpenTelemetryMiddleware` vira `exception.type = "panic"` e continua desenrolando. |
| `ConsoleSpanExporter` | Atributos do resource na ordem de inserção; `telemetry.sdk.language` `python`. | Em ordem de chave (o `Resource` do SDK Rust é mapa de hash); `rust`. A fixture dá o resource já em ordem de chave para comparar byte a byte. |
| `LINKEDIN_API_VERSION` com dígito não ASCII | `\d` e `int()` aceitam qualquer dígito Unicode: `２０２５０５` carrega e vai no header `LinkedIn-Version`, que só leva ASCII. | Só dígitos ASCII; o resto é `must be in YYYYMM format`. `tests/settings_integ_contract.rs` fixa os dois. |
| `MinIOSettings` | Classe filha de `StorageSettings` que emite `DeprecationWarning` ao ser composta ou instanciada, com os atributos `MINIO_*` de leitura. | `MinioSettings` é um `type` com `#[deprecated]`: aviso de compilação, sem atributos `MINIO_*` (leia `storage_*`). As variáveis `MINIO_*` continuam valendo nos dois. |
| `*_kwargs()` das integrações | `TypedDict` para espalhar no construtor; `ValueError` quando falta o modelo. | Struct com os mesmos nomes de chave (`NotRequired` é `Option` omitido no JSON); o erro é `HostedGenAiError` com a mesma mensagem. `StorageKwargs` e afins existem antes do cliente. |
| argumento da chave do `@cached` | Qualquer valor; UUID, data, `Decimal`, `bytes`, dataclass e model Pydantic viram objeto marcado (`{"__t__": "UUID", ...}`), e lista ou dict que os contém vira `{"__seq__"...}`/`{"__dict__"...}`; objeto sem codificação roda sem cache. | `CacheArgs` de `serde_json::Value`: a chave é a do Python para `str`/`int`/`float`/`bool`/`None`/`list`/`dict` (fixture `keys`); tipo rico entra como texto, e a chave é a da chamada Python com `str(valor)`. Sem receptor `self`/`cls`: os argumentos são os que o chamador passa. |
| `serializer` / `deserializer` do `@cached` | Plugáveis. | `serde`, escrevendo o `json.dumps` do Python (`ensure_ascii`, `", "`/`": "`, `float.__repr__`); valor que não decodifica como `T` é recalculado, como o `ValueError` do Python. |
| `AsyncRedisManager.disconnect`, `**client_kwargs` | `disconnect` `async` fecha o pool; `**client_kwargs` e `decode_responses` vão ao `redis-py`. | `disconnect` síncrono solta o cliente; `with_config(url, ConnectionManagerConfig)`. Leitura em bytes ou texto pelo tipo pedido. `connect` segue `async`: o cliente do `redis` faz `tokio::spawn`, que entra em pânico fora do runtime (a primeira versão síncrona quebrou os doctests assim). |
| tentativas de reconexão | As do `redis-py`: ~5 s até o comando falhar contra Redis fora do ar. | `DEFAULT_CONNECTION_RETRIES = 2`: ~3,5 s. O padrão do crate `redis` (6) segurava 16,5 s cada requisição de um store *fail open*. |
| `rediss://` | Suportado. | Recusado no `connect` (D28). |
| `repr` do `client_proxy` | `<redis client proxy redis://:senha@host>`: a senha da URL vai para quem fizer `repr`/log. | `Debug` de `AsyncRedisManager`/`RedisClient` não mostra a URL. |
| `media_type` do `RedisIdempotencyStore` | Gravado e usado na repetição (o middleware sempre grava `None`). | Gravado `null`, ignorado na leitura: o `CachedResponse` do Rust não tem o campo (D18). |
| `HTTPClient(max_attempts=0)` / `RetryPolicy(max_attempts=0)` | `AssertionError` no cliente, `ValueError` no `async_retry`. | `NonZeroU32`: não compila. |
| `ConnectTimeout` no `HTTPClient` | Não é repetido nem conta no breaker: só `ConnectError` entra no `except`. Host que engole o SYN nunca abre o circuito. | `HttpClientError::Connect`: repetido e contado, como a conexão recusada. |
| conexão derrubada sem resposta (`RemoteProtocolError`, `ReadError`, `WriteError`) | Repetida, e conta no breaker (v1.0.0, gravado na fixture). | Não repetida (o pedido pode ter chegado), mas conta no breaker como falha do host. Cenário `a_dropped_connection_is_not_retried_nor_counted`. |
| chave do breaker | `httpx.URL(base_url + url).host`: `"health"` com base que tem porta levanta `InvalidURL`; sem porta a chave vira `api.x.comhealth`. | O host da URL já montada pelo merge do `httpx`. Cenário `relative_path_without_slash_and_a_port`. |
| `stream` com `4xx` | Conta no breaker (o `request` não conta). | Não conta: só status de `retry_statuses` depois da última tentativa. Cenário `a_stream_client_error_trips_the_breaker`. |
| corpo do `HTTPClient` | `json=`, `data=`, `files=`, `content=`; o `httpx` usa o primeiro. | `RequestBody`, um tipo por vez; `data=` com `files=` é `Multipart`. |
| texto do `stream` | `charset` do `Content-Type`. | Sempre UTF-8 com substituição. |
| classe do erro de transporte | As do `httpx`. | `Connect`, `ReadTimeout`, `Transport` (o resto do `TransportError`), `Status`, `InvalidUrl`. O contrato compara a classe, não o texto. |
| `transport=` do `HTTPClient` | Parâmetro para injetar o transporte (teste). | Não existe: o contrato usa servidor HTTP falso em processo. |
| host IDN no `CircuitOpenError` | `repr` do host do `httpx` (Unicode). | O host em punycode (`xn--caf-dma.test`), como o `Url` o guarda. |
| algoritmo do `WebhookSignatureVerifier` | Qualquer nome do `hashlib`. | `WebhookAlgorithm`: SHA-1 e SHA-2. MD5, SHA-3 e BLAKE2 não fazem parse (`unsupported hashlib algorithm: ...`). |
| assinatura de webhook não ASCII | `hmac.compare_digest` levanta `TypeError`: **500**. | Compara bytes: `401`. O contrato pula o caso e afirma o `401`. |
| header extra do `WebhookSender` em outra caixa | `{**extra, **own}` é `dict` sensível à caixa: `x-webhook-event: spoofed` vai **junto** e antes do verdadeiro, e o mesmo vale para `content-type` e a assinatura. | O extra com nome de header do sender, em qualquer caixa, é descartado. Cenário `extra_headers_in_another_case_are_sent_too`. |
| header extra inválido no `WebhookSender` | O `h11` recusa no envio com `LocalProtocolError`, que é `TransportError`: a entrega é repetida `max_attempts` vezes e termina com esse erro. | Falha antes de qualquer tentativa: `attempts == 0`, `error` `InvalidHeader: ...`. |
| egress do `WebhookSender` | Nenhum: posta em qualquer endereço, e o cliente injetado pode seguir redirect. | Guard ligado por padrão (`allow_private_networks: false`), como resolvedor de DNS do cliente próprio; redirect nunca seguido. IP literal privado: `attempts == 0`. |
| texto do erro de transporte do `WebhookSender` | `f"{type(exc).__name__}: {exc}"` do `httpx`. | `ConnectError: ...` / `ReadTimeout: ...` / `TransportError: ...` com o texto do `reqwest`. O contrato compara a classe. |
| `make_flag_dependency` e JSON malformado | O FastAPI lê e decodifica o corpo antes de resolver a dependência: `POST` com `{not json` numa rota com a flag desligada responde `422`, e a rota que devia parecer ausente se revela. Com JSON válido (mesmo fora do schema), `404`. | A guarda é `Layer` (D32) e roda antes do handler: `404 FEATURE_DISABLED` sempre. `tests/flags_contract.rs` fixa a troca. |
| ordem de `FeatureFlags.all()` | A do `dict`: inserção na memória, a do `os.environ`, a do `HGETALL`. | `BTreeMap`, ordem alfabética. Mesmo conteúdo; o contrato compara como mapa. |
| `EnvFeatureFlagBackend` com nome de variável que não é UTF-8 | Entra no `all()` com *surrogate escape*. | Fica de fora do `all()` (o Rust não representa o nome como `String`). Valor que não é UTF-8 é `false` nos dois. |
| `GET /me` com `sub` que não é UUID | O loader do `make_auth_router` roda `UUID(sub)` sem `try`: token bem assinado com `sub` `"not-a-uuid"` responde **500** (`ValueError: badly formed hexadecimal UUID string`). | `401`, como o token sem usuário. `tests/auth_flows_contract.rs::a_subject_that_is_not_a_uuid_is_declined`. |
| e-mail não ASCII no cadastro (`EmailStr`) | O `email-validator` normaliza com NFC e checa o domínio por IDNA: `jose` + acento combinante vira `josé`. | Só o caminho ASCII do `email-validator`: endereço não ASCII fica como veio, sem NFC nem IDNA. Normalizar pediria `unicode-normalization` + `idna`. `schemas::input::email::a_non_ascii_address_is_not_normalized`. |
| `null` em `signup(fields)` / `admin_create_user` | `setattr(user, key, None)`: grava `NULL` explícito, mesmo com default no servidor. | A coluna fica fora do `INSERT` e vale o default do banco; sem default, as duas dão `NULL`. `tests/auth_flows_contract.rs::a_null_signup_field_is_accepted`. |
| override de `issue_token_pair` / `require_*` no `UserAuthService` | Subclasse sobrescreve `issue_token_pair` para o MFA; `require_authenticated`/`require_active`/`require_admin` repassam para `auth`. | Sem herança: o MFA entra por `AuthRouterOptions::mfa_challenge`, cujo padrão é o do próprio serviço (`is_mfa_enrolled` + `issue_mfa_token`, D36); o `amr` sempre segue. Os `require_*` não são repetidos no service (seriam wrapper pass-through); fica `require_active_user`, com o erro de conta inativa (D31). |
| TTL do índice do usuário no `RedisSessionStore` | Todo `set`/`touch` dá `EXPIRE` com o TTL da sessão escrita, mesmo menor que o atual. Sem `SESSION_SLIDING`, renovar uma sessão antiga perto do fim deixa `tempest:user:<id>` com segundos (fixture: `1` com outra sessão a `2600` s); quando o índice some, `revoke_all` e `list_sessions` não veem mais a sessão viva: o logout global deixa sessão aberta. | `EXPIRE NX` + `EXPIRE GT` (Redis 7): o TTL do índice só cresce. Chave, valor e TTL das sessões iguais. `tests/sessions_contract.rs` compara o resto do dump e fixa a troca (`python_shrinks_the_user_index_below_a_live_session`). |
| `EmailStr` do `SessionLoginSchema` | `email-validator` inteiro; o valor aceito sai com o domínio em minúsculas. | Só as quatro primeiras regras (sem `@`, nada antes, nada depois, domínio sem ponto), com o mesmo item de erro; o resto passa e o login responde `401`. O valor sai só sem espaços. Contrato `login_emails_match_the_ported_rules`. |
| store de sessão sem `touch` | `resolve` cai no `set`, com `DeprecationWarning`, e pode recriar sessão revogada. | `touch` é método obrigatório do trait `SessionStore`: não compila. |
| `expires` gigante no link do storage local | `verify_link` faz `int(expires)` sem guarda: acima de 4300 dígitos o `ValueError` do limite de conversão do CPython vira **500**. | Link inválido como qualquer outro: `403 SIGNED_URL_INVALID` (`tests/storage_deviations.rs`). |
| `offset`, `min_bytes` negativos no storage | `ValueError` (`offset must be zero or positive`, `min_bytes must not be negative`). | `u64`: a chamada não compila. Os casos continuam na fixture e o teste afirma que existem. |
| tipo de mídia do download | `mimetypes.guess_type`, que também lê o `/etc/mime.types` da máquina: `.deb` vira `application/vnd.debian.binary-package` no Linux e `None` sem o arquivo. | Só a tabela compilada (a do `mimetypes` sem arquivo do sistema, mais a do `media_types.py`): a resposta é a mesma em todo host. |
| `put_object` do storage local | Aceita `bytes` ou arquivo (`BinaryIO`) com `length`. | Só bytes (`impl Into<Bytes>`); stream vai por `write_stream`, que aplica o teto antes de gravar. |
| `204`/`304`/`416` vazios do storage | Sem `Content-Length`. | `content-length: 0`: o `Route` do axum põe o tamanho de todo corpo de tamanho exato. O contrato remove só esse cabeçalho, nesses três status. |
| arquivo do `POST` com política | O Starlette faz *spool* do arquivo (memória até 1 MiB, depois disco). | Em memória, até `max_bytes + 1` (`max_bytes` ≤ `max_upload_bytes`, 25 MiB por padrão); acima disso o form é recusado com `413` sem ler o resto. |
| região do cliente S3 sem `region` | `_get_region` faz `GET ?location` por bucket e guarda no cache. | Assina com `us-east-1` (ou o `region` configurado), sem consulta: é o que o MinIO responde. `tests/storage_s3_transport.rs::no_bucket_location_lookup_is_made`. |
| tentativas do transporte S3 | `urllib3.Retry(total=5, backoff_factor=0.2)`: respeita `Retry-After`; esgotado, `MaxRetryError`. | Mesmo número e mesmo *backoff* (0; 0,4; 0,8; 1,6; 3,2 s), sem `Retry-After`; esgotado, o `S3Error` da última resposta. `retries_ignore_retry_after_and_return_the_last_answer`. |
| `copy_object` acima de 5 GiB numa credencial | `minio` cai no `compose_object` (cópia *multipart*). | `StorageError::Invalid` depois do `HEAD`, sem cópia. `a_copy_over_five_gib_is_refused`. |
| resposta de erro do S3 que não é XML | `InvalidResponseError`. | `StorageError::Io` com a mesma mensagem. `a_non_xml_error_is_an_io_error_with_minios_message`. |
| `remove_object(..., version_id=)` / `put_object(data=<arquivo>, length=-1)` | Argumentos do mesmo método. | `remove_object_version` e `put_object_stream` (`AsyncRead`): o tipo do argumento muda o método. Os dois rodam no contrato contra o MinIO. |
| partes do *multipart* S3 | 3 *threads* em paralelo. | Em sequência; mesmas partes, mesmo `ETag` (`-3`, `-2` na fixture). |
| `BucketRoutedMinIOClient` | Subclasse com `bucket_credentials=`. | `type BucketRoutedMinioClient = AsyncMinioClient`; as rotas ficam em `MinioOptions::bucket_credentials`. |
| `presigned_get_urls` | `async`, com `asyncio.gather` limitado. | Síncrono: assinar não faz I/O. `max_concurrency=0` continua erro, com a mensagem do Python. |
| `S3Error` | Sem o status HTTP. | Campo `status` a mais. |
| `provisioning_qr` do `/auth/mfa/enroll` | Data URI SVG do `segno` quando o extra está instalado. | Sempre `null`: o QR fica com o cliente (D21). `tests/auth_mfa_contract.rs::the_qr_code_is_left_to_the_client`. |
| `POST /auth/mfa/disable` e o throttle | Checa o código com `verify_mfa_code` sem `throttle=`: quem tem o access token e a senha chuta códigos sem limite (fixture: cinco `401` seguidos e o sexto acerta, `204`). | Gasta o orçamento do `mfa_throttle` (chave `mfa:<user_id>`), como o `/verify`: depois do limite, `429 MFA_THROTTLED`. `tests/auth_mfa_contract.rs::disable_draws_on_the_mfa_budget`. |
| gasto do código de recuperação | `SELECT` da linha com `used_at IS NULL` e depois `used_at = now`: duas transações concorrentes com o mesmo código passam as duas. | `UPDATE ... WHERE id = ? AND used_at IS NULL` com `rows_affected == 1`. `tests/auth_mfa_contract.rs::a_recovery_code_is_spent_once_across_sessions`. |
| `recovery_code_model=` | Parâmetro com a classe da tabela de recuperação. | `recovery_codes: bool` nas opções: a tabela é a fixa `user_recovery_code_model` (D31). |
| `oauth_account_model=` | Parâmetro com a classe da tabela de identidades vinculadas. | `oauth_accounts: bool` em `UserAuthServiceOptions`: a tabela é a fixa `user_oauth_account_model`; sem ela os métodos de OAuth respondem `500` (D37). `tests/auth_oauth_contract.rs::social_login_needs_the_linked_identity_table`. |
| configuração do OAuth no `make_auth_router` | `RuntimeError` sem cliente, sem `oauth_account_model` ou sem coluna `name`. | `panic!` na montagem, com a mesma frase. `tests/auth_oauth_contract.rs::the_router_refuses_social_login_without_clients`. |
| `OIDCProvider(tokeninfo_url=, introspection_url=)` juntos | `ValueError` no construtor. | `OidcProvider::new` devolve `Err(OAuthClientConfigError)` com a mesma frase. `tests/auth_oauth_contract.rs::an_oidc_provider_takes_one_audience_check`. |
| claim de texto que não é string (`email`, `name`, `picture`) | O valor cru vai para o `OAuthUser` (dataclass): `"email": 42` quebra no `.strip()` do serviço (`500`), e `name` numérico chega ao banco. | O `str()` do Python: `"42"`, `"True"`; `null` é `None`. `api::oauth::tests::a_text_claim_that_is_not_a_string_is_its_python_str`. |
| `token_verifier` do `OIDCProvider` | Verifica o access token offline contra o JWKS do realm (RSA). | Não portado: só há JWT HMAC (linha "algoritmos de JWT"); a conferência vai ao `tokeninfo_url`/`introspection_url` (D37). |
| `pubKeyCredParams` do registro | Todo algoritmo que o `cryptography` instalado verifica: `-7, -8, -35, -36, -37, -257, -47` e, com `cryptography` 50, ML-DSA `-48, -49, -50`. | Só os três que o crate verifica (D41): ES256 `-7`, EdDSA `-8`, RS256 `-257`, na ordem do `fido2`. `tests/auth_webauthn_contract.rs::the_registration_options_offer_only_what_this_crate_verifies`; o contrato troca a lista do Python pela do Rust e compara o resto. |
| chave de algoritmo não verificável no registro | O `fido2` grava a credencial de qualquer `alg` e só falha no login, quando o usuário não tem mais como escolher outro autenticador. | `401 "invalid WebAuthn registration"` no `register/complete`, nada gravado. `tests/auth_webauthn_contract.rs::a_key_this_crate_cannot_verify_is_refused_at_registration`. |
| tamanho da chave RSA do autenticador | Qualquer módulo que o `cryptography` carregue. | 1024 a 16384 bits (`MIN_SIZE` do `rsa` e `RSA_MAX_BITS`): fora disso a assinatura não verifica. `auth::webauthn::cose::tests::rsa_moduli_outside_1024_to_16384_bits_are_refused`. |
| campo binário da resposta do navegador | O `fido2` aceita `int` e lista como bytes (`bytes(42)`, `bytes([1, 2])`). | Só texto base64url (ou `null` onde é opcional); o resto é a mesma recusa `401` da cerimônia. `auth::webauthn::data::tests::a_bytes_field_must_be_base64url_text`. |
| nome exibido no registro | `user.name` só com `NameMixin`; sem ele, o e-mail. | Qualquer coluna `name` de texto não vazia; Rust não tem o mixin. O contrato usa um model com `NameMixin` e coluna `name` anulável dos dois lados. |
| `make_auth_router(webauthn=...)` | Recebe um `WebAuthnService` pronto e, se o serviço não tem `webauthn_credential_model`, atribui o dele. | `AuthRouterOptions::webauthn: Option<WebAuthnServiceOptions>`: o router constrói o `WebAuthnService` sobre o próprio `UserAuthService`, e o construtor liga `webauthn_credentials` (o `revoke_user_passkeys` passa a apagar a tabela). Sem as opções com `AUTH_WEBAUTHN_ENABLED`, `panic!` com a frase do `RuntimeError`. `tests/auth_webauthn_contract.rs::the_router_refuses_passkeys_switched_on_without_options` e `revoking_passkeys_deletes_in_the_session_only_once_wired`. |
| texto das colunas JSON (auditoria, outbox, event store) | `json.dumps`: `{"name": "\u00e9"}`. | O do `serde_json` pelo SeaORM: `{"name":"é"}`. O valor é o mesmo e é ele que os dois SDKs leem; `tests/events_deviations.rs::a_json_column_holds_compact_utf8_text`. O `to_payload` de um evento sai igual ao Python byte a byte quando serializado como o Python serializa (contrato). |
| ordem das chaves do diff de `update_audited` | Itera um `set`: a ordem muda com o `PYTHONHASHSEED`. | A do snapshot anterior, depois as chaves novas. A fixture grava o diff do Python ordenado; `the_update_diff_follows_the_before_snapshot_then_the_new_keys`. |
| `DomainEvent.event_type` ausente | Cai no nome da classe. | `const EVENT_TYPE` obrigatório: renomear o tipo Rust não pode deixar órfãs as linhas já gravadas. |
| `__audit_redact__` com coluna que o model não tem | `ValueError` na primeira entrada de auditoria. | `#[model(audit_redact = [...])]` não compila. |
| `audit_model=` ausente no repositório | `RuntimeError` ao chamar `add_audited`. | A tabela é parâmetro de tipo (`add_audited::<A>`): não existe a chamada sem ela. |
| `batch_size` (relay, projeção) e `snapshot_every` zero | `ValueError`. | `NonZeroU64`: não compila. |
| `publish` / `handler` de aridade errada | `TypeError`: o do `publish` no construtor do `OutboxRelay`, o do `handler` quando a projeção chama. | `OutboxPublish` / `ProjectionHandler` tipados: não compila. |
| `expected_version` como texto (`"exists"`) ou de outro tipo | Aceita o texto; `TypeError` para o resto. | `ExpectedVersion`: só `Exact(i64)` ou `StreamStateEnum`. |
| dois tipos no mesmo `event_type` | `is already registered to OrderPlaced` (nome da classe). | O caminho do tipo Rust (`app::events::OrderPlaced`); `a_second_type_under_one_name_reports_the_rust_type_path`. |
| `current_user_id` do `make_tus_router` | Dependência do FastAPI; o dono é o `str()` do resultado, e outro tipo que não `str`/`int`/`UUID` levanta `TypeError`. | `TusCurrentUserId`: `Fn(&Parts)` que devolve `Result<Option<String>, AppError>`; o tipo errado não compila. |
| `tags`, `include_in_schema` do `make_tus_router` | Parâmetros do `APIRouter`. | Não portados: as rotas tus não entram no OpenAPI. |
| `S3TusStore(client, ...)` | *Duck typing*: qualquer cliente com `put_object`, `stream_object`, `list_objects`, `remove_object`. | `Arc<dyn TusObjectClient>`, implementado por `AsyncMinioClient` e `LocalObjectStorageClient`. |
| relógio do tus | `datetime.now(UTC)` no router e no `is_expired`. | `TusRouterOptions::clock` (padrão `Utc::now`); `purge_expired(Option<now>)`, como o `now=` do Python. |
| `204` do tus | Sem `Content-Length`. | `content-length: 0` (o axum põe); o contrato remove só esse cabeçalho quando o Python não o mandou. |
| `app_id` da mensagem publicada | `faststream-0.7.5`. | `tempest-rust-sdk-<versão>` (`queue::APP_ID`). O contrato troca só esse campo; `the_app_id_names_the_rust_sdk`. |
| `DeadLetter.kwargs["body"]` | `bytes`. | Texto quando o corpo é UTF-8; senão a lista de bytes. `a_failed_message_is_dead_lettered_as_python`. |
| `AckPolicy.MANUAL` | Existe; a recusa numa fila com dead-letter sugere `REJECT_ON_ERROR (the default) or MANUAL`. | Não portado (o handler não recebe a mensagem para confirmar); a recusa termina em `(the default).`. `the_ack_policy_checks_match_python`, `the_ack_policy_has_no_manual_member`. |
| `register` sem assinatura | `declares no @subscribe method and no channel — pass channel=...`. | `<Tipo> declares no subscription; return at least one from Consumer::subscriptions.`: o Rust tem uma forma só (`Consumer::subscriptions`). `registering_a_consumer_without_subscriptions_is_refused`. |
| `declare_topology`/`declare_retry_topology` antes do `connect` | O erro que o FastStream levantar. | `QueueError::Runtime("MessageBroker.connect() must be called before declaring.")`. `declaring_before_connect_is_a_runtime_error`. |
| `schema=` do `Publisher` / `publisher_for` | Conferido a cada `publish` (`TypeError`). | `Publisher<M>`: outro tipo não compila. |
| `health_check(timeout=)` | Espera até `timeout`. | Sem timeout: lê o estado da conexão do `lapin`. `health_follows_the_connection`. |
| `headers` que não é mapeamento em `message_key` | Ignorado. | Impossível: headers AMQP são tabela (`QueueMessage::headers` é `Map`). `the_message_key_ignores_headers_that_are_not_a_mapping_by_construction`. |
| `cron_offset` com chave IANA | `ZoneInfo(chave)`: segue o horário de verão, se a imagem tiver `tzdata`. | Recusa com a mensagem do Python (`normalize_cron_offset`); só `±HH:MM` e `CronOffsetEnum` (D44). `cron_offsets_normalize_as_python_except_time_zone_keys`. |
| cron com passo zero (`*/0`) | `ZeroDivisionError` no `pycron`, que o `SchedulerLoop` não pega: o loop morre e nenhuma tarefa agenda mais. | `CronValueError`: o agendador loga e pula a expressão; as outras seguem. `broken_expressions_are_refused_and_zero_steps_too`. |
| `TimeoutError` guardado | `exc_context` com o `CancelledError` do scope do anyio. | `exc_context: null`; tipo, argumentos e módulo iguais. `a_rabbitmq_worker_stores_retries_and_dead_letters_as_taskiq` troca só esse trecho. |
| nome de tarefa | `module:function` por padrão; registrar o mesmo nome de novo sobrescreve calado. | Obrigatório; vazio ou repetido é `TaskQueueError::Value`. `task_names_are_explicit_and_unique`. |
| parâmetros da tarefa | O TaskIQ converte `args`/`kwargs` pela anotação da função. | O corpo recebe o JSON (`TaskCall`) e converte ele mesmo. |
| `result_serializer="pickle"` | Opt-in. | Não portado: ler pickle executa código. |
| `XAUTOCLAIM` do Redis Streams | Sob o lock `autoclaim:<grupo>:<stream>`. | Sem o lock: o comando já é atômico, e o lock nem fica no Redis (a dump do Python não o mostra). |
| token do lease | `uuid1().hex`. | `uuid4` em hex: mesmo formato de 32 dígitos. `the_scheduler_lease_is_redis_pys_lock`. |
| registro do `/logs` que não cabe no `LogEntrySchema` | Sem `logger`, ou `level` que não é texto: `ValidationError` no meio do handler, **500** para a página inteira. | Pulado, como linha malformada; `total` não o conta. `tests/logs_contract.rs::lines_python_answers_500_for_are_skipped`. |
| timestamp sem fuso no `/logs` com `start`/`end` | Comparar `datetime` ingênuo com consciente levanta `TypeError`: **500**. | Lido como UTC, como o `_as_aware` já faz com o `start`/`end`. Mesmo teste. |
| linha que não é UTF-8 num arquivo de log | `UnicodeDecodeError` ao ler o arquivo: **500**. | A linha é pulada; as outras do arquivo continuam. Mesmo teste. |
| `make_logs_router(dependencies=...)` | Dependências do FastAPI (`Depends`, `Security`). | `Vec<RouteDependency>`: `Fn(&Parts)` que devolve futuro de `Result<(), AppError>`, rodadas em ordem depois do token. `tag` e `docs_locale` não portados: o router não entra no OpenAPI. |
| `make_prometheus_router(dependencies=...)` | Lista de dependências; recusa `require_x_token` com `TypeError`. | Sem o parâmetro: o gate é um `route_layer` no router devolvido (`TokenAuth` ou outro). Não existe o erro de tipo a recusar. |
| `/metrics` atrás do token | O `Cache-Control: no-store` do `make_token_dependency` se perde: o endpoint devolve o próprio `Response`. | O `TokenAuth` põe `no-store` na resposta. `tests/metrics_contract.rs::the_gated_router_answers_as_python_plus_no_store`. |
| `BusinessMetrics` com nome de outro tipo | `metrics.gauge("x")` depois de `counter("x")` devolve o `Counter` do cache (o `cast` mente), e o `.set()` levanta `AttributeError`. | `MetricError` `x is already registered as a counter, not a gauge`. `a_name_of_another_kind_is_refused_where_python_hands_back_the_wrong_metric`. |
| `DuplicateTimeseries` com vários nomes | `{...}` na ordem do `set` (sal de hash por processo). | Os nomes em ordem alfabética. |
| check registrado | Decorator `@check(*tags)`, e a função volta do `register`. | `register_check(fn, &[tags])` / `CheckRegistry::register`, sem retorno; o contexto é `Option<&dyn CheckContext>`. |
| `_declared_default` de campo com `default_factory` | Não há default a comparar. | O derive não distingue fábrica de valor: o default é o valor que o campo assume sem a variável. Nenhum segredo do SDK usa fábrica. |
| `page_size` abaixo de 1 no `list_comments` do `make_reviews_router` (e no `paginate` por baixo) | `0`: `ZeroDivisionError` no cálculo de `pages`, **500**. Negativo: o SQLite lê `LIMIT -1` como "sem limite" e devolve todas as linhas com `pages` negativo; o PostgreSQL recusa o `LIMIT` (500). Repro no relatório da D49. | Página vazia, `pages` `0` (o `page_size` volta como veio). `tests/reviews_contract.rs::page_sizes_below_one_answer_an_empty_page_where_python_breaks`. |
| `make_reviews_router(tags=, docs_locale=)` | Documentam as rotas no OpenAPI. | Não portados: as rotas ainda não entram no OpenAPI, como as do `make_session_router`. |
| `SubjectGraph.export` de `DateTime(timezone=True)` no SQLite | O SQLite devolve a data sem fuso e o `isoformat()` sai sem offset (`"2026-01-02T03:04:05.123456"`); no PostgreSQL sai com `+00:00`. | Sempre `+00:00`, como os dois no PostgreSQL. O contrato acrescenta o offset ao valor do Python; `tests/privacy_contract.rs::a_zoned_timestamp_keeps_its_offset_where_python_on_sqlite_drops_it`. |
| `value_matches` na tabela raiz | `violations()` aceita; `export`/`count` ignoram (a raiz casa só pela chave primária), mas `erase` apaga toda linha raiz cujo valor coincide, com a cascata: `erase(1, values={"email": <e-mail do usuário 2>})` apaga o usuário 2 e devolve prova zerada (reproduzido contra a 0.385.0). | `violations()` relata `<tabela.coluna>: listed in value_matches but '<raiz>' is the root, matched by its primary key only`, e `erase` pula a raiz. `a_value_match_on_the_root_never_erases_another_subject`. |
| `SubjectGraph(metadata, root=...)` | `root` por nome ou `Table`; raiz ausente é `KeyError('nope')`. | `root` por nome; `SubjectGraphError::UnknownTable("table 'nope' is not in the metadata")`; tabela repetida na lista é `Invalid`. `construction_and_lookup_errors_match_python`. |
| `SubjectObjectStorage.presign*` / `put` | `async`; `put` aceita bytes ou arquivo com `length`. | Síncronos (assinar não faz I/O); `put` só bytes (`impl Into<Bytes>`), como o `put_object` do storage local. `the_steps_on_a_local_store_match_python`. |
| `rooms`: `allowed_message_types` com `data.type` não-texto | `data.get("type") not in allowed`: uma lista ou um objeto levanta `TypeError: unhashable type`, que o `RoomSession` não pega; a conexão cai sem resposta e o lugar vai para a janela de reconexão. | `message_not_allowed`, a conexão continua. `a_non_string_type_is_not_allowed_where_python_drops_the_connection`. |
| `rooms`: `NaN`/`Infinity` num frame | O `json.loads` aceita; o `echo` devolve `NaN`, que nenhum parser JSON lê. | `bad_request` (`invalid JSON`). `nan_in_a_frame_is_refused_where_python_echoes_it` e o passo de NaN do cenário de contrato. |
| `rooms`: inteiro além de 64 bits no `data` | Repassado exato. | Repassado como float (`serde_json` sem `arbitrary_precision`). `an_integer_beyond_64_bits_is_relayed_as_a_float`. |
| `rooms`: `reconnect_grace_seconds` / `grace_seconds` | Sai como veio na política: `0` se recebeu inteiro. | Sempre float (`0.0`): o campo é `f64`. `the_grace_window_is_always_a_float_on_the_wire`. |
| `rooms`: erros de sala | Uma classe por erro (`RoomFullError`, …), todas com `code`. | Um `RoomError` com `RoomErrorKind`; `code()` é o mesmo texto. |
| `rooms`: `FRAME_HEADER` | `struct.Struct(">IB")`. | `FRAME_HEADER_SIZE` (`5`) e `encode_frame` / `read_frame`. |
| `rooms`: `serve_game_rooms_tcp` | Devolve o `asyncio.Server`. | Devolve `TcpRoomServer` (`local_addr`, `close`, aborta no `Drop`). |
| `rooms`: aviso aos outros jogadores | `asyncio.gather` de `_send_quietly`. | Envio sequencial; o erro de um peer é ignorado, como no `_send_quietly` do Python, e a ordem das mensagens por peer é a mesma. |
| `share`: id com `%2F` | `404`: o Starlette casa a rota antes de decodificar. | Servido como `a/b` (o axum decodifica o segmento). `%FF` é `400`, onde o Python lê `U+FFFD`. `an_id_with_an_encoded_slash_is_served_where_python_answers_404`. |
| `share`: prévia montada sem validar | `SharePreviewSchema.model_construct` com URL ruim é escrita na página. | O fallback é recusado em `make_share_router` (`ShareRouterError::Fallback`); a prévia do resolvedor vira `500`. `a_fallback_built_as_a_literal_with_a_bad_url_is_refused` e `a_resolver_preview_with_a_bad_url_is_a_server_error`. |
| `share`: `make_share_router(tags=, dependencies=, include_in_schema=)` | Parâmetros do `APIRouter`. | Sem os parâmetros: `route_layer` no `Router` devolvido. |
| campos do formulário de cadastro (`make_auth_pages_router`) | Lidos do `model_fields` do `signup_schema`: tipo, obrigatório e rótulo de cada campo. | O Rust não introspecta struct: `AuthPagesOptions::signup_fields` (padrão `SignupFormField::base()`, `email`/`password`/`name`) lista os campos; o mesmo HTML para o schema base. `tests/auth_pages_contract.rs`. |
| formulário `multipart/form-data` nas páginas | `request.form()` lê os dois formatos. | Só `application/x-www-form-urlencoded`; o multipart chega sem campos (o CSRF falha com `403`). `auth::page_support::tests::a_multipart_form_carries_no_field`. |
| `IntrospectionAuth`, *claim* de app em texto | `required_app in claims[app_claim]`: com texto, teste de substring; `"superadmin"` concede `"admin"`. | Texto vale como um nome só, comparado por igualdade. `tests/auth_introspection_contract.rs::deviations_from_python_are_pinned` e `introspection::tests::a_string_app_claim_is_one_name_not_a_substring`. |
| `IntrospectionAuth`, `200` sem objeto JSON | Sem `audiences` nem `required_app`, uma lista volta como *claims* (`200`); com eles, `AttributeError`: **500**. | Sempre `500`: as *claims* são um objeto. Mesmo teste. |
| `FirebaseAuth`, chaves do Google | `firebase_admin` baixa os certificados X.509 de `robot/v1/metadata/x509/securetoken@...`. | Lê o JWKS das mesmas chaves (`FIREBASE_JWKS_URL`), sem *parser* de X.509 (D48). Mesmos tokens aceitos e recusados: `tests/auth_firebase_contract.rs`. |
| `FirebaseAuth` sem projeto ou com `clock_skew_seconds` fora de `0..=60` | O construtor passa; cada `verify_id_token` levanta `ValueError`, e toda requisição responde `401 FIREBASE_TOKEN_INVALID`. | `FirebaseAuth::new` devolve `FirebaseCredentialError`. `firebase::tests::construction_refuses_what_python_refuses_per_request`. |
| `FirebaseAuth(check_revoked=True)` e o emulador | Uma chamada autenticada ao backend do Firebase por requisição; `FIREBASE_AUTH_EMULATOR_HOST` desliga a assinatura. | Não portados: `FirebaseTokenRevokedError` e `FirebaseUserDisabledError` ficam sem caminho e não existem. |
| chave VAPID inválida ou `exp` não inteiro | O `pywebpush` só descobre no primeiro envio (`ValueError` / `TypeError`). | `WebPushDispatcher::new` devolve `WebPushConfigurationError`. `a_bad_key_or_exp_fails_at_construction` em `tests/webpush_contract.rs`. |
| endpoint com IPv6 literal | Passa no `subscribe`; no envio o `aud` (`https://[::1]`) não assina e sai `WebPushConfigurationError`, que o `send_many` relança: **um** inscrito derruba o fan-out inteiro. | O `aud` leva o host entre colchetes e é assinado; o envio segue. `an_ipv6_literal_endpoint_is_signed_with_its_bracketed_origin` e o caso `/s/34`. |
| chave do navegador inutilizável (`p256dh` fora da curva, `auth` que não é base64) | `ValueError` / `binascii.Error` escapam do `send` sem tipo e abortam `send_many` / `notify_*`. | `WebPushErrorKind::Delivery` `"... (HTTP None)"` daquela inscrição; as outras seguem. `unusable_subscription_keys_are_a_delivery_error_not_a_crash` e os casos `/s/32`, `/s/33`. |
| assinatura ECDSA do JWT VAPID | Aleatória (`cryptography`). | Determinística (RFC 6979, `p256`). O contrato verifica a assinatura com a chave pública e compara o resto byte a byte. |
| `notify_all(page_size=...)` | `int`; `0` ou negativo não é checado. | `NonZeroU64`: o tipo recusa. |
| `make_web_push_router` / `make_push_router` | `service_factory` / `session_factory` do FastAPI. | Recebem `DatabaseConnection` mais o dispatcher (ou os transportes) e montam o service por requisição; as rotas não entram no OpenAPI. |
| falha do endpoint de token do Google no FCM | `google.auth.exceptions.RefreshError` escapa do `FCMTransport` (que só pega `FirebaseError`/`ValueError`), e o `asyncio.gather` do `DeviceService.notify_user` aborta **todos** os aparelhos, web inclusive. | `PushError` `"FCM delivery failed for <mask>: RefreshError"` daquele aparelho. Cenário `token_refused` em `tests/push_contract.rs`. |
| `X-FIREBASE-CLIENT` e `x-goog-api-client` | Nomeiam `firebase-admin`, `google-auth` e a versão do Python. | Nomeiam `tempest-rust-sdk/<versão>` (`gl-rust` no segundo). `assert_rust_client` no mesmo teste; o resto da requisição é igual byte a byte. |
| `FCMTransport` sem credencial configurada | Cai na credencial padrão do ambiente (ADC). | `FcmTransport::from_settings` devolve `FcmConfigError`: não há ADC aqui. `from_settings_has_no_application_default_credential`. |
| `FCMTransport.send` com a integração desligada | Levanta `IntegrationDisabledException`. | `PushError` com `PushErrorKind::Disabled` e a mesma mensagem; o `DeviceService` nem chega a chamar, porque o transporte não atende plataforma. `a_disabled_fcm_transport_serves_nothing`. |
| FCM `2xx` sem `name` no corpo | `KeyError` dentro do `firebase-admin`. | Entregue. `a_success_without_a_message_name_is_delivered`. |
| conexão recusada pelo FCM | O `urllib3` tenta de novo uma vez (`connect=1`) antes do `UnavailableError`. | `UnavailableError` sem nova tentativa de conexão: a política de retry do `HttpClient` cobre só `500`/`503`. Mesmo resultado no cenário `fcm_unreachable`. |
| `/admin/m/{slug}/{identity}` com identidade que não é UUID | `_identity_value` devolve a string, que vai para a coluna UUID: `StatementError`, **500**. | `404 record not found`: o lookup numa coluna UUID com valor que não é UUID não acha a linha. `tests/admin_contract.rs` (passo `detail_not_uuid` e `python_answers_500_for_an_identity_that_is_not_a_uuid`). |
| `tempest` sem projeto | Acha os settings por import (`src.core.settings`) e o model por caminho pontuado; `--settings`, `--model`, `--import`. | O binário do serviço registra os tipos no builder `Tempest` (`settings::<S>()`, `users::<U>()`, `command`); as opções de caminho não existem. No binário global, `check-config` avisa `NO_SETTINGS_HINT`, `doctor` diz `NO_SETTINGS_DETAIL` e `user` sai `2` com `NO_USER_ENTITY`. `tests/cli_contract.rs` fixa os três textos. |
| `tempest doctor` | Primeira linha `python` (versão e caminho do interpretador); `sdk` é `tempest-fastapi-sdk X`. | Sem a linha `python`; `sdk` é `tempest-rust-sdk X`. Sonda de feature desligada vira `skip`. O detalhe de `fail` é o erro do driver Rust. `doctor_drops_the_interpreter_line_and_names_the_crate`. |
| erro de uso (valor inválido, faixa) | Painel Rich do Typer, ajuda no stdout e `Error: ...` no stderr, saída `2`. | Erro do `clap` no stderr, saída `2`. O `--fail-level` desconhecido repete a última linha do Python. `secrets_reject_out_of_range_values_before_running`. |
| `refresh_tokens` em `tempest user` | Acha `src.db.models:UserRefreshTokenModel`; se não houver, segue sem revogar. | `UserCommandOptions::refresh_tokens` diz se a tabela existe; sem ela, `deactivate` avisa `NO_REFRESH_TOKENS_NOTE` no stderr. `user_needs_a_registered_entity_and_says_when_no_session_was_revoked`. |
| healthcheck do `api` no compose | `python -c "urllib.request.urlopen(...)"`: a imagem `python:3.13-slim` não tem curl. | `curl -fsS http://127.0.0.1:<porta>/health/readiness`: a imagem de runtime do Dockerfile gerado instala o curl. O comentário do `.env.example` cita a feature `postgres` em vez do `asyncpg`. `compose_renders_as_python_but_the_healthcheck`. |
| `tempest new` / `generate` | Projeto FastAPI (`pyproject.toml`, `src/`, Alembic). | Projeto Cargo com axum e o SDK, mesma árvore de camadas (D45); `generate --src` e `--standard` não existem. Fixado por snapshot (`tests/cli_scaffold.rs`). |
| `ServerSentEvent` com quebra de linha em `event`, `id` ou `comment` | Vai para o fio: `event="a\ndata: x"` injeta uma linha `data:`; `id="1\r\nevent: x"` injeta um campo. | O comentário vira uma linha `: ` por linha; CR e LF saem de `event` e `id`. `tests/sse_contract.rs` (`a_line_break_cannot_inject_a_field`) fixa os dois. |
| `EventStream.close()` com a fila `block` cheia | `await queue.put(None)` espera vaga: com o cliente parado, o `close` nunca volta, embora a docstring diga que o sentinela sempre entra. | O sentinela sempre entra. Teste `close_gets_in_even_when_a_blocking_queue_is_full`. |
| `sse_response` com header em minúsculas | `{**headers, **_SSE_HEADERS}` é `dict` sensível a caixa: `cache-control` do chamador sai junto com o `Cache-Control: no-cache`. | `HeaderMap` não diferencia caixa: só o `no-cache`. O contrato (`/lowercase`) tira o header a mais do Python. |
| `NaN` no envelope do `SSEBroker` | `json.loads` aceita; o frame sai `data: NaN`. | `serde_json` recusa: `SseDispatchError::InvalidJson`, mensagem pulada. |
| prazo do `heartbeat` WebSocket | `time.monotonic()` quando o `sleep` acorda: com `timeout` múltiplo do intervalo (30 / 60), o atraso do timer fecha o cliente mudo na 2ª batida; num relógio exato, na 3ª. | Silêncio medido no instante agendado da batida: sempre a 3ª, como a fixture de relógio controlado. |
| export do admin: coluna `Numeric` | `Decimal`: o CSV escreve o `str()` (`12.50`), o JSON escreve texto (`"12.50"`), e um negativo ganha o `'` do `_csv_cell` (`'-7.25`), virando texto na planilha. | O admin lê `Numeric` como `f64` (o crate não tem `rust_decimal`): `12.5` e `-7.25`, número nos dois formatos. `tests/admin_contract.rs` (`export_prices_*`) fixa os dois lados. |
| `make_admin_router(export_max_rows=0)` | Aceito; toda exportação responde `500` (`ZeroDivisionError` no `paginate`). | `AdminRouterError` na construção (`export_max_rows must be >= 1`). |
| `Inline(model, fk_field)` com coluna inexistente | Aceito na configuração; o detalhe do pai falha no request (`UnknownFilterKeyException`). | `AdminInline::new` devolve `AdminConfigError` (D74). `tests/admin_contract.rs::an_inline_on_a_missing_column_is_refused`. |

Defeito que os dois SDKs **compartilham**, porque geram o mesmo SQL: o
cursor por coluna anulável perde as linhas com `NULL`
([tempest-fastapi-sdk#947](https://github.com/mauriciobenjamin700/tempest-fastapi-sdk/issues/947)).
O teste de contrato fixa o comportamento atual (`cursor` por `price`); a
correção sai nos dois juntos, porque o cursor passa de um para o outro.

O defeito do CSV do export do admin (`Fee;=1+1` virava a célula `=1+1` no
Excel com `;` como separador de lista) foi corrigido nos dois na base
v1.0.0 (D73): o `_csv_cell` também neutraliza o gatilho depois de `;`, `\r`
ou `\n`, e `Fee;=1+1` sai `Fee;'=1+1`.

## D12 — Filtros são o dicionário JSON do Python (2026-12-05)

**Decisão:** o `filters` do repository é `Filters = serde_json::Map<String,
Value>`, com as chaves e os erros do Python. O caminho tipado é o
`sea_query::Condition` do próprio SeaORM, aceito no `Where` como o Python
aceita um `ColumnElement`. Revê as linhas de `Filters<E>` e `Q` da D3.

**Por quê:** o filtro chega da query string (`get_conditions()` já devolve o
mapa JSON), e o Python valida a chave contra o model em tempo de execução. Um
`Filters<E>` tipado duplicaria o que `Column::eq/gte/is_in` do SeaORM já
fazem, e o caminho textual teria de existir de qualquer forma. Com o mapa, o
teste de contrato roda **os mesmos dicionários** nos dois lados
(`tests/fixtures/db.json`).

**Consequências:**

- O valor JSON é convertido pelo tipo da coluna (`ColumnType`): UUID, data,
  timestamp, número. O que não converte é `INVALID_FILTER_VALUE` (D11).
- `AAAA-MM-DD` numa coluna de data ou timestamp é o `date` do Python: o dia
  inteiro. O Python decide pelo tipo do valor; o JSON não tem tipo de data.
- A chave só casa com o nome do campo em `snake_case`. O `FromStr` do
  SeaORM aceita também `camelCase`; o Python não.
- `DroppedFilterWarning` vira `tracing::warn!` com a mesma mensagem.
- O `AppError` é o erro do crate inteiro, então o lint
  `clippy::result_large_err` fica desligado no workspace em vez de
  encaixotar cada `Result`.
- `#[model]` exige `name`: o nome da classe Python vai nas mensagens
  (`"ProductModel not found"`) e não se deduz do `Model` do SeaORM.

## D13 — `BaseRepository`, `BaseService` e `BaseController` são structs genéricos, não traits (2026-12-05)

**Decisão:** `BaseRepository<'c, E, C = DatabaseConnection>` é um struct
genérico sobre a entidade (`E: TempestModel`) e a conexão (pool ou
`DatabaseTransaction`). Revê a linha de herança da D3 para o repository.

**Por quê:** o Python instancia `BaseRepository(session, model=...)` direto
na maioria dos serviços; a subclasse só acrescenta consultas. Um trait com
métodos *provided* obrigaria todo repository a declarar tipos associados e
um acessor de conexão para não ganhar nada. O struct genérico cobre o uso
direto, e o repository de domínio embute o base e acrescenta métodos.

**Consequências:**

- Os kwargs do construtor viram `RepositoryOptions`; `with_options` recusa
  coluna inexistente com `RepositoryConfigError`, a mensagem do `ValueError`
  do Python.
- A exceção configurável é uma fábrica `fn(String) -> AppError`, o
  `cls(message=...)` do Python.
- `commit`, `flush`, `rollback` e `autocommit` não existem: no pool cada
  escrita já é confirmada, e numa `DatabaseTransaction` quem confirma é o
  dono da transação. `transaction()` e `savepoint()` devolvem a
  `DatabaseTransaction`; um repository novo sobre ela grava dentro do bloco.
- `add_all` roda numa transação própria: tudo ou nada, como o commit único
  do Python.
- Erro do banco que não é violação de restrição vira `AppError` 500 via
  `From<DbErr>`, com a causa no log e fora da resposta.
- `with_` (relacionamentos) fica para quando as relações forem portadas.
- `BaseService<'c, E, R, C>` e `BaseController<'c, E, R, C>` seguem o mesmo
  desenho: o Python também os instancia direto e só subclassifica para
  acrescentar. `R: From<E::Model>` é o `map_to_response`. O controller é
  repasse puro, como no Python: é a fronteira que o router recebe por
  injeção, a exceção que a regra "sem wrapper pass-through" já prevê.

## D14 — Settings: fragmentos compostos por `#[settings(flatten)]` (2026-12-05)

**Decisão:** cada mixin do Python (`EnvironmentSettings`, `ServerSettings`,
`DatabaseSettings`, `CORSSettings`, `LogSettings`) é um struct que deriva
`Settings`. O serviço declara **um** struct próprio com os fragmentos em
campos `#[settings(flatten)]` e os seus campos. O derive gera o trait
`BaseAppSettings` inteiro; não há `#[serde(flatten)]`, porque quem lê o
ambiente é o derive (D5), não o serde.

**Por quê:** a herança múltipla do Python vira composição, como a D3 já
prevê. O derive recebe do fragmento a lista de variáveis, as renomeadas e as
regras de produção, então o build monta as fontes uma vez para o struct
inteiro, como o `pydantic-settings` faz para a classe composta.

**Consequências:**

- O nome da variável é o nome do campo em maiúsculas (`server_port` →
  `SERVER_PORT`), o mesmo nome que o Python usa como campo. Sem prefixo e
  com caixa, porque o `BaseAppSettings` fixa `case_sensitive=True`.
  `env_prefix`, `env_nested_delimiter`, `case_sensitive=False` e o diretório
  de secrets não são portados: nenhum mixin do SDK usa.
- A ordem dos campos é a de declaração. O Python coleta na ordem inversa das
  bases; o teste de contrato declara os fragmentos assim para comparar a
  ordem dos erros.
- O `production_violations` cooperativo (`super()` e depois `append`) é uma
  função `fn(&Self, Vec<String>) -> Vec<String>` declarada no atributo:
  recebe a lista dos fragmentos e pode acrescentar ou filtrar.
- O guard de `EnvironmentSettings` olha o struct de cima, porque um
  fragmento não enxerga os irmãos (no Python, `self` é a classe composta). O
  campo marcado `#[settings(environment)]` liga o guard e a regra de
  `ENV=test` sem `.env`. **Revisto na D24:** o guard roda na posição do
  `EnvironmentSettings` na cadeia de validadores de modelo, não no fim.
- As fontes são injetáveis (`SettingsSources`): no Rust 2024
  `std::env::set_var` é `unsafe` e o crate proíbe `unsafe`, então teste
  nenhum mexe no ambiente do processo. `load()` lê o processo e `./.env`.
- O `DeprecationWarning` do Python vira `tracing::warn!` e o texto volta em
  `load_with_warnings`, mesmo quando a validação falha depois.
- O conversor de variável renomeada é `fn(&DeprecatedEnv) -> Option<String>`.
  Não há o caminho `Failed to convert ...` do Python: a função não levanta
  exceção.
- `int` do Python vira `i64` (`SERVER_PORT` não é `u16`), para que um valor
  fora da faixa responda o `less_than_equal` do Python e não
  `int_parsing_size`. `Literal` vira enum (`AppEnvironment`, `PublicScheme`,
  `DocsLocale`); o `""` de `SERVER_PUBLIC_SCHEME` é
  `PublicScheme::Connection`.
- Feature `settings`, embora no Python o módulo seja base. O
  `CORS_ORIGIN_REGEX` da regra de produção compila no `fancy-regex`, o mesmo
  motor do `CorsLayer`. A primeira versão usava o crate `regex`, sem
  look-around: `(?=https)https://.*` com credenciais passava no guard e o
  layer depois ecoava qualquer origem com credenciais.
- Os `*_kwargs()` do Python viram conversões para as opções do Rust quando o
  alvo existe: `DatabaseSettings::database_options()` (feature `db`). O
  `logging_kwargs()` chega com o `core` de logging.

## D15 — Bearer token: extractor com a configuração numa `Extension` (2026-12-05)

**Decisão:** `make_bearer_token_dependency` vira o extractor `BearerToken`
(`FromRequestParts`), e `make_mfa_required_dependency` vira `MfaToken`. Os
kwargs viram `BearerTokenOptions` / `MfaRequiredOptions` (D3: mesmos nomes de
campo), e a configuração completa (`Arc<JwtUtils>` + opções) é
`BearerTokenAuth` / `MfaRequiredAuth`, que o extractor lê das extensões da
requisição. O router a põe com `.layer(Extension(auth))`; a rota que aceita
outro tipo de token troca com `.route_layer(Extension(outra))`, porque a
camada de dentro insere por último. `soft=True` é `Option<BearerToken>`
(`OptionalFromRequestParts` do axum 0.8).

**Por quê:** no FastAPI cada rota chama a fábrica com as suas opções, e a
mesma app tem rotas de access, de refresh, de ticket de SSE (`stream` +
`query_param`) e de MFA. As alternativas medidas no desenho:

- `State` + `FromRef`: verificado em tempo de compilação, mas o estado tem
  **uma** configuração por tipo; rota com outro `accepted_typ` exigiria um
  tipo marcador por variante ou um estado por sub-router.
- Genérico sobre um marcador (`BearerToken<RefreshOnly>`): fecha o tipo, mas
  cada variante vira um `impl` de trait que o consumidor escreve à mão, o
  oposto de passar opções.
- `Extension`: uma configuração por camada, sobrescrita por rota, e o mesmo
  papel do `tokens: Callable[[Request], JWTUtils]` do Python (helper montado
  no `create_app`, lido por requisição). O custo é o erro de montagem virar
  runtime: sem a extensão, o extractor responde `500` e loga com
  `tracing::error!`. O teste de contrato fixa esse `500`.

**Consequências:**

- `bearer_scheme` não é portado: o header é lido como o `HTTPBearer
  (auto_error=False)` lê (esquema até o primeiro espaço, sem diferença de
  caixa, credencial com strip, Latin-1), sem objeto de esquema.
- O cookie segue o `cookie_parser` do Starlette (todos os headers `Cookie`,
  último par vence, `_unquote` do `http.cookies`); a query, o
  `query_params.get` (último valor vence).
- `BearerTokenAuth::verify` / `verify_soft` e `MfaRequiredAuth::verify` são
  públicos, para um extractor de usuário (`JwtUser<U>`, D3) reaproveitar a
  leitura sem repetir a regra.
- Sem desvio de contrato HTTP: as 72 requisições da fixture dão o mesmo
  status, `content-type`, `www-authenticate` (ausente nos dois) e corpo.

## D16 — Controller por requisição: `FromConnection` + `Inject<T>` (2026-12-05)

**Decisão:** o repository guarda a conexão emprestada (`BaseRepository::new`)
**ou** própria (`BaseRepository::owned`). `FromConnection` diz como montar um
tipo a partir da `DatabaseConnection`; `Inject<T>` é o extractor que o faz
por requisição, lendo a conexão do estado do router por `FromRef`. `Db` é o
extractor da conexão crua (o `session_dependency` do Python).

**Por quê:** a regra de camadas diz que a rota recebe o controller por
injeção e nunca o constrói. Com a conexão só emprestada (`&'c C`), um
extractor não consegue devolver o controller: ele empresta de algo que morre
no extractor. A `DatabaseConnection` do SeaORM é um handle do pool (clone
barato), então possuir é o caminho direto. Alternativas medidas:

- Handler recebe `Db` e monta o controller: funciona, mas é a rota
  construindo a cadeia, o que a regra proíbe.
- `State` com o controller pronto: um controller por app, sem estado por
  requisição (usuário, locale) quando ele chegar.
- Trait própria por controller com `FromRequestParts`: a regra de órfão
  impede um `impl` genérico do crate para o tipo do consumidor; o `Inject<T>`
  é o embrulho que contorna isso com um `impl` só.

**Consequências:** `BaseRepository::connection()` devolve `&C` preso a
`&self`, não mais `&'c C`. Não há sessão por requisição para fechar: cada
consulta pega uma conexão do pool e devolve. Nada é commitado
automaticamente, como no Python; escrita atômica usa
`BaseRepository::transaction`.

## D17 — Guardas HTTP: token CSRF como parte da resposta; `run_server` entrega o peer e para no `SIGTERM` (2026-12-05)

**Decisão:** `make_csrf_token_dependency` vira o extractor `CsrfToken`, que
implementa também `IntoResponseParts`: o handler o devolve na tupla da
resposta e é isso que escreve o `Set-Cookie` quando o token foi gerado. As
opções (`CsrfTokenOptions`) vêm de uma `Extension`, como na D15, mas **sem a
extensão valem os padrões** em vez de `500`: diferente do `BearerTokenAuth`,
não falta nada para montar o padrão.

**Por quê:** o FastAPI injeta um `Response` que a dependência altera; o axum
não tem esse objeto compartilhado. As alternativas eram um layer que
inspeciona a resposta (acopla dois tipos e esconde o efeito) ou devolver só o
`Set-Cookie` para o handler montar. Devolver o próprio extractor deixa o
efeito visível no tipo de retorno.

**`run_server`:** passa a servir com `into_make_service_with_connect_info` e a
parar também no `SIGTERM` (Unix), como o uvicorn. Sem o peer,
`get_client_ip_from_scope` devolvia `"unknown"` para todo mundo, e o honeypot
baniria todos os clientes de uma vez; sem o `SIGTERM`, o processo morria no
meio das requisições, o problema que o `GracefulShutdownMiddleware` existe
para evitar.

**Consequências:**

- O padrão do honeypot é texto na sintaxe do `re` (`DEFAULT_HONEYPOT_PATTERNS`
  é a fonte do Python com `(?i)`), traduzido para o `fancy-regex` (`\b`,
  `\B`, `\w`, `\W`, `\s`, `$`, `\Z` com o significado do Python). A API
  pública não expõe tipo do `fancy-regex`.
- `BanStore` é trait com `async fn` (RPITIT + `Send`); o middleware é
  genérico sobre o store. `RedisBanStore` fica para o `cache`.
- `MemoryBanStore` usa o relógio do tokio (`tokio::time::Instant`), então o
  teste congela o tempo com `start_paused` em vez de uma API de relógio.
- O `api` ganha `getrandom` (já aprovado, era do `auth`) e `tokio/sync`.

## D18 — Idempotência: store como trait de objeto, layer com a configuração (2026-12-05)

**Decisão:** `IdempotencyStore` é um trait *dyn-compatible* (`get`/`set`
devolvem `StoreFuture`, um `Pin<Box<dyn Future>>`), e o
`IdempotencyMiddleware::new(Arc<dyn IdempotencyStore>, IdempotencyOptions)`
segue o `store=` do Python. O `MemoryIdempotencyStore` mede o TTL no relógio
do tokio (`tokio::time::Instant`), então o teste pausa e avança o tempo sem
API de relógio. Os erros do store são `AppError`. `SignedPath` segue a D15:
extractor + `Extension(SignedPathAuth)`.

**Por quê:** genérico sobre o store (`IdempotencyMiddleware<S>`) vazaria o
tipo para cada `Router`; o custo do `Box` é uma alocação por requisição com
chave, ao lado de um hash SHA-256 do corpo. A feature `api` passa a ligar
`hmac` e `sha2`, já no lockfile pelo `auth`, porque URL assinada e
idempotência são base no Python (stdlib).

## D19 — Rate limit por rota é `tower::Layer`, não extractor (2026-12-05)

**Decisão:** `make_rate_limit_dependency` devolve `RateLimitDependency`, um
`tower::Layer` pendurado com `.route_layer(...)`. As funções de chave são
`RateLimitKeyFn` (`Fn(&Parts) -> String`, a dos `key_by_*` e do middleware) e
`RateLimitKeyFunc` (`Head` ou `Body`, várias chaves). Os backends plugáveis
(`RateLimitStore`, `ThrottleBackend`) devolvem `BoxFuture`, para viverem em
`Arc<dyn ...>`, e o tempo vem de um `Clock` injetável.

**Por quê:** a dependência do Python escreve `RateLimit-Limit` /
`RateLimit-Remaining` na resposta aceita pelo `Response` que o FastAPI injeta.
Um extractor (D3) roda antes do handler e não toca a resposta. O layer vê os
dois lados, lê o template da rota no `MatchedPath` (o `path_format` do
Python) e só bufferiza o corpo quando uma chave `Body` pede.

**Consequências:**

- A requisição é contada antes do handler; o FastAPI resolve o corpo antes
  da dependência. Os dois desvios estão na D11.
- Função de chave `async` não existe: a fábrica `store` por requisição
  também não, porque o router é montado com o store já pronto.
- `policy=`/`quota_store=` e o `RedisRateLimitStore` ficam para a fatia de
  `quota.py` e para quando houver Redis no gate.

## D20 — Autorização: loader genérico, registry por valor, sem `@requires` (2026-12-05)

**Decisão:** `make_jwt_user_dependency` vira o extractor `JwtUser<U>`, com a
configuração `JwtUserAuth<U>` numa `Extension` (D15) e um **loader genérico**
`Fn(serde_json::Value) -> Future<Output = Result<Option<U>, AppError>>` no
lugar de um model de usuário. `make_role_dependency` /
`make_permission_dependency` viram `RoleToken` / `PermissionToken`;
`make_permission_checker` vira `PermissionChecker<U>` + o extractor
`Permitted<U>`, com `get_user` / `get_object` como closures sobre `&mut Parts`
(`UserGetter`, `ObjectGetter`). `make_token_dependency` vira `TokenAuth`, um
`Layer`. O que a autorização lê do usuário (`is_active`, `is_admin`,
`permissions`) é o trait `AuthUser`.

**Por quê:**

- O crate ainda não tem `BaseUserModel`, e prender o extractor a um model
  obrigaria todo serviço a usar o nosso. O loader é o mesmo ponto de extensão
  do Python (`user_loader`), e `Ok(None)` recusa como lá.
- O registry global do Python é estado mutável do processo preenchido por
  decorador na importação. Em Rust, um `static` genérico sobre `U` não existe,
  e um mapa por `TypeId` atrás de `Mutex` traria o vazamento de regra entre
  testes que o `clear()` do Python remenda. Um valor em `Arc` é explícito.
- O `@requires` existe para pegar, por introspecção, guard com aridade
  errada, guard `async` em função síncrona, guard que devolve `False` e erro
  fora de `AppException`. Com guard tipado `Fn(Option<U>) -> Result<U,
  AppError>`, nenhum desses compila; o que sobra é encadear com `?`.
- O objeto de `has_perm` é `&(dyn Any + Send + Sync)`: cada regra conhece o
  seu tipo e faz `downcast_ref`, como a regra Python lê o objeto que espera.
- `make_token_dependency` escreve `Cache-Control` na resposta; no axum só um
  middleware alcança a resposta, por isso `Layer` e não extractor.

**Consequências:** sessão, Redis, WebAuthn e Firebase (o resto de `auth`)
ficam fora desta fatia. Um `PermissionChecker<U>` por rota: dois na mesma rota
com o mesmo `U` disputam a mesma `Extension`; para isso, chame
`PermissionChecker::check` no handler.

## D21 — MFA e e-mail: features com o nome do extra, SMTP à mão sobre o `lettre` (2026-12-05)

**Decisão:**

- Features `mfa` e `email`, com o nome dos extras `[mfa]` e `[email]` do
  Python. `mfa` liga `auth` e traz só o `sha1`; o TOTP mora em
  `auth::TotpHelper`. Os tokens opacos vêm com `auth`, como no Python vêm
  sem extra.
- TOTP implementado sobre `hmac` + `sha1`, sem o `totp-rs`: o valor é uma
  função HOTP de vinte linhas, e o que precisa ser igual ao `pyotp` (o
  `b32decode` com padding, a URI com o `quote` do Python, a janela, a ordem
  da busca) é exatamente o que o `totp-rs` faz diferente.
- QR code fora. O `qrcode` 0.15 só bate com o `segno` na versão 2; nas
  versões 6 e 9, que uma URI real usa, difere em ~148 módulos mesmo com a
  máscara forçada. Sem matriz igual não há contrato, e o cliente já tem
  biblioteca de QR.
- `EmailUtils` sobre o `lettre` só para montar o MIME e falar os comandos
  (`AsyncSmtpConnection`): a transação (`MAIL`, `RCPT`, `DATA`, `RSET` depois
  de recusa, destinatários parciais, uma conexão por lote, `QUIT` depois de
  login falho no lote) é escrita à mão para seguir o `aiosmtplib`. O
  `AsyncSmtpTransport` do `lettre` derruba a mensagem inteira na primeira
  recusa e não diz qual destinatário falhou, o que o `BulkEmailReport`
  precisa.
- O contrato roda os dois lados contra o mesmo servidor SMTP falso em
  processo (reescrito em Rust nos testes) e compara o resultado, a conversa
  de cada conexão e cada mensagem recebida, decodificada pelo `mail-parser`
  0.11 (dev-dependency; a 1.x pede rustc 1.98) e reduzida ao que um cliente
  de e-mail mostra. Fica de fora, nos dois lados, o que não é determinístico
  ou é escolha do transporte: `Date`, `Message-ID`, `MIME-Version`,
  boundary, transfer encoding, CRLF × LF, nome do `EHLO` e parâmetros do
  `MAIL FROM`. Nada de rede externa.
- `EmailSettings::email_utils()` no lugar do `email_kwargs()`: o Rust não tem
  `**kwargs`, e o mapeamento `SMTP_USE_SSL` → `use_tls`, `SMTP_USE_TLS` →
  `use_starttls` fica num lugar só.
- `auth/email_delivery.py` e `auth/token_delivery.py` ficam para quando o
  router de auth existir: dependem dele e dos cookies.

**Consequências:** dependências novas `sha1` e `lettre` (opcionais) e
`mail-parser` (dev). `lettre` sem default features: `builder`,
`smtp-transport`, `tokio1-rustls-tls`.

## D22 — OpenTelemetry pelo `Context` do próprio OpenTelemetry, sem a ponte do `tracing` (2026-12-05)

**Decisão:** a feature `otel` (que liga `api`) usa `opentelemetry` 0.33,
`opentelemetry_sdk` e `opentelemetry-otlp` (gRPC/`tonic`, TLS por `rustls`
+ `ring` com as raízes do sistema). O span ativo vive no `Context` do
OpenTelemetry, que `FutureExt::with_context` liga enquanto o futuro roda: o
papel das `contextvars` do Python. O `JsonFormatter` lê o `trace_id` /
`span_id` dali, e o `Timed::run` abre o span filho do `Context` atual. O span
de requisição é o `OpenTelemetryMiddleware`, que porta os atributos do
`FastAPIInstrumentor` no modo padrão (convenções HTTP antigas) e usa o mesmo
escopo, `opentelemetry.instrumentation.fastapi`.

**Por quê:**

- O `tracing-opentelemetry` faz cada span do `tracing` virar span do
  OpenTelemetry, mas o nome de span do `tracing` é estático (o nome dinâmico
  vai num campo `otel.name`), e o id do span só existe nas extensões do
  registry: o `JsonFormatterLayer` teria de exigir `LookupSpan` e, dentro do
  `on_event`, o dispatcher atual não pode ser consultado de novo. O `Context`
  do OpenTelemetry é um thread-local legível de qualquer ponto, como a
  `contextvar` que o Python lê.
- A instrumentação de axum disponível em crate grava outros atributos (as
  convenções novas) e outro nome de escopo; a paridade é com o que o
  `FastAPIInstrumentor` grava, então o middleware é nosso. A extração do
  `traceparent` também, porque o `TraceContextPropagator` do Rust aceita id
  mais curto que 32 hex.
- O `ConsoleSpanExporter` é nosso (~400 linhas com o JSON indentado do
  Python): o `opentelemetry-stdout` imprime outro formato e seria uma crate
  só para depuração.
- OTLP/gRPC é protocolo de verdade (`tonic`, `prost`): depender é o certo.
  Custo medido: a árvore de dependências normais com `--features otel` tem
  178 crates, contra 107 com `--features api`
  (`cargo tree -p tempest-rust-sdk --features <f> -e normal --prefix none | sort -u | wc -l`).
  Nenhuma das três crates tem teto de versão além do semver; MSRV do `tonic`
  é 1.88, a do workspace.

**Consequências:**

- `setup_tracing` devolve o router embrulhado e o provider (D11). Um provider
  por processo, guardado num `Mutex`: a segunda chamada reaproveita.
- `run_server` passa a pôr `ServerAddress` (o `scope["server"]` do ASGI) em
  cada requisição; sem ele, `http.host`/`net.host.port` são `0.0.0.0:80`,
  o padrão do Python.
- `Timed::run` exige `E: Display` em qualquer build, para a feature não
  mudar a assinatura.
- O exportador OTLP precisa de runtime Tokio; o lote só sai inteiro com
  `provider.shutdown()`.
- Fora: instrumentação do SeaORM (o Python instrumenta o SQLAlchemy) e de
  cliente HTTP (o crate não tem). O `tracing-opentelemetry` segue em
  `PLANNED_CRATES`, sem uso.

## D23 — Alertas e Sentry: canais sobre traits, `on_server_error` no handler, sem o crate `sentry` (2026-12-05)

**Decisão:** o pacote `alerts` vira o módulo `alerts`, sempre compilado
(como `throttle` e `authz`), com a parte que lê uma requisição atrás da
feature `api`. `AdminMailer` e `AlertChannel` são traits de objeto
(`Arc<dyn _>`, métodos devolvendo `BoxFuture`), e `AlertRecipientsProvider`
é um `Arc<dyn Fn() -> BoxFuture<Result<Vec<String>, BoxError>>>`, o
`Callable` do Python. O `AlertNotifier` conta no `ThrottleBackend` que o
crate já tem. O `register_exception_handlers` ganha o
`on_server_error`, que recebe um `ServerError` com o que sobrevive à
requisição. `make_sentry_before_send` vive no `core` e trabalha sobre
`serde_json::Value`, **sem depender do crate `sentry`**.

**Por quê:**

- O canal de e-mail do Python só conhece o protocolo `AdminMailer`; o SMTP é
  do `EmailUtils`, que é outra fatia. Com o trait, o canal e o notifier
  entram inteiros agora, e o `EmailUtils` em Rust só precisa implementar um
  método.
- O Python não tem canal HTTP (webhook, Slack, Telegram): `channels.py` só
  traz o e-mail. Não há payload HTTP para portar; quem quiser um implementa
  `AlertChannel`.
- `on_server_error` é o ponto onde o alerta se liga ao app. Sem ele,
  `make_server_error_alert` não teria onde entrar. `Request` e `Exception`
  não sobrevivem ao handler em axum (o corpo foi consumido, o pânico é um
  `Box<dyn Any>`), então o callback recebe um `ServerError` já reduzido, e
  roda num `tokio::spawn`, o `BackgroundTask` do Starlette.
- `sentry_sdk` não é importado pelo `core/sentry.py`: o callback só lê o
  formato do evento. O crate `sentry` é um SDK de verdade, mas a parte que
  usaríamos é a assinatura do `before_send`, e ele traz transporte HTTP,
  TLS e um *upper bound* de versão que todo consumidor herdaria. O que o
  Python configura é só o `before_send`: ambiente, *sample rate* e
  transporte ficam com o serviço, que chama `sentry::init` como quiser.
  `SentryBeforeSend::redact` cobre o `Event` tipado pela ida e volta em
  JSON.

**Consequências:** `app_error_alert` espera o `app_errors`;
`admin_recipients` espera o model de usuário (D20 ainda não tem
`BaseUserModel`); `frames_of` não existe. O teste de contrato
(`tests/alerts_contract.rs`) roda os mesmos cenários do notifier nos dois
SDKs, com relógio roteirizado, e compara **cada chamada** ao backend.

## D24 — Settings: validador de modelo na ordem do Pydantic (2026-12-05)

**Decisão:** `#[settings(model_validator = Self::f)]`, com
`f: fn(&Self) -> Result<(), String>`, é o `@model_validator(mode="after")`
do Python. O derive gera `BaseAppSettings::model_validators(&self, guard)`,
que percorre os campos na ordem de declaração: cada fragmento roda os seus,
o campo `#[settings(environment)]` roda o guard de produção, e o validador da
própria struct roda por último. O primeiro `Err` vira um `value_error` na
raiz, com o input inteiro, como o `ValueError` do Python.

**Por quê:** o `KafkaSettings` recusa no boot combinação que o protocolo
ignoraria (SASL sem usuário, arquivo TLS sem TLS, chave sem certificado), e
isso cruza campos; o `validate` de campo não enxerga o vizinho. A ordem foi
medida: o Pydantic roda primeiro o validador da classe mais base, e só um
erro sai. Com `class S(EnvironmentSettings, KafkaSettings, ...)` um Kafka
incoerente em produção responde o erro do Kafka; com
`class S(KafkaSettings, EnvironmentSettings, ...)` responde o guard. O
Rust declara os fragmentos na ordem inversa das bases (D14), então rodar na
ordem de declaração dá a mesma resposta; o teste de contrato fixa os dois
casos e o validador próprio de uma struct.

**Consequências:**

- O guard de produção deixou de ser um passo fixo depois do build: é o
  validador do `EnvironmentSettings` e roda onde ele está declarado. Struct
  sem `EnvironmentSettings` não tem guard, como antes.
- Os validadores só rodam quando todo campo passou, como no Pydantic: erro
  de campo em qualquer fragmento esconde o do Kafka.
- `mode="before"` de modelo não tem par: nenhum mixin do SDK usa. O
  `field_validator(mode="before")` do `SESSION_COOKIE_SAMESITE` (strip antes
  do literal) mora no `FromInput` do `SessionCookieSameSite`.
- Os `*_kwargs()` seguem a D14: viram conversão quando o tipo Rust existe
  (`JwtSettings::jwt_options()` com `auth`, `SessionCookieKwargs` →
  `SetCookieOptions` com `api`). `redis_kwargs()`, `upload_kwargs()`,
  `kafka_kwargs()` e `kafka_ssl_context()` esperam o cliente Redis, o upload
  e o broker Kafka; os campos já estão no fragmento.

## D25 — Regra de produção que depende de fragmento irmão (2026-12-05)

**Decisão:** o trait `BaseAppSettings` ganha
`production_violations_within(&self, disabled: &[String])`, gerado pelo
derive, e `production_violations()` vira método provido que o chama com
`self.disabled_integrations()`. O fragmento embutido recebe a lista da struct
de **fora** e a repassa aos que embute. Um hook novo no struct,
`#[settings(production_violations_with_disabled = path)]`, é
`fn(&Self, Vec<String>, &[String]) -> Vec<String>`; o
`production_violations = path` de dois argumentos continua igual.

**Por quê:** o `AuthSettings.production_violations` do Python lê
`getattr(self, "EMAIL_ENABLED", True)`. Lá `self` é a classe composta, então
o mixin enxerga o campo do `EmailSettings` irmão; na D14 um fragmento só vê a
si mesmo. A lista de `disabled_integrations()` é o contrato público que o
Python já define para "integração desligada" (`"email"`, `"storage"`, ...),
então o fragmento pergunta por ela em vez de conhecer o tipo do irmão. O
hook antigo não mudou de assinatura, para não quebrar os fragmentos que outras
fatias escrevem em paralelo.

**Consequências:**

- `AuthSettings` sozinho (ou numa struct sem `EmailSettings`) aplica a regra
  dos links, como o Python sem o atributo.
- Struct de serviço que acrescenta `"email"` no próprio
  `disabled_integrations` também desliga a regra; no Python só o atributo
  `EMAIL_ENABLED` desliga (linha na tabela D11).
- A lista é calculada uma vez por chamada, na struct de fora.

## D26 — Settings: emenda à D24 para as integrações (2026-12-05)

**Decisão:** as integrações usam o validador de modelo da D24 sem mudança. A
emenda é por campo: `before = path` (o `field_validator(mode="before")`,
`fn(&Value) -> Value`, no `GENAI_PROVIDER` em branco virando ausente) e
`allow_inf_nan = false` (o `finite_number` de `Field(allow_inf_nan=False)`,
nos timeouts de zap, Places e Maps), os dois também no `#[derive(Schema)]`.
`SecretStr` é o da `values.rs` (D24), com `From<&str>` e `From<String>`.

**Por quê:** a ordem da D24 foi medida de novo com os validadores das
integrações (WebPush, HostBridge, Storage, RevenueCat no guard), em duas
ordens de base e com validador próprio na struct de cima: o Pydantic sai
pelo primeiro validador do MRO ao contrário, o guard na posição do
`EnvironmentSettings`, o da struct por último. O contrato
(`tests/settings_integ_contract.rs`, casos `ChainA`, `ChainB`, `OwnCheck`)
fixa os três casos. O `before` e o `allow_inf_nan` não têm outra forma de
dar o mesmo erro: sem o `before`, `GENAI_PROVIDER=""` seria `literal_error`;
sem o `allow_inf_nan`, `inf` passaria no `gt = 0`.

**Consequências:** nenhuma mudança na D24. O `mode="before"` de modelo
continua sem par.

## D27 — Redis nos testes: container descartável do `make` (2026-12-05)

**Decisão:** o contrato do `cache` roda contra um Redis de verdade, o mesmo
nos dois lados. `scripts/with_redis.sh` sobe `redis:7-alpine` num container
próprio (`trs-redis-<worktree>`, porta aleatória em `127.0.0.1`), exporta
`TEMPEST_TEST_REDIS_URL` e derruba o container no fim, passe ou falhe. O
`make test` (e com ele o `make check`) e o `make fixtures` (o
`python_fixtures.py`) passam por ele.

**Por quê:** o que precisa ser igual ao Python é o que fica gravado no Redis
(chave, tipo, valor, TTL) e o script Lua que o servidor executa. Um mock do
protocolo provaria só que o Rust manda os comandos que o mock espera. O
`fakeredis` não roda do lado Rust, e o rate limit lê o `TIME` do servidor.

**Consequências:**

- Teste que precisa de Redis **falha** sem a variável, em vez de pular: um
  gate que pula em silêncio deixa de ser gate. Rodar `cargo test` fora do
  `make` exige exportar a variável à mão.
- O script nunca reaproveita um Redis que já roda na máquina, nem respeita
  uma `TEMPEST_TEST_REDIS_URL` já exportada: os testes dão `FLUSHDB`.
- Cada teste usa um banco próprio (`/1` a `/8`); os binários de teste rodam
  em sequência, os testes de um binário em paralelo.
- A fixture apaga o banco 0 antes de cada cenário e grava o *dump* (chaves em
  ordem, tipo, `TTL`, valor ou membros). Membro e score do sorted set do rate
  limit são aleatório e relógio do servidor: ficam só a contagem e o formato
  (32 hex), e o SHA-1 do script, conferido com `SCRIPT EXISTS` depois de o
  Rust rodá-lo.
- Exige Docker no `make check`.

**Emenda (2026-12-06): relógio do servidor congelado.** O `TTL` lido no
*dump* é o que sobrou, não o que o código pediu: numa máquina carregada o
`make fixtures` gravou 57 em vez de 60 e 3597 em vez de 3600 (2 de 5
execuções), e o `redis_stores_contract` leu `ttl: 2` contra o 5 da fixture,
porque a chave escrita no passo 3 ainda aparece no *dump* do passo 14. As
sessões têm chave com `TTL` 1 que sobrevive a quatro passos e podia expirar
de verdade no meio do cenário.

- O `scripts/with_redis.sh` constrói `trs-redis-frozen:7` (`redis:7-alpine`
  mais o pacote `libfaketime`) e sobe o `redis-server` com
  `LD_PRELOAD=libfaketime`, `FAKETIME="2026-01-01 00:00:00"` (relógio de
  parede parado) e `FAKETIME_DONT_FAKE_MONOTONIC=1` (o laço de eventos
  continua andando). O *entrypoint* da imagem fica de fora porque troca para
  o usuário `redis`, que o semáforo do `libfaketime` recusa; por isso o
  `--protected-mode no` vai à mão, como o *entrypoint* faria.
- Com o relógio parado, o `TTL` lido é exatamente o pedido, nenhuma chave
  expira no meio do cenário e o `TIME` do rate limit é constante. A
  comparação continua exata: um mutante que troca 60 por 61 reprova como
  antes. As fixtures gravadas não mudaram.
- Os dois *dumps* (`dump` de `scripts/python_cache_fixtures.py` e de
  `tests/redis_support/mod.rs`) conferem `TIME == (1767225600, 0)`
  (`FROZEN_EPOCH`) e recusam um servidor cujo relógio corre, em vez de
  voltar a ser intermitente.
- Descartados: arredondar o `TTL` dos dois lados não cobre 5 → 2 sem fundir
  o 1 e o 5 que existem nas fixtures; `PEXPIRETIME` menos o instante da
  escrita só é exato se o passo durar menos de 1 s, que é justamente o que a
  carga quebra.
- O primeiro `make` numa máquina sem a imagem precisa de rede para o
  `apk add`; depois o `docker build` sai do cache.

## D28 — Cliente Redis: crate `redis`, sem TLS por enquanto (2026-12-05)

**Decisão:** feature `cache` sobre o crate `redis` 1.8 (redis-rs), sem
default features, com `aio`, `tokio-comp`, `connection-manager` e `script`.
`AsyncRedisManager` guarda um `ConnectionManager` preguiçoso
(`new_lazy_with_config`); `client_proxy()` devolve `RedisClient`, que resolve
o cliente vivo a cada comando, o papel do `_LiveRedisClientProxy`. O
`RedisClient` implementa `ThrottleBackend`, como o Python passa o cliente ao
`AttemptThrottle`. Os stores do HTTP moram em `api/redis_stores.rs`, atrás de
`api` + `cache`.

**Por quê:** cliente Redis é protocolo (RESP, pipeline, `EVALSHA` com
recarga do script, reconexão), a engenharia que a regra de dependência manda
aceitar. Entre os dois candidatos, o `fred` não passa na D9 (última release
em 2025-02); o `redis` 1.8.3 passa (2026-11-23) e declara `rust-version`
1.88, a do workspace. A 2.0 ainda é RC e pede 1.96.

**Consequências:**

- `rediss://` é recusado no `connect` (`CacheError::Redis`, testado): TLS
  pede `tokio-rustls-comp` e um provedor de cripto do `rustls`. Fica para
  quando houver um Redis com TLS no gate para provar.
- `@cached` vira `cached(&redis, CachedOptions) -> Cached` e
  `Cached::call(nome, &CacheArgs, || futuro)`; `default_key_builder` é
  público para o chamador calcular a chave do `invalidate_keys`.
- O crate `redis` sai re-exportado em `tempest_rust_sdk::cache::redis`, para
  o consumidor usar o `ConnectionManager` de `client()` na versão certa.
- `DEFAULT_CONNECTION_RETRIES = 2` (D11).

## D30 — Cliente HTTP sobre `reqwest`; sleep e relógio injetados; guard de egress como resolvedor de DNS (2026-12-05)

**Decisão:**

- Feature `http`, com o nome do extra `[http]` do Python, sobre o `reqwest`
  0.13 (`rustls`, `stream`, sem default features). Pela regra depender ×
  implementar (D9) o `reqwest` entra: pool de conexão, HTTP/1.1 com corpo em
  chunks, TLS e resolução de nome são engenharia real, e o `hyper` direto
  pediria reescrever o pool e o `connect`. O que o `httpx` faz com a
  requisição (merge do `base_url`, `params=` que troca a query, JSON compacto,
  form, multipart com o `mimetypes` do CPython, o `LineDecoder`) é escrito à
  mão em `http_client/encode.rs`, porque é ali que o byte precisa bater.
- `retry` é módulo sempre compilado, como o `utils/retry.py`. O sleep do
  backoff é um tipo (`retry::Sleep`) injetável no `HttpClientOptions`, no
  `AsyncRetryOptions` e no `WebhookSenderOptions`, e o relógio do breaker é
  o `Clock` do `core`: o contrato roda os dois lados com sleep que só anota e
  relógio falso, sem esperar backoff.
- Contrato com servidor HTTP/1.1 falso em processo nos dois lados
  (`scripts/python_http_fixtures.py` `FakeHttp` ↔ `tests/http/fake_http.rs`):
  sequência de tentativas, sleeps, abertura/meia-abertura/fechamento do
  breaker, cada requisição recebida (método, alvo, headers do SDK, corpo),
  `Retry-After` ignorado, timeouts reais curtos. Sem rede externa.
- `is_public_address` usa as tabelas do `ipaddress` do Python 3.13
  **com as lacunas** (NAT64 `64:ff9b::/96`, IPv4-compatível, `fec0::/10`
  passam como públicos), para a tabela de egress ser igual nos dois. A
  correção é do Python e sai nos dois juntos.
- `EgressGuard` é superfície nova: no Python a checagem
  (`_pin_destination`) é privada e repetida em cada consumidor. Aqui ela é
  pública e, como `reqwest::dns::Resolve`, vira o resolvedor do cliente:
  a conexão usa o mesmo endereço validado (sem janela de DNS rebinding) e o
  TLS continua validando o nome. IP literal, que o `reqwest` não resolve, é
  checado antes. Com guard o cliente ignora proxy de ambiente.
- `webhooks` na raiz do crate (`tempest_rust_sdk::webhooks`), compilado com
  `api` ou `http`: o verificador serve aos dois lados; o extractor
  (`VerifiedWebhook`, configuração em `Extension`, D15) pede `api`, o sender
  pede `http`. O sender é dono do seu `reqwest::Client`, porque é nele que o
  guard mora; o egress é ligado por padrão.
- Fora desta fatia: `RSAWebhookSignatureVerifier` (o `rsa` tem a
  RUSTSEC-2023-0071 sem correção, a mesma razão do JWT só HMAC), a caixa de
  entrada (`db/webhook_inbox.py`, fase de banco) e o `transport=` do
  `HTTPClient`.

**Consequências:** dependência nova `reqwest` (opcional, já em
`PLANNED_CRATES`); a `http` liga também `hmac` e `sha1`. O `mimetypes`
saiu de `email/` para a raiz do crate, compartilhado pelo e-mail e pelo
multipart. Os desvios estão na tabela da D11.

## D32 — Feature flags: backend como trait de objeto, guarda como `Layer`, sem rollout (2026-12-05)

**Decisão:** o `tempest_fastapi_sdk.flags` vira `tempest_rust_sdk::flags`,
**sem feature própria**: o núcleo (`coerce_flag`, `FeatureFlagBackend`,
`MemoryFeatureFlagBackend`, `EnvFeatureFlagBackend`,
`CompositeFeatureFlagBackend`, `FeatureFlags`) é base, o
`RedisFeatureFlagBackend` pede `cache` e a guarda `make_flag_dependency` pede
`api`. `FeatureFlagBackend` é *dyn-compatible* (os métodos devolvem
`FlagFuture`, um `BoxFuture`), como os stores da D18/D19, e
`make_flag_dependency` devolve `FlagDependency`, um `tower::Layer` pendurado
com `.route_layer(...)`. Os erros são `FeatureFlagError::ReadOnly(mensagem)`
(o `NotImplementedError`, único que o `CompositeFeatureFlagBackend` pula) e
`FeatureFlagError::Backend(BoxError)`; no `?` de um handler, `500` logado.

**Por quê:**

- No Python `flags` não é extra (`pyproject.toml` não tem `[flags]`), e a
  regra 5 do `CLAUDE.md` dá a feature pelo nome do extra. O `parity-map.md`
  já planejava `(base) / cache`.
- A dependência do FastAPI não devolve valor ao handler: só barra. O lugar
  dela é o `dependencies=[Depends(...)]` da rota ou do router, e o par no
  axum é o `route_layer`, que vale para uma rota ou para um router inteiro
  sem mudar a assinatura do handler. Um extractor (D15) obrigaria um
  parâmetro inútil em cada handler e não serviria para o router.
- O serviço segura `Arc<dyn FeatureFlagBackend>`: o composite empilha
  backends de tipos diferentes, e o tipo do backend não vaza para cada
  `Router`, como na D18.
- **Sem rollout percentual nem regra por usuário/atributo**: o Python não
  tem (`backends.py`, `service.py` e `dependencies.py`, 544 linhas, só
  booleano por nome). Inventar o hash de rollout no Rust quebraria a regra 1
  (a fonte da verdade é o Python) e não haveria fixture para provar.

**Consequências:**

- `all()` devolve `BTreeMap` (D11).
- A guarda roda antes do corpo ser lido: JSON malformado dá `404` em vez de
  `422` (D11).
- `FlagDependency::check()` é público, para guarda fora do router.
- O hash do Redis (`feature_flags`, `"1"`/`"0"`, sem TTL) é o do Python; o
  contrato compara o *dump* depois de cada operação (`tests/redis_support`
  passou a ler `hash`).

## D31 — Fluxo de conta: `UserAuthService<U>` genérico, sessão explícita, relógio injetado (2026-12-05)

**Decisão:** o `UserAuthService` do Python (cadastro, ativação, login,
tokens de uso único, refresh com família, e-mail) e o `make_auth_router`
saem em `auth::service` e `auth::router`, sobre as features
`auth + api + db + settings` (`email` opcional).

- **Usuário genérico.** `UserAuthService<U: AuthUserModel>`; a tabela é do
  consumidor, declarada com `#[model(..., user)]`, que injeta as colunas do
  `BaseUserModel`. As tabelas de link (`user_tokens`) e de refresh
  (`user_refresh_tokens`) são fixas, com os nomes padrão do Python.
- **Sessão explícita.** Cada operação recebe `&mut AuthSession` (transação
  aberta no primeiro uso); o router abre uma por requisição e faz o commit no
  fim. A revogação por reuso de refresh faz rollback, revoga a família e
  commita **antes** do `401`, como o Python.
- **Determinismo injetado.** `clock`, `uuid_factory` e `token_factory` em
  `UserAuthServiceOptions`; o padrão é `Utc::now`, UUIDv4 e
  `generate_opaque_token`. O teste de contrato fixa os três; o Python é
  gravado com `utcnow`, `uuid4` e `generate_opaque_token` trocados pelo mesmo
  contador.
- **E-mail.** O trait `AuthMailer` (enviar + renderizar) é a costura;
  `EmailUtils` o implementa. Os templates do Python são copiados para
  `src/email/templates/` pelo gerador da fixture e renderizados no
  `minijinja`, byte a byte iguais ao Jinja2. O envio em segundo plano é
  `BackgroundEmails` (task-local): o router dispara os envios só se o
  handler respondeu com sucesso, como `BackgroundTasks`.
- **Pontos de extensão em vez de override.** `mfa_challenge`,
  `add_session_revoker`, `add_passkey_revoker`, `refuses_email_link`,
  `signup_schema::<S>()` e `on_signup` cobrem o que no Python é subclasse.
- **Gasto do refresh** é `UPDATE ... WHERE token_hash = ? AND used_at IS NULL`
  com `rows_affected == 1`, seguido de `SELECT` na mesma transação: o SeaORM
  não tem `UPDATE ... RETURNING` no SQLite.

**Por quê:** o Python resolve variação por herança e por `getattr` no
modelo; em Rust isso vira parâmetro de tipo e closures registradas. Sessão
explícita deixa a fronteira da transação visível no tipo, que é o que o
`AsyncSession` faz implicitamente. O relógio e as fábricas injetados são o
que torna o contrato byte a byte possível sem `mock` global.

**Consequências:**

- Contrato: `scripts/python_auth_flows_fixtures.py` grava 7 cenários (76
  requisições, 6 e-mails, 28 linhas de banco) em
  `tests/fixtures/auth_flows.json`; `tests/auth_flows_contract.rs` reproduz e
  compara status, headers, cookies, corpos, e-mails e linhas.
- Fora desta fatia: reset/troca de senha, troca/verificação/recuperação de
  e-mail, MFA, OAuth, WebAuthn, páginas, firebase, SSE. As peças públicas
  (`issue_token`, `consume_token`, `peek_token`, `send_email`,
  `render_email`) são as que essas fatias usam.
- Desvios na tabela D11 (`sub` não UUID, e-mail não ASCII, `null` em
  `fields`, override de `issue_token_pair`).

## D33 — Sessões: usuário por trait, extractor com extensão opcional (2026-12-05)

**Decisão:** a feature `sessions` (liga `api`, `auth`, `cache`, `settings`)
porta o `tempest_fastapi_sdk.sessions` inteiro. `SessionStore` é trait de
objeto (`BoxFuture`, erro `BoxError`); `MemorySessionStore` e
`RedisSessionStore` recebem o relógio (`UtcClock`) e o `SessionAuth` recebe
relógio e gerador de id (`SessionIdGenerator`), para o contrato fixar os dois.
O `user_model=` vira o trait `SessionUserLoader` (`find_by_email`,
`record_login`), e o "exatamente um de `user_model=`/`authenticator=`" vira
construtores separados (`with_users`, `with_authenticator`,
`from_credentials`). `make_session_dependency` vira o extractor
`CurrentSession` / `Option<CurrentSession>`, que lê o `RequestSession` do
`SessionMiddleware` e, opcionalmente, um `SessionDependency` (`session_auth`,
`on_missing`) na rota; sem a extensão, é o `make_session_dependency()` do
Python. `make_session_user_dependency` vira `SessionUser<U>` com
`SessionUserAuth<U>` (loader `Fn(Uuid)`, `U: AuthUser`). `MissingSessionHandler`
devolve a `Response`, não uma exceção.

**Por quê:**

- O crate não tem `BaseUserModel` (D20) e a fundação do fluxo de auth está em
  porte: um trait de duas funções é o ponto de extensão que um repository
  SeaORM implementa depois sem mudar o `SessionAuth`.
- O redirect do Python é `HTTPException` 3xx, que o handler do SDK devolve
  intocado (`{"detail": "See Other"}`); no axum a rejeição já é a resposta.
- `SessionAuthFactory` (o `session_auth` como função da requisição) existe
  para declarar a dependência antes de o serviço existir; no axum a extensão
  entra quando o app é montado, então não foi portado. `on_missing` com
  `required=False` (`ValueError` no Python) não tem como acontecer: o
  `Option` não o chama.
- O bcrypt do login roda em `spawn_blocking`; o resultado é o mesmo.

**Consequências:** o router exige o `SessionMiddleware` no app, como o
Python. `tags`/`docs_locale` do router esperam o OpenAPI das rotas. O
contrato (`tests/sessions_contract.rs`) roda 50 passos (46 requisições e 4
chamadas de serviço) por cenário (Redis com e sem `SESSION_SLIDING`, memória) e compara
status, `Set-Cookie`, cabeçalhos, corpo e o dump do Redis (bancos 9 e 10).
## D34 — Storage local: feature `storage`, AES-GCM do RustCrypto, formato do Python byte a byte (2026-12-05)

**Decisão:** o porte do `tempest_fastapi_sdk.storage` começa pelo armazenamento
local: `LocalObjectStorageClient` (bytes, *stream*, `stat`, listagem, remoção,
links assinados de `GET`/`PUT`/`POST`), a criptografia em repouso
(`local_crypto`: `LocalObjectCipher`, `encrypt_existing`, `reencrypt`) e o
`make_local_storage_router` (download com `ETag`, `Range`, `If-None-Match`,
`If-Modified-Since`, `If-Range`; upload por `PUT` e por formulário). Tudo atrás
da feature `storage`; `storage-encryption` é um alias dela.

- **Nome das features.** A regra é o nome do extra Python. O Python tem
  `storage-encryption` (puxa o `cryptography`) e `minio`; não existe extra
  `storage` nem `storage-s3`. O storage local não tem extra no Python (vem no
  pacote base), mas no Rust ele traz `tokio/fs`, `axum/multipart` e a cripto,
  então ganha a feature `storage`. `storage-encryption = ["storage"]` existe só
  para quem traduz o `pyproject` ao pé da letra. O cliente S3, quando vier, se
  chama `minio`, como o extra — não `storage-s3`.
- **Criptografia sempre compilada.** Separar `aes-gcm` do resto custaria um
  `cfg` em cada caminho de leitura e escrita para economizar uma crate pequena;
  com a criptografia fora, `encryption_keys` teria de virar erro de execução,
  como o `ImportError` do Python. Fica dentro.
- **AEAD: depender.** `aes-gcm` 0.11.1 (RustCrypto, 2026-08) sem default
  features, com `aes` e `alloc`. É cripto: a regra manda depender. O formato
  (cabeçalho `TFSDKENC`, versão, id da chave, prefixo de nonce de 7 bytes,
  blocos de 64 KiB, nonce = prefixo + contador big-endian + byte de último
  bloco, AAD = cabeçalho + `<bucket>/<key>`) é escrito à mão e conferido byte
  a byte contra 9 arquivos do Python com prefixo fixo.
- **ETag: `md-5` 0.11.0.** O Python grava o MD5 dos bytes em disco; trocar de
  hash quebraria o `If-None-Match` de quem migrou. Hash é cripto, então
  depende.
- **Formulário: `multer`, pela feature `multipart` do axum.** Parser de
  `multipart/form-data` é protocolo; o axum já o embrulha.
- **Um `mimetypes` só.** O `crate::mimetypes::guess_type` (o
  `mimetypes.guess_type` inteiro, com `suffix_map` e `encodings_map`) serve o
  cliente HTTP, o e-mail e o download. O e-mail cai em
  `application/octet-stream` quando há compressão, como o Python; o download
  fica com o tipo e descarta a compressão (`a.tar.gz` é `application/x-tar`),
  como o `guess_media_type` do Python. Continua `pub(crate)`.
- **Resposta vazia proposital.** O handler de exceções embrulha em envelope
  JSON todo status de erro sem corpo (o `HTTPException` do Starlette). O `416`
  do download não é exceção, é a resposta (com `Content-Range`): ele leva a
  marca `pub(crate) DeliberateStatus` e o handler o deixa passar, como o
  Starlette deixa passar um `Response` devolvido.
- **Relógio injetável.** `with_clock(WallClock)` fixa o "agora" dos links
  assinados; é o que o `mock.patch` de `utcnow` faz na fixture.

**Por quê:** a paridade é de disco e de rede. Um arquivo cifrado pelo Python
é lido pelo Rust e vice-versa, com a mesma chave; o `meta.json` é o
`json.dump` do Python (`ensure_ascii`, `", "`/`": "`); uma URL assinada por um
lado vale no outro.

**Consequências:**

- Contrato: `tests/storage_contract.rs` (9 arquivos cifrados, 11 faixas, 17
  arquivos danificados, 10 layouts, 7 anéis de chave inválidos e as chamadas do cliente
  numa árvore real), `tests/storage_http_contract.rs` (81 requisições contra
  o FastAPI, com o disco recriado byte a byte) e `tests/storage_deviations.rs`
  (os desvios da D11).
- S3/MinIO (`minio_client`, `presign` SigV4, `bucket_router`) e tus ficam para
  a próxima fatia; o contrato do S3 roda contra `minio/minio` descartável, no
  padrão da D27.

## D35 — Senha e e-mail: módulos próprios, `SecondFactor` como costura do MFA (2026-12-06)

**Decisão:** a redefinição e a troca de senha, a troca, a nova verificação e
a recuperação de e-mail do `UserAuthService` e do `make_auth_router`
(Python 0.385.0) saem em módulos próprios, sobre as peças da D31:

- Serviço em `auth/service/password.rs` (`request_password_reset`,
  `confirm_password_reset`, `change_password`, `verify_current_password`),
  `auth/service/email_account.rs` (`request_email_change`,
  `confirm_email_change`, `request_email_verification`,
  `confirm_email_verification` e os e-mails) e `auth/service/recovery.rs`
  (`request_email_recovery`, `EmailRecoveryOptions`, `SecondFactor`). Rotas em
  `auth/router/account.rs`; schemas em `auth/account_schemas.rs`,
  reexportados por `auth::schemas`.
- Os `_maybe_send_*_email` viram um corpo só, `send_link_email` (locale do
  usuário, link carimbado, `<kind>_subject`/`<kind>_body`); o
  `send_activation_email` passou a usá-lo. O hash + `UPDATE` da senha é
  `set_password`, também usado pelo `admin_set_password`.
- **`SecondFactor<M>`** (trait de objeto: `is_enrolled` e `verify`) é o que
  estas rotas pedem do MFA, em `AuthRouterOptions::second_factor` e em
  `EmailRecoveryOptions::second_factor`. Faz o papel de `is_mfa_enrolled`,
  de `_verify_mfa_code` com `recovery_code_model` e do `mfa_throttle`:
  `verify` gasta o código sob o limite por conta e responde
  `429 MFA_THROTTLED` quando ele acabou. Sem ele, nenhuma conta tem MFA,
  como sem o `mfa_challenge`.
- `POST /password-change` com conta inscrita: sem `code`, troca a senha e
  devolve o desafio do `mfa_challenge` com `["pwd"]` (o
  `issue_mfa_token(user)` do Python); com `code`,
  `verify_current_password`, `SecondFactor::verify` (`401`
  `"invalid MFA code"`) e o par com `MFA_AMR` (o `reauthenticate` do Python).
  Inscrito sem `mfa_challenge` configurado cai no par com o `amr` do token,
  sem desafio: é configuração incompleta, não caso do Python.
- `revoke_sessions` / `revoke_passkeys` ficam posicionais (`bool`), como no
  `admin_set_password` da D31, e não `Options`.

**Por quê:** o agente do MFA porta o `TotpHelper`, o `reauthenticate` e o
`change_password_with_mfa` em paralelo; um trait de duas funções é o ponto
mínimo que ele implementa sem tocar nestas rotas, e que um teste daqui
simula. O `ValidationException` "recovery_code_model is required" do Python
não existe: quem implementa `SecondFactor` traz a verificação junto.

**Consequências:**

- Contrato: `scripts/python_auth_account_fixtures.py` grava 7 cenários (106
  requisições, 22 e-mails, 16 revogações, 48 linhas) em
  `tests/fixtures/auth_account.json`; `tests/auth_account_contract.rs` compara
  status, `Set-Cookie`, corpo, e-mails (HTML byte a byte), as chamadas de
  `add_session_revoker` / `add_passkey_revoker` (no Python, o revoker e o
  `revoke_user_passkeys` embrulhado) e as linhas. Os tokens são
  `account-token-<nnnn>` (os schemas de confirmação pedem 16 caracteres) e um
  passo pode adiantar o relógio (`advance`).
- O MFA destas rotas é provado só no Rust, com um `SecondFactor` falso
  (`password_change_asks_an_enrolled_account_for_the_second_factor`,
  `email_recovery_asks_an_enrolled_account_for_the_second_factor`): o
  contrato com o Python entra com o MFA.
- Os bancos Redis 11 e 12 ficaram reservados e sem uso: a revogação é
  provada pelo revoker registrado; o `revoke_all` do `RedisSessionStore` já
  tem contrato (D33).
- Fora: as páginas HTML (`/password-reset/{token}`, `/email-change/{token}`,
  `/email-verify/{token}`), o `change_password_with_mfa` e as rotas `/mfa/*`.

## D36 — MFA: colunas pelo nome, TOTP no relógio do serviço, rotas no `make_auth_router` (2026-12-06)

**Decisão:** o MFA do `UserAuthService` (enroll, confirm, verify, disable,
reset, `reauthenticate`, `change_password_with_mfa`, códigos de
recuperação) é porte de `tempest_fastapi_sdk/auth/service.py` e `router.py`
0.385.0, em módulos próprios (`auth/service/mfa.rs`, `auth/router/mfa.rs`,
`auth/schemas/mfa.rs`, `auth/exceptions/mfa.rs`).

- **Colunas pelo nome.** `#[model(..., user, mfa)]` injeta `totp_secret`
  (secreta), `totp_enabled_at` e `totp_last_step`; o serviço as acha por
  `column_named`, como o `isinstance(user, MFAMixin)` do Python. Tabela sem
  elas nunca tem MFA; `mfa_enroll` nela é `500`, como o `TypeError`.
  `mfa` sem `user` é erro de compilação.
- **Sem a feature `mfa` ninguém está inscrito.** Não há como checar código,
  então `is_mfa_enrolled` é `false` e o login segue em um passo; as rotas
  só existem com a feature e com `AUTH_MFA_ENABLED`.
- **TOTP no relógio do serviço.** `totp()` monta o `TotpHelper` da D21 com
  o `clock` do `UserAuthService`; o segredo do enroll vem de
  `totp_secret_factory` (padrão: `TotpHelper::generate_secret`). É o que
  deixa o contrato comparar códigos com o relógio fixado.
- **Passo do TOTP gasto por `UPDATE` condicional**
  (`totp_last_step IS NULL OR totp_last_step < passo`), como o Python.
- **Tabela de recuperação fixa** (`user_recovery_code_model`): o
  `recovery_code_model=` vira `recovery_codes: bool`; o gasto é `UPDATE`
  condicional (D11).
- **Throttle** `mfa:<user_id>`: tentativa reservada antes do código,
  `429 MFA_THROTTLED` com `Retry-After` depois do limite, acerto zera.
  `AuthRouterOptions::mfa_throttle` (padrão 5 em 900 s, em memória) vale
  para `/verify` e, desvio, para `/disable` (D11).
- **`mfa_challenge` padrão é o do serviço.** Sem `AuthRouterOptions::mfa_challenge`,
  o router usa `is_mfa_enrolled` + `issue_mfa_token`, que é o
  `issue_token_pair` sobrescrito do Python.
- **`SecondFactor` da D35 é o `MfaSecondFactor`.** `is_enrolled` é
  `is_mfa_enrolled`; `verify` aceita TOTP ou código de recuperação sob o
  `mfa_throttle` do router (a mesma chave `mfa:<user_id>` do `/verify`).
  Sem `AuthRouterOptions::second_factor`, o router o instala: o
  `/password-change` e o `/email-recovery/request` que já existiam pedem o
  código, sem rota paralela. O `change_password_with_mfa` continua método
  do serviço, como no Python (a rota do Python chama `reauthenticate` +
  `change_password`, que é o que o `/password-change` faz com o
  `SecondFactor`).

**Por quê:** o Python decide pelo tipo da instância e por argumento de
classe; em Rust o modelo é genérico e as colunas são achadas em tempo de
execução, o que mantém um `UserAuthService<U>` só. O relógio injetado
substitui o `time.time()` global que a fixture precisa trocar.

**Consequências:**

- Contrato: `scripts/python_auth_mfa_fixtures.py` grava 4 cenários (94
  passos: bearer com refresh no banco, cookie sem estado, o `/disable`
  sem throttle do Python e o `/password-change` com MFA, que fecha o
  contrato que a D35 deixou só com `SecondFactor` falso) em
  `tests/fixtures/auth_mfa.json`;
  `tests/auth_mfa_contract.rs` compara status, corpo, `Set-Cookie`,
  `Retry-After`, resultado das chamadas de serviço e as linhas de usuário,
  tokens, refresh e recuperação.
- Os bancos Redis 13 e 14 reservados para esta fatia ficaram sem uso: o
  throttle do Rust é só em memória.
- Fora: páginas HTML (`login_mfa.html`) e QR code. O `/email-recovery`
  com MFA usa o mesmo `MfaSecondFactor`, mas não tem cenário próprio na
  fixture (pede o mailer).

## D37 — Login social: clientes sobre o `HttpClient`, tabela fixa, rotas no `make_auth_router` (2026-12-06)

**Decisão:** o login OAuth2/OIDC é porte de
`tempest_fastapi_sdk/api/oauth.py` (movido para `tempest-common`, em
`tempest_common/security/oauth/clients.py` e
`tempest_common/security/oauth/oidc.py`), `auth/service.py` e `auth/router.py`
0.385.0, em módulos próprios: `api/oauth/` (clientes, feature `http` com
`api`), `auth/service/oauth.rs`, `auth/router/oauth.rs`,
`auth/schemas/oauth.rs` e `exceptions/oauth.rs`.

- **Clientes sobre o `HttpClient` da D30.** `GoogleOAuthClient`,
  `GitHubOAuthClient` e `OidcProvider` fazem os mesmos pedidos que o Python
  (form `client_secret_post` na troca, `Bearer` no userinfo, `tokeninfo` por
  `GET`, introspecção RFC 7662 por `POST`, Basic auth no
  `/applications/{client_id}/token` do GitHub), com o `HttpClient` padrão do
  Python (`timeout=10`, `failure_threshold=0`, as 3 tentativas em 429/5xx).
  As URLs do Google e do GitHub são constantes públicas e trocáveis por
  `with_endpoints`, que é o que o teste usa: o Python reescreve as origens
  num `HTTPClient` subclasse, o Rust aponta o cliente para o mesmo servidor.
- **`OAuthClient` é trait de objeto** (`Arc<dyn OAuthClient>` no
  `AuthRouterOptions::oauth_clients`), e o `isinstance(client,
  OAuthAudienceVerifier)` da rota de token vira
  `OAuthClient::audience_verifier()`, `None` por padrão.
- **Tabela de identidades fixa** (`user_oauth_account_model`, como a de
  recuperação na D36), ligada por `UserAuthServiceOptions::oauth_accounts`.
  Os dois `UNIQUE` compostos do Python saem de `unique_indexes()`: o
  SeaORM aceita um `unique_key` por coluna.
- **Conta criada pelo login social** reusa o `insert_user` do cadastro
  (D31), com `email_verified_at` carimbado; o nome vazio é o
  `default_display_name` do locale da página.
- **Sem PKCE**, como o Python: o `state` (32 bytes, `generate_oauth_state`,
  que é o `generate_csrf_token`) vai num cookie `<provider>:<state>` e o
  callback compara em tempo constante. O cookie só é limpo no callback que
  dá certo: no FastAPI, a exceção descarta os headers do `Response`
  injetado, e o Rust repete isso.
- **Sem `token_verifier` offline.** O `OIDCTokenVerifier` do Python valida o
  access token contra o JWKS do realm, com RSA. O `Cargo.toml` não tem crate
  de JWT além do HMAC próprio, e a D11 rejeita o `rsa` (RUSTSEC-2023-0071):
  a conferência do token vai ao provedor (`tokeninfo_url` ou
  `introspection_url`).

**Por quê:** o Python decide por protocolo em tempo de execução e recebe a
classe da tabela por argumento; em Rust o trait de objeto e a tabela fixa
mantêm um `UserAuthService<U>` só, sem parâmetro de tipo novo. Endpoints
explícitos no lugar de transporte injetável deixam o contrato rodar o
cliente HTTP real, retry incluído, contra o mesmo servidor falso dos dois
lados.

**Consequências:**

- Contrato: `scripts/python_auth_oauth_fixtures.py` grava 2 cenários (66
  passos: 56 requisições, 6 chamadas de `login_with_oauth`, 4 escritas
  diretas no banco) em `tests/fixtures/auth_oauth.json`, com o provedor
  servido pelo `FakeHttp` em processo (o do `http.json`, D30). Cada passo
  declara as respostas do provedor; o `tests/auth_oauth_contract.rs`
  compara status, `Location`, `Set-Cookie`, corpo, os 58 pedidos que o
  provedor recebeu (método, caminho, headers, corpo) e as 22 linhas de
  usuário, identidade e refresh. O `state` aleatório é marcado `{nome}`
  nos dois lados.
- Defeito que os dois SDKs **compartilham**: com
  `AUTH_OAUTH_LINK_BY_VERIFIED_EMAIL`, uma segunda identidade do mesmo
  provedor com o e-mail verificado de uma conta que já tem vínculo nesse
  provedor tenta inserir uma segunda linha e quebra o `UNIQUE(user_id,
  provider)`: `500`. A fixture fixa o comportamento (passo `g-5`); a
  correção (`409 OAUTH_EMAIL_TAKEN` antes do `INSERT`) sai nos dois juntos,
  porque muda a sequência de ids que o contrato compara.
- Fora: o `token_verifier` offline, as páginas HTML e o PKCE (que o Python
  também não tem).

## D38 — S3/MinIO: SigV4 próprio, `quick-xml`, MinIO descartável do Chainguard (2026-12-06)

**Decisão:** o cliente S3 (`AsyncMinioClient`, o `BucketRoutedMinIOClient`
como alias e os presigns) fica na feature `minio`, como decidiu a D34, e fala
S3 por conta própria: SigV4, montagem de URL, *multipart* e leitura de erro
escritos à mão a partir do `minio-py` 7.2.20; o XML vai pelo `quick-xml`
0.42.0 (sem default features); HTTP e HMAC pelo `reqwest` e `hmac` que já
eram dependência.

- **`aws-sdk-s3`: não.** O presign dele acrescenta `x-id=GetObject` e
  ordena os parâmetros de outro jeito: a URL não pode sair igual à do
  Python, e o contrato é byte a byte. Além disso puxa o `aws-smithy-*`
  inteiro, o `aws-config` e um runtime próprio, para usarmos uma dúzia de
  chamadas.
- **`object_store`: não.** Não tem os `response-*` do presign (o
  `Content-Disposition` do download), nem política de `POST`, nem
  `X-Accel-Redirect`; o *multipart* dele não reproduz o `ETag` do
  `minio-py`. Seria depender e ainda escrever metade.
- **SigV4 é cripto? Não: é formatação.** A cripto é o HMAC-SHA256 do
  `hmac` + `sha2`. O resto (query canônica ordenada como lista, `host`
  assinado, `UNSIGNED-PAYLOAD`, política em base64 do `json.dumps`) é
  montagem de string, e é justamente o que precisa ser igual ao Python.
  Regra de dependência: o valor da crate seria pequeno perto do que ela
  restringe.
- **XML: depender.** Parser é engenharia real; `quick-xml` sem features
  vira um DOM mínimo (`find`, `findall`, `findtext`, como o `ElementTree`).
  O corpo que sai (`<Delete>`, `<CompleteMultipartUpload>`) é escrito à mão,
  escapado com `partial_escape` (`&`, `<`, `>`, como o `ElementTree`).
- **Comportamento do `minio-py` portado:** `BaseURL` (regex de host AWS,
  *virtual-host* para AWS e Aliyun, *path-style* para bucket com ponto em
  HTTPS e para `PUT` de bucket), `get_part_info` (5 MiB a 5 GiB, 10 000
  partes, leitura de `part_size + 1` quando o tamanho é desconhecido), a
  política de tentativas do `urllib3` e o `error_map` de resposta sem corpo.
- **Relógio injetável:** `with_clock(WallClock)`, o mesmo tipo do storage
  local. A fixture congela `minio.time.utcnow`, o `datetime` do
  `minio.datatypes` e o `utcnow` do SDK.
- **Imagem do MinIO:** `minio/minio` saiu do Docker Hub e do quay; a do
  Bitnami não tem a tag. `scripts/with_minio.sh` usa
  `cgr.dev/chainguard/minio` fixada por digest (MinIO RELEASE.2026-11-23),
  num container `trs-minio-<worktree>` em porta aleatória de loopback,
  removido ao fim. `make test` e `make fixtures` passam por ele, como pelo
  `with_redis.sh` (D27).
- **tus fica de fora.** `LocalTusStore`, `S3TusStore` e `make_tus_router`
  somam 2313 linhas de Python e são um protocolo próprio: fatia separada.
  `build_storage_client` dos settings também não veio:
  `AsyncMinioClient::from_kwargs(settings.storage_kwargs())` cobre o caso
  do S3. O `SubjectStorageClient` da privacidade chega com a privacidade.

**Por quê:** a paridade que importa é de rede. Um link assinado pelo Rust
é o mesmo que o Python assinaria no mesmo instante, então um serviço migra
sem invalidar link nem mudar regra de proxy; o `ETag` de *multipart* é o
mesmo, então o `If-None-Match` de quem já baixou continua valendo.

**Consequências:**

- Contrato: `scripts/python_storage_s3_fixtures.py` grava
  `tests/fixtures/storage_s3.json`: 10 clientes × (16 `GET`, 2 `PUT`,
  7 `POST`, 5 nginx, 2 lotes) = 320 resultados de presign, 11 construtores
  inválidos e o cliente desligado (`tests/storage_s3_contract.rs`, sem
  rede); 59 passos contra o MinIO e 10 downloads pelo FastAPI
  (`tests/storage_s3_minio_contract.rs`, pelo `with_minio.sh`). Os desvios
  da D11 e o que o MinIO de HTTP aceita de qualquer jeito (`Content-MD5`,
  corpo do `<Delete>`, `NoSuchVersion`) ficam em
  `tests/storage_s3_transport.rs`, contra um endpoint falso.
- O teste do MinIO falha sem `TEMPEST_TEST_MINIO_ENDPOINT`: rode pelo
  `make test`.
- `PutObjectOptions` ganhou `part_size`, que o storage local ignora.

## D39 — Auditoria, outbox e event sourcing: tabelas pelo `#[model]`, dados sem `KurrentDB` (2026-12-06)

**Decisão:** auditoria (`db::audit`), outbox (`db::outbox`) e event
sourcing SQL (`eventsourcing`) entram na feature `db`, porque no Python
são base (só o `kurrentdb` é extra). As tabelas continuam do serviço: o
`#[model]` ganhou `audit_log` (com `audit_request`), `outbox`, `event_log`,
`event_stream`, `event_snapshot` e `projection_checkpoint`, que injetam as
colunas do Python com os mesmos tipos e tamanhos e implementam o trait de
marca (`BaseAuditLogModel`, `BaseOutboxModel`, `BaseEventModel`...), e
`audit_redact = [...]`, checado na compilação. O store acha as colunas pelo
nome, como o MFA (D36).

- **Estender, não duplicar.** As escritas auditadas e o `save_with_outbox`
  são métodos do `BaseRepository` (D13), com os mesmos erros de conflito
  (`create_conflict`/`update_conflict`) e a mesma transação; o JSON de data
  do snapshot reaproveita o conversor do cursor (`python_json`, agora com
  `DatetimeText::IsoFormat`). `UtcClock`, `utc_clock` e `UuidFactory`
  subiram para o `core`, porque sessions, auth, outbox e o store usam os
  mesmos.
- **Tabela de auditoria como parâmetro de tipo** (`add_audited::<A>`), no
  lugar do `audit_model=` do construtor: repositório sem tabela não chama.
- **Eventos tipados e apagados.** `DomainEvent` é um tipo `serde` com
  `EVENT_TYPE`; o `EventRegistry` guarda um decodificador por nome, e a
  leitura devolve `Arc<dyn AnyDomainEvent>`, que se converte com
  `downcast_ref` (o `isinstance` do Python). `Aggregate` embute um
  `AggregateState` (id, versão, pendentes).
- **Concorrência igual à do Python:** `UPDATE` condicional na linha do
  stream, `INSERT` em savepoint para o stream novo, e no PostgreSQL o
  advisory lock de transação com a chave do Python
  (`crc32("tempest_fastapi_sdk.eventsourcing:<tabela>")`). O CRC-32 é
  escrito à mão (12 linhas, teste com vetores do `zlib`): o `crc` que já
  está na árvore é transitivo do `sqlx` e não vale uma dependência direta.
- **Relógio e ids injetáveis** (`with_clock`, `with_uuid_factory`), na
  ordem em que o Python tira os `uuid4` (stream, eventos, outbox): o
  contrato compara ids e instantes como estão, sem marcador.
- **KurrentDB fica de fora.** Existe o cliente oficial `kurrentdb` 1.2.0,
  mas ele fala gRPC com o servidor: o adaptador do Python só traduz
  chamadas, e não há o que provar sem um KurrentDB rodando (não há imagem
  descartável no `make fixtures`, como Redis e MinIO). Ele ainda puxaria
  `reqwest` 0.12, `tonic` 0.13 e `prost` 0.13 ao lado das versões que o
  crate já usa (`reqwest` 0.13; `tonic`/`prost` 0.14 do `otel`). Volta
  quando houver serviço que precise e um contrato contra servidor real.

**Por quê:** a trilha de auditoria, o outbox e o log de eventos são dados
que sobrevivem ao serviço. Um serviço migrado do Python para o Rust tem de
ler o histórico que já existe e continuar escrevendo nele; uma tabela com
outra forma obrigaria migração de dados.

**Consequências:**

- Contrato: `scripts/python_events_fixtures.py` grava
  `tests/fixtures/events.json` (13 entradas de auditoria, 8 escritas
  auditadas, 9 passos de outbox, com as linhas depois de cada um;
  `tests/events_contract.rs`); `scripts/python_eventsourcing_fixtures.py`
  grava `tests/fixtures/eventsourcing.json` (44 passos do event store, 12
  eventos e 12 linhas de outbox, `json.dumps(to_payload())` e o texto de
  `data` byte a byte, chaves de lock; `tests/eventsourcing_contract.rs`).
  Os desvios da D11 estão em `tests/events_deviations.rs`.
- `AuditEntryError` vira `500` (o `ValueError` sem handler do Python);
  `EventStoreError` vira `409` no conflito e `500` no resto.
- O índice `UNIQUE (stream_id, version)` do log não cabe numa coluna do
  SeaORM: `event_unique_index::<E>()` monta o do Python, com o nome do
  Python, para o serviço criar junto com a tabela.

## D40 — Upload resumível tus: stores como trait de objeto, *spool* próprio, NFC pelo `unicode-normalization` (2026-12-06)

**Decisão:** o porte do `tempest_fastapi_sdk.storage.tus` (0.385.0) entra na
feature `storage` (`make_tus_router`, `LocalTusStore`) e na `minio`
(`S3TusStore` sobre o `AsyncMinioClient`), sem feature nova, como o Python,
que não pede extra.

- **`TusStore` é trait de objeto** (`BoxFuture`), como o `IdempotencyStore`
  (D18): o router guarda `Arc<dyn TusStore>`, e `list_uploads` e
  `purge_expired` são métodos com implementação padrão, como na classe
  abstrata do Python. O lock por upload (`TusUploadLocks`) é do store, com
  guarda RAII; `try_hold` dá o `409 TUS_UPLOAD_LOCKED` sem esperar.
- **`S3TusStore` recebe `Arc<dyn TusObjectClient>`**: as quatro chamadas
  que ele usa. `AsyncMinioClient` (via `put_object_stream`) e
  `LocalObjectStorageClient` (via `write_stream`) implementam; o segundo
  testa o layout do bucket sem rede.
- **Corpo do `PATCH` em *spool* próprio** (`Spool`, 1 MiB em memória, depois
  arquivo temporário removido no `Drop`), o `SpooledTemporaryFile` do
  Python. A montagem do S3 usa o mesmo, com 8 MiB. Sem `tempfile`: o que
  usamos dele são dez linhas.
- **Timeout por pedaço do corpo** com `tokio::time::timeout` em cada
  `frame()`, o `asyncio.wait_for` do Python; desconexão no meio do corpo é
  `400` vazio (`DeliberateStatus`), o `ClientDisconnect` do Starlette.
- **NFC: depender do `unicode-normalization`** 0.1.26 (sem default
  features, já no lock por transitiva). Normalização é tabela Unicode com
  composição canônica: engenharia real, não *wrapper*. `isalnum` não veio
  junto: o `char::is_alphanumeric` da std difere só nas marcas
  `Other_Alphabetic` (D11), e uma tabela de categoria para isso seria
  dependência por uma linha de comportamento.
- **Relógio injetado** (`TusRouterOptions::clock`, o `WallClock` do
  storage); o id aleatório (`getrandom`, 24 bytes em base64 URL-safe) não:
  o teste aprende o par id Python ↔ id Rust a cada `201` e traduz URLs,
  respostas e estado.

**Por quê:** um upload começado no serviço FastAPI tem de continuar no
serviço Rust, então o registro (`<id>.json` no disco, `info.json` no bucket), o layout do disco e
do bucket e o digest da `Idempotency-Key` são os do Python byte a byte.

**Consequências:**

- Contrato: `scripts/python_storage_tus_fixtures.py` grava
  `tests/fixtures/storage_tus.json` com relógio fixo: codecs e registros
  (`models`), as 13 exceções, 82 requisições sobre o `LocalTusStore` com os
  arquivos e as chamadas do `on_complete` depois de cada uma
  (`tests/storage_tus_contract.rs`), 17 chamadas diretas ao store e 18
  requisições sobre o `S3TusStore` no MinIO descartável, com cada objeto do
  bucket (`tests/storage_tus_minio_contract.rs`, bucket `tus-contract`).
- O que o gravador não alcança pelo `TestClient` (lock segurado, corpo
  parado, corpo quebrado, chunk acima do *spool*) roda só no Rust, no mesmo
  arquivo de contrato.
- A ordem das checagens de cada rota é a do Python (dependência do usuário
  antes da versão), então a mesma requisição inválida dá o mesmo erro.

## D41 — Passkeys: CBOR do `fido2` à mão, verificação em `p256`, `ed25519-dalek` e `rsa` 0.10 (2026-12-06)

**Decisão:** o WebAuthn é porte de `tempest_fastapi_sdk/auth/webauthn.py`,
das rotas de passkey de `auth/router.py` e do model
`user_webauthn_credential_model` da 0.385.0, na feature nova `webauthn`
(`auth` + três crates opcionais), em `auth/webauthn/` (`cbor`, `cose`,
`data`, `rpid`, `store`, `service`), `auth/router/webauthn.rs` e
`auth/schemas/webauthn.rs`. O que o Python tira do `fido2` 2.2.1 é portado
no tamanho em que o SDK o usa.

- **`webauthn-rs` 0.6: não.** Tem opções, estado e formato de credencial
  próprios (o `Passkey` serializado pelo `serde`): não lê nem grava o
  `credential_data` que o `fido2` grava (AAGUID + tamanho + id + COSE em
  CBOR canônico), não monta as opções que o Python devolve byte a byte e
  não guarda o estado no JSON `{"challenge", "user_verification"}` que um
  Redis compartilhado precisa ler dos dois lados. Puxa `x509-parser`,
  `der-parser`, `nom`, `serde_cbor_2` e `crypto-glue` para usarmos a
  verificação de três algoritmos. Pelas perguntas da regra de dependência:
  restringe mais (formato de linha e de estado) do que entrega.
- **`ciborium`: não.** Última versão em 2024-01, reprova na D9; e o que
  precisamos é o CBOR **do `fido2`**: ordem canônica das chaves (tipo maior,
  tamanho, bytes), tipo 7 só para `true`/`false`, recusa de byte string
  truncada. São 197 linhas de `cbor.py`; o porte tem o mesmo tamanho e é
  exercido pelo contrato (o `credential_data` gravado é comparado byte a
  byte).
- **Assinatura: depender.** É cripto de verdade. `p256` 0.14 (`ecdsa`,
  `std`), `ed25519-dalek` 3.0 (sem default features) e `rsa` 0.10
  (`std`, `pkcs1v15`), todos do RustCrypto e com o `crypto-bigint` 0.7 em
  comum. Os três passam no `make audit-crates` (entraram em
  `PLANNED_CRATES` no lugar do `webauthn-rs`).
- **O `rsa` e a RUSTSEC-2023-0071.** A advisory (Marvin, canal lateral de
  tempo na operação com a **chave privada**) tem correção desde o `rsa`
  0.10.0 (`patched = [">= 0.10.0"]` no advisory-db). E o relying party só
  verifica: a chave privada nunca está no servidor, então a operação da
  advisory nem existe aqui. Verificar RS256 é aceitável; o JWT continua só
  HMAC (a linha da D11 ganhou a nota).
- **Algoritmos: três.** ES256, EdDSA (Ed25519) e RS256 cobrem as chaves de
  segurança, o Windows Hello e as passkeys de Apple e Google. ES384, ES512,
  PS256 e ML-DSA, que o Python oferece porque o `cryptography` verifica,
  ficam fora das opções e são recusados no registro (D11).
- **Origem:** `AUTH_WEBAUTHN_ALLOWED_ORIGINS` compara texto; vazio, é o
  `verify_rp_id` do `fido2`, que consulta a lista de sufixos públicos. A
  lista é a que o `fido2` empacota (MPL-2.0, arquivo de dados), copiada
  pelo `make fixtures` para `src/auth/webauthn/public_suffix_list.dat` e
  vigiada pelo `make fixtures-check`: os dois SDKs julgam o mesmo
  `RP_ID` com a mesma lista.
- **Estado da cerimônia** atrás do trait `WebAuthnChallengeStore`, em
  memória (relógio injetável, como o `time.monotonic` do Python) ou em
  Redis (feature `cache`, `SET ... EX` e `GETDEL`, o JSON do `json.dumps`).
- **`revoke_user_passkeys(session, user_id)`** ganhou a sessão: apaga as
  linhas na transação do chamador, como o `delete` do Python antes do
  commit, e depois roda os `add_passkey_revoker`. Liga por
  `UserAuthServiceOptions::webauthn_credentials` ou ao construir o
  `WebAuthnService`.
- **O registro reautentica** com o `SecondFactor` do router (D35): senha,
  depois código para conta inscrita, gasto e commitado antes do desafio,
  no orçamento `mfa:<id>`.

**Por quê:** a paridade aqui é de dado. Uma credencial registrada num
serviço Python tem de verificar no Rust que o substitui, e uma cerimônia
começada num deve terminar no outro pelo Redis; isso fixa o formato da
linha, do estado e das opções, e só um porte do recorte do `fido2` o
garante. A cripto vem de crates auditados; o resto é formato.

**Consequências:**

- Contrato: `scripts/python_auth_webauthn_fixtures.py` grava
  `tests/fixtures/auth_webauthn.json` com um autenticador falso
  determinístico (chaves P-256, Ed25519 e RSA 2048 fixas, ECDSA RFC 6979,
  desafio `n` feito do byte `n`): 3 cenários, 114 passos (109 requisições,
  2 chamadas de `revoke_user_passkeys`, 3 escritas diretas) e as linhas de
  usuário, refresh e credencial ao fim de cada um, mais os comandos do
  `RedisWebAuthnChallengeStore`. `tests/auth_webauthn_contract.rs` compara
  status, `Set-Cookie`, corpo e linhas; o Redis roda no banco 11.
- O `make_auth_router` recebe opções, não um serviço pronto (D11).
- `revoke_user_passkeys` mudou de assinatura (ganhou `session`): os três
  chamadores do serviço passam a sessão que já tinham.
- Fora: atestação (o Python usa `attestation=None` do `fido2`, que não
  checa o `attStmt`), extensões e as páginas HTML de passkey.

## D42 — Fila: RabbitMQ sobre o `lapin`, sem TLS, RabbitMQ descartável com a management API (2026-12-06)

**Decisão:** o porte do `tempest_fastapi_sdk.queue` (0.385.0) entra na
feature `queue` com o transporte RabbitMQ só, sobre o `lapin` 4.12.3
(`default-features = false`, `features = ["tokio"]`). `futures-core`
(sem default) entra para ler o `Consumer` do `lapin`, que é `Stream`.

- **`lapin` contra `amqprs`.** O `amqprs` 2.1.5 é menor (~19 crates contra
  ~57 do `lapin`, que traz `url`/`idna`/`icu`) e nativo de tokio, mas a
  confirmação do publisher é só por *callback*, e tem ~105 mil downloads
  recentes contra 2,6 milhões. O
  `lapin` dá `PublisherConfirm` aguardável, `basic_get`, `Confirmation` com
  a mensagem devolvida (`mandatory`) e é o cliente AMQP de referência. AMQP
  0-9-1 é protocolo: engenharia real, não *wrapper*. O resolver escolheu a
  4.12.3 porque a 4.13 pede Rust 1.89 e o workspace mira 1.88.
- **Sem TLS.** Os backends TLS do `lapin` trazem `rustls`/`native-tls` com
  as próprias features; `amqps://` fica para quando houver necessidade,
  como o `rediss://` (D28).
- **`MessageBroker` concreto**, não trait: um transporte só. Consumidor é
  `on` (closure tipada) ou o trait `Consumer` (uma forma, no lugar das duas
  do Python). Middlewares são trait de objeto (`ConsumeMiddleware` com
  `Next`), primeiro adicionado por fora, como no FastStream.
- **O contrato é o broker, não o FastStream.** O que importa para dois
  serviços conversarem é o que fica no RabbitMQ: corpo, headers,
  propriedades, filas com argumentos, exchanges, bindings, `x-death`.
  `scripts/with_rabbitmq.sh` sobe `rabbitmq:4-management-alpine` (4.4.1,
  fixado por digest) com nome `trs-rabbitmq-<worktree>`, portas aleatórias
  no loopback, e o remove no fim; nunca usa um RabbitMQ que já esteja
  rodando. A management API lê de volta topologia e mensagens; cada cenário
  roda num vhost próprio, criado e apagado (o gravador usa `<cenário>`, o
  teste `rust.<cenário>`).
- **Fora:** os transportes Redis, Kafka e NATS do FastStream (cada um é um
  cliente e um contrato próprios, sem demanda hoje), os botões de Kafka
  (`group_id`, `auto_offset_reset`, `key`, `OffsetResetEnum`,
  `kafka_from_settings`), `QueueMetrics`/`enable_metrics` (chega com o
  Prometheus, 0.5), `publisher()` (devolve o objeto do FastStream),
  `lifespan`/`broker_dependency` e `AsyncQueueManager`/`AsyncBrokerManager`
  (o ciclo de vida é `connect`/`disconnect` do serviço). `TransportEnum` e
  `unsupported_fields`/`require_supported` existem para um spec ser
  conferido contra os outros transportes com as mensagens do Python.

**Por quê:** um evento publicado pelo serviço FastAPI precisa ser consumido
pelo Rust e vice-versa, na mesma fila, com o mesmo dead-letter e o mesmo
orçamento de retentativa.

**Consequências:**

- Contrato: `scripts/python_queue_fixtures.py` grava `tests/fixtures/queue.json`
  (131 casos sem broker e 10 passos do `RedisDedupStore` com o Redis depois
  de cada um) e `scripts/python_queue_rabbitmq_fixtures.py` grava
  `tests/fixtures/queue_rabbitmq.json` (15 publicações, 5 topologias, 9
  consumos, dedup, dead-letter, retentativa e replay) contra o RabbitMQ
  descartável. UUID, hora do `x-death` e `timestamp` recente viram
  marcadores; duas gravações seguidas saem iguais (`cmp`).
- Defeito do Python achado no porte: o orçamento de retentativa nunca
  termina (D11). O Rust move a mensagem para `<canal>.dead`.
- `app_id` difere (D11), então um consumidor que filtre por ele vê a origem.

## D43 — Operação: checks por `CheckContext`, formato Prometheus à mão, router de logs sobre funções públicas (2026-12-06)

**Decisão:** a fatia de operação da 0.5 é porte de `checks/` (`builtins`,
`messages`, `registry`), de `api/routers/metrics.py` e de
`api/routers/logs.py` da 0.385.0.

- **`checks`** (sem feature, como no Python) em `src/checks/`. O contexto é o
  trait `CheckContext` (`attribute`, `declared_default`), implementado para
  todo `BaseAppSettings` (feature `settings`) e para `serde_json::Map`. O
  `declared_default` de um struct de settings refaz o parse a partir do
  próprio `model_dump` sem a variável: é o default que o derive aplicaria.
  `default_registry()` registra os cinco checks embutidos na primeira vez.
- **Prometheus à mão, sem o crate `prometheus-client`.** O 0.26 (o mais
  novo) só escreve OpenMetrics: `# EOF` no fim, contador inteiro como `1`,
  float pelo `dtoa`, `_created` só quando pedido. O `prometheus` (tikv)
  escreve o texto 0.0.4, mas ordena as famílias por nome e formata `1` sem
  `.0`. O contrato é o `generate_latest` do `prometheus_client` byte a byte
  (`repr` do Python, `floatToGoString`, séries `_created` em gauge à parte,
  escape de label e de HELP, nome fora do conjunto clássico trocado por
  `_`). Pelas perguntas da regra de dependência: o que o crate faria (três
  tipos de métrica e o texto) é menor que o pós-processamento para desfazer
  o formato dele. São três tipos (`Counter`, `Gauge`, `Histogram`), o
  registry e o texto, em `src/api/metrics/`, feature `prometheus` (o nome do
  extra) sobre `api`. `prometheus-client` saiu do `PLANNED_CRATES`.
- **Relógios injetáveis.** O `_created` lê o relógio do registry
  (`CollectorRegistry::with_clock`), o `time.time()` do Python; a latência
  lê `PrometheusMiddlewareOptions::clock`, o `time.perf_counter`. Os dois
  são lidos nos mesmos pontos e na mesma ordem do Python, e o contrato
  repete os relógios roteirizados da fixture.
- **`path` pelo `MatchedPath`.** O middleware vai em `Router::layer`, depois
  das rotas: vê o template e também o fallback (`<unmatched>`). Resposta
  abandonada conta como `500`, como o `finally` do Python.
- **Logs.** As funções de arquivo (`read_log_entries`, `clear_log_files`,
  `resolve_log_files`, `rotated_log_files`, os dois exportadores) ficam no
  `core` (sem feature); o router (`make_logs_router`) e o
  `RouteDependency` no `api`; `LogEntrySchema` e `LogFilesClearedSchema` no
  `schemas`. A leitura repete o modo texto do Python (`\n`, `\r\n` e `\r`
  terminam linha), o teto por arquivo com os backups e a ordem dos backups
  (mtime, número, data invertida).
- **Ajustes no que já existia.** `literal` / `enum_member` saíram de
  `settings::values` para `schemas::input` (o `LogSource` precisa deles sem
  a feature `settings`); `dumps_compact` vale também com `api`; o
  `python::dumps_indent` é o `json.dumps(indent=2)`; o `TokenAuth` não põe
  mais `no-store` num `422` de validação de query, que no Python é erro
  levantado.

**Por quê:** a métrica e o log são lidos por ferramentas (Prometheus,
Grafana, scripts) que já leem o serviço Python. O formato tem de ser o
mesmo para o painel e o alerta não mudarem na troca de backend.

**Consequências:**

- Contrato: `scripts/python_checks_fixtures.py`,
  `scripts/python_metrics_fixtures.py` e `scripts/python_logs_fixtures.py`
  gravam `tests/fixtures/checks.json`, `metrics.json` e `logs.json`;
  `tests/checks_contract.rs`, `tests/metrics_contract.rs` e
  `tests/logs_contract.rs` comparam mensagem, exposição, status, cabeçalho,
  corpo e o diretório depois de cada `DELETE`.
- Os quatro casos em que o `/logs` do Python responde `500` e o Rust pula a
  linha entram na D11.
- Fora: a CLI (`tempest check-config`, `doctor`), que é outra fatia; as
  métricas de `genai`, `modelops` e `tasks`, que chegam com os módulos; os
  tipos `Summary`, `Info` e `Enum` e os exemplares do `prometheus_client`,
  que o SDK não expõe; o modo multiprocesso.

## D44 — Tarefas: TaskIQ byte a byte sobre o `lapin` e o `redis`, `pycron` portado (2026-12-06)

**Decisão:** o porte do `tempest_fastapi_sdk.tasks` (0.385.0) entra nas
features `tasks` (memória e RabbitMQ, sobre o `lapin` da D42) e
`tasks-redis` (`tasks` + `cache`: Redis Streams, resultados no Redis e o
lease). Nenhum crate novo.

- **O contrato é o do TaskIQ, não o do apalis.** O plano antigo dizia
  "TaskIQ ≈ apalis"; o apalis tem formato de job próprio, e um worker
  Python não leria o que ele grava. O que dois serviços precisam combinar
  é o que fica no broker: a mensagem (`json.dumps` do `TaskiqMessage`,
  `ensure_ascii`, separadores padrão, labels como texto mais
  `labels_types`), a topologia e os headers do `taskiq-aio-pika` 0.6.0
  (exchange topic `taskiq`, fila quorum `taskiq` com dead-letter em
  `taskiq.dead_letter`, `delivery_mode` 2, `priority` da label), a entrada
  `XADD taskiq * data <corpo>` do `taskiq-redis` 1.2.3, o resultado
  (`TaskiqResult` do `JSONSerializer`, chave `tempest:results:<id>`,
  `EX 86400`) e o lease (`SET NX PX` e os scripts Lua de renovar e soltar
  do `redis-py`). O receptor segue o `Receiver.callback` do TaskIQ 0.12.6:
  mensagem ilegível ou de tarefa desconhecida fica sem ack, as labels
  registradas entram sob as da mensagem, `timeout`, `ack_type`, o
  `SimpleRetryMiddleware` (mesmo id, `_retries` somado, sem resultado
  enquanto houver retentativa) e o dead-letter de `_is_terminal_failure`.
- **Cron: porte do `pycron` 3.2.0, não `cron` nem `croner`.** Os dois
  crates têm semântica de Quartz/Vixie diferente da do `pycron`: dia do
  mês e dia da semana em OU só quando nenhum é `*`, `a-b/n` contando de
  `a`, faixa de dia que dá a volta (`SAT-MON`), nomes, `*/n` pelo módulo
  do Python e cinco campos separados por espaço único. O que o agendador
  precisa é responder "dispara neste minuto?" igual ao Python (o teste
  confere 391 casos), e `next_runs` é o mesmo laço minuto a minuto. Um crate
  traria a semântica errada e um `upper bound` a mais.
- **Offset fixo só.** `cron_offset` aceita `±HH:MM` e `CronOffsetEnum`;
  chave IANA exigiria o `chrono-tz` (base de fusos embutida) para um uso
  que o Python já condiciona ao `tzdata`. Fica para quando houver pedido
  (D11).
- **`TaskQueue` concreto com transporte em `enum`.** Três transportes
  fixos (memória, `AmqpTransport`, `StreamTransport`), sem trait público de
  broker; `ResultBackend`, `DeadLetterSink`, `SchedulerLock` e
  `ProgressSink` são traits de objeto, porque é ali que o serviço pluga o
  que é dele. O corpo da tarefa é `Fn(TaskCall) -> Future<Result<Value,
  TaskError>>`: sem a conversão de parâmetros pela anotação do TaskIQ
  (D11).
- **`serde_json` com `float_roundtrip`.** O parser padrão do `serde_json`
  erra o último dígito de alguns `float` (`0.9805068226120859` lia como
  `0.980506822612086`); o `json.loads` arredonda certo. Como `args` e
  `kwargs` cruzam a fronteira, a feature vale para o crate inteiro.
- **Fora (ficam para quando houver demanda):** `JobStore` e os estágios
  (`jobs.py`/`stages.py`, sobre SeaORM), o modelo e o admin de dead-letter
  (`dead_letter.py`), `TaskDef`/`task_method` (`oop.py`), `TaskMetrics`
  (Prometheus, agora possível com a D43), os hooks
  `on_startup`/`on_shutdown`/`use`, `lifespan`, as fachadas
  `AsyncTaskBrokerManager`/`AsyncTaskScheduler` (`manager.py`,
  `scheduler.py`), as chaves de progresso no Redis, o serializador `pickle`,
  a fila de atraso do RabbitMQ (`delay` sem fila configurada é
  `TaskQueueError::Send`, como no Python) e o módulo
  `python -m ...heartbeat` (o healthcheck chama `is_heartbeat_fresh`).

**Por quê:** a API enfileira em Rust e o worker roda em Python, ou o
contrário, durante a migração; os dois precisam ler o broker um do outro,
e só uma réplica, de qualquer dos dois, pode agendar.

**Consequências:**

- Contrato: `scripts/python_tasks_fixtures.py` grava
  `tests/fixtures/tasks.json` (labels, mensagens, decodificação, cron,
  `SchedulerLoop`, resultados, retentativa, progresso, heartbeat) e
  `scripts/python_tasks_broker_fixtures.py` grava
  `tests/fixtures/tasks_broker.json` contra o RabbitMQ e o Redis
  descartáveis (bancos 12, 13 e 14). Ids de tarefa vêm de um contador,
  `message_id`, `execution_time`, o scope do anyio e o token do lease
  viram marcadores; duas gravações seguidas saem iguais (`cmp`).
- Defeitos do Python achados no porte: `*/0` derruba o agendador inteiro
  (D11) e mensagem de tarefa desconhecida nunca recebe ack, voltando à fila
  a cada reconexão (o Rust faz igual, por compatibilidade).

## D49 — `text` e `reviews` portados; `asyncapi` removido (2026-12-06)

**Decisão:** da 0.8 entram adiantados `text` (sem feature) e `reviews`
(feature `db`, router com `api`), portados da 0.385.0. `asyncapi` sai do
roadmap, pelo mesmo motivo do `openapi`.

- **`asyncapi` não gera documento.** O módulo Python
  (`asyncapi/{loader,parse,ir,emit_stream,generate}.py`) lê um documento
  AsyncAPI 3 e **escreve código Python**: um cliente `websockets` tipado
  (`stream.py`), os payloads Pydantic (`schemas.py`, pelo
  `openapi.emit_schemas`) e o barrel, para o `tempest asyncapi-client`. A
  metade dos schemas é o parser do `openapi` (`_Parser`, 2.082 linhas) e a
  nomeação de classe Python. Não há no SDK Python nada que gere o documento
  a partir da fila, do SSE ou do WebSocket (`grep -rn asyncapi` na 0.385.0:
  só o módulo, a CLI, a menção ao AsyncAPI do FastStream em
  `queue/broker.py` e o cliente gerado do `zap_ws`). Quem gera documento é o
  `tempest-express-sdk` (`src/asyncapi/registry.ts`, `mount.ts`). Gerar
  código Python a partir do Rust não tem par no escopo do crate (D9, o
  mesmo motivo do `openapi`), e um gerador de documento a partir do
  `queue` não teria referência Python para o contrato. Se um gerador de
  documento AsyncAPI for desejado, é uma decisão nova, com o
  `tempest-express-sdk` como referência, e o ponto de extensão natural é o
  `QueueSpec` do `queue` (D42) mais o router de SSE/WebSocket que ainda não
  está na `main`.
- **`text`: tabela Unicode do Python, não a do Rust.** O Python fixado traz
  o Unicode 15.1; o `std` do Rust 1.96, um mais novo. O
  `scripts/python_text_fixtures.py` grava em
  `src/text/unicode_tables.json` (lido uma vez, por `LazyLock`) os pontos
  atribuídos, os `str.isalnum` (o `[^\W_]` do tokenizador) e as 297
  exceções em que `casefold` difere de `lower`. Ponto que o Python não
  conhece passa sem mudança. A decomposição NFKD e a classe combinatória
  vêm do `unicode-normalization` (já na árvore desde a D40), que deixou de
  ser opcional: o `text` é base no Python. Pela política de estabilidade do
  Unicode, decomposição e classe de um ponto já atribuído não mudam; o
  contrato prova isso nos 1.112.064 pontos de código (SHA-256 de
  `strip_accents` e `normalize_text` de cada um).
- **`text`: posições em caracteres.** `Token::start`/`end`, comprimentos e
  distância contam *code points*, como o Python; `Token::original` evita o
  recorte. `levenshtein(left, right, limit: Option<usize>)` leva o único
  *kwarg* como `Option`, sem struct; `FuzzyIndex::search` leva
  `SearchOptions { limit, cutoff }` (D3) e devolve `CutoffError` com a
  mensagem do `ValueError`. `trigrams` devolve `BTreeSet` (o `frozenset`
  em ordem).
- **`reviews`: tabelas pelo `#[model]`, como a D39.** `#[model(comment)]` e
  `#[model(rating)]` injetam as colunas, tipos e índices do Python e
  implementam `BaseCommentModel` / `BaseRatingModel`; o serviço lê e grava
  as colunas pelo nome. `make_comment_model` / `make_rating_model` não têm
  par (criam classe em runtime): a FK para o usuário é `Relation` do
  serviço, e `rating_unique_index` monta o `uq_rating_target_user`.
  `ReviewService<'c, Cm, Rm, C>` embute os dois `BaseRepository` (D13).
- **`reviews`: o router valida como o FastAPI.** O `current_user_id`
  (`ReviewsCurrentUserId`, como o do tus) roda antes de qualquer validação:
  anônimo leva `401` mesmo com caminho e corpo inválidos. Depois os erros de
  caminho (`target_id` UUID), query (`page`, `page_size`) e corpo voltam
  juntos num `422`, nessa ordem. O `service_factory` é
  `Fn() -> ReviewService<'static, ...>` sobre o pool (o `session_factory`
  do Python some: o `DatabaseConnection` já é o pool).
- **Ajuste no que já existia.** `json_invalid` de um literal mal escrito
  (`not json`, `trux`) reportava a posição do caractere que quebrou
  o literal (`1`); agora reporta onde o valor começa (`0`), como o `json`
  do Python (`api::extract::literal_start`). O texto de `ctx.error`
  continua o do `serde_json` (D11).

**Por quê:** o `text` e o `reviews` são lógica de domínio sem dependência
nova que pesa, e o contrato prova os dois contra o Python. O `asyncapi`
seria um gerador de código Python dentro de um crate Rust.

**Consequências:**

- Contrato: `scripts/python_text_fixtures.py` grava
  `tests/fixtures/text.json` (o hash dos 1.112.064 pontos, 18 textos, 315
  pares de distância com 6 limites cada, 132 `max_edits`, 20 buscas e 6
  consultas exatas sobre 17 entradas no `FuzzyIndex`;
  `tests/text_contract.rs`) e a tabela
  `src/text/unicode_tables.json`; `scripts/python_reviews_fixtures.py`
  grava `tests/fixtures/reviews.json` (40 requisições ao router num app
  FastAPI sobre SQLite, com status e corpo; 5 chamadas ao serviço; colunas
  e constraints; `tests/reviews_contract.rs`). Ids gerados e instantes
  viram marcadores (`<id:N>`, `<ts:FORMA>`) dos dois lados.
- `asyncapi` vai para `removido` no `MAPPING` do `parity_table.py`.
- Bug do Python registrado no relatório: `page_size=0` no
  `list_comments` responde `500` (`ZeroDivisionError`), e negativo devolve
  todas as linhas no SQLite.

## D46 — Privacidade: esquema como `TableMetadata`, consultas sobre `sea_query`, storage por trait de objeto (2026-12-06)

**Decisão:** o porte do `tempest_fastapi_sdk.privacy` (0.385.0) vira o módulo
`privacy`, sem feature própria (o Python não tem extra): o `SubjectGraph` e o
esquema ficam atrás de `db`, o `SubjectObjectStorage` atrás de `storage`.

- **`MetaData` vira `Vec<TableMetadata>`.** O `SeaORM` não guarda registro de
  todas as entidades. `TableMetadata::of::<E>()` lê da entidade as colunas
  (tipo, nulidade, chave primária) e toda relação que o próprio `SeaORM`
  transforma em `FOREIGN KEY` no DDL (`!is_owner && !skip_fk`), com o
  `on_delete`. As tabelas do SDK não declaram relação (a chave fica na
  migration, D31), então `with_foreign_key` acrescenta a chave à mão. O
  `info={"secret": True}` do Python vira `ColumnMetadata::secret`
  (`with_secret`); `SECRET_INFO_KEY` não tem equivalente.
- **`OnDeleteAction` próprio.** O `ForeignKeyAction` do `sea_query` não é
  `PartialEq` e é `non_exhaustive`; o enum do crate fecha as cinco ações com
  a grafia do `_ondelete` do Python.
- **Consulta sobre `sea_query`, conversão por tipo de coluna.** A condição é
  a do Python (`IN (SELECT ...)` aninhado, tupla para chave composta, ciclo
  cortado pelo caminho, `value_matches` como `OR`), sobre qualquer
  `ConnectionTrait` (pool ou transação). Cada coluna é lida pelo
  `ColumnType` e escrita pelo `python_json` do `db` (o `_jsonable` do
  Python); decimal sai com a escala da coluna (`"19.90"`), bytes em base64.
  O `python_json` passou a escrever hora com seis casas de fração, como o
  `str(time)` do Python (o `Display` do `chrono` escrevia `.250`).
- **Sem *flush* nem *commit*.** `erase` executa os `DELETE` na conexão
  recebida e devolve o `count`; quem quer desfazer passa uma transação.
- **Storage por trait de objeto.** `SubjectStorageClient` repete as nove
  chamadas do protocolo do Python com as assinaturas dos clientes Rust e é
  implementado, por uma macro, para `LocalObjectStorageClient` e
  `AsyncMinioClient`. O `TusObjectClient` (D40) é outro protocolo, com
  outras chamadas, e continua separado. `SubjectErasureError` é uma
  variante nova de `StorageError` (`SubjectErasure`), que já fecha os erros
  do storage num enum.
- **Opções por método (D3):** `SubjectGraphOptions`, `SubjectValues` (o
  `values=`), `SubjectObjectStorageOptions`, `SubjectPutOptions`,
  `SubjectPresignOptions`, `SubjectPresignPutOptions`,
  `SubjectPresignPostOptions` e `SubjectReadOptions`.

**Por quê:** exportação e exclusão do titular são obrigação legal, e a prova
de que a exclusão alcançou tudo é a contagem por tabela. Ler o esquema das
entidades mantém a regra do Python: tabela nova com cascata até a raiz entra
na exportação sem configuração.

**Consequências:**

- Contrato: `scripts/python_privacy_fixtures.py` grava
  `tests/fixtures/privacy.json`: o esquema de 11 tabelas (tipos de coluna
  do `_jsonable`, chave composta, auto-referência, `SET NULL` retido,
  convite por valor, chave `NO ACTION` dentro do fecho), a semente, 2 grafos × 13 cenários de `export`,
  `count` e `erase` com as linhas inteiras de toda tabela depois de cada
  `erase`, 2 casos de `violations` (6 e 10 problemas), 5 erros, e 30 passos
  do `SubjectObjectStorage` sobre o storage local (links assinados no mesmo
  instante, arquivos deixados no disco) mais o erro de exclusão recusada.
  `tests/privacy_contract.rs` compara também `TableMetadata::of` com o que
  o SQLAlchemy lê da tabela; `tests/privacy_storage_contract.rs` cobre o
  storage.
- Desvios na D11: offset de `DateTime(timezone=True)` no SQLite,
  `value_matches` na raiz, `root` só por nome e `presign*` síncronos.
- O `FakeObjectStorageClient` do `testing` do Python não foi portado: o
  `LocalObjectStorageClient` num diretório temporário faz o papel.
- `app_errors` (967 linhas: model, schemas, service, router e o
  `app_error_alert` que a D23 deixou pendente) fica para uma fatia própria: a
  prioridade desta foi a exportação e a exclusão do titular.

## D50 — Salas multiplayer e prévia de links: tempo real atrás de `RoomPeer`, desenho atrás de `ShareCardRenderer` (2026-12-06)

**Decisão:** `rooms` e `share` da 0.385.0 são portados como núcleo de
domínio, com o transporte e o desenho atrás de trait.

- **`rooms`** (feature `rooms`) em `src/rooms/`: `RoomPolicy`,
  `RoomRegistry` (salas em memória, `Arc<Mutex>`, a janela de reconexão
  numa task tokio), `RoomSession` (o protocolo JSON + binário) e o servidor
  TCP (`serve_game_rooms_tcp`, `TcpRoomPeer`, `encode_frame`/`read_frame`).
  O transporte é o trait `RoomPeer` (`send_json`, `send_bytes`, `close`):
  o TCP o implementa aqui.
- **O endpoint WebSocket fica para o porte de `websockets`.**
  `make_game_room_router`, `WebSocketRoomPeer`,
  `make_jwt_room_identity_resolver`, `UNAUTHORIZED_CLOSE_CODE` e
  `DEFAULT_GAME_ROOM_PATH` dependem do heartbeat e do resolvedor de bearer
  do `websockets`, portado em paralelo por outro agente. Quando ele entrar,
  o `WebSocketRoomPeer` é um `RoomPeer` e o laço do endpoint é o mesmo do
  TCP; nada no registry muda.
- **`share`** (feature `share`, sobre `api`) em `src/share/`: schemas
  (`urlsplit` do Python reimplementado, NFKC pelo `unicode-normalization`),
  `render_share_page` (o `html.escape` byte a byte) e `make_share_router`
  (página, `HEAD`, `og.png` com `ETag` fraco e `304`). O desenho é o trait
  `ShareCardRenderer` (`fingerprint`, `render`), chamado em
  `spawn_blocking`.
- **O desenho do Pillow não foi portado.** O `ShareCardRenderer` concreto,
  `ShareFrameRenderer`, `render_qr`, `LAYOUTS`, `MAX_PHOTO_PIXELS` e as
  constantes de QR pedem crates de imagem, fonte e QR, e pixel não se
  compara byte a byte com o Pillow: o contrato seria outro. Entram como
  fatia própria se um serviço pedir.
- **Ajustes no que já existia.** `http_cache` saiu de `storage` para
  `api` (o `share` lê o `If-None-Match` sem a feature `storage`);
  `enum_member` vale também com `share`; `dumps_compact` e
  `compare_digest` com `rooms`; `quote` com `share`. O
  `#[derive(Schema)]` ganhou `#[schema(validate = path)]` e
  `#[schema(before = path)]`, o `field_validator` do Pydantic.

**Por quê:** o valor dos dois módulos está no protocolo (o que o cliente de
jogo e o robô do mensageiro leem), e esse é comparável byte a byte. O
transporte WebSocket é de outra fatia em andamento; o desenho é pixel.

**Consequências:**

- Contrato: `scripts/python_rooms_fixtures.py` grava
  `tests/fixtures/rooms.json` com 10 cenários sobre TCP real (cada frame
  dos clientes, com `$code0`, `$player0` e `$token0` no lugar dos valores
  aleatórios), os frames, as mensagens de política e de servidor;
  `scripts/python_share_fixtures.py` grava `tests/fixtures/share.json` com
  URLs, schemas, páginas, ETags e as respostas dos routers, com um renderer
  stub nos dois lados (`fingerprint` fixo, `PNG:<title>`).
- `tests/rooms_contract.rs` e `tests/share_contract.rs` comparam.
- Bug do Python achado: `allowed_message_types` com `data.type` não
  hasheável derruba a conexão (`TypeError` não pego); a linha está na D11.

## D48 — Páginas de auth, introspecção e Firebase: templates do Python, `HttpClient` e JWKS (2026-12-06)

**Decisão:** o resto do `auth` da 0.385.0 (`auth/pages.py`,
`auth/page_renderer.py`, `auth/form_csrf.py`, `auth/introspection.py`,
`auth/firebase.py` e `auth/templates/`) vira, no Rust:

- **Páginas** em `auth::pages` (`make_auth_pages_router`, features
  `sessions` + `email` + `db`) e as páginas dos links do e-mail em
  `auth/router/backend_links.rs`, montadas pelo `make_auth_router` com
  `AUTH_BACKEND_LINKS` (pede `email`; sem ela o router entra em pânico na
  montagem, como a configuração impossível da D36). O HTML é o do Python
  byte a byte: os 31 templates (`_auth_layout.html` e 15 páginas por
  idioma) são **os arquivos do Python**, copiados pelo `make fixtures` para
  `src/email/templates/` e vigiados pelo `make fixtures-check`;
  `email/bundled.rs` os embute.
- **`render_auth_page` não ganha função.** É o `EmailTemplates::render` com
  o idioma da página: mesma busca (`template_dir`, depois o embutido, por
  idioma). O que o Jinja2 faz e o minijinja não, o `dict.get(chave,
  padrão)` que os templates chamam, entrou como *unknown method callback* do
  ambiente, não como template reescrito.
- **`FormCSRF` vira `auth::form_csrf::FormCsrf`** (feature `api`): o
  *double-submit* do Python, com o prefixo `__Host-` quando o cookie é
  `Secure`, comparação em tempo constante e o token injetável
  (`with_token_factory`) que o contrato fixa.
- **Introspecção** em `auth::introspection` (`auth` + `api` + `http`),
  sobre o `HttpClient` da D30 com uma tentativa, *breaker* desligado e sem
  `X-Request-ID`: é o `httpx.AsyncClient` cru do Python. Cache por instância
  num relógio monotônico injetável. Extractors `IntrospectionClaims` e
  `IntrospectionUser` com a configuração em `Extension` (D15).
- **Firebase** em `auth::firebase`, feature nova `firebase` (`auth` + `api`
  + `http` + `rsa`). O `firebase_admin` não tem par em Rust; as checagens
  do `verify_id_token` (as do `_JWTVerifier` e as do
  `google.auth.jwt.decode`) foram portadas na ordem em que rodam, porque a
  ordem decide a resposta (um token malformado com o endpoint fora do ar é
  `INVALID`, não `UNAVAILABLE`). A assinatura é RS256 no `rsa` 0.10 que a
  D41 já trouxe (só verificação: a RUSTSEC-2023-0071 é sobre a chave
  privada). As chaves vêm do **JWKS** do Google, não dos certificados X.509
  do Python: o JWKS dá `n`/`e` direto, e o X.509 pediria um *parser* DER
  (`x509-cert` e família) só para tirar a mesma chave. Cache pelo
  `max-age` da resposta, como o `cachecontrol` do Python.

**Por quê:** o contrato é o HTML byte a byte e as respostas das
dependências. Copiar os templates (em vez de reescrever) e repetir a ordem
das checagens é o que torna isso verificável; depender do JWKS é o que
evita uma árvore de crates de ASN.1 para ler duas chaves.

**Consequências:**

- Contrato: `scripts/python_auth_pages_fixtures.py`,
  `scripts/python_auth_introspection_fixtures.py` e
  `scripts/python_auth_firebase_fixtures.py` gravam
  `tests/fixtures/auth_pages.json`, `auth_introspection.json` e
  `auth_firebase.json`. O do Firebase roda o `firebase_admin` de verdade
  com duas chaves RSA derivadas de um gerador com semente (nenhuma chave
  no repositório) e o relógio do `google.auth` fixo; o lado Rust serve o
  JWKS das mesmas chaves num servidor local. Nenhum teste sai para a rede.
- `bearer_credentials` passou a `pub(crate)`; `python::parse_uuid` é o
  `uuid.UUID(texto)` do Python, que a introspecção usa no `sub`.
- `DeliberateStatus` (o marcador que impede o handler de exceções de trocar
  um `403` sem corpo) vale também para as páginas.
- Fora: página de passkey (o Python não tem), `check_revoked` e o
  emulador do Firebase, o registro global de apps (`app_name`, `app`) e o
  `FCMTransport` que o usa (D11).

## D47 — Push: Web Push com VAPID e `aes128gcm` próprios, FCM direto na API HTTP v1 (2026-12-06)

**Decisão:** a fatia de notificação é porte de `webpush/` e `push/` da
0.385.0. O `webpush` sai do "removido" da D9.

- **Sem o crate `web-push`.** Ele reprova na D9 (última release em 2025-02),
  e o que ele faz é pequeno diante do que já temos: o JWT VAPID é ES256 sobre
  o `p256` (já no grafo pela D41) e a cifra é a RFC 8291 sobre o `aes-gcm`
  (D34), com o HKDF escrito sobre o `hmac` (vinte linhas, sem o crate
  `hkdf`). O teste de contrato fixa a chave efêmera e o *salt* pelo
  `Entropy` injetável e compara o corpo cifrado com o `http_ece` byte a
  byte, registro por registro (4096 bytes, delimitador `0x01`/`0x02`).
- **O JWT é o do `py_vapid` `Vapid02`:** header literal
  `{"typ":"JWT","alg":"ES256"}`, claims ordenados em JSON compacto ASCII,
  `aud` do `scheme://netloc` do endpoint, `exp` doze horas à frente salvo
  `exp` configurado ainda válido. ECDSA é determinística aqui (RFC 6979); o
  contrato verifica a assinatura e compara o resto.
- **Egress pelo guard do `HttpClient` (D30).** Todo envio passa pelo
  `pin_destination`: só `https`, só endereço público, sem redirect, e a
  sessão padrão (`ReqwestWebPushSession`) conecta no IP resolvido. Recusa
  por esquema ou IP literal é permanente; recusa decidida pelo DNS só vira
  poda depois de `prune_after_dns_refusals` vezes espalhadas pela janela,
  num LRU de 10 000 endpoints, como no Python.
- **FCM sem SDK do Google.** O `firebase-admin` é token OAuth (asserção
  RS256 da conta de serviço) mais um `POST` na API HTTP v1. A asserção é
  assinada com o `rsa` 0.10 (já aprovado na D41; a feature `firebase` da
  D48, a mesma do `FirebaseAuth`, liga `rsa/encoding` e `sha2/oid`, e o
  `FcmTransport` aparece com `firebase` + `webpush`), o envio passa pelo `HttpClient` com retry em
  `500`/`503` (cinco tentativas) e o `401` renova o token até duas vezes,
  como o `google-auth`. Corpo, headers e formulário do token são iguais ao
  `firebase-admin` 7.5 byte a byte, salvo os dois headers que identificam o
  cliente (D11).
- **Transporte como trait de objeto.** `PushDispatcher` (`platforms`,
  `send` devolvendo `BoxFuture`) é o protocolo Python;
  `web_push_dispatcher()` deixa o `DeviceService::register` conferir o
  endpoint web sem *downcast*. `DeviceService` aceita `&[Arc<dyn
  PushDispatcher>]`, e o primeiro que atende a plataforma fica com ela.
- **Features.** `webpush` (`api`, `db`, `http`, `settings`, `p256` com
  `ecdh`/`pkcs8`, `aes-gcm`, `hmac`, `getrandom`) traz os dois módulos e o
  transporte web; `firebase` acrescenta o `FcmTransport`. Nenhuma crate nova
  no `PLANNED_CRATES`.
- **Ajustes no que já existia.** `PushEndpointNotPublicException` (`422
  PUSH_ENDPOINT_NOT_PUBLIC`) nas exceções; o envelope de
  `RequestValidationError` passa a renderizar `ctx.error` de `value_error` /
  `assertion_error` como `{}`, como o `jsonable_encoder` do FastAPI faz com a
  exceção; `python::dumps_ascii` vale também com `webpush`; o módulo
  `http_client::egress` ficou `pub(crate)` para o dispatcher.

**Por quê:** o front (`tempest-react-sdk`, `WebPushClient`) e os apps
móveis já falam com o serviço Python. A troca de backend não pode mudar a
rota, o JSON nem o que chega no push service e no Google.

**Consequências:**

- Contrato: `scripts/python_webpush_fixtures.py`,
  `scripts/python_webpush_service_steps.py`, `scripts/python_push_fixtures.py`
  e `scripts/python_push_service_fixtures.py` gravam
  `tests/fixtures/webpush.json` e `push.json` contra um servidor HTTP em
  processo (`tests/push_support`), sem rede real; `tests/webpush_contract.rs`
  e `tests/push_contract.rs` comparam chave, schema, cifra, headers, poda,
  rotas, linhas do banco e cada requisição ao Google.
- Três defeitos do Python (IPv6 literal, chave do navegador inutilizável e
  `RefreshError`) e os desvios de forma entram na D11.
- Fora: APNs direto (o Python também não tem); a credencial padrão do
  ambiente (ADC) no `FcmTransport::from_settings`; o `send_each` em lote do
  `firebase-admin`, que o Python não usa.

## D51 — Painel admin: núcleo sobre os templates do Python, entidade como trait de objeto (2026-12-06)

**Decisão:** o `admin` da 0.385.0 (19.286 linhas, 24 arquivos) entra em
fatias. A primeira é o núcleo que dá valor sozinho: registro de models,
login, as páginas de lista, detalhe, criação, edição e exclusão, a busca
global e a política de acesso. Feature `admin` (sobre `api`, `auth`, `mfa`,
`db` e `settings`), em `src/admin/`.

Mapa do módulo Python (`wc -l target/python-sdk/v0.385.0/tempest_fastapi_sdk/admin/*.py`)
e o que entrou:

| Arquivo | Linhas | Nesta fatia |
| --- | ---: | --- |
| `router.py` | 8398 | Login, logout, MFA, dashboard (sem cartões, atividade e métricas), lista, export CSV/JSON (segunda fatia), busca global, detalhe, criação, edição, exclusão, ações em massa `activate`/`deactivate`/`delete`, `static` e `htmx.js`. Ficam: export XLSX, import, autocomplete, upload, inlines editáveis, duplicar, restaurar, impersonation, ações customizadas e edição em massa, métricas, mapas, logs, SQL, tasks, storage. |
| `config.py` | 1459 | `AdminModel` com `list_display`, `list_filter`, `search_fields`, `readonly_fields`, `ordering`, `page_size`, `identity_field`, `verbose_name(_plural)`, `can_*`, `exclude_fields`, `count_strategy`. Ficam: `scope`, `inlines`, `fk_*`, `m2m`, `upload_fields`, `password_fields`, `choices`, `actions`, `lenses`, `audit_model`, `create_handler`, `validate_edit`, `display_timezone`, `bulk_edit_fields`, `can_duplicate`, `readonly_fields_for`. |
| `storage.py` | 1063 | Fica (navegador de storage). |
| `i18n.py` | 950 | Inteiro: o catálogo é copiado pelo gravador para `assets/messages.json`. |
| `forms.py` | 908 | Widgets, valores do formulário e `parse_submission` das colunas escalares. Ficam: senha, upload, `choices`, FK, M2M, schema de ação. |
| `sql_shell.py` | 902 | Fica (fora do escopo pedido). |
| `session.py` | 679 | Inteiro: `TimestampSigner` do `itsdangerous` byte a byte, `AdminSession`, `SignedCookieSessionStore`, CSRF do login, revogação e digest da credencial. O nonce de submissão é emitido; o consumo chega com as ações customizadas. |
| `auth.py` | 645 | `AdminAuthBackend` e `UserModelAuthBackend` (senha, `is_admin`, `is_active`, `require_mfa`, claim do passo TOTP). |
| `spreadsheet_io.py` | 432 | Fica (XLSX). |
| `manual_payout.py` | 408 | Fica (extra de pagamentos). |
| `tasks.py` | 395 | Fica (página de tasks). |
| `site.py` | 377 | `AdminSite` com título, marca, subtítulo, `site_url`, tema e locale. Ficam: mapas e áreas de métrica. |
| `__init__.py` | 347 | Os re-exports da fatia. |
| `metrics.py` | 306 | Fica. |
| `csv_import.py` | 290 | Fica (importação). |
| `actions.py` | 288 | Fica (ações customizadas). |
| `theme.py` | 238 | Inteiro. |
| `display.py` | 212 | Inteiro. |
| `dashboard.py` | 211 | Fica (cartões e atividade). |
| `mercado_pago_simulation.py` | 194 | Fica (extra de pagamentos). |
| `location_map.py` | 161 | Fica. |
| `impersonation.py` | 158 | Fica. |
| `permissions.py` | 137 | `AdminPermission` e a política; `AdminSurfaceEnum` fica com as superfícies. |
| `discovery.py` | 128 | Fica (registro automático). |

Templates: entram os 9 que as rotas portadas renderizam (`_macros`,
`base`, `dashboard`, `detail`, `form`, `list`, `login`, `mfa`, `search`),
copiados do pacote Python pelo gravador para `src/admin/assets/`, com o
`admin.css`, o `htmx.min.js` e o catálogo. Rust: 5.567 linhas em
`src/admin/` (`wc -l crates/tempest-rust-sdk/src/admin/*.rs crates/tempest-rust-sdk/src/admin/router/*.rs`).

- **Templates do Python no `minijinja`, não `askama`.** O contrato é o HTML
  byte a byte; reescrever os templates num motor compilado criaria uma
  segunda fonte. O `minijinja` já estava na árvore (e-mail) e roda os
  mesmos arquivos. As diferenças de motor são resolvidas em
  `admin::templates`: objeto com atributos e métodos (`admin.get_slug()`,
  `pagination.query_for(n)`), `str.startswith` e `dict.get` pelo callback
  de método desconhecido, `url_for` absoluto como o `request.url_for` do
  Starlette, e nenhum `None`/`True` impresso (o `minijinja` escreve
  `none`/`true`). O escape é o `markupsafe`, extraído do e-mail para
  `src/jinja.rs`.
- **Entidade como trait de objeto.** `AdminEntity` (implementado para todo
  `#[model]` por `AdminModel::new::<E>`) lê e escreve linhas como
  `AdminRow` (`IndexMap<String, AdminValue>`), com a ordem de colunas do
  mapper do Python (`TempestModel::COLUMN_ORDER`, emitido pelo `#[model]`).
  Assim o site guarda models de tipos diferentes e o router não é genérico
  sobre eles; só é genérico sobre o backend de login. A escrita passa pelo
  `BaseRepository`, com a mensagem de conflito do Python.
- **JSON `None` é `null` JSON.** Como o `JSON` do SQLAlchemy
  (`none_as_null=False`), `None` numa coluna JSON grava o texto `null`, e um
  `null` gravado volta como `None`. A ordenação por coluna JSON depende disso.
- **Edição sem mudança não grava.** Como o `setattr` do SQLAlchemy, que não
  emite `UPDATE` quando o valor é o mesmo: `updated_at` só anda com mudança
  real. A versão otimista é o `UPDATE ... WHERE updated_at = ?` do Python.
- **Política síncrona.** `AdminAccessPolicy<P>` é um `Fn(&P, &AdminModel,
  AdminPermission) -> bool`; o principal já vem carregado. O Python aceita
  função `async`.
- **Relógio, tokens e ids injetáveis** (`AdminRouterOptions::clock`,
  `token_factory`, `uuid_factory`): é o que torna o contrato determinístico.
- **Reuso.** `urlencode`/`quote_plus` estavam copiados em três módulos e
  ficaram em `schemas::link_headers`; o hex em `encoding::hex`; a
  luminância de cor em `src/color.rs` (e-mail e tema); o
  `python::dumps_indent` ganhou `ensure_ascii`.

**Por quê:** o painel é a parte mais visível do SDK para quem opera o
serviço. Com o HTML e o cookie iguais, um serviço Rust e um Python atrás do
mesmo domínio e da mesma chave mostram o mesmo painel e aceitam a mesma
sessão.

**Consequências:**

- Contrato: `scripts/python_admin_fixtures.py` grava
  `tests/fixtures/admin.json` (três cenários: 91 passos em inglês, 15 em
  PT-BR com tema escuro e política de acesso, e 4 com limite por IP) e copia
  os assets;
  `tests/admin_contract.rs` compara status, cabeçalhos, `Set-Cookie`, corpo
  byte a byte (static por SHA-256) e as linhas finais das três tabelas. A
  tabela de usuários do gravador é `admin_users`, porque `users` já existe
  no `MetaData` dos outros gravadores.
- O gravador constrói o hash descartável do login de conta desconhecida
  antes de fixar os tokens: o do Python sai de `secrets.token_urlsafe` e o
  do Rust não usa a fábrica de tokens.
- O desvio da identidade que não é UUID está na D11.
- Próxima fatia, pela ordem de valor: import CSV e JSON, escopo de
  linha, FK com autocomplete e inlines, filtro de data e
  `display_timezone`, auditoria e restauração, ações customizadas e edição
  em massa, upload, impersonation; depois métricas, mapas, logs, tasks,
  storage e o SQL shell.

**Segunda fatia: export (2026-12-06).** `GET {prefix}/m/{slug}/export.{fmt}`
é o `export_view` da 0.385.0, em `src/admin/router/export.rs`: sessão,
`404 unknown admin`, `404 unsupported format`, `View`, e então a busca, os
filtros e a ordem da lista (`resolve_list_query` e `list_search`, os mesmos
da página) numa leitura de até `export_max_rows` linhas
(`AdminRouterOptions::export_max_rows`, `ADMIN_EXPORT_MAX_ROWS` = 5000). O
CSV é o `csv.writer` do Python (dialeto `excel`, `QUOTE_MINIMAL`, `\r\n`,
célula vazia sozinha como `""`) com o `_csv_cell`, que já neutraliza o
começo de fórmula (`=`, `+`, `-`, `@`, tab, CR) com `'`; o JSON é o
`json.dumps(ensure_ascii=False)`. Escopo de linha não entra porque o núcleo
ainda não tem `scope`.

- **XLSX: `303`, como o Python sem o extra.** O `rust_xlsxwriter` está no
  `PLANNED_CRATES` para a feature `spreadsheet` (0.8, D9), que traz também o
  import; adiantar só a escrita criaria a feature pela metade. Até lá,
  `export.xlsx` responde o que o Python responde sem `[spreadsheet]`
  (`303` para a lista, flash `export.error.xlsx_extra`) e a lista continua
  com `xlsx_available = false`, byte a byte. A mensagem leva o
  `pip install "tempest-fastapi-sdk[spreadsheet]"` do Python: é o texto do
  catálogo copiado, e a rota só é alcançada por URL digitada à mão.
- **Contrato:** `scripts/python_admin_export_fixtures.py` grava
  `tests/fixtures/admin_export.json` com o `_run_scenario` do gravador do
  admin (que passou a receber tabelas, seed, site e política): 22 passos
  sobre duas tabelas próprias, `export_entries` (vírgula, aspas, quebra de
  linha, CR, unicode, `None`, datetime com microssegundo, UUID, bool,
  negativos, coluna JSON com texto, número e contêiner, e os seis começos
  de fórmula) e `export_prices` (`Numeric`, desvio na D11). O
  `admin_contract.rs` compara status, cabeçalhos (com
  `content-disposition`) e corpo byte a byte.

## D52 — `app_errors` e o fim da 0.7: tabela por `#[model]`, resolvedor opcional, data do pydantic-core (2026-12-09)

**Decisão:** o `app_errors` da 0.385.0 (967 linhas) entra inteiro, com o
`app_error_alert` e o `admin_recipients` que o D23 deixou para depois.
Schemas e constantes compilam em todo build (o `alerts`, que é base, usa o
`AppErrorResponseSchema`); tabela e serviço pedem `db`; o router, `api` +
`db`.

- **Tabela por `#[model(..., app_error)]`, não `make_app_error_model`.**
  Como no D49, a entidade é um tipo. O macro põe as colunas, os índices de
  coluna e o padrão `error` de `severity`; o índice de `created_at` sai de
  `app_error_created_at_index` e a chave estrangeira `ON DELETE SET NULL`
  é a `Relation` do serviço. O contrato compara nome e nulidade de cada
  coluna e o conjunto de colunas indexadas.
- **Quem chama é um resolvedor opcional.** `current_user_id_optional` vira
  `Option<AppErrorsCurrentUserId>` (`Fn(&Parts) -> Future<Result<Option<Uuid>>>`);
  `None` grava todo relato como anônimo, o padrão do Python. O portão da
  listagem é o `RouteDependency` do D43 e roda antes da validação da query,
  como `dependencies=[...]` no FastAPI (403 mesmo com query inválida).
- **`NaiveDate` com as regras do pydantic-core.** `start_date`/`end_date`
  aceitam o que o Pydantic aceita: data ISO, datetime à meia-noite exata,
  número Unix; datetime com hora vira `date_from_datetime_inexact` e texto
  ruim vira `date_from_datetime_parsing` com o motivo do `speedate`. Mora em
  `schemas::input::datetime`, ao lado do `DateTime<Utc>`.
- **`admin_recipients` recebe a conexão, não a `session_factory`.** O
  `DatabaseConnection` do SeaORM já é o pool; cada entrega faz um `SELECT`
  nele, fora da transação da requisição, como o Python.
- **O alerta sai pelo `dispatch`.** Falha em agendar (fora de runtime tokio)
  vira `warn` no log, não erro da requisição: o alerta é efeito colateral do
  erro e não pode virar um segundo.

**Consequências:** a 0.7 fecha. `enum_member` deixou de depender de
`settings`/`share`. `tags` e `docs_locale` do router não existem, como nos
outros routers fora do OpenAPI.

## D53 — `artifacts`: mixin como tipo de tabela, digest no pool de bloqueio (2026-12-09)

**Decisão:** o `artifacts` da 0.385.0 (535 linhas) entra sem a ação de
admin. `#[model(..., artifact_version)]` põe as colunas do
`ArtifactVersionMixin` e implementa o trait de mesmo nome, que expõe
`name_column()` e `is_current_column()` para o `activate` montar o
`UPDATE` tipado. Registro e manifesto pedem `db`; `file_digest`, só o
`sha2` da base; `object_digest`, `minio`.

- **`activate` em uma transação, com `updated_at`.** Dois `UPDATE`: limpa o
  nome, marca o id. Os dois carimbam `updated_at`, como o `onupdate` do
  SQLAlchemy faz no `update()` do Core e no flush. Depois do commit a linha
  é lida de novo (o `refresh` do Python).
- **`build_manifest_entries` devolve `BoxError`.** O `digest_source` do
  serviço erra com I/O ou com o storage; o erro do registro (`AppError`)
  entra na mesma caixa.
- **Cache do digest no processo**, como o dict de módulo do Python: um
  `LazyLock<Mutex<HashMap>>`. Falha não é memorizada.
- **`make_activate_artifact_action` fica** até o painel ter ações
  customizadas (D51 deixou essa parte do `router.py` de fora).

**Consequências:** sem crate novo. O contrato
(`tests/artifacts_contract.rs`) refaz os 11 passos do Python sobre SQLite e
compara as linhas devolvidas e o `is_current` de todas depois de cada um,
o 404 de id inexistente, o manifesto e o digest em volta do bloco de 1 MiB.

## D56 — `spreadsheet`, escrita: `rust_xlsxwriter`, paridade pelo arquivo relido (2026-12-09)

**Decisão:** o `spreadsheet` da 0.385.0 entra em fatias. A primeira traz
`formats`, `styles` e `writer`; a leitura (`reader`, com `calamine`) e o
Google Sheets (`google`, sobre o cliente HTTP) vêm depois.

- **Engine: `rust_xlsxwriter`**, atrás da feature `spreadsheet` (o extra
  do Python). Passa na D9. O `Workbook`, o `Worksheet` e o `XlsxError`
  dele são reexportados: o `SheetWriter` escreve numa aba que o chamador
  pega do workbook, como o Python recebe a aba do openpyxl.
- **A paridade se prova pelo arquivo relido, não pelos bytes.** O
  recorder grava o que o openpyxl lê do `.xlsx` do Python (valor, tipo,
  formato, fonte, preenchimento, alinhamento, borda, merges, painel
  congelado, larguras). O teste relê o `.xlsx` do Rust do mesmo jeito,
  com `zip` e `quick-xml` como dependências de teste (`zip` passa na D9;
  `quick-xml` já estava no crate). A única normalização é a fonte
  `Calibri` que o `rust_xlsxwriter` nomeia em todo formato, onde o
  openpyxl não nomeia nenhuma.
- **Largura crua.** `Column::width` é a largura gravada, como no
  openpyxl; o writer passa `width * 7` pixels, que o `rust_xlsxwriter`
  converte de volta para exatamente `width`.
- **Os padrões do openpyxl viram constantes.** Data sem formato recebe
  `yyyy-mm-dd`, data e hora `yyyy-mm-dd h:mm:ss`
  (`DEFAULT_DATE_FORMAT`, `DEFAULT_DATETIME_FORMAT`), o workbook sem
  título tem a aba `Sheet` (`DEFAULT_SHEET_TITLE`), e os caracteres de
  controle saem do texto como no `ILLEGAL_CHARACTERS_RE`.
- **Tipos fechados.** `CellValue` é um enum (`Empty`, `Text`, `Int`,
  `Number`, `Date`, `DateTime`, `Formula`); `Decimal` vira `Number`.
  `Column::horizontal` é `HorizontalAlignment`, com os valores do
  openpyxl. `Formula::new` recusa expressão sem `=` com a mensagem do
  Python (`repr()` incluído).
- **Título de uma coluna não mescla**: o `rust_xlsxwriter` recusa
  intervalo mesclado de uma célula só, que o openpyxl grava.

**Consequências:** feature nova `spreadsheet`; dependências de teste
`zip` e `quick-xml`.

## D55 — Payout manual: tipo de tabela, estorno sobre a transação da transição (2026-12-09)

**Decisão:** o payout manual da 0.385.0 (`manual_payout`,
`manual_payout_models`, `manual_payout_service`) entra em `wallet`; as
ações do painel (`admin.manual_payout`) esperam as ações customizadas do
admin, como o `make_activate_artifact_action` (D53).

- **`#[model(..., manual_payout)]`** é um tipo de tabela, com o trait
  `BaseManualPayoutModel`: as colunas `status` e `receipt_key` e
  `payout_of`, que copia id, dono, valor, correlation id e status do
  `Model` para um `ManualPayoutRow`. O provedor e o serviço leem a linha
  por ele, sem conhecer o `Model` concreto.
- **`reject::<U, W>` monta o ledger sobre a transação da transição.** O
  Python recebe um `WalletLedger` opcional e recusa um que esteja em outra
  sessão; aqui o serviço guarda só o `WalletLedgerOptions` e constrói o
  ledger em cima da `DatabaseTransaction` do `UPDATE`. Somem a recusa de
  sessão e o `ValueError` de "sem ledger": `mark_paid` não pede os tipos
  da carteira, `reject` pede.
- **Hooks são `Arc<dyn Fn(&DatabaseTransaction, &Model) -> BoxFuture<Result<(), AppError>>>`.**
  A sessão do Python vira a transação da transição; o hook que levanta
  vira `Err`, que desfaz a transição.
- **O provedor guarda uma `DatabaseConnection`, não um repository.** Ele
  vive num `Arc<dyn PayoutProvider>` que dura além do request, então a
  conexão é a do pool (`Option`, `None` só manda o e-mail) e cada escrita
  abre a própria transação, como o `records.transaction()` do Python.
- **"Não entregue" é o erro do mailer que é `EmailDeliveryException` ou
  `IntegrationDisabledException`**, em caixa (`BoxError`) como a própria
  exceção ou como o `AppError` dela, que é o que o `EmailUtils` devolve.
  Outro erro é `PayoutError::Failed` e o débito fica.
- **`format_brl` e `mask_pix_key` contam caracteres**, como o fatiamento
  do Python, não bytes.

**Consequências:** sem crate novo. O contrato
(`tests/manual_payout_contract.rs`) refaz 21 passos do Python (saque
confirmado, não entregue, desligado, ambíguo, hook que falha em cada
transição, `mark_paid` com e sem recibo, `reject` com estorno), o estado
final das linhas e do extrato, e as funções puras.

## D54 — `wallet`, primeira fatia: ledger por `UPDATE` com guarda, payout como contrato (2026-12-09)

**Decisão:** o `wallet` da 0.385.0 (2.456 linhas) entra em duas fatias. A
primeira traz `money`, `schemas`, `models`, `ledger`, `service` e `router`;
a segunda, o payout manual (`manual_payout*`, 840 linhas), que depende do
`AdminMailer` e de um fluxo de aprovação próprio.

- **Mixin de saldo e tipo de tabela no `#[model]`.** `wallet_balance` é um
  flag como o `mfa` (põe `wallet_cents BIGINT DEFAULT 0` em qualquer
  model); `wallet_entry` é um tipo de tabela, com o trait
  `BaseWalletEntryModel` expondo `user_id`, `amount_cents` e
  `available_at` para a subquery da carência.
- **`UPDATE` com guarda e `SELECT` na mesma transação, sem `RETURNING`.**
  O SeaORM 2.0 recusa `UPDATE ... RETURNING` no SQLite sem a feature
  `sqlite-use-returning-for-3_35`, que mudaria todo `INSERT` do crate. O
  `UPDATE` trava a linha até o commit (no SQLite, o banco inteiro), então o
  `SELECT` seguinte lê o valor deste movimento; a decisão (casou ou não
  casou o guarda) continua sendo do `UPDATE`, sem janela entre conferir e
  escrever.
- **Re-entrância pelo savepoint.** Cada movimento abre `begin()` na
  conexão do ledger: sobre o pool é uma transação; sobre a
  `DatabaseTransaction` do chamador é um savepoint, que comita ou volta
  junto com ela, o `transaction()` re-entrante do Python.
- **Uma conexão, dois repositories.** O Python recusa repositories com
  sessões diferentes; aqui `WalletLedger::new(&conexão)` e
  `owned(conexão)` montam os dois sobre a mesma, e a recusa some por
  construção.
- **`ValueError` e `LookupError` viram `WalletError`.** `Invalid` e
  `NoWallet` (500 logado ao chegar numa resposta, como a exceção não
  tratada do Python) e `App` (a exceção de aplicação). Mensagens iguais.
- **Payout como contrato, não integração.** O `PayoutProvider` do
  `integrations.payment.base` entra sem nenhum provedor, em
  `integrations::payment`, sempre compilado. O erro é
  `PayoutError::{Rejected, Failed}`: a regra do Python ("levante
  `PayoutRejectedException` só na recusa definitiva, deixe o resto
  propagar") vira tipo.
- **`PixKeyType` em `tempest_rust_sdk::pix`.** O `utils.regex` do Python é
  portado sob demanda; a detecção e a normalização da chave entram nesse
  módulo quando alguém precisar.
- **Sem os repasses do `WalletService`.** `credit`, `debit_available`,
  `reverse`, `balance` e `statement` do serviço só delegam ao ledger, que
  fica público em `service.ledger`.
- **Router: dependências antes do corpo.** `current_user_id`,
  `payout_provider` e `pix_destination` rodam antes da validação do
  corpo, como o FastAPI resolve; o `pix_destination` recebe o id do
  usuário já resolvido.

**Consequências:** sem crate novo. O contrato
(`tests/wallet_contract.rs`) refaz 29 passos do Python (requisições e
chamadas ao ledger intercaladas, com saque confirmado, recusado e
ambíguo), `claim_once`, taxa e divisão.

## D45 — CLI `tempest`: feature `cli` no próprio crate, builder `Tempest` no lugar do import pontuado, projeto gerado em Rust (2026-12-06)

**Decisão:** a CLI da fase 0.5 é o porte de `cli/main.py`, `commands`,
`config`, `project`, `check_config`/`doctor`, `secrets`, `user`,
`docker_compose`, `new`, `generate` e `_templates` da 0.385.0, no módulo
`tempest_rust_sdk::cli`, atrás da feature `cli`.

- **Feature, não crate.** O binário `tempest` é um `[[bin]]` do próprio
  `tempest-rust-sdk` com `required-features = ["cli"]`
  (`cargo install tempest-rust-sdk --features cli`). Um crate
  `tempest-cli` separado teria de reexportar o SDK inteiro para o binário do
  serviço montar o seu `tempest`, e o par de versões teria de andar junto. A
  feature liga `settings`, `clap` (sem `color`/`suggestions`), `getrandom`,
  `p256`, `rpassword` (aprovada na D9 pelo `make audit-crates`, para esconder
  a senha no prompt de `user create` num terminal interativo, com queda para
  stdin e o mesmo aviso do `getpass` fora de terminal) e o `tokio` de rede;
  `cli` com `db`/`auth`/`api` liga `user`, e cada
  sonda do `doctor` depende da feature do cliente (`db`, `cache`, `queue`,
  `minio`). `cli::clap` é reexportado para o comando de projeto usar
  a mesma versão.
- **Builder no lugar do import.** O Python importa `src.core.settings`,
  `src.db.models:UserModel` e os comandos do projeto em tempo de execução.
  Em Rust, o serviço compila o próprio `src/bin/tempest.rs` com
  `Tempest::new().settings::<Settings>().users::<UserEntity>(..)
  .command(..)`. O binário global não conhece tipo de projeto e diz isso
  (`NO_SETTINGS_HINT`, `NO_USER_ENTITY`).
- **`CliIo`.** Diretório, ambiente, stdin e as duas saídas entram por
  parâmetro: o contrato roda cada caso em paralelo, sem `chdir` nem
  variável de processo. Caminho SQLite relativo resolve contra
  `CliIo::cwd`.
- **Projeto gerado.** `tempest new` escreve um serviço axum com a árvore do
  Python: `core/settings.rs`, `api/{app,dependencies,routers}`,
  `controllers`, `services`, `schemas`, `db/{models}`, `server.rs` e
  `main.rs` de uma linha. O exemplo `service_info` passa pelas camadas. O
  compose e o bloco do `.env.example` são os geradores do Python portados
  byte a byte, menos o healthcheck (curl) e um comentário (D11). O schema é o
  *schema sync* do SeaORM (`sync-schema` e o boot com
  `DATABASE_MIGRATE_ON_STARTUP`), não Alembic.
- **Segredos.** `SecretSource` separa a aleatoriedade (`OsSecretSource`:
  `getrandom` + base64url, par P-256 pelo `p256`); o contrato instala o
  contador da fixture.

**Por quê:** a CLI é o primeiro contato de quem cria um serviço, e o
`check-config`/`doctor` são o gate de deploy. As mensagens e os códigos de
saída iguais aos do Python deixam o mesmo script de CI servir aos dois
backends.

**Consequências:**

- Contrato: `scripts/python_cli_fixtures.py` grava `tests/fixtures/cli.json`
  (25 casos de `secrets`, 10 de `check-config`, 9 de `doctor` com Redis e
  RabbitMQ descartáveis, 16 renders do compose e 27 passos de `user`);
  `tests/cli_contract.rs` compara saída, código e arquivos. O scaffold é
  fixado por snapshot e compilado de verdade (`tests/cli_scaffold.rs`:
  `cargo test --offline` do projeto gerado contra o SDK por `path`, mais
  `sync-schema` e `user create` no binário dele).
- O `MessageBroker` passou a tratar `amqp://host/` como o vhost padrão `/`,
  como o `aiormq`; antes o `lapin` pedia o vhost `""`, e o `RABBITMQ_URL` do
  `.env.example` gerado não conectava.
- Fora: `tempest db` (Alembic), `permissions` (lê `@requires` pela AST do
  Python, D20), `lint`, `openapi`, `serve`, `routes`, `shell`; em `user`,
  `set-password`, `mfa-reset`, `--set`, `--require-mfa` e `--audit-model`;
  `generate --src`/`--standard`; agents, voice, pdf, mercado_pago,
  hostbridge, integrations, pr_prompt, queue, tasks, storage, email, flags,
  cache e model, que pedem os módulos de cada um.

## D29 — SSE e WebSocket: frames próprios, socket com dono, barramento como trait (2026-12-05)

**Decisão:**

- Features `sse` (o Python não tem extra: o módulo é base, mas aqui depende
  de `api`) e `websocket`, o nome do extra `[websocket]` do Python (regra
  "feature por extra"). Módulos `sse` e `websockets`, os do Python. O router
  SSE e o resolver JWT pedem também `auth`.
- **SSE sem `axum::response::sse`.** O `Event` do axum entra em pânico com
  quebra de linha em `event`/`id`, quebra o `data` em `\r` e `\n`
  separados (o `\r\n` vira uma linha vazia a mais), não conhece o frame de
  controle sem `data:` e escreve os campos na ordem das chamadas. O contrato
  é byte a byte com o Python, então `ServerSentEvent::encode` escreve o
  frame (com o `str.splitlines` e o `json.dumps` do Python em `python.rs`) e
  o corpo é um `http_body::Body` próprio sobre `EventStream::next_frame`.
- `EventStream` é um handle clonável (`Arc`) sobre `VecDeque` + `Notify`; o
  heartbeat é um `tokio::time::timeout` em volta da leitura. `on_disconnect`
  roda no `Drop` do corpo, que o hyper solta quando o stream acaba ou o
  cliente sai: callback síncrono.
- **Barramento do `SSEBroker` como trait.** `SsePubSub` são os dois comandos
  que o Python chama no Redis (`PUBLISH`, `PSUBSCRIBE` com o padrão
  `<prefix>:*`); `MemoryPubSub` é o de processo e, com `cache`, o
  `AsyncRedisManager` (D28) implementa o trait: `PUBLISH` pela conexão do
  manager, `PSUBSCRIBE` numa conexão própria (`get_async_pubsub`), como o
  `redis.pubsub()` do Python. O envelope e a decodificação
  (`SseBroker::dispatch`, o `_dispatch_raw`) são do broker e têm contrato
  sem Redis; `tests/sse_redis_contract.rs` prova no Redis descartável (D27)
  que o envelope no fio é o do Python e que dois brokers se alcançam.
- **WebSocket com o socket num task.** `heartbeat(socket, opções)` devolve
  um `LiveSocket`: uma task é dona do `WebSocket` do axum e faz `select!`
  entre o que o handler manda, o que chega (com a reserva de vaga no canal de
  entrada, para não parar o ping quando o handler não lê) e a batida. É o
  único jeito de pingar enquanto o handler está ocupado sem `split` do
  socket. O hub guarda um `WsSender` (fila limitada) por conexão.
- O prazo do heartbeat é medido no instante agendado da batida (D11). O
  contrato roda no relógio real com batida de 1 s: o `paused` do tokio com
  socket TCP de verdade avança o relógio enquanto o frame ainda está no
  kernel, e a ordem dos eventos deixa de ser a do script.
- O router, o hub e o `heartbeat` recebem `WebSocketRouterOptions`,
  `WebSocketHubOptions` e `HeartbeatOptions`, não o `WebSocketSettings`:
  cada um tem `From<&WebSocketSettings>` (feature `settings`), e o serviço
  sem settings monta as opções à mão.

**Consequências:** dev-dependencies `tokio-tungstenite` 0.29 (a versão do
axum `ws`) e `futures-util` 0.3, na lista do `audit_crates.py`;
`futures-util` também entra opcional na feature `sse` (o `StreamExt` do
`PSUBSCRIBE`), sem crate novo na árvore: o axum e o `redis` já o puxam. As rotas SSE
e WebSocket não entram no OpenAPI (`tag`, `tags`, `docs_locale` não existem).
`channel_for` do router SSE é obrigatório: o padrão do Python é
`str(user.id)`, e um `U` genérico não tem `id`. `make_sse_router` recebe
`current_user` / `fallback_user` como `UserGetter<U>` (D20), e `Ok(None)` no
`current_user` vira `401`.

## D57 — `spreadsheet`, leitura: XML lido à mão, regras do openpyxl (2026-12-09)

**Decisão:** o `reader` da 0.385.0 entra sem engine de planilha pronta. O
`.xlsx` é aberto com `zip` e as partes são lidas com `quick-xml`, que já
estavam no crate; as duas viram dependências da feature `spreadsheet`.
O `calamine`, que a D56 previa, sai do plano e da lista da D9.

- **Por que não `calamine`.** O contrato é o que o openpyxl
  (`read_only=True, data_only=True`) devolve, e ele decide pelo **texto
  cru** da célula: `50` é `int`, `30.0` é `float`. O `calamine` entrega
  número já convertido, sem essa distinção, e reconhece data por outra
  regra. Emular o openpyxl em cima dele exigiria reler o XML de qualquer
  jeito.
- **Regras portadas do openpyxl** (`cells.rs`): `_cast_number`,
  `from_excel` (o dia extra antes de 1900-03-01, `time` para serial em
  `[0, 1)`, `#VALUE!` fora do calendário, arredondamento par em
  milissegundos), `is_date_format` / `is_timedelta_format` com o
  `STRIP_RE`, a tabela `BUILTIN_FORMATS`, o sistema 1904, `x005F_` nas
  shared strings e runs fonéticos fora do texto.
- **Linhas como o `iter_rows`**: linha que falta no XML vira registro
  vazio (a numeração segue a da planilha), a largura de cada registro vai
  até a última célula dela, cabeçalho repetido mantém a posição do
  primeiro com o valor do último.
- **Limites antes do parse**, pelo diretório central do ZIP, com as
  mensagens e `details` do Python; o CRC do `zip` cobre a entrada que
  mente o tamanho.
- **Tipos fechados.** `XlsxSource` é bytes ou caminho (objeto de arquivo
  não entra); `SheetRef` é título ou posição; `XlsxLimits` agrupa os três
  limites; o `ValueError` vira `SpreadsheetReadError::Invalid` (500 se
  chegar à resposta, como exceção não tratada no Python).
- **Async**: `spawn_blocking` atrás de um `Semaphore` de 4 compartilhado
  pelo processo (o Python tem um por event loop), ou o que o chamador
  passar.
- **Contrato**: o recorder monta os workbooks parte por parte, com datas
  de ZIP fixas (o openpyxl grava o relógio e quebraria o
  `fixtures-check`), e grava linhas ou erro de cada chamada. O motivo de
  `SPREADSHEET_INVALID` é da engine e fica fora da comparação.

## D58 — `spreadsheet`, Google Sheets: cliente por trait, `csv.reader` portado (2026-12-09)

**Decisão:** o `google` da 0.385.0 fecha o `spreadsheet`. O download passa
por um trait, `SheetExportClient` (com `SheetExportResponse`: status,
header, body em chunks), no lugar do `httpx.AsyncClient` injetável do
Python. O `reqwest::Client` implementa o trait com a feature `http`; sem
ela, a parte pura (link, CSV) e os leitores continuam no build, e quem
chama traz o próprio cliente.

- **Por que trait e não `reqwest::Client` direto.** A URL de exportação é
  fixa em `https://docs.google.com`, e o teste do Python injeta um
  `MockTransport`. O trait é a mesma costura: o teste de contrato responde
  com o status, os headers e os chunks que o recorder gravou e confere a
  URL pedida. O `reqwest` tem teste próprio contra um servidor local.
- **`client` obrigatório.** Não há cliente próprio com `timeout = 30.0`:
  o timeout e o redirect (o Python passa `follow_redirects=True`; o
  `reqwest` segue por padrão) são do cliente.
- **`csv.reader` portado, sem crate.** A máquina de estados do
  `Modules/_csv.c` com o dialeto `excel` (`strict=False`), a divisão de
  linhas do `TextIOWrapper(newline="")` e o limite de campo de 131 072
  caracteres, com as mensagens do `_csv.Error`. A crate `csv` divide
  diferente nos casos que o Python tolera (aspas no meio do campo,
  caractere depois da aspa de fechamento, aspa sem fechamento no fim).
- **`urlsplit` e `parse_qs` portados** no que o link usa: remoção de
  `\t\r\n`, esquema, `netloc` com `Invalid IPv6 URL`, `hostname` sem
  usuário e porta, `+` e `%XX` decodificados, valor vazio descartado, e o
  `$` da regex casando antes do `\n` final. O `\d` fica em dígitos ASCII:
  o Python aceitaria outros dígitos Unicode no `gid`.
- **Tipos fechados.** `GoogleExportFormat` substitui o `Literal`, então o
  `ValueError` de formato some; `GoogleCsvLimits` agrupa `max_bytes` e
  `max_rows`; `GoogleSheetRowError` é exceção própria (no Python, subclasse
  de `SpreadsheetRowError`).
- **Os resumos OpenAPI** das exceções do `spreadsheet` passam a ser a
  primeira linha da docstring do Python; a D57 tinha frases próprias.


## D59 — `chat`, serviço: cinco tipos de tabela, bounds implícitos, colunas lidas por nome (2026-12-09)

**Decisão:** a primeira fatia do `chat` da 0.385.0 traz as tabelas, os
enums, os schemas e o `ChatService` inteiro; o `make_chat_router` com o
stream SSE fica para a fatia seguinte.

- **Cinco tipos do `#[model]`:** `conversation`,
  `conversation_participant`, `message`, `message_attachment` e
  `message_reaction`, com as colunas e os índices de coluna do Python. As
  constraints compostas e os índices de várias colunas das `make_*_model`
  saem de `conversation_indexes`, `participant_indexes`,
  `message_indexes`, `attachment_indexes` e `reaction_indexes`, com os
  mesmos nomes (`uq_participant` sem o nome da tabela, como no Python). As
  FKs ficam com o serviço, como em todo outro tipo.
- **Enums como texto.** `kind` e `role` são colunas `VARCHAR(16)` com o
  valor do enum, como os status do `outbox` e do payout; o Python usa
  `TempestEnum` nativo com `CHECK`. Valor desconhecido lido do banco é
  `500`, como o erro de validação do Pydantic.
- **Bounds implícitos.** Os cinco traits de marcador herdam de
  `ChatTable`, que leva os bounds do `BaseRepository` (`Model:
  IntoActiveModel`, `Send`) como bounds de tipo associado no supertrait.
  Assim o `ChatService<'c, Cv, Pt, Ms, At, Rc, C>` declara só os cinco
  traits, em vez de quinze cláusulas `where`.
- **Colunas lidas e escritas por nome,** como no `reviews`: o serviço
  converte cada linha numa struct interna (`ConversationRow`,
  `MessageRow`...) e escreve com `set_column`. Um `update` muda só as
  colunas tocadas; sem nenhuma (preferências todas `None`, `mark_read` que
  não avança), não há `UPDATE`, como no objeto limpo do SQLAlchemy.
- **Opcionais em tempo de execução.** Anexos, reações e broker entram por
  `with_attachments`, `with_reactions` e `with_broker` (feature `sse`); o
  tipo das tabelas de anexo e reação faz parte do serviço mesmo sem o
  repository.
- **Identity map.** O Python devolve a conversa recém-criada com o
  `last_message_at` que a mensagem de sistema gravou, porque o objeto na
  sessão é o mesmo; o Rust relê a conversa no fim do `start_conversation`.
- **Contrato** em `tests/chat_contract.rs`: 99 chamadas em ordem sobre
  SQLite, com o retorno ou o erro (status, código, mensagem, campo,
  detalhes) e os eventos SSE de cada uma, capturados num `SsePubSub` falso;
  mais as colunas e os índices compostos das cinco tabelas.

## D60 — `chat`, router: handlers por macro, stream filtrado no corpo, re-check pelo `service_factory` (2026-12-10)

Base: `tempest_fastapi_sdk.chat.router` da v0.385.0.

- **Mesma forma do `reviews` e do `wallet`.** `make_chat_router` recebe um
  `ChatServiceFactory` (`Fn() -> ChatService<'static, ...>`) e um
  `ChatCurrentUserId`; o chamador é resolvido antes de qualquer validação
  e os erros de path, query e corpo saem num só `422`, na ordem do
  FastAPI. As dezessete rotas têm o mesmo `where` de cinco traits, então
  saem de uma macro local (`chat_handler!`) em vez de repetir os bounds.
- **`page_size` com teto do router.** O `le` do `Query` depende de
  `max_page_size`, que só existe em tempo de execução; o `MessagesQuery`
  valida o `ge` e o router acrescenta o `less_than_equal` na posição em
  que o Pydantic o reporta (depois dos erros de `page`).
- **Stream filtrado no corpo.** O `SseBroker` entrega o mesmo frame a
  todo assinante; o corpo de cada conexão (`member_body`) aplica
  `removed_user_id` e `scope_frame`, portes diretos de `_removed_user_id`
  e `_scope_frame`, e encerra quando o membro sai. O `on_disconnect`
  desregistra o stream, como o `broker.unregister` do Python.
- **Re-check sem `stream_session_factory`.** O Python precisa de uma
  segunda fábrica de sessão para o re-check não usar a sessão da
  requisição, já fechada. Aqui o `service_factory` não recebe a
  requisição, então o re-check chama ele de novo; o parâmetro não é
  portado. `membership_recheck_seconds: None` desliga, como no Python.
- **Sem `sse`,** o serviço não tem broker: o stream responde `403` fora da
  conversa e `404` dentro, a mesma resposta do Python sem broker.
- **Contrato** em `tests/chat_router_contract.rs`: 64 requisições em ordem
  sobre SQLite, sem broker, com status e corpo byte a byte; os dois
  filtros sobre 30 frames; e o stream ao vivo (remoção, re-check ligado e
  desligado, janela de histórico), que o `TestClient` do Python não segura
  aberto. O gravador usa `not json` como corpo inválido: no `{` truncado a
  posição que o `body_value` reporta difere do Python (`0` contra `1`),
  divergência do extrator comum, fora desta fatia.

## D61 — `db`, escrita em lote, `F` e signals (2026-12-10)

Base: `tempest_fastapi_sdk.db.repository`, `expressions` (`F`) e
`signals` da v0.385.0.

- **Escritas em lote no `BaseRepository`**, num módulo próprio (`bulk.rs`)
  para o `repository.rs` ficar abaixo de 1000 linhas: `update_many`,
  `bulk_update`, `update_returning`, `bulk_create_values`, `bulk_upsert` e
  `delete_batch`, com os mesmos erros de conflito
  (`bulk_update_conflict_*` entra no `RepositoryOptions`).
- **`ValueError` vira `500`.** Filtro vazio, nenhuma linha, nenhuma coluna
  para atualizar: o Python levanta `ValueError`, que sem handler responde
  `500`. O Rust loga a mensagem do Python e devolve o `500`.
- **`bulk_upsert` sem sobrecarga.** O Python tem `on_conflict`,
  `update_columns`, `set_`, `returning` e `returning_ids`, com
  combinações proibidas checadas em tempo de execução. Aqui
  `UpsertConflict` (`UpdateAll`, `Update(colunas)`, `Set(Values)`,
  `Nothing`) torna as combinações inválidas impossíveis, e o retorno é
  sempre as linhas escritas: contagem e ids saem delas. `commit=False` não
  é portado: o repository sobre uma `DatabaseTransaction` já não commita.
- **Grupos de colunas.** Um `INSERT` de várias linhas tem uma lista de
  colunas; o SeaORM grava `NULL` na coluna que uma linha omite, onde o
  SQLAlchemy aplica o default da linha. As linhas consecutivas com as
  mesmas colunas viram um `INSERT`, todos na mesma transação.
- **`RETURNING` no SQLite.** `update_returning` e `bulk_upsert` precisam
  dele; a feature `sqlite` liga `sqlite-use-returning-for-3_35`, como o
  SQLAlchemy usa no SQLite 3.35+.
- **`F` e `Values`.** `F` é um enum com `+`, `-`, `*`, `/` (também com o
  literal à esquerda, `10 - F::new("stock")`) e `F::excluded` para o
  `set_` do upsert; o literal toma o tipo da coluna de destino, como o
  bind do SQLAlchemy. `Values` mantém a ordem. Um update em lote grava
  `updated_at` quando o chamador não grava, como o `onupdate`.
- **Signals por tipo.** O registro é global por `TypeId` da entidade
  (sem MRO: não há herança de model). O handler é sempre `async`, recebe
  `SignalInstance` (`Unsaved(ActiveModel)` no `PreSave`, `Stored(Model)`
  nos outros) e é identificado pelo `Arc` no `connect`/`disconnect`. Sem
  `on_signal`: o decorator é o próprio `connect`.
- **`dialect_insert` não entra:** o `OnConflict` do SeaORM já escreve o
  dialeto.
- **Contrato** em `tests/repository_writes_contract.rs`: 26 passos em
  ordem sobre SQLite, com resultado ou erro, os signals disparados e a
  tabela depois de cada um.

## D62 — `db`, webhook inbox e erros de integridade (2026-12-10)

Base: `tempest_fastapi_sdk.db.webhook_inbox` e `db.integrity` da v0.385.0.

- **Tabela pelo `#[model]`.** `webhook_event` é mais um tipo de tabela do
  atributo, como `outbox`; o `UNIQUE (provider, external_id)` sai de
  `webhook_event_indexes`, com o nome que a naming convention do Python dá
  (`uq_<tabela>_provider_external_id`).
- **Opções fechadas.** `max_attempts` é `NonZeroU32` e `stale_after` é
  `Option<Duration>`: os `ValueError` do construtor Python não compilam.
  Backoff negativo conta como zero. `clock` entra nas opções, como no
  `OutboxRelay`.
- **`record` sempre com `ON CONFLICT DO NOTHING ... RETURNING`.** O Python
  tem o caminho com `begin_nested` para dialetos sem `ON CONFLICT`; o SDK
  Rust só fala SQLite e PostgreSQL, que têm. O `ValueError` de provider ou
  `external_id` vazio vira 500 (D61).
- **Handler recebe a `DatabaseTransaction`.** O erro do handler vai para o
  `last_error` pelo `Display`; o Python grava `Tipo: mensagem`, e um erro
  Rust não tem nome de tipo. O teste de contrato monta o texto igual.
- **SQLite e schema em cache.** O SQLite resolve o alvo do `ON CONFLICT`
  com o schema já lido pela conexão, antes de checar o cookie: conexão do
  pool aberta antes do `CREATE INDEX` falha com `ON CONFLICT clause does
  not match`. O Python não vê porque cria o schema antes de abrir o pool;
  a doc manda rodar a migration antes de subir.
- **Integrity sem regex.** Os padrões do Python viraram busca de prefixo e
  aspas, sem a crate `regex` na base. No PostgreSQL os campos estruturados
  vêm do `PgDatabaseError` do sqlx (code, detail, constraint, table,
  column), o equivalente aos atributos do `asyncpg`. O `driver=` do
  `describe_database_error` sai: o tipo do driver Rust não é o do Python.
- **Contrato** em `tests/inbox_contract.rs`: 18 passos do inbox com a
  tabela depois de cada um, as mensagens capturadas do Postgres 16 e do
  SQLite que o teste do Python usa, e violações reais no SQLite com o
  `describe`. O merge dos campos do servidor é testado no módulo, contra
  os casos `merged` da mesma fixture.

## D63 — `db`, leituras do repository: resolve, delta sync e full-text (2026-12-10)

Base: `tempest_fastapi_sdk.db.repository` e `db.search` da v0.385.0.

- **Módulo `reads.rs`.** `cursor_paginate` sai do `repository.rs` (que
  passaria de 1000 linhas) para junto de `changes_since`, que reusa o mesmo
  keyset com uma condição extra (o `deleted_at IS NULL` do
  `include_deleted: false`, que no Python é o `query=` base).
- **`resolve` com `ModelRef`.** O Python aceita id ou instância e
  re-anexa a instância destacada à sessão; modelo do SeaORM não tem
  sessão, então `ModelRef::Model` volta como veio.
- **`changes_since` devolve `SyncPaginationSchema`**, o envelope que o
  Python monta à mão com o dicionário do `cursor_paginate` e o
  `server_time`. `watermark_lag` negativo é 500 (o `ValueError`, D61).
  `since` vira o filtro `<order_by>__gt` com o instante no texto que o
  Python grava, então o cursor sai byte a byte igual.
- **Full-text num `Expr::cust_with_exprs` só.** Aninhar o `tsvector` como
  operando faz o `sea-query` pôr parênteses extras; o SQL inteiro é um
  template com as colunas e o termo como operandos, e sai igual ao do
  SQLAlchemy a menos de aspas de identificador e caixa. A língua é um enum
  de nomes minúsculos, inlinada como o `_regconfig` do Python.
- **Contrato** em `tests/repository_reads_contract.rs`: 21 passos sobre
  SQLite (onde o full-text cai no `LIKE`) e o SQL de condição e rank que o
  SQLAlchemy compila para PostgreSQL, em três casos. Sem PostgreSQL vivo:
  o ranking real não é exercitado.

## D64 — `db`, repository multi-tenant (2026-12-10)

Base: `tempest_fastapi_sdk.db.tenant` da v0.385.0.

- **Escopo dentro do `BaseRepository`, não subclasse.** O Python
  sobrescreve uma dúzia de métodos da base. Em Rust não há herança: o
  escopo é um campo do repository, ligado por `for_tenant(tenant_id)` /
  `for_tenant_field(campo, tenant_id)`, e cada ponto que monta `WHERE`,
  insert, upsert, update ou delete o aplica. `TenantScopedRepository` é um
  alias de `BaseRepository`, o nome do Python. Vantagem: método novo da
  base já nasce com escopo, sem lista de overrides para esquecer.
- **Construtor.** O `AttributeError` de model sem a coluna vira
  `RepositoryConfigError`.
- **Checagem de instância.** O Python lê o histórico de atributo da sessão.
  Aqui o `ActiveValue` diz o mesmo: `Unchanged` é o tenant gravado, `Set` é
  mudança (o gravado é lido do banco pelo id) e `NotSet` também lê do
  banco. Linha de outro tenant → 404; mudança de tenant → 500 (o
  `ValueError`). A leitura acontece antes de qualquer `await`, para o
  futuro continuar `Send` sem exigir `ActiveModel: Sync`.
- **Upsert** com atualização ganha `ON CONFLICT ... DO UPDATE ... WHERE
  tenant = ?`, o `_upsert_conflict_where` do Python.
- **Contrato** em `tests/tenant_contract.rs`: 27 passos com dois tenants e
  a tabela depois de cada um; seis mutações (escopo de leitura, where do
  upsert, stamp, as duas checagens de instância e o `delete_batch`)
  derrubam o teste.

## D65 — `db`, `explain_queries` e `SlowQueryLogger` (2026-12-10)

Base: `tempest_fastapi_sdk.db.explain` e `db.slow_query` da v0.385.0.

- **Gancho: o metric callback do SeaORM.** O Python ouve eventos do
  SQLAlchemy (`do_orm_execute`, `before/after_cursor_execute`). O SeaORM
  chama `set_metric_callback` após cada statement com o tempo e o
  `Statement`, e o leva para as transações que a conexão abre. É a mesma
  informação, sem crate nova.
- **Por handle, não por engine.** O callback vive no `DatabaseConnection`
  em que foi posto; um clone anterior não é medido. `attach_to(&manager)`
  troca a conexão guardada no manager, então todo handle pedido depois é
  medido. `detach` põe um callback vazio.
- **`explain_queries` recebe o bloco como closure** (`|db| async {..}`) em
  vez de context manager: roda numa cópia da conexão que grava os
  statements e explica cada um depois, na conexão original. O `sql` do
  plano é o do SeaORM.
- **`explain` do slow logger roda numa task** (o callback é síncrono) e
  loga a linha com o plano quando ela termina; sem runtime tokio, loga sem
  o plano.
- **Opções fechadas.** `threshold_ms` negativo conta como zero (o
  `ValueError`); o nível é um `tracing::Level`.
- **Contrato** em `tests/explain_contract.rs`: os planos de quatro
  statements no SQLite batem com o Python (SQLite 3.47 do Python, 3.54 do
  `libsqlite3-sys`, mesmo texto), o relatório vazio, e o formato da linha
  do slow logger.

## D66 — `db`, `DatabaseBackup` (2026-12-10)

Base: `tempest_fastapi_sdk.db.backup` da v0.385.0.

- **Só a biblioteca.** O `tempest db backup/restore` do Python é uma casca
  de typer sobre a classe. O grupo `db` da CLI continua fora (D45); quem
  precisa chama `DatabaseBackup` num binário próprio.
- **Síncrono, como no Python.** `std::process::Command` e `std::fs`; o
  rustdoc manda usar `spawn_blocking` em código async. Sem crate nova.
- **URL lida à mão** no formato do `make_url`: usuário e senha
  percent-decoded, `?query` fora do banco, IPv6 entre colchetes.
- **Erro fechado.** `BackupError` tem uma variante por exceção do Python
  (`BackupToolMissingError`, `UnsupportedBackupBackendError`,
  `FileNotFoundError`, `RuntimeError`) com a mesma mensagem, mais `Io` para
  falha do próprio SDK; `python_name()` devolve o nome.
- **Caminho no formato do `pathlib`** nas mensagens (`./gone.db` vira
  `gone.db`).
- **Contrato** em `tests/backup_contract.rs`: 26 passos contra
  `pg_dump`/`pg_restore`/`psql`/`docker` falsos (shell só com builtins)
  comparam argumentos, `PGPASSWORD`, stdin, arquivos gerados com modo, e
  mensagens de erro. Cada passo roda num processo filho do binário de
  teste, com `PATH` e diretório próprios, porque `set_var` é `unsafe` e o
  crate proíbe `unsafe`.

## D67 — `db`, `EnumSync` e PostgreSQL descartável no gate (2026-12-10)

Base: `tempest_fastapi_sdk.db.enum_migrations` da v0.385.0.

- **O buraco é do schema sync.** O SeaORM 2.0.4 compara o `CREATE TYPE`
  do enum com o do banco; se a lista mudou, tenta criar de novo e o
  PostgreSQL recusa (`// TODO add enum variants` no `schema/builder.rs`).
  `EnumSync` roda antes e deixa o tipo igual ao da entidade.
- **Só a metade que não é Alembic.** Portados: a detecção do
  `sync_enum_types` (membros em `pg_enum`, rename pelo `udt_name` das
  colunas), a troca do `ReplaceEnumOp` (`postgresql_replace_statements`,
  com `DEFAULT` retirado e devolvido) e o `RenameEnumTypeOp`. Fora: render,
  `CreateEnumCheckOp`/`DropEnumCheckOp`, `CreateEnumTypeOp`/`DropEnumTypeOp`
  e os hooks de autogenerate, que só existem para o Alembic. SQLite fica de
  fora: o SeaORM não grava `CHECK` de enum.
- **`RegisterEntity`.** Trait implementado para o `SchemaBuilder` do
  SeaORM e para o `EnumSync`, para o `register` do serviço gerado alimentar
  os dois. As entidades declaram o enum pela `ColumnType::Enum` da coluna;
  `declare` cobre declaração sem entidade.
- **Quoting do SQLAlchemy.** `quote_identifier` porta as 102 palavras
  reservadas do dialeto e a regra `_requires_quotes`, para a DDL sair igual.
  O `DEFAULT` remapeado mantém o comportamento do Python: o primeiro
  literal da expressão (até de um `nextval('x')`).
- **PostgreSQL descartável.** `scripts/with_postgres.sh` sobe
  `postgres:17-alpine` (digest fixo) em porta aleatória de loopback, dados
  em tmpfs e `fsync` desligado, e exporta `TEMPEST_TEST_POSTGRES_URL`;
  entra no `make test`, no `make fixtures` e no `fixtures-check`, como
  Redis, MinIO e RabbitMQ (D27). O recorder e o teste criam um banco
  próprio por cenário.
- **Contrato** em `tests/enum_sync_contract.rs`: 4 casos de DDL e 11
  cenários no PostgreSQL (membro novo, remoção e reordenação, rename,
  rename com membro novo, tipo compartilhado, nome antigo ainda declarado,
  colunas em tipos diferentes, membro removido em uso com rollback)
  comparam mudanças planejadas e o estado final (labels, tipo e default da
  coluna, valores).

## D68 — `api`, cotas: token bucket e política por plano (2026-12-10)

Base: `tempest_fastapi_sdk.api.middlewares.quota` e o modo `policy=` do
`RateLimitMiddleware` da v0.385.0.

- **Modo de política no mesmo middleware.** `RateLimitOptions` ganha
  `policy` e `quota_store`, como os kwargs do Python; os dois modos se
  excluem com a mesma mensagem. Na política, a resposta aceita leva
  `RateLimit-Reset`.
- **Regra fechada.** `RateLimitRule::new` valida com as mensagens do
  `__post_init__`; os campos são leitura. `effective_scope` reproduz o
  `{:g}` do Python (`"7/1e+06s"`).
- **Política como trait sobre `Parts`.** `RateLimitPolicy::rules_for`
  recebe o cabeçalho da requisição; o resolvedor de plano é
  `PlanResolver` (`Arc<dyn Fn(&Parts) -> Option<String>>`). Os planos são
  `Vec<(nome, regras)>`, na ordem do `dict`.
- **Redis com o script do Python**, byte a byte depois do prólogo de
  `TIME`, então réplicas Rust e Python dividem as chaves.
- **Contrato** em `tests/quota_contract.rs`: campos derivados de 8 regras,
  8 erros de configuração, 7 cenários do `MemoryQuotaStore` com relógio
  falso, 5 cenários do middleware (bucket estático, plano por header, plano
  por claim JWT com chave por plano, planos com regras iguais, recusa
  customizada) e o `RedisQuotaStore` no Redis descartável, com fail-open.

## D69 — `oidc`: `OidcTokenVerifier` (2026-12-10)

Base: `tempest_fastapi_sdk.api.oidc_verifier` e o `token_verifier` do
`OIDCProvider` da v0.385.0, com o PyJWT 2.15.1 que ela fixa.

- **Feature `oidc`, o nome do extra.** Não entra crate nova: `rsa`, `p256`,
  `ed25519-dalek` e `sha2` já passaram na D9 com o WebAuthn e o Firebase.
- **O PyJWT portado, não substituído.** Do PyJWT vem o que decide o
  contrato: que chave do JWK Set é usável (`PyJWK`/`PyJWKSet`), a
  decodificação estrita do segmento, `crit`, o `int()` dos claims de tempo
  e o nome da exceção, que vira o `reason`. A aritmética fica nas crates.
- **Algoritmos fechados.** Só RS256/384/512, PS256/384/512, ES256 e
  EdDSA (Ed25519); outro nome em `algorithms` é `OAuthClientConfigError` no
  `new`, em vez de verificar com uma crate que a D9 não aprovou. Chave de
  outro algoritmo no set é guardada e recusa com `InvalidKeyError`.
- **Relógio do cache por `with_clock`**, como o `MemoryQuotaStore`; o
  `exp` usa o relógio de parede, como o PyJWT.
- **`assert_audience_with`** recebe os `details` da recusa, para o
  verificador mandar `{issuer, reason}` e os provedores `{provider}`.
- **Contrato** em `tests/oidc_verifier_contract.rs`: 20 cenários contra o
  `FakeHttp` (todo algoritmo, chaves puladas, 16 recusas de cabeçalho,
  21 de claims, público, leeway, falhas do set, retry do 5xx, cool-down,
  `lifespan`, rotação de chave), 5 erros de configuração e o
  `OidcProvider` com `token_verifier`. Chaves derivadas de semente e
  assinaturas determinísticas (ECDSA RFC 6979, PSS com sal fixo) deixam a
  fixture estável.

## D70 — `firebase`: `check_revoked` (2026-12-10)

Base: `FirebaseAuth(check_revoked=True)` da v0.385.0 sobre o
`firebase-admin` 7.5.0 (`_check_jwt_revoked_or_disabled`, `get_user`,
`UserRecord`) e o `google-auth` que ele usa.

- **Conta de serviço compartilhada.** A asserção RS256, o token em cache e
  a renovação no `401` saíram do `push::fcm` para `auth::google_account`
  (`GoogleSession`), usados pelo FCM e pela revogação. `FcmCredentials` e
  `FcmConfigError` continuam no mesmo caminho público.
- **Só com conta de serviço.** Sem `credentials_json`/`credentials_path`, o
  `new` falha; o Python cai na ADC. O emulador continua fora.
- **A ordem e a verdade do Python.** Desabilitado (`bool()` do campo, então
  `"false"` desabilita) antes de revogado; `int(validSince)` que falha vira
  `401 FIREBASE_TOKEN_INVALID` (o `ValueError` que o `except` pega);
  `iat * 1000 < validSince * 1000`. Usuário inexistente, status de erro
  depois dos retries e token recusado viram `500`, a exceção do
  `firebase_admin` que o Python não trata.
- **`firebase.rs` dividido** em `firebase_jwt.rs` (decodificação e JWKS) e
  `firebase_revocation.rs`, para ficar abaixo de 1000 linhas.
- **Contrato** em `tests/firebase_revoked_contract.rs`: 23 passos com o
  corpo da resposta e os bytes de cada requisição ao token e ao
  `accounts:lookup` (asserção determinística com o relógio fixo).

## D71 — `admin`: escopo de linha (2026-12-10)

Base: `AdminModel(row_scope=...)` da v0.385.0 (`scope_for`,
`_get_scoped`, `_write_in_scope`, `_delete_scoped`, `_toggle_in_scope` e
as rotas que os chamam).

- **Um escopo no router, não um por model.** `AdminModel` não é genérico
  sobre o principal (D51), então o `row_scope` mora no
  `AdminRouterOptions`, como a `access_policy`: `AdminRowScope<P>` é um
  `Fn(&P, &AdminModel) -> Option<Condition>`, e `None` deixa o model sem
  restrição. Síncrono, como a política.
- **Sem `AdminRowScopeError`.** No Python o escopo que esquece o `return`
  devolve `None` e o painel recusa (fail closed). Em Rust o tipo já separa
  "sem escopo" (`None`) de "nenhuma linha" (`Condition::any()` vazia).
- **Escrita na transação do adaptador.** `AdminEntity` recebe o escopo em
  `find`, `insert`, `update`, `delete` e `set_active`; com escopo, o
  adaptador genérico abre a transação, escreve, conta a linha dentro do
  escopo e desfaz quando ela saiu (`insert` → `None`, `update` →
  `AdminUpdate::OutOfScope`, `set_active` → `None`). A versão otimista
  (`AdminUpdate::Conflict`) também roda dentro dela. Mudança que quebra
  quem implementa ou chama `AdminEntity` à mão.
- **Lote sem a pré-filtragem.** O Python filtra os `ids` pelo escopo antes
  de agir; aqui o escopo entra com `AND` no `DELETE`/`UPDATE`, o que dá o
  mesmo conjunto de linhas.
- **Fora do que existe.** FK, inlines, upload, import e ações customizadas
  ainda não foram portados; o escopo entra neles com cada fatia.
- **Contrato** em `scripts/python_admin_scope_fixtures.py` →
  `tests/fixtures/admin_scope.json`: 27 passos (notas por e-mail do
  principal, flags pelo `is_active`) e as linhas finais.

## D72 — `admin`: chave estrangeira e autocomplete (2026-12-13)

Base: `fk_fields`, `fk_label`, `AdminModel(autocomplete_fields=...)`,
`_fk_scope_errors`, `_resolve_fk_options`, `_fk_filter_options`,
`_form_fields`, `_decorate_autocomplete_fields`, `autocomplete`,
`FK_OPTION_CAP`, `_AUTOCOMPLETE_LIMIT` e `autocomplete.html` da v0.385.0.

- **Metadados lidos do `Relation` do `SeaORM`.** `EntityAdapter::new()`
  percorre `E::Relation::iter()`, ignora `is_owner` e `skip_fk` (como o
  `privacy`, D46) e guarda em `AdminColumn::foreign_key` (`AdminForeignKey
  { table, column }`) o primeiro destino de cada coluna, reproduzindo
  `next(iter(column.foreign_keys))`.
- **Ordem de leitura sem `ORDER BY`.** `BaseRepository.list(where=...)` e o
  `autocomplete` do Python não aplicam `ORDER BY`, ao contrário de
  `AdminEntity::page` (que cai para `created_at DESC`). `AdminEntity::list`
  faz o `SELECT` sem ordenação com `LIMIT`, e
  `AdminEntity::autocomplete_condition` aplica o `ILIKE` literal do termo
  inteiro (sem tokenizar por espaço), `OR` sobre os `search_fields` do alvo.
  Mudança que quebra quem implementa `AdminEntity` ou chama
  `build_form_fields` à mão.
- **Validação contra o `row_scope` do alvo.** Como o `row_scope` em Rust
  mora no router (`AdminRowScope<P> -> Option<Condition>`, D71), alvo que
  devolve `None` é tratado como `referenced.row_scope is None` no Python: a
  validação de campo é pulada e fica a cargo da restrição do banco; alvo
  que devolve `Some(cond)` exige que a linha exista naquele escopo,
  respondendo `form.error.fk_missing` quando falta ou está fora. Valor
  igual ao já gravado na edição é mantido sem rechecagem, e o `<select>`
  adiciona `(valor, valor)` quando o valor atual não está nas opções.
- **Template e filtros.** `autocomplete.html` passa a ser copiado pelo
  gravador para `src/admin/assets/templates/`; `admin::templates` registra
  `string` (usado pelo `select` em `form.html`), `tojson` (o
  `htmlsafe_json_dumps` do Jinja2: ASCII + escapes `\u003c`/`\u003e`/
  `\u0026`/`\u0027`, marcado seguro) e a rota nomeada `admin_autocomplete`.
- **Exibição na lista e no detalhe.** No Python v0.385.0, colunas FK são
  renderizadas como o valor bruto via `cell(...)` tanto em `_RowView` quanto
  em `_detail_response`, sem link nem rótulo extra (`links` no detalhe é só
  M2M).
- **Fora desta fatia.** Inlines (`Inline`, `_build_inlines`, `inline_submit`)
  e `RelatedCount` ficam para a fatia seguinte.
- **Contrato** em `scripts/python_admin_fk_fixtures.py` →
  `tests/fixtures/admin_fk.json`: 30 passos (lista e filtro FK, formulário de
  criação/edição com select/autocomplete/sem `VIEW`/não registrado, prefill
  e preservação de valor fora do escopo, criação/edição recusada e aceita no
  escopo do alvo e fora dele, rota `autocomplete` com busca por nome/e-mail,
  sem tokenização, escape `%`, escape HTML/`tojson`, `403` e `404`) e as
  linhas finais.

## D73 — Base do contrato: `tempest-fastapi-sdk` v1.0.0 (2026-12-13)

**Contexto.** O Python lançou a v1.0.0 (280 commits depois da v0.385.0):
a raiz do pacote exporta só o núcleo, os nomes depreciados saem, os
retornos públicos se estreitam e a superfície MinIO vira S3. As fixtures
eram gravadas na v0.385.0.

**Decisão.** O `TAG` de `scripts/python_sdk.sh` passa a `v1.0.0`; toda
fixture foi regravada e todo contrato passa nela. Onde o Python mudou de
comportamento, o Rust acompanha (a fonte é o código da tag, não a doc).

- **Gravadores.** Importam dos subpacotes (`.db`, `.auth`, `.api`,
  `.sessions`, `.exceptions`...), não da raiz; os módulos partidos no
  #1064 (`auth._service_*`, `admin._routes_*`) são corrigidos módulo a
  módulo (`auth_service_patches()`).
- **MinIO → S3 (D3: mesmo nome do Python).** Feature `minio` → `s3`,
  `AsyncS3Client`, `BucketRoutedS3Client`, `S3Options`,
  `ArtifactRegistry::s3`; saem `MinioSettings` e `minio_kwargs()`. Os oito
  `MINIO_*` saem dos `deprecated_env_aliases` e entram no novo atributo
  `removed_env_vars` do derive (`BaseAppSettings::removed_env_vars`): uma
  variável velha ainda definida falha a carga com `OLD -> NEW`, sem valor.
  O serviço e as imagens do servidor MinIO no compose mantêm o nome do
  produto, como no Python.
- **Erro do S3 traduzido (`storage._errors` do Python).** A tradução fica
  no transporte, onde nasce o erro: `StorageError::from_s3` ordena pelo
  código (`S3_NOT_FOUND_CODES` → `ObjectNotFound` 404,
  `S3_UNAVAILABLE_CODES` → `Unavailable` 503, resto → `Refused` 502),
  resposta que não é documento S3 vai por status
  (`UNAVAILABLE_HTTP_STATUSES` → 503, resto 502) e falha de conexão ou de
  leitura do corpo é 503. O `s3_code` e a causa (`S3Cause`) ficam na
  variante para log e para quem decide (`bucket_exists` olha
  `NoSuchBucket`; o `S3TusStore` trata `ObjectNotFound` como ausente, o
  `FileNotFoundError` do Python); o corpo HTTP leva só o envelope. XML de
  erro malformado continua `Io`, como o `minio` deixa escapar o
  `ParseError`.
- **Segredo é `SecretStr`.** Os campos que o Python passou a `SecretStr`
  (#993) mudam de tipo. Os checks de sistema comparam o valor
  (`get_secret_value()`): o `CheckContext` dos settings serializa com
  `with_revealed_secrets`, flag por thread que só o `SecretStr` lê; o dump
  comum continua mascarado.
- **Correções do Python que fecham desvios D11** (linhas removidas da
  tabela): `export Y=2` no `secrets init`; id do tus com `\n` final e nome
  com sinal vocálico índico; a mensagem de retry que girava para sempre
  em vez de ir para a `dead_exchange`; o CSV do export com `;=` (agora
  `;'=` nos dois).
- **Comportamento novo portado:** `401` com `WWW-Authenticate`,
  `DEFAULT_LEGACY_TYPE_CLAIMS`, throttle e `409` no `mfa_confirm`,
  `OAuthEmailTaken` para identidade irmã, `EMAIL_REQUIRE_TLS`,
  `cursor_paginate` recusando coluna anulável (`reason`), `Link` que
  preserva a query, SSE por CR/LF/CRLF, endurecimentos de IP (CORS, links,
  egress, endpoint de storage, NAT64), redação, CSRF com cookie vazio, Web
  Push com chave inutilizável, cotas com janela não finita, `doctor` que
  pula Redis/RabbitMQ no default, `user create` em minúsculas,
  `route_prefix` raiz recusado, `declare_topology` com as cadeias de retry
  lembradas e o *undeliverable guard* do worker de tasks.
- **Undeliverable guard.** O Python embrulha o `listen` do broker; em Rust
  o mesmo vive no `TaskQueue::handle_message`, por onde passam todas as
  entregas. O erro do corpo que não decodifica é `ValueError("Cannot parse
  message: ...")`: o Python entrega o erro do formatter (pydantic ou
  `json`), ambos `ValueError`.

**Diferente do Python (D11).**

- `EmailUtils` com `require_tls` e os dois TLS desligados falha no envio
  (`TransportFailure`, `smtp`); o Python recusa na configuração.

**Fora desta fatia** (novidade da v0.386..v1.0.0 ainda não portada):
dependencies de lifespan dos managers, `EndpointDoc`, filtro de período e
cartão de série nas métricas do admin, alerta por e-mail na falha terminal
de task e de consumidor (#1053), `DbDeadLetterSink` para dado pessoal
(#1054), `tempest mercado-pago fake-api --state-file`,
`GracefulShutdownMiddleware.wrap`, `BaseRepository.reload_after_insert` e
o `COUNT(*)` sem `ORDER BY` do `paginate`. Entram com o módulo dono, cada
um com o contrato dele.

**Consequências.** Quem usa a feature `minio`, `StorageError::S3`, os
segredos como `String` ou constrói `EmailUtilsOptions`,
`MfaConfirmOptions` e `OrderByNotAllowedException` por literal quebra (o
crate é 0.x; o CHANGELOG lista a troca). Subir a base de novo é o mesmo
roteiro: trocar o `TAG`, `make fixtures`, contrato a contrato.

## D74 — `admin`: inlines só leitura (2026-12-13)

Base: `Inline`, `_AdminRouterDetail.build_inlines` (metade só leitura),
`_INLINE_ROW_LIMIT` e o trecho de inlines do `detail.html` da v1.0.0.

- **`AdminInline` guarda um `AdminModel` do filho.** O Python recebe a
  classe e, sem admin registrado, monta `AdminModel(inline.model,
  can_create=False)` a cada request. Em Rust o tipo do filho só existe na
  construção, então `AdminInline::new::<E>` já cria esse admin descartável
  e o router o usa quando `site.get(slug)` falha.
- **`fk_field` validado na construção.** O Python aceita qualquer nome e
  falha no request (`UnknownFilterKeyException`). Em Rust coluna
  inexistente é `AdminConfigError` em `AdminInline::new` (D11: tipo
  fechado recusa cedo).
- **Contagem e leitura separadas.** O Python lê todos os filhos e corta em
  50 na memória; em Rust é `count` + `list(limit 50)`, ambos sem `ORDER BY`
  (mesma ordem de armazenamento). Saída idêntica, sem carregar tudo.
- **`AdminEntity::equals_condition`** monta `coluna = valor` com o tipo da
  coluna. Quebra quem implementa o trait à mão.
- **Fora desta fatia:** o formset editável (`Inline(editable=True,
  can_delete=...)`, a rota `POST /m/{slug}/{identity}/inlines/{child}` e o
  re-render com erro, `inline_error`). Entra na próxima fatia.

**Consequências.** Contrato `admin_inline.json`: filho registrado com
`row_scope` e 52 linhas (truncamento), segundo inline do mesmo filho por
outra chave com `list_display` e `label`, filho não registrado com
`hashed_password` escondido, filho negado pela política e pai sem filhos.

## D75 — `admin`: formset editável dos inlines (2026-12-13)

Base: `Inline(editable=..., can_delete=...)`, `_build_editable_inline`,
`_prefix_row_fields`, `inline_editable_names`, `inline_submit` e o formset
do `detail.html` da v1.0.0.

- **`inline_editable_names` sem upload e senha.** O Python tira
  `upload_fields`, `autocomplete_fields` e `password_fields`. Upload e
  senha ainda não existem em Rust (entram com as fatias deles), então sai
  só o `autocomplete_fields`, além da chave do pai. Quando upload e senha
  chegarem, a função ganha os dois.
- **`only` aplicado depois.** O Python passa `only=names` a
  `build_form_fields` e `parse_submission`. Em Rust o filtro roda no
  resultado (mesma ordem, mesmos erros), sem mudar a assinatura pública das
  duas funções.
- **Cada linha grava sozinha.** A docstring do Python fala em "uma
  transação", mas `repository.add`/`update` comitam por linha; o contrato
  (`save_errors`) fixa que a linha válida do mesmo POST fica salva quando
  outra falha. Rust faz o mesmo: `insert`/`update`/`delete` por linha.
- **Detalhe compartilhado.** `render_detail` (o `_detail_response` do
  Python) monta a página com `inline_overrides` e `inline_error`; o GET do
  detalhe e o 400 do formset passam por ele.

**Consequências.** Contrato `admin_formset.json`: atualização, inclusão,
exclusão, linha nova em branco ignorada, linha de outro pai e fora do
escopo ignoradas, chave do pai forjada descartada, erros de campo com
escrita parcial, `403` de inclusão sem `Create`, caixa de excluir ignorada
sem `can_delete`, `404` para inline só leitura ou desconhecido e pai
inexistente, CSRF errado.

## D76 — `admin`: muitos-para-muitos (2026-12-13)

Base: `AdminModel(m2m_fields=...)`, `_check_m2m_fields`, `m2m_targets`,
`reachable_ids`, `m2m_order`, `m2m_option_rows`, `m2m_extra_rows`,
`m2m_form_fields`, `parse_m2m`, `m2m_detail` e o `multiselect` do
`form.html` da v1.0.0.

- **Junção nomeada.** O Python lê o `secondary` do `relationship`. O
  `SeaORM` declara muitos-para-muitos com `Related::via()`, que não é
  alcançável de um `AdminEntity` apagado; `AdminManyToMany::new::<Alvo>`
  recebe a tabela de junção e as duas colunas. O `_check_m2m_fields` do
  Python (recusa relação sem `secondary`) vira a recusa de nome em branco.
- **Junção sem model.** A leitura é `alvo.id IN (SELECT alvo_col FROM
  junção WHERE origem_col = ?)` e a escrita `DELETE` + `INSERT` nas duas
  colunas, dentro da transação de `insert`/`update` (que passam a receber
  `links`). O SQLAlchemy grava a diferença; o estado final é o mesmo para
  uma junção de duas colunas, que é o que o `secondary` do Python é.
- **Ordem do detalhe.** O Python lê a coleção pelo `relationship`, sem
  `ORDER BY`; Rust lê as linhas do alvo sem `ORDER BY` (ordem de
  armazenamento do alvo). O contrato fixa os casos em que as duas coincidem.
- **`FormField::selected`.** O Python guarda lista em `value` no
  `multiselect`; em Rust `value` continua `String` e o `Serialize` manual
  emite `selected` como `value` nesse widget, para o template
  (`val in f.value`) ver lista e não substring.
- **`readonly_fields_for` não existe em Rust**: o campo travado é o de
  `readonly_fields`, na criação e na edição.
- **Fora desta fatia:** o formulário de restauração e o de duplicar, que
  também desenham os multi-selects, chegam com a auditoria e as ações.

**Consequências.** Contrato `admin_m2m.json`: alvo registrado com
`row_scope` e vínculo de outro dono mantido em toda gravação, alvo não
registrado (sem link), alvo negado pela política (campo ausente, vínculo
intacto), id fora do escopo, id inválido e id inexistente recusados, id
repetido no POST, edição só de vínculos sem mexer em `updated_at`, e
re-render com a seleção postada. `scripts/python_admin_fixtures.py` passa a
gravar as linhas por chave primária, para ler as junções sem `id`.

## D77 — `admin`: filtro de data na lista (2026-12-13)

Base: `_filter_kind` (`"date"`), `_coerce_date_bound`,
`_date_shortcut_ranges`, `_date_shortcut_url` e o ramo `daterange` de
`_resolve_filters_and_order` e `filter_specs` da v1.0.0.

- **Fuso.** O Python lê o dia em `display_timezone` (UTC quando não há). O
  Rust ainda não tem `display_timezone`: o dia e o "hoje" dos atalhos são
  UTC, igual ao Python sem fuso configurado. Quando o `display_timezone`
  chegar, os dois pontos (`bound` e `date_spec` em `router/dates.rs`) leem
  o fuso do model.
- **Filtro como `Filters`.** Os limites entram como `<campo>__gte` /
  `__lt` (timestamp) ou `__lte` (data), as mesmas chaves que o repositório
  do Python recebe; o valor é texto ISO, que o `bind` converte pelo tipo da
  coluna.
- **`date.fromisoformat`** aceita só `YYYY-MM-DD` aqui: o `<input
  type="date">` não manda outra forma, e o contrato fixa o descarte de
  texto e de data impossível.

**Consequências.** Contrato `admin_dates.json`: timestamp com fronteira em
`23:59:59.5` e meia-noite, data inclusiva nos dois lados, limite inválido
ignorado, atalho ativo mantendo busca/ordem/filtro e descartando `page`,
paginação e export CSV com o intervalo. O helper de linhas do teste passa a
escrever microssegundos como o `isoformat` do Python.

## D78 — `admin`: `display_timezone` (2026-12-13)

Base: `AdminSite(display_timezone=)`, `AdminModel(display_timezone=)`,
`to_display_timezone`, `from_display_timezone`, `_localized`,
`offset_label`, `FormField.timezone` e os pontos que os chamam
(`_RowView`, `_router_detail`, `build_form_fields`, `parse_submission`,
`_coerce_date_bound`, `filter_specs`) da v1.0.0.

- **`jiff`, não `chrono-tz`.** `chrono-tz` reprova no D9 (último release
  em 2025-07, mais de 12 meses). `jiff` passa, lê a base tz do host como o
  `zoneinfo` do Python (com a base embutida onde o host não tem) e entra
  opcional na feature `admin`. Fica fora da API pública: o fuso aparece
  como `String` nas opções e o `DisplayZone` é `pub(crate)`.
- **`fold=0`.** `replace(tzinfo=zone)` do Python, numa hora que não existe,
  usa o offset de antes da transição (anda para frente) e, numa hora
  repetida, a primeira ocorrência. É o `compatible()` do `jiff`; teste
  unitário fixa os dois casos em `America/New_York`.
- **Célula com fuso.** O Python converte o `datetime` antes de desenhar e o
  filtro `cell` lê o offset dele. Em Rust o `AdminValue::DateTime` é UTC;
  o `CellValue` do template carrega o fuso junto e o filtro `cell` desenha
  a hora local, o `title` ISO local e o sufixo (`UTC` com offset zero).
  `AdminValue` não muda.
- **Erros.** O Python levanta `ValueError`; aqui é `AdminConfigError`
  (model) e `AdminSiteError::Timezone` (site), com o mesmo texto.

**Consequências.** Contrato `admin_timezone.json`: fuso herdado do site e
fuso próprio do model (Kiritimati, UTC+14, onde o "hoje" já é outro dia),
lista, detalhe com microssegundos, formulário com dica, edição sem offset e
com offset, re-render com erro, criação, filtro de data pelo dia local e o
export em UTC. O modelo do gravador usa `UtcDateTime`, que devolve aware no
SQLite como o `DateTimeUtc` do Rust.

## D79 — `admin`: ações customizadas (2026-12-13)

Base: `actions.py` (`AdminAction`, `AdminActionContext`,
`AdminActionResult`, `AdminSecret`, `admin_action`), o ramo `custom:` de
`bulk_action`, `call_custom_action`, `allows_custom_action`,
`secrets_response`, `already_processed`, `AdminSubmissionNonces` e
`action_secrets.html` da v1.0.0.

- **Construtor, não decorator.** `@admin_action(label=, name=,
  dangerous=)` vira `AdminAction::new(name, label, handler)` e
  `.dangerous()`. O `name` é obrigatório: Rust não tem `__name__` de
  closure.
- **Transação em vez de repository.** O Python dá `ctx.repository` e
  `ctx.db_session` e faz commit/rollback da sessão. Aqui o contexto leva
  `txn: Arc<DatabaseTransaction>`; o painel faz `commit` no `Ok` e
  `rollback` no `Err`. Handler que guarda o `Arc` depois do futuro não deixa
  o painel fechar a transação: ela cai no drop (rollback) e a resposta é
  `500`. `principal_id` entra no lugar do `principal` (o `AdminModel` não é
  genérico no principal), e `now` (o relógio do painel) no lugar do
  `utcnow` que o repository do Python usa para `updated_at`.
- **Erro do handler.** O Python repropaga a exceção para o handler de
  exceção do app. Aqui o `AppError` vira a própria resposta (é o que o
  handler do SDK faz), depois do rollback. O contrato não cobre esse caso:
  depende do app.
- **`action_policy` síncrona**, como a `access_policy` do Rust.
- **Fora desta fatia:** ação com `schema=` (formulário de entrada gerado de
  um model Pydantic, que não tem equivalente em Rust ainda), `bulk_edit` e o
  `make_activate_artifact_action` dos artefatos.

**Consequências.** Contrato `admin_actions.json`: menu com as ações
permitidas (a negada pela política some), escrita na transação com id fora
do escopo e id inválido descartados, nonce reusado e nonce vazio voltando
com "já enviado", ação sem retorno, página de segredos com e sem nonce
(`reload_safe`) e seus cabeçalhos, ação desconhecida (`400`), negada
(`403`), seleção vazia após escopo, sem ids e CSRF errado. O gravador ganha
`router_extra` para passar `action_policy` ao `make_admin_router`.

## D80 — `artifacts`: ação de ativar versão no admin (2026-12-14)

Base: `tempest_fastapi_sdk.artifacts.actions.make_activate_artifact_action`
da v1.0.0.

- **Genérica na entidade.** O Python lê `ctx.repository.model`; o
  `AdminActionContext` do Rust não carrega o model, então a função é
  `make_activate_artifact_action::<E>()` com `E: ArtifactVersionMixin`.
- **Argumentos viram campos.** `label=`, `name=` e `dangerous=` são os
  defaults (`Activate version`, `activate_artifact`, `false`); quem quer
  outro valor muda `name`/`label` da `AdminAction` devolvida ou chama
  `.dangerous()`.
- **Carimbo.** O `update` do SQLAlchemy aplica o `onupdate` de
  `updated_at` às irmãs e ao alvo; aqui as duas escritas gravam
  `ctx.now`, o relógio do painel, o mesmo instante.
- **Commit.** O Python faz `session.commit()` dentro do handler e o painel
  faz de novo; aqui só o painel faz, no `Ok`.
- Fica atrás de `admin` (que já liga `db`); nenhuma combinação nova em
  `check_features.sh`.

**Consequências.** Contrato `admin_artifact.json`: duas versões
selecionadas (aviso, nada gravado), uma (ativada, irmãs limpas, outro
`name` intocado, `updated_at` com o relógio do passo) e seleção inválida.

## D81 — Admin: export `.xlsx` (2026-12-14)

Base: `tempest_fastapi_sdk.admin.spreadsheet_io.build_xlsx`,
`_router_records._xlsx_cell` e o ramo `xlsx` do `export_view` da v1.0.0.

- **Disponível pela feature.** O Python pergunta em tempo de execução se o
  `openpyxl` importa (`spreadsheet_available`); aqui é
  `cfg!(feature = "spreadsheet")`. Com a feature, a lista mostra o botão e
  `export.xlsx` responde o workbook; sem ela, o `303` com
  `export.error.xlsx_extra` de antes.
- **O gravador deixa de esconder o extra na lista.** O patch de
  `spreadsheet_available` sai do `_routes_list` (fica no
  `_routes_create`, até a importação `.xlsx` chegar): toda lista das
  fixtures tem o botão, e o teste de contrato do admin passa a exigir a
  feature `spreadsheet`. O `303` sem a feature deixa de ter fixture.
- **Paridade pelo arquivo relido (D56).** Uma resposta `.xlsx` é gravada
  como o `openpyxl` a lê (`xlsx`, sem corpo nem tamanho); o teste relê a do
  Rust com o `dump` que saiu do `spreadsheet_contract.rs` para
  `tests/xlsx_dump/`. O dump aprende a célula booleana (`t="b"`) e decodifica
  `_xHHHH_` nas strings compartilhadas, como o `openpyxl`: o
  `rust_xlsxwriter` grava `\r` como `_x000D_`.
- **Texto vazio.** O `openpyxl` grava `""` como `inlineStr` sem valor; o
  `rust_xlsxwriter`, como célula em branco. Os dois leem `None`; o
  comparador lê o tipo gravado como `n`.
- **`CellValue::Bool`.** O `_export_value` mantém o `bool`, e o
  `SheetWriter` do Python o aceita (é um `int`) e o `openpyxl` grava célula
  booleana; o enum ganha a variante e `From<bool>`.
- **`Numeric` vira número**, como o `Decimal` do Python: o desvio D11 do
  CSV/JSON (`12.5` contra `12.50`) não existe no `.xlsx`.

**Consequências.** Fixtures do admin regeneradas com o botão; passos
`export_xlsx`, `export_xlsx_all`, `export_xlsx_empty` e
`export_prices_xlsx` no `admin_export.json`.

## D82 — Admin: ações do payout manual (2026-12-14)

Base: `tempest_fastapi_sdk.admin.manual_payout` da v1.0.0
(`make_mark_paid_action`, `make_reject_action`, `_summary`, as
constantes).

- **Entram as ações, o preset fica.** `manual_payout_admin` monta o
  `AdminModel` com upload do comprovante (`upload_fields`,
  `upload_accept`), `validate_edit`, `readonly_fields_for`, `choices`,
  `can_create`/`can_delete`/`can_toggle_active` e auditoria, que o admin
  Rust ainda não tem. As duas ações e as constantes funcionam hoje num
  `AdminModel` montado à mão.
- **Uma linha por savepoint.** O Python abre uma transação por linha na
  sessão do painel; aqui o `ManualPayoutService` roda sobre a transação da
  ação (`BaseRepository<_, DatabaseTransaction>`) e cada `begin` dele é um
  savepoint: o que mudou fica, o que falhou volta, e o painel commita no
  fim.
- **Tipos no lugar da fábrica.** O `ledger_factory(session)` do Python
  vira `make_reject_action::<E, U, W>(ledger, hooks)`: o serviço monta o
  ledger sobre o savepoint da linha. O parâmetro `model` vira o tipo `E`.
- **Ator.** `str(getattr(ctx.principal, "id", ctx.principal))` vira
  `ctx.principal_id`.
- **Erros por código.** O `except` por classe vira o `code` do
  `AppError` (`WALLET_MANUAL_PAYOUT_*`); o resto (`Invalid`, hook, banco)
  vai para "falharam" com `tracing::error!`, como o `logger.exception`.

**Consequências.** Contrato `admin_payout.json`: marcar três (uma muda,
sem comprovante, já finalizado), marcar de novo, recusar três (uma
estornada com `WITHDRAW_REFUND`, sem motivo, já finalizado) e recusar de
novo. As colunas de data que o serviço carimba com o próprio relógio
ficam fora da comparação.

## D83 — Admin: `choices` (2026-12-14)

Base: `choices` do `AdminModel` (`_config_parts._normalize_choices`,
`_choice_options`), `forms.build_form_fields` / `parse_submission` e
`_router_scope._filter_specs` da v1.0.0.

- **Pares, em ordem.** `AdminModelOptions::choices` é
  `Vec<(String, Vec<(String, String)>)>`: coluna e seus `(valor, rótulo)`.
  O `ChoiceSource` do Python aceita também uma classe `Enum` (valores
  rotulados pelo `humanize_field` do nome do membro) ou valores soltos;
  aqui um enum vira pares escritos por quem registra, e um valor solto é
  `(v, v)`. A referência de coluna (`Model.campo`) vira o nome.
- **Mesmas recusas.** Coluna que o model não tem e lista vazia são
  `AdminConfigError` com as mensagens do `ValueError` do Python.
- **Mesma precedência.** No formulário, autocomplete e chave estrangeira
  vêm antes de `choices`; no filtro, `choices` vem logo depois das datas e
  antes de chave estrangeira e booleano. A validação roda depois do
  obrigatório, sobre o valor sem espaços.

**Consequências.** Contrato `admin_choices.json`: lista com o filtro
(nenhum e um ativo), formulário de criação, envio fora das listas,
dois válidos (um com espaços, um sem prioridade) e formulário de edição.

## D84 — Admin: `readonly_fields_for` e `validate_edit` (2026-12-14)

Base: `readonly_fields_for`, `validate_edit`, `readonly_field_names_for`
e `editable_field_names(instance=)` do `AdminModel`, e o `edit_form` /
`edit_submit` de `_routes_edit.py` da v1.0.0.

- **Closures embrulhadas.** `AdminReadonlyFieldsFor` e
  `AdminEditValidator` guardam um `Arc<dyn Fn>` com `Debug` próprio, para
  o `AdminModelOptions` continuar `Debug + Clone`. A linha é o `AdminRow`
  gravado; o formulário, o `FormValues` (só texto: upload ainda não existe).
- **`only`, como no Python.** `build_form_fields` e `parse_submission`
  ganham `only: Option<&[String]>`; a edição passa
  `editable_field_names_for(&row)` no desenho, no envio e no redesenho, e
  o muitos-para-muitos recebe `readonly_field_names_for(&row)` como
  travado. Quebra a assinatura pública das duas funções (0.x).
- **Ordem do envio.** Erros do parse, depois os do `validate_edit` (que
  sobrescrevem o mesmo campo), depois o escopo das chaves estrangeiras.
- Edição em massa e restauração por auditoria, que o Python também trava,
  não existem ainda no Rust.

**Consequências.** Contrato `admin_locks.json`: formulário de uma linha
aberta e de uma fechada, salvar a fechada com `reason` (ignorado), recusar
`note` nela e salvar a aberta.

## D85 — Admin: duplicar registro (2026-12-14)

Base: `can_duplicate` do `AdminModel`, `forms.duplicate_values` /
`unique_field_names` e `duplicate_form` de `_routes_edit.py` da v1.0.0.

- **`AdminColumn::unique`.** Vem do `ColumnDef::is_unique` do SeaORM. O
  Python junta também as colunas de um `UniqueConstraint` ou índice único
  composto; o SeaORM guarda a chave composta (`unique_key`) sem getter
  público, então essas colunas são copiadas. O banco ainda recusa a cópia
  que repete a tupla, com o erro de conflito do formulário.
- **O resto igual.** Botão só com `can_duplicate`, `can_create` e
  `Create`; rota exige `View` e `Create`, linha no escopo (`404` fora
  dele); título `form.title.duplicate`; o envio vai para a criação comum.
  Upload e senha, que o Python também pula, não existem ainda no Rust.
- **Muitos-para-muitos.** O formulário lê os vínculos da linha de origem
  pelo mesmo caminho do formulário de edição.

**Consequências.** `AdminColumn` ganha um campo (quem implementa
`AdminEntity` à mão quebra). Contrato `admin_duplicate.json`: detalhe com e
sem botão, formulário de cópia, linha inexistente, model sem a opção e o
envio da cópia.

## D86 — Admin: `related_counts` (2026-12-14)

Base: `RelatedCount` de `_config_parts.py`, `_check_related_counts`,
`related_count_columns`, `parent_filter_fields` e `parent_filter_chips`
de `_router_relations.py`, e o `extra_fk_filters` de
`_resolve_filters_and_order`, da v1.0.0.

- **Nome.** `RelatedCount` vira `AdminRelatedCount`, como `Inline` virou
  `AdminInline`. Recebe o tipo do filho e o nome da coluna
  (`new::<Filho>("fk")`) no lugar do atributo mapeado; o alvo vem do
  `belongs_to` da coluna, e a falta dele é o mesmo `ValueError` do Python.
- **Uma consulta por coluna.** `AdminEntity::count_by` faz o
  `SELECT fk, COUNT(*) ... GROUP BY fk` com o `row_scope` do filho e
  decodifica a chave pelo tipo da coluna (UUID, inteiro, texto). É método
  obrigatório novo do trait (0.x).
- **Filtro do pai.** A lista e o export do filho aceitam `filter_<fk>` das
  contagens que apontam para ele, fora do `list_filter` e fora das colunas
  escondidas; o chip mostra o rótulo do pai (`fk_label`) quando o
  principal o vê e alcança, o id cru senão, e o link de limpar tira só
  esse filtro e a página.

**Consequências.** Contrato `admin_related.json`: lista de donos com as
duas contagens (com e sem link, rótulo explícito e plural), link seguido
com chip, chip com busca e ordenação preservadas, id inexistente e export
filtrado.

## D87 — Admin: `lenses` (2026-12-14)

Base: `Lens` de `_config_parts.py`, o ramo de lens de
`_check_filter_keys` e o `list_view` de `_routes_list.py` da v1.0.0.

- **Nome e forma.** `Lens` vira `AdminLens`, com os campos públicos do
  Python (`name`, `filters`, `order_by`, `label`) e construtores
  `with_filter`/`with_order_by`/`with_label`. `filters` é o `Filters` do
  `BaseRepository`, com as mesmas convenções.
- **Checagem.** Chave cuja coluna não existe ou cujo operador não está em
  `FILTER_OPERATORS` é recusada na construção com a mensagem do Python;
  `start_in`/`end_in` passam. O Python também recusa uma lens que filtra
  ou ordena por coluna de `exclude_fields`; essa checagem cruzada ainda
  não existe no Rust para nenhuma opção além de `autocomplete_fields`.
- **Lista.** Filtros da lens por baixo dos do usuário (o usuário vence na
  mesma chave), ordenação da lens só sem `sort` na URL, `lens` entra nos
  parâmetros da paginação e do link de export. O export, como no Python,
  não aplica a lens.

**Consequências.** Contrato `admin_lenses.json`: lista com as abas, cada
lens, lens sob ordenação do usuário, sob filtro do usuário (somado e
sobrescrito), com busca e lens desconhecida.

## D88 — Admin: edição em massa (`bulk_edit_fields`) (2026-12-14)

Base: `bulk_edit_fields` e `_check_bulk_edit_fields` do `AdminModel`, e
`_bulk_edit` / `_bulk_edit_form` de `_routes_bulk.py`, da v1.0.0.

- **Mesmo fluxo.** Três `POST` na rota de ação em massa (`bulk_field`,
  `bulk_input=1`, nonce), as mesmas recusas na mesma ordem (parse com
  `required`, escopo da FK, trava por linha com a contagem no plural,
  `validate_edit` até a primeira linha recusada), os mesmos `flash`.
- **`AdminEntity::update_many`.** Um `UPDATE` com `updated_at`, filtrado
  pelo escopo, numa transação; devolve `AdminBulkUpdate` (`Updated`,
  `OutOfScope`, `Refused`). `Refused` é o `IntegrityError` do Python,
  reconhecido pelo `SqlErr` do SeaORM (chave única ou estrangeira); outro
  erro do banco sobe como `500`. É método obrigatório novo do trait.
- **Fora do Rust por ora.** `updated_by` (o Python grava o ator quando a
  coluna existe; o Rust não grava ator em nenhuma escrita do admin),
  auditoria por linha (`audit_model` não existe) e a recusa de campos de
  upload e senha, que ainda não existem.

**Consequências.** Contrato `admin_bulk_edit.json`: escolha da coluna
(seleção filtrada pelo escopo), coluna inválida, passo do valor, valor
ausente, recusa do validador, trava, sem nonce, gravação, nonce
repetido, valor fora do escopo, chave única recusada, widget de FK,
admin de um campo só, seleção vazia e admin sem a opção.

## D89 — Admin: `password_fields` (2026-12-14)

Base: `password_fields`/`password_policy` do `AdminModel`,
`parse_password_submission`, `apply_password_fields`, `_password_label`
e o ramo de senha de `build_form_fields` em `forms.py`, e o uso em
`_routes_create.py`/`_routes_edit.py`, da v1.0.0.

- **Mesma superfície.** Widget `password`, rótulo sem `hashed_`,
  obrigatório só sem `instance` e com coluna `NOT NULL` (inclusive no
  redesenho da edição, que o Python também desenha sem `instance`),
  coluna fora do `parse_submission` e lida à parte, escondida em
  `hidden_field_names`, fora do `duplicate_values`, recusada em
  `bulk_edit_fields`.
- **Hash.** `PasswordUtils::default()` (bcrypt, custo 12) dentro de
  `spawn_blocking`, como o `asyncio.to_thread` do Python. O Python
  prefere o `set_password` do model para `hashed_password`; o
  `BaseUserModel` dele faz o mesmo hash, e o Rust não tem esse gancho no
  model, então todo campo usa o `PasswordUtils`.
- **Fixture determinística.** O gravador fixa o sal do bcrypt; o Rust
  usa sal aleatório. O `cfp` do cookie de sessão é um digest do hash
  gravado, então só no passo de login do usuário criado o teste compara
  o cookie sem `cfp` e sem a assinatura (`credential_varies`). O login
  passar é a prova de que o hash do Rust confere com a senha digitada.
- O Python também recusa `password_fields` com `can_import`, que ainda
  não existe no Rust.

**Consequências.** Contrato `admin_passwords.json`: lista sem a coluna,
formulário de criação, senha em branco e curta recusadas, criação,
detalhe, formulário de edição, edição em branco (mantém o hash),
dispositivo sem pin (coluna anulável) e login com a senha criada.

## D90 — Admin: impersonation (2026-12-14)

Base: `admin/impersonation.py`, `_routes_impersonation.py`,
`impersonation_account`/`impersonation_refused`/`may_impersonate` de
`_router_detail.py` e `is_admin_account`/`is_admin_identity` de
`admin/auth.py`, da v1.0.0.

- **Handler no router, por slug.** O Python guarda `impersonate` no
  `AdminModel`, que lá é genérico no principal. O `AdminModel` do Rust não
  é, então o handler vai em `AdminRouterOptions::impersonate`
  (`BTreeMap<slug, AdminImpersonateHandler<P>>`), como `row_scope` e
  `access_policy`. Slug que o site não registra é `AdminRouterError`.
- **Contrato do handler.** Recebe `AdminImpersonation { operator,
  operator_id, account }` e devolve `Result<String, AppError>`. `Err` é o
  `AppException` do Python (página com a mensagem, `400`); URL vazia é o
  `TypeError` (`500`). O Python deixa outra exceção virar `500`; no Rust
  todo erro do handler é `AppError`.
- **Recusa.** `AdminAuthBackend` ganha `is_admin_account(row)` (padrão:
  coluna `is_admin` verdadeira) e `is_admin_identity(db, id)` (padrão:
  `load_principal` acha alguém). O `UserModelAuthBackend` sobrescreve o
  segundo para olhar o usuário sem o filtro de login (inativo, sem MFA),
  como o `load_account` do Python.
- **Fora desta fatia.** `impersonate_account`: o Rust não tem relação
  lazy para resolver a conta a partir da linha, então a conta é sempre a
  própria linha. A auditoria (`ADMIN_IMPERSONATION_EVENT`) espera o
  `audit_model`; as constantes de evento entram com ele.
- `make_jwt_impersonation_handler` recebe `Arc<JwtUtils>` (o `JwtUtils`
  do Rust não é `Clone`), com as mesmas claims e os mesmos erros.

**Consequências.** Contrato `admin_impersonate.json`: botão no detalhe,
confirmação, nonce ausente (`422`), CSRF errado (`403`), redirecionamento
com `no-store`/`no-referrer`, reenvio (já processado), conta admin e
identidade de admin recusadas, mensagem do handler, linha inexistente e
modelo sem handler.

## D91 — Admin: carimbo `created_by` / `updated_by` (2026-12-14)

Base: `_stamp_audit` de `_router_records.py`, seus usos em
`_routes_create.py`, `_routes_edit.py` (edição e formset) e
`_routes_bulk.py`, e `actor_label` de `_router_relations.py`, da v1.0.0.

- **Escrita.** `actors::stamps` devolve os pares a juntar aos valores da
  escrita: `created_by` só na criação, `updated_by` sempre, cada um só se
  a coluna existe, e nada se o `principal_id` não é UUID. Fecha a lacuna
  anotada na D88.
- **Leitura.** `actor_label`: sem valor, `None`; principal que o backend
  não carrega mais, o id; senão o `display_name`, salvo quando o model dos
  principais está registrado com escopo que esconde o autor (ou sem
  `View`), caso em que volta o id.
- **Achar o model dos principais.** O Python faz `site.get(type(actor))`.
  O principal do Rust é genérico, então o trait ganha
  `principal_model_name()` (padrão `None`; o `UserModelAuthBackend`
  responde `U::MODEL_NAME`) e o admin é o de mesmo `model_name`.
- **"Tem `row_scope`".** O Python pergunta se o admin dos usuários declara
  `row_scope`; aqui o escopo é uma função para todos os models, e a
  pergunta vira "ela restringe esse admin" (`scope_for` não `None`). A
  diferença só aparece com um `row_scope` do Python que devolve `None`
  para o operador e a política negando `View` nos usuários: o Python
  mostra o id, o Rust o nome.

**Consequências.** Contrato `admin_actors.json`: autor por nome, por id
(não admin, inativo, fora do escopo), sem autor, e os carimbos da
criação, edição, edição em massa e formset (linha editada e linha nova)
nas linhas gravadas.

## D92 — Admin: histórico `audit_model` e restauração (2026-12-14)

Base: o ramo `audit_model` de `_router_detail.py`, `_format_audit_changes`,
`_audit_event_name`, `_audit_value_for_form` e `_restorable_values` de
`_router_records.py`, a rota `restore_form` de `_routes_edit.py` e o
cruzamento `exclude_fields` × `audit_redacted_columns` de
`_config_checks.py`, da v1.0.0.

- **Só leitura, como no Python.** O `build_repository` do admin Python é
  um `BaseRepository` sem `audit_model`: criação, edição e exclusão pelo
  painel não gravam entrada (o serviço audita pelo próprio repositório).
  As duas gravações que o admin Python faz (edição em massa e
  impersonation) ficam para a fatia seguinte.
- **Handle sem tipo.** `AdminAuditLog::new::<A>()` guarda a tabela atrás
  de um trait-objeto e lê cada linha por `snapshot_model::<A>`, então
  `event` (das tabelas `audit_request`) vem junto quando existe.
- **Valores na tela.** Antes/depois são o `str()` do Python sobre o JSON
  guardado (`True`, `{'a': 1}`), pelo `python::str_value`.
- **Restauração.** Mesmos 404 (`entry not found` para id que não é UUID,
  entrada de outra linha ou outro model, entrada que não é `update` ou
  sem coluna restaurável); o select ganha a opção do valor antigo que
  saiu de `choices`. O valor guardado volta pelo tipo da coluna (data,
  hora, UUID); texto que não converte fica texto.
- `AdminEntity` ganha `audit_redacted` (método obrigatório novo), para o
  cruzamento com `exclude_fields` sem o tipo da entidade. A mensagem cita
  `__audit_redact__`, como no Python; no Rust é
  `#[model(audit_redact = [...])]`.

**Consequências.** Contrato `admin_audit.json`: linha do tempo com
criação, edição restaurável (com `choices` antigo), edição só de coluna
redigida, evento de impersonation, evento próprio e coluna escondida;
formulário de restauração; os 404 da restauração; detalhe de outra linha
e de model sem `audit_model`.

## D93 — Admin: gravação de auditoria (edição em massa e impersonation) (2026-12-14)

Base: o ramo `audit_model` de `bulk_edit_submit` (`_routes_bulk.py`) e de
`impersonate_submit` (`_routes_impersonation.py`), e
`_impersonation_audit_entry` de `_router_records.py`, da v1.0.0.

- **Edição em massa.** `update_many` ganha `audit: Option<AdminAuditWrite>`:
  com ele, lê o snapshot das linhas antes do `UPDATE`, relê depois da
  checagem de escopo e grava um `update` por linha **na mesma transação**,
  com `audit_update_changes::<E>` (o diff redigido que o
  `for_update` já guardava, agora público em `db`). Como o Python, o diff
  inclui `updated_at` (e `updated_by`, D91).
- **Impersonation.** A tentativa é gravada e commitada antes do handler;
  falha de gravação é `500` e nenhuma credencial sai. Recusa do handler
  (`Err`) ou URL vazia (`TypeError` no Python) gravam o evento de falha
  com `reason`; erro ao gravar a falha só vai para o log, como o
  `_record_failure`.
- **Ids e horários.** A entrada recebe o `id` do `uuid_factory` e o
  `created_at` do relógio do router, então a fixture com ids fixos do
  Python bate.
- **Sem colunas de origem.** Tabela com `audit_request` (`event`, `ip`,
  `user_agent`) recebe no Python o evento e a origem da requisição nas
  colunas próprias; aqui o evento vai sempre em `context["event"]` e a
  origem não é gravada. Fica para quando o admin gravar com
  `AuditRequestContext`.

**Consequências.** Contrato `admin_audit_writes.json`: duas entradas
`update` da edição em massa (com `[redacted]` fora do diff quando a
coluna não muda), a tentativa de impersonation, a tentativa e a falha do
handler, e o histórico dos detalhes.

## D94 — Admin: ação com formulário de entrada (`schema=`) (2026-12-14)

Base: `admin_action(schema=...)` (`actions.py`), o ramo `schema` de
`bulk_action` (`_routes_bulk.py`), `custom_action_form`
(`_router_forms.py`) e `schema_form_fields` / `parse_schema_submission`
(`forms.py`), da v1.0.0.

- **Metadado vem do derive.** O Python lê `model_fields` em runtime; aqui
  `#[derive(Schema)]` gera também `SchemaFields::fields()`: nome,
  `title` (novo argumento de `#[schema]`), obrigatório (sem `default` e
  `when_missing()` vazio), o controle e o default como texto. Trait
  separado, não método novo de `Schema`, para não quebrar `Schema`
  implementado à mão.
- **O controle vem do tipo.** `FromInput` ganha `input_kind()` (default
  `Text`) e `input_text()` (default `None`), com o mapeamento do
  `_schema_widget`: `bool`, inteiros, floats, `SecretStr`, `NaiveDate`,
  `DateTime<Utc>`; `Option<T>` delega. Enum de string implementa
  `input_kind` com `InputKind::Choice`; não há derive de enum ainda.
- **Tipo apagado na ação.** `AdminAction` guarda `fn() -> Vec<SchemaField>`,
  um `fn` de parse que devolve `Box<dyn Any + Send>` e o handler que faz
  o downcast para `S`; a API pública é só `with_schema::<S>` e
  `input_fields()`.
- **Mesma ordem do Python.** Sem o marcador `action_input`, o formulário
  (`200`); com ele, valida (inválido: `400` com erros); válido sem nonce:
  `400 missing submission nonce`; nonce gasto: "já enviado"; `Err` do
  handler: rollback e o formulário com `form_error`, `400`.
- **Texto do default.** `str()` do Python: `True`/`False`, `repr` de
  float, data ISO, datetime com espaço.

**Consequências.** Contrato `admin_action_schema.json` (formulário com
título, default, checkbox marcado e senha; erros de `min_length` e `ge`
com eco do digitado e senha vazia; nonce ausente; recusa do handler;
execução e nonce repetido) e teste dos `fields()` gerados. A mesma base
serve ao `create_handler`.

## D95 — Admin: `create_handler` (2026-12-14)

Base: `AdminCreateHandler` (`actions.py`), `handler_form` e
`run_create_handler` (`_router_forms.py`), `inserts_in_scope` e
`fk_scope_errors` (`_router_scope.py`) e o desvio de `create_form` /
`create_submit` (`_routes_create.py`), da v1.0.0.

- **Mesmo motor da D94.** `AdminCreateHandler` guarda o mesmo
  `SchemaHandler` da ação com `schema=`; o fluxo é o do Python: valida
  (inválido não gasta o nonce), checa as chaves estrangeiras, exige e
  consome o nonce, roda na transação, mostra os segredos ou faz o flash.
- **`can_create` sem `None`.** O Python aceita `can_create=None` e só
  recusa `True` explícito junto do handler. Em Rust o campo é `bool` com
  default `true`, então o handler força `false` em vez de recusar; a
  checagem de `can_duplicate` continua com a mensagem do Python.
- **`inserts_in_scope` por contagem.** Sem `before_flush` no SeaORM, o
  painel conta, na mesma transação, as linhas do model fora do escopo
  (`total − dentro`) antes e depois do handler; mais depois desfaz tudo
  com `error.out_of_scope`. Pega insert e edição que tira a linha do
  escopo; o Python também deixa passar escrita por Core e outros models.
  Não existe o caso "o handler já commitou": a transação é do painel.
- **FK do schema pelo texto enviado.** O Python passa o `model_dump()` ao
  `fk_scope_errors`; aqui vão os campos do schema com nome de coluna de
  chave estrangeira, como o texto do formulário (vazio fica de fora), que
  `identity_value` converte.
- **`ctx.uuid_factory`.** O handler cria a linha por conta própria; para
  ela ter o `id` que o painel daria (e a fixture com ids fixos bater), o
  contexto passa a levar a `uuid_factory` do router.
- **`count_in` no `AdminEntity`.** Contagem dentro da transação, para ver
  o que o handler gravou.

**Consequências.** Contrato `admin_create_handler.json` (rótulo do
"+ Novo", formulário, inválido, FK fora do escopo, nonce ausente,
recusa, linha fora do escopo, segredos, nonce repetido, flash simples) e
teste de configuração.

## D96 — Admin: importação CSV (2026-12-14)

**Contexto.** O Python importa CSV em dois passos (`import_form`,
`import_submit`, `import_confirm` em `_routes_create.py` e
`csv_import.py`, v1.0.0): o upload valida tudo numa transação desfeita e
mostra a prévia; a confirmação refaz o passe e grava só se nenhuma linha
falhar. O arquivo vai da prévia à confirmação num token
`URLSafeTimedSerializer` (salt `tempest-admin-import`, 1 h).

**Decisão.**

- **Leitor CSV escrito à mão.** A máquina de estados do `_csv` do CPython
  (dialeto `excel`) e a semântica do `DictReader` (linha em branco pulada,
  célula faltando vira `None`, sobra descartada) cabem em ~150 linhas; a
  crate `csv` traz outro comportamento nos cantos (aspas no meio do campo,
  `\r` solto) e mais uma dependência.
- **`flate2` entra na feature `admin`.** O token do itsdangerous comprime
  o JSON com zlib quando fica menor, e o harness reenvia o token gravado
  pelo Python: o Rust precisa inflar. `flate2` (backend `zlib-rs`) já
  estava no lock via `zip` e passa na D9. A compressão do zlib-rs não sai
  byte a byte igual à do zlib; o passo da prévia compara o corpo com o
  `payload` mascarado (`payload_varies`), e a confirmação prova que o Rust
  lê o token do Python.
- **Multipart à mão.** `Incoming` passa a ler `multipart/form-data` como o
  `MultiPartParser` do Starlette: parte com `filename` vira arquivo, o
  resto campo de texto. Os dois harnesses ganharam passo com upload
  (boundary fixo).
- **Savepoint por linha.** `AdminEntity::insert_in` grava numa savepoint
  da transação do passe e devolve `AdminInsert` (`Inserted`,
  `OutOfScope`, `Refused` para violação de unique/FK, o `IntegrityError`
  do Python → `import.error.conflict`).
- **Sem `.xlsx` nesta fatia.** O gravador desliga `spreadsheet_available`;
  o Rust responde `import.error.xlsx_extra` a um `.xlsx` (nome ou
  assinatura ZIP). A leitura de planilha fica para a D97.
- **`can_import`** em `AdminModelOptions` (default `false`), recusado junto
  de `password_fields` com a mensagem do Python; as rotas exigem
  `can_import && can_create`.
- **`preserve_order` no minijinja.** O template itera `err.errors.items()`;
  sem a feature, o mapa do minijinja ordena as chaves e a ordem dos erros
  da linha muda. O callback de métodos ganhou `dict.items()`.

**Consequências.** Contrato `admin_import.json` (link na lista, página,
`.xlsx` sem extra, CSV ilegível, prévia com erro de parse, conflito,
fora do escopo e linha curta, prévia limpa com BOM e aspas, token forjado,
confirmação, nonce repetido) e testes unitários do leitor e do token.

## D97 — Admin: importação XLSX (2026-12-14)

**Contexto.** No Python (v1.0.0), `import_submit` (`_routes_create.py`)
manda um `.xlsx` (nome ou assinatura `PK\x03\x04`) para `xlsx_to_csv`
(`admin/spreadsheet_io.py`): `read_xlsx` lê a primeira aba com limites
próprios (`ADMIN_XLSX_IMPORT_MAX_ROWS` = 32 768,
`ADMIN_XLSX_IMPORT_MAX_UNCOMPRESSED_BYTES` = 16 MiB),
`_uncached_formulas` recusa fórmula sem valor calculado, e `_cell_text`
escreve cada célula como texto de CSV; daí em diante é o caminho do CSV
(D96). Sem `openpyxl`, `spreadsheet_available()` é falso e o `.xlsx` é
recusado com `import.error.xlsx_extra`.

**Decisão.**

- **`spreadsheet_available()` é `cfg!(feature = "spreadsheet")`.** Com
  `admin` + `spreadsheet` (nova entrada em `COMBINATIONS`), o upload lê a
  planilha com o `read_xlsx` do crate e a converte em CSV pelo mesmo
  `csv_row` do export; sem a feature, o comportamento da D96 fica.
- **`_uncached_formulas` no leitor.** A varredura da primeira aba entra
  em `spreadsheet/workbook.rs` (atrás de `admin`), reusando a lista de
  abas do leitor. O Python acha a primeira aba pelo `_rels/.rels`; aqui
  pelo `[Content_Types].xml`, como o leitor. Só um pacote quebrado (que o
  leitor aceitou e não tem `_rels/.rels`) distingue os dois: o Python dá
  500 (`KeyError`), o Rust passa sem recusar fórmula.
- **Mesmo semáforo.** Conversão e varredura rodam juntas no pool
  bloqueante, atrás do semáforo dos leitores (`guarded`), como o
  `_read_semaphore` do Python.
- **Fixture da D96 regravada.** O gravador desligava
  `spreadsheet_available` em todo cenário, porque o Rust só lia CSV. Com a
  leitura portada, o patch sai do `_run_scenario`: em `admin_import.json`
  a página passa a aceitar `.xlsx` e o passo `xlsx` (dois bytes `PK`)
  responde `import.error.unreadable_xlsx` em vez do aviso do extra. O
  teste de contrato roda com todas as features, então o caminho sem
  `spreadsheet` fica coberto só pelo `cargo hack`.
- **Upload binário no harness.** `_multipart` aceita o conteúdo de um
  arquivo como `{"base64": ...}` e então monta o corpo em bytes; o passo
  grava `body_base64` no lugar de `body`, e o `request` do harness Rust
  decodifica. Passos de texto ficam idênticos. As planilhas são geradas
  pelo openpyxl no gravador e reescritas com data fixa nos membros do ZIP
  e no `docProps/core.xml`, para a fixture sair igual a cada gravação.

**Consequências.** Contrato `admin_import_xlsx.json`: página com `.xlsx`
aceito, prévia limpa com texto, inteiro, float inteiro, data, hora,
duração, booleano, linha em branco e coluna ignorada (nome `upload.bin`,
detectado pela assinatura), prévia com célula vazia e float fracionário
recusados, fórmulas sem valor (seis, mais uma em coluna sem cabeçalho),
planilha só com cabeçalho, arquivo corrompido, planilha acima de 16 MiB
descompactados, confirmação e lista final. Teste unitário de `_cell_text`.

## D98 — Admin: campos de upload (2026-12-14)

**Contexto.** O Python desenha `upload_fields` como `<input type="file">`
e grava o arquivo no `upload_storage` (`config.py`, `_save_uploads`,
`_upload_refusal`, `_uploaded_keys` e `_discard_uploads` em
`_router_records.py`, o uso em `create_submit`/`edit_submit`,
`upload_urls` em `_router_detail.py` e `upload_download` em
`_routes_detail.py`, v1.0.0). O protocolo `UploadStorage` e os backends
`LocalUploadStorage`/`S3UploadStorage` moram em
`utils/storage_backends.py`, e o `sniff_mime` em `utils/upload.py`; o
`UploadUtils` não foi portado.

**Decisão.**

- **Trait no admin, sem a feature `storage`.** O painel só precisa
  gravar, apagar, testar e linkar uma chave; o `src/storage` (cliente de
  objetos com bucket, cifra e links assinados) é outro contrato. O trait
  `UploadStorage` e o `LocalUploadStorage` ficam em `admin` (a feature
  liga `tokio/fs`); o `S3UploadStorage` embrulha o `AsyncS3Client` só com
  `admin` + `s3` (combinação nova no `check_features.sh`). Mesmo nome do
  Python, módulo diferente: `utils` porta sob demanda.
- **`write_stream` recebe os bytes.** O `Incoming` já lê o corpo
  multipart inteiro (D96), então não há iterador de chunks;
  `max_size_bytes`, `validator` e `metadata` ficam de fora porque o
  admin não os usa. Os `runtime_checkable` do download viram métodos com
  default: `web_view_link` (`SupportsWebViewLink`) e `local_path` (o
  `isinstance(storage, LocalUploadStorage)`). `presigned_url` devolve
  `Ok(None)` quando não há link; o `PresignedUrlUnsupportedException` não
  existe.
- **Chave do `uuid_factory`.** A chave é
  `{slug}/{campo}/{uuid hex}{sufixo}`; o Rust tira o uuid do
  `uuid_factory` do router, e o gravador troca o `uuid4` de
  `_router_records` pelo contador da cena, então chave e id de linha se
  intercalam igual nos dois lados (a criação recusada por outro campo
  também gasta um uuid, porque o Python grava e depois apaga).
- **Mesma ordem do Python.** Criação: `parse_submission` (que pula os
  uploads), FK, uploads, senhas, m2m; edição só grava arquivo se nada
  falhou antes. Toda resposta que não redireciona apaga o que gravou.
  `Path(filename).suffix` e o `content_type or
  "application/octet-stream"` do Starlette seguem iguais; vale a última
  parte multipart com o nome, e nome de arquivo vazio é "sem arquivo".
- **Upload fora dos outros fluxos.** Como no Python, upload sai do
  formset inline, da cópia de `can_duplicate`, da restauração do
  histórico e é recusado em `bulk_edit_fields`.
- **Download local sem `etag`.** O `FileResponse` do Starlette manda
  `etag` (MD5 de mtime e tamanho) e `last-modified`; o Rust manda tipo,
  `content-disposition` de anexo, tamanho, `accept-ranges` e `nosniff`,
  sem puxar `md-5` para a feature `admin`. O contrato cobre o `303` do
  link; o caminho do disco tem teste unitário.
- **Lint pré-existente.** `similar_names` do clippy 1.96 reprovava o
  `encoder`/`encoded` do `csv_import.rs` (D96); o binding virou `zlib`.

**Consequências.** Contrato `admin_upload.json` (formulário com
`accept=` e `enctype`, criação sem arquivo, tipo declarado recusado, PDF
que não é PDF, criação com outro erro, criação com dois arquivos, links
do detalhe, downloads, campo desconhecido, linha sem arquivo, dica do
arquivo atual na edição, edição que mantém, recusa, edição com outro
erro, troca de arquivo e a lista), teste das mensagens de configuração e
testes unitários do `sniff_mime`, do `LocalUploadStorage` e do anexo. As
páginas de storage do painel (`_routes_storage.py`) ficam para outra
fatia, e o preset `manual_payout_admin` ainda não declara o
`receipt_key` como upload (o Python declara, com
`RECEIPT_CONTENT_TYPES`).

## D99 — Admin: métricas (2026-12-14)

**Contexto.** O Python tem dois jeitos de mostrar indicadores
(`dashboard.py`, `series.py`, `metrics.py`, `metrics_page.py` e as rotas
`/` e `/metrics/{slug}` de `_routes_pages.py`, v1.0.0): `MetricCard` no
topo do dashboard, calculado de uma sessão, e `MetricsArea`, uma página
por área com um cartão por campo de um schema Pydantic devolvido por um
serviço. A área é a superfície `METRICS` do `surface_policy`. O mapa de
localização (`location_map.py`, `BRLocationMap`) mora ao lado, mas depende
de `geo.br_map` (geometria dos estados e `render_br_map_svg`) e de
`BRLocationMixin`, que o crate não tem.

**Decisão.**

- **Tipos fechados.** `CardData` é um enum (`Value`, `Trend`,
  `Partition`, `Series`); `MetricValue.value` é um `AdminValue` (número ou
  texto pronto), `MetricTrend`, `MetricPartition` e `MetricSeries` levam
  `f64`. O Python aceita `int` nesses campos e o imprime sem `.0`; aqui o
  `number` dá o mesmo texto, mas o valor é sempre float.
- **Área sem schema nem classe de serviço.** `MetricsArea::new(title,
  fields, provider, options)`: `fields` é a lista de `MetricField` (nome,
  título, descrição, o que o Python lê de `model_fields`) e `provider` é
  uma função `(DatabaseConnection, Option<DateRange>) -> MetricsRecord`
  (provider e método do Python numa só). Campo declarado que falta no
  registro é o `TypeError` do Python (método que devolve outro schema):
  a página mostra o aviso de falha. A mensagem de `thresholds`/`units`
  desconhecidos não cita o nome do schema, que não existe aqui.
- **Descritor em `serde_json`.** `card_entry` e `series_view` devolvem um
  mapa JSON, que vai ao template pelo `Serde` do minijinja; o `f64` chega
  como float e o template imprime `50.0` como o Jinja. `round(x, 3)` é
  `format!("{x:.3}")` lido de volta, o mesmo arredondamento correto do
  CPython.
- **`AdminSurface` e `surface_policy`.** Portados com os cinco valores do
  enum, mas só `Metrics` é montado (quando o site tem áreas). Sem
  `surface_policy`, a superfície abre sem `access_policy` e fecha com
  ela, como no Python; `Nav` guarda as superfícies permitidas, que a barra
  lateral e o `403` da rota leem.
- **`today_in` sai do relógio do router.** `AdminSite::day_of` converte o
  `clock` no `display_timezone`. O gravador troca o `today_in` do Python
  por um que lê o relógio fixo do harness.
- **Sem painel de sistema.** O `_system_metrics` (psutil) segue fora; o
  harness grava com `show_metrics=False`.
- **`encoder` → `zlib` em `csv_import.rs`.** O clippy 1.96 passou a
  reprovar `encoded`/`encoder` (`similar_names`); só o nome da variável
  mudou.
- **Mapa de localização fora.** Exige portar `geo.br_map` e o mixin de
  localização antes; fica para outra fatia, e `nav_location_maps` segue
  vazio.

**Consequências.** Contrato `admin_metrics.json` com três cenários:
`metrics` (dashboard com todos os tipos de cartão, um cartão que falha e
partição vazia; área com limiares e unidades; período padrão no fuso
`Pacific/Kiritimati`, 35 dias sem marcadores, um dia, só fim, só início,
vazio, espaços e `YYYYMMDD`, e os três erros de período; área vazia, área
que falha, área com campo faltando, slug desconhecido),
`metrics_policy` (`access_policy` sem `surface_policy`: sem entrada na
barra lateral e `403`) e `metrics_surface` (`pt-BR`, `surface_policy`
abrindo `METRICS`, datas em `dd/mm`).
## D100 — Admin: console SQL (2026-12-14)

**Contexto.** O Python monta o console SQL quando recebe
`make_admin_router(sql_shell=SqlShellService(...))` (`admin/sql_shell.py`,
as rotas `sql_console` e `sql_console_run` de `_routes_tools.py` e o
template `sql_shell.html`, v1.0.0). Cada envio passa por `analyze_sql`
(`sqlglot`), `check_policy` e roda numa transação desfeita sob política só
de leitura; toda tentativa vai para o auditor. Quem abre o console é o
`surface_policy` (`AdminSurfaceEnum.SQL`), que nega tudo quando só há
`access_policy`.

**Decisão.**

- **`sqlparser` 0.64 na feature `admin-sql`**, o nome do extra do Python.
  Passa na D9 (Apache DataFusion, release em 2026-11) e é um parser de
  verdade, como o `sqlglot`; escrever um à mão não daria a mesma
  classificação. Entra com `default-features = false` e `visitor`.
- **Mesma classificação, provada por corpus.** O gravador grava
  `analyze_sql(dialect="sqlite")` + `check_policy` de 31 comandos (CTE que
  apaga, `PRAGMA` de leitura, atribuição e ação, `EXPLAIN`, `VALUES`,
  DDL, transação, erro de parse, entrada vazia); o Rust dá a mesma
  capacidade, tabelas, `WHERE` e recusa
  (`tests/admin_sql_shell_contract.rs`). As regras portadas: `EXPLAIN` e
  `SHOW` são `Admin` fora do `mysql` (o `sqlglot` 30 cai em `Command`),
  `VALUES` solto e `REPLACE INTO` também; o nó mais privilegiado decide e
  é dele que se lê o `WHERE`; nome de CTE sai das tabelas; o alvo de
  `DROP`/`TRUNCATE` entra.
- **`PRAGMA nome(identificador)`** não passa no `sqlparser`, que só aceita
  literal. Quando o parse falha, `PRAGMA table_info(t)` é reescrito como
  `PRAGMA table_info('t')` (o SQLite lê igual) e analisado de novo.
- **Executa o comando reescrito pelo parser**, como o Python executa o
  `expression.sql()`: o que a política julgou é o que roda. O texto vem do
  `Display` do `sqlparser`, não do `sqlglot`, então o nome de coluna de
  uma expressão sem alias pode mudar (`count(*)` aqui, `COUNT(*)` lá).
  Só o primeiro comando roda, como no Python.
- **Mensagens do parser e do banco são outras.** Erro de parse diz
  `could not parse SQL: ` + a mensagem do `sqlparser`; erro do banco é a
  mensagem do driver (`no such table: x`), não a string do SQLAlchemy. O
  contrato marca esses passos `error_varies` e compara a página com a
  mensagem mascarada.
- **Células.** O valor é decodificado tentando inteiro, real, booleano,
  texto, bytes, UUID e data; `SqlCell::python_str` imprime como o `str()`
  do Python (`2.0`, `b'\x00'`, `True`). Tipo fora dessa lista (`numeric`,
  `timestamptz`, `json`, array no PostgreSQL) sai `?`. O SQLite é coberto
  inteiro.
- **Resultado vazio** traz as colunas do statement preparado (`prepare` do
  `sqlx`, depois da transação), como o `cursor.keys()`; comando que não é
  `Read` roda com `execute` e mostra linhas afetadas, então um `DELETE ...
  RETURNING` liberado mostra a contagem, não as linhas.
- **Tipos fechados.** `SqlCapability` (ordem de privilégio no `Ord`),
  `SqlDialect` (`Sqlite`, `Postgres`, `Mysql`; `None` é o genérico),
  `SqlShellError::{Denied, Failed}` no lugar da subclasse
  `SqlShellDenied`. `SqlShellService::new` recusa `max_rows`,
  `max_statements` ou `statement_timeout_ms` zero (o `gt=0` do Pydantic).
  O auditor devolve um future e não falha; o relógio do `seconds` é
  injetável (`SqlShellServiceOptions::monotonic`), o que o gravador faz
  com `mock.patch` no `time`.
- **Superfícies.** O console reusa o `AdminSurface`, o
  `AdminSurfacePolicy` (síncrona) e o `AdminRouterOptions::surface_policy`
  da D99 (nome sem o sufixo `Enum`, como `AdminPermission`): `Sql` entra
  no `_mounted_surfaces` quando há `sql_shell`, e o `nav_sql_url` sai do
  `Nav`. Um só `router/surfaces.rs` guarda `mounted_surfaces` (na ordem
  do Python), `allows_surface`, `require_surface` (o `403`) e
  `surface_url` (o link da barra), e monta as rotas das superfícies
  (métricas e console).
- **O console tem o próprio banco no contrato.** No Python, o console
  sobre o mesmo SQLite em memória do admin falha com `cannot start a
  transaction within a transaction` (a sessão do request segura a única
  conexão). O gravador dá ao console um banco em memória semeado com
  `console_seed`, que é o arranjo que o módulo recomenda (um papel
  restrito), e o Rust faz igual.
- Para caber no limite de 1000 linhas, `AdminError` saiu de
  `router/mod.rs` para `router/errors.rs`, e as máscaras do harness
  (inclusive o `without_payload` da importação) para
  `tests/admin_support/masks.rs`.

**Consequências.** Contrato `admin_sql_shell.json` com dois cenários:
`sql_shell` (link na barra, página, `SELECT` com inteiro, real, `NULL` e
texto escapado, resultado cortado em `max_rows`, resultado vazio, escrita
recusada, dois comandos, tabela negada, envio em branco, erro de parse,
erro do banco, CSRF forjado e ausente, e um admin sem a superfície: sem
link e `403` nas duas rotas) e `sql_shell_default` (`access_policy` sem
`surface_policy`: `403` para todos). Mais o corpus do analisador e testes
da política, do commit sob política de escrita e do auditor.
## D101 — Admin: páginas de tarefas e logs (2026-12-14)

**Contexto.** O Python monta duas páginas que não são de um model
(v1.0.0): o painel de tarefas (`task_panel`, `task_detail`, `task_cancel`
em `_routes_tools.py`, dados de `admin/tasks.py`) quando
`make_admin_router(tasks=TaskPanelService(...))`, e os logs (`logs_view`,
`logs_export` em `_routes_pages.py`) com `show_logs=True`. As duas passam
por `surface_policy` (`AdminSurfaceEnum`), que também decide os links da
barra lateral. O painel lê a agenda do registro do `TaskQueue`
(`task_inventory`) e as execuções de um `JobStore`; o Rust não porta o
`JobStore` (D44).

**Decisão.**

- **`AdminJobStore` no admin, sem exigir a feature `tasks`.** Um trait
  com os três métodos que o painel chama (`list_recent`, `get` no lugar de
  `JobNotFoundError` devolve `None`, `cancel`) e a linha `AdminJob`, com
  `JobStatusEnum` e `CANCELLABLE_JOB_STATUSES` portados junto. Quando o
  `JobStore` vier, ele implementa o trait. O `status` do filtro segue cru
  para o store, como no Python: um valor desconhecido não casa nada.
- **Agenda atrás de `tasks`.** `TaskPanelService::from_queue` /
  `with_queue` existem só com a feature; sem ela `shows_schedule()` é
  `false`. Não há código com `cfg(all(admin, tasks))`: o campo e os
  métodos usam só `cfg(feature = "tasks")` dentro do admin, e
  `cargo hack --each-feature` cobre os dois lados. `tasks` ganha
  `task_inventory` e `TaskInfo` (Python `tasks.dead_letter`).
- **Construtor no lugar do `ValueError`.** Sem fila nem store o Python
  recusa o serviço; o Rust só constrói a partir de uma das metades
  (`from_job_store`, `from_queue`).
- **`cron_offset` só como `TimeDelta`.** O `ScheduleEntry` do Rust guarda o
  offset normalizado; a chave IANA que o Python mostra crua não tem como
  chegar ao painel. `TaskTrigger.extra` (nunca renderizado) não existe.
- **`ctx.append` no `logs.html`.** Lista literal do minijinja é imutável;
  o template na pasta segue cópia byte a byte, e só o literal
  `{% set ctx = [] %}` é trocado ao carregar por `mutable_list()`, um
  objeto cujo `append` cresce.
- **Leitor de logs alinhado ao v1.0.0.** O `_read_newest` do Python pula a
  linha que o `LogEntrySchema` recusa (sem `logger`, nível numérico) antes
  de contar; o Rust só pulava JSON inválido e filtrava depois, na rota
  JSON. A checagem foi para `read_newest`. Bytes não UTF-8 ainda pulam a
  linha no Rust (o Python troca por U+FFFD).
- **Superfícies unificadas.** As duas páginas reusam o `AdminSurface`,
  o `AdminSurfacePolicy` e o `AdminRouterOptions::surface_policy` da D99
  (o mesmo tipo do console SQL, D100; sem o sufixo `Enum`, como
  `AdminPermission`): `Logs` entra no `_mounted_surfaces` com
  `show_logs`, `Tasks` com `tasks`, e o `router/surfaces.rs` único
  responde o `403` (`require_surface`), os links `nav_logs_url` e
  `nav_tasks_url` (`surface_url`) e monta as rotas. O `AdminError` fica
  no `router/errors.rs` da D100, e as duas rotas estáticas saíram do
  `make_admin_router` para `static_routes` (`clippy::too_many_lines`).

**Consequências.** Contrato `admin_tasks_logs.json`, dois cenários:
`tasks_logs` (links do dashboard, lista com limite e filtro, status
desconhecido, detalhe rodando, falho, concluído, sumido em `404` e id
inválido em `422`, cancelamento sem CSRF, com CSRF errado, cancelado, já
concluído e sumido, página de logs com duas páginas, página além do fim,
origens `error` e `500`, filtro, filtro vazio, `source`/`page` inválidos,
export markdown e JSON e `format` inválido) e `tasks_logs_denied`
(`access_policy` com `surface_policy` que só abre os logs: tarefas em
`403`, logs no estado vazio de diretório inexistente).

## D102 — Admin: navegador de storage (2026-12-14)

**Contexto.** O Python monta um navegador de bucket (v1.0.0) quando
`make_admin_router(storage=StorageBrowserService(...))`: `install_storage_routes`
(`_routes_storage.py`) serve `/storage`, `/storage/object`, `/storage/raw`
e os `POST` de upload, substituição, edição de texto, renomeação e
exclusão, com o serviço em `admin/storage.py` e os tipos e helpers puros
em `admin/_storage_types.py`. O serviço fala com qualquer loja que tenha
os cinco métodos do protocolo `AdminStorageClient` (`AsyncS3Client` e
`LocalObjectStorageClient`), e o acesso passa pela superfície
`AdminSurfaceEnum.STORAGE`, entre `TASKS` e `METRICS` no
`_mounted_surfaces`.

**Decisão.**

- **Atrás de `admin` + `storage`.** O navegador depende do módulo
  `storage` do crate (o `ObjectStat`, o `DownloadableStore` e o
  `object_download_response` que a rota raw usa), então `admin::storage`,
  `router/storage.rs` e os campos `storage` do `AdminRouterOptions` e do
  estado só existem com `cfg(feature = "storage")` dentro do admin. A
  combinação `admin,storage` entrou em `COMBINATIONS`; o `impl` para
  `AsyncS3Client` fica sob `s3`, coberto por `admin,s3`. O
  `UploadStorage` da D98 não serve: não lista nem descreve objetos.
- **`AdminStorageClient: DownloadableStore`.** O trait acrescenta
  `list_objects`, `put_object` e `remove_object` ao par que o download já
  usa, e as duas lojas do crate o implementam. `put_object` recebe
  `Vec<u8>`: o painel lê o multipart inteiro (D98), então não há o
  `SpooledTemporaryFile` do Python, e `STORAGE_SPOOL_BYTES` e
  `_STORAGE_READ_CHUNK` não foram portados. O limite de upload é checado
  depois da leitura, na mesma ordem de mensagens do Python. A renomeação
  lê o objeto todo na memória (o Python derrama em disco acima de 8 MiB).
- **Erro fechado.** `StorageBrowserError` tem `Refused` (o
  `StorageBrowserError` do Python), `ObjectMissing` (o
  `StorageObjectMissingError`) e `Store` (a exceção que o Python deixa
  subir, que a rota responde com `500`). As mensagens usam o `repr` do
  Python (`repr_str`). O `ValueError` do construtor para limite zero vira
  `Refused`, e os argumentos nomeados viram `StorageBrowserOptions`.
- **Stat em lotes.** `browse` descreve os arquivos da página em lotes de
  `STORAGE_STAT_CONCURRENCY` com `tokio::spawn`, mantendo a ordem, no
  lugar do semáforo do `_gather_bounded`. `describe` lê `stat.size` bytes
  em vez de `max_text_bytes`, o que dá o mesmo resultado porque só lê
  quando `size <= max_text_bytes`.
- **Filtros do Jinja2.** Os templates usam `filesizeformat(true)`, que o
  minijinja não tem, e `urlencode` com dicionário, que o minijinja escreve
  diferente (mantém `/` e escreve espaço como `%20`). Os dois entram em
  `templates.rs` com a semântica do Jinja2; nenhum template anterior usava
  `urlencode`. O `strftime` de `last_modified` vem de um objeto de
  template próprio.
- **Superfície.** `AdminSurface::Storage` deixa de ser só declarado: entra
  no `mounted_surfaces` na ordem do Python e o `nav_storage_url` sai do
  `surface_url`.

**Consequências.** Contrato `admin_storage.json`, três cenários, todos
sobre um `LocalObjectStorageClient` num diretório novo e com o
`last_modified` do stat fixado por um invólucro nos dois lados (a loja
local lê o mtime do arquivo). `storage` (limites pequenos): listagem com
três páginas, página além do fim e zero, `page` inválido em `422`, pastas,
pasta desconhecida, prefixo inválido em `400`, flash de sucesso e de
erro; página do objeto em cada prévia (texto, imagem, HTML como fonte,
binário, UTF-8 inválido, texto grande demais, tipo adivinhado pela
extensão, metadados), objeto ausente (`404`), chave inválida e vazia
(`400`); rota raw `inline`, anexo, HTML forçado a anexo, imagem por
SHA-256, ausente, chave inválida e `download` inválido; upload, substituição,
edição, renomeação e exclusão com CSRF ausente e errado, sucesso e cada
recusa. `storage_read_only`: sem formulários e `403` em toda escrita.
`storage_denied`: `access_policy` com `surface_policy` que só abre os
logs, toda rota de storage em `403`. O cabeçalho `Range` não entra no
contrato (o harness não manda cabeçalhos); a rota delega ao
`object_download_response`, que tem contrato próprio.

## D103 — `geo`: núcleo offline (2026-12-14)

**Contexto.** O `geo` do Python (v1.0.0) tem 19,5 mil linhas e 175
símbolos: matemática esférica, *polyline*, municípios do IBGE, o mapa do
Brasil em SVG, mas também OSRM, Nominatim e o cache dele, posição ao vivo
em Redis, tráfego de frota (grafo de vias, *map matching*), grade decimal,
mixins de banco (`GeoPointMixin`, `BRLocationMixin`) e o vocabulário de
viagem. O mapa de localização do admin (`admin/location_map.py`) só usa
`render_br_map_svg`, `br_map_legend`, `BRMapPoint`, os municípios e os
schemas de contagem de `location.py`. A tabela de paridade previa as crates
`geo` e `h3o`.

**Decisão.**

- **Primeira fatia sem rede, sem banco e sem rota.** Entram `schemas`
  (`Coordinate`, `BoundingBox`), `enums`, `distance`, `geometry`,
  `polyline`, a parte offline de `br` (`UF_CENTROIDS`, `uf_centroid`,
  `CEP_PATTERN`, `extract_cep`), `municipalities` inteiro, `br_map` inteiro
  e a parte sem banco de `location` (`BR_CITY_MAX_LENGTH`,
  `UnknownMunicipalityError`, `resolve_br_municipality` e os três schemas
  de contagem com `state_counts`). Feature `geo = []`, o nome do extra; não
  há crate opcional atrás dela porque nada desta fatia precisa de uma: a
  feature só tira os ~430 KB de dados dos builds que não usam.
- **Sem crate nova.** Haversine, geometria, *polyline* e SVG são pequenos e
  foram escritos à mão. `geo` e `h3o` continuam em `PLANNED_CRATES`, mas
  nenhuma entrou no `Cargo.toml`; a grade do Python é decimal, não H3, e
  decide-se na fatia dela. O CEP usa o `fancy-regex` da base.
- **`utils.locations` em `tempest_rust_sdk::locations`, sempre
  compilado**, como `pix`: `UfEnum`, `RegionEnum`, `StateBr`,
  `InvalidUfError` (código `INVALID_UF`, mensagem do Python),
  `is_valid_uf`, `normalize_uf`, `list_states`, `get_state`,
  `cities_by_uf`, `states_by_region`. Ficam para quando alguém usar: as
  *choices*, `is_valid_city`/`normalize_city` e os campos Pydantic.
- **Dados gerados do Python, por script determinístico.**
  `scripts/python_geo_fixtures.py` grava, a partir da tag fixada,
  `src/geo/data/br_municipalities.json` (as linhas do
  `BR_MUNICIPALITIES_CSV` como o `csv.reader` lê, mais
  `CENTROID_FALLBACK_IBGE_CODES` e `KELVINS_COMMIT`),
  `src/geo/data/br_state_outlines.txt` (o `BR_STATE_OUTLINES`, byte a byte)
  e `src/locations/br_locations.json` (cópia do arquivo do Python). Os três
  entram no `GENERATED` do `check_fixtures.py`, então o `fixtures-check`
  reprova regeneração que muda dado. O Rust lê por `include_str!` e
  `LazyLock`; nenhum `.rs` passa de 1000 linhas.
- **Bit a bit.** `to_radians`/`to_degrees` multiplicam pela mesma constante
  do CPython; o `%` de float segue o sinal do divisor; `path_length_km`
  soma com a compensação de Neumaier do `sum()` do Python 3.12+; o
  arredondamento do *polyline* é `round_ties_even`; `{:.1}` do Rust
  arredonda como o `{:.1f}` do Python. A legenda compara
  `value ** levels <= peak ** level` com inteiro de precisão arbitrária
  (limbs de 32 bits), como o Python, sem estouro de `i64`.
- **Tipos fechados (D3).** `uf_centroid` recebe `UfEnum` (o `str` passa
  antes por `normalize_uf`); `search_municipalities` recebe
  `Option<UfEnum>` em `SearchMunicipalitiesOptions`. Onde o Python devolve
  `None` para sigla inválida (`municipality_by_name`,
  `resolve_br_municipality`), o Rust recebe `&str`, e `UfEnum` implementa
  `AsRef<str>`. `render_br_map_svg` e `br_map_legend` recebem qualquer
  `IntoIterator<Item = (K, i64)>`; os *kwargs* vão em
  `RenderBrMapSvgOptions`. `Literal["seat", "centroid"]` vira
  `MunicipalityPoint`. `BRMapPoint`, `BRMapLegendEntry` e os schemas `BR*`
  seguem a regra de casing (`BrMapPoint`, `BrStateCountSchema`).
- **Erros do Python como tipos.** O `ValueError` do Python vira
  `GeometryError` / `BrMapError` com a mesma mensagem; o `cutoff` fora de
  `(0, 1]` é o `CutoffError` do `text`, que só aparece quando a busca com
  erro de digitação roda, como no Python. `resolve_br_municipality`
  devolve `ResolveMunicipalityError` (`Unknown` ou `Cutoff`), porque o
  Python levanta os dois como `ValueError`. `decode_polyline` devolve
  `PolylineDecodeError` onde o Python levanta `IndexError` (texto cortado)
  ou `ValidationError` (ponto fora do intervalo); com um número maior que
  64 bits o Rust para antes, com o mesmo resultado (erro).
- **Um *kwarg* numérico vira posicional.** `precision` do *polyline* e o
  `k` de `nearest` ficam posicionais, com `DEFAULT_POLYLINE_PRECISION`
  para o `5`; o `key` de `within_radius`/`nearest` é uma closure
  obrigatória (`|ponto| *ponto` para uma lista de coordenadas).
- **`Coordinate` valida na borda.** Com `derive(Schema)`, a entrada é
  recusada fora de `[-90, 90]` / `[-180, 180]`, como os campos do Pydantic;
  `Coordinate::new` em código não valida, como `model_construct`.

**Consequências.** Contrato `geo.json`: distâncias, rumos, pontos
projetados, caixas, filtros por raio, *nearest*, polígonos, caminhos e o
*polyline* comparados pelos bits do `f64`; centroides, CEP (com dígitos
arábico-índicos) e `normalize_uf`; um SHA-256 sobre todas as linhas dos
municípios e dos contornos (floats pelos bits) e dos estados;
`municipality_by_name`, `search_municipalities`,
`find_municipalities_in_text` e `resolve_br_municipality` em 53 casos,
incluindo os erros de cutoff; `br_map_height`, `project_br`, `uf_at`, a
legenda (até `10**12` e 13 tons) e oito mapas, um SVG inteiro byte a byte e
os outros por SHA-256. Ficam para as próximas fatias, nesta ordem
sugerida: `BRLocationMixin`, `BRLocationSchema` e
`br_location_distribution` (com o mapa de localização do admin); `grid` e
`estimate`; OSRM, Nominatim, o cache, `cep_to_coordinate` e
`resolve_br_coordinate` (feature `geo` + `http`); `GeoPointMixin` e os
repositórios por raio; posição ao vivo, tráfego, *map matching*,
`match_quality`, `road_inference`, `osm`, `places` e o vocabulário de
viagem (`trip_intent`, `trip_vocabulary`).

## D104 — Admin: mapa de localização (2026-12-14)

**Contexto.** O mapa de localização do Python (v1.0.0:
`admin/location_map.py`, `templates/location_map.html`, a rota
`/maps/{slug}` de `_routes_pages.py`, `map_admin` e `visible_maps` de
`_router_context.py`, `location_maps` de `site.py`) foi o que a D99 deixou
de fora: depende do mapa do Brasil (entregue na D103) e da parte com banco
de `geo/location.py`, que a D103 adiou: `BRLocationMixin`,
`BRLocationSchema` e `br_location_distribution`.

**Decisão.**

- **O mixin vira `#[model(..., br_location)]`.** Como `mfa` e
  `wallet_balance`, é uma flag que se soma a `user` ou a uma tabela comum:
  põe `city` (`String(64)`), `state` (`String(2)`, indexada) e
  `city_ibge_code` (`Integer`, indexada), todas anuláveis, e implementa o
  trait `geo::BrLocationMixin` com os três `*_column()`. A ordem das
  colunas é a do mapper do Python para `class X(BRLocationMixin,
  BaseModel)`: as próprias, as do mixin, depois as da base (o contrato
  confere o `COLUMN_ORDER`). `set_br_location`, `clear_br_location` e
  `br_municipality` são métodos padrão do trait: os dois primeiros
  escrevem no `ActiveModel` (o que se salva), o último lê o `Model`. O
  `TypeError` do Python para model sem as colunas é a restrição do trait.
- **`br_location_distribution::<E, C>(db, options)`**, feature `geo` +
  `db`, com `BrLocationDistributionOptions { where_, city_limit }`. As três
  consultas do Python (`COUNT(*)`, `GROUP BY state`, `GROUP BY
  city_ibge_code`), sobre qualquer `ConnectionTrait`; `where` é uma
  `Condition`. Código que os municípios não conhecem sai de `cities`, como
  no Python.
- **`BrLocationSchema` com `FromInput`/`Schema` à mão.** O `Validate` do
  crate só lê `&self`, e o `model_validator(mode="after")` do Python
  troca `city` pela grafia oficial e preenche o código. Um struct privado
  com `derive(Schema)` lê os campos; a cidade é medida depois do `strip`
  (o `str_strip_whitespace` do `BaseSchema`), com o texto enviado no
  `input` do erro, como o Pydantic; cidade desconhecida é um
  `value_error` na raiz, com o objeto inteiro no `input`.
- **`BrLocationMap::new::<E>(title, BrLocationMapOptions)`**, módulo
  `admin::location_map` atrás de `cfg(feature = "geo")` (com `admin` já
  ligado): `where_` é uma closure `Fn() -> Condition`, chamada a cada
  request como o `where` do Python; `city_limit` (50) e `value_label`
  (`"users"`). O slug sai do título por NFKD sem não-ASCII, como
  `_location_slug`; título sem letra ou dígito e `city_limit` 0 são o
  `ValueError` do Python (`BrLocationMapError`, mesma mensagem). O mapa
  guarda o `AdminModel` descartável da tabela; `map_admin` usa o
  registrado quando existe (`site.get` pelo slug, que é o nome da tabela).
- **`AdminSiteOptions::location_maps`** (atrás de `geo`) e
  `AdminSiteError::LocationMapSlug` para dois mapas com o mesmo slug, com
  a mensagem do Python. A conferência de slug repetido virou
  `repeated_slugs`, usada pelas áreas de métricas e pelos mapas.
- **Barra lateral pelo `Nav`.** O Python calcula `visible_maps` em
  `_resolve_principal`; aqui o `Nav` ganhou `maps`, preenchido no mesmo
  lugar, e o `nav_location_maps` do `_render` lê dele. Sem `geo`, a lista
  é vazia.
- **Erros.** Contagem que falha (um `DbErr`) mostra `map.failed` e vai ao
  log, como o `except Exception` do Python. Estado gravado à mão que não é
  sigla do Brasil faz o `render_br_map_svg` falhar fora do `try`: `500`
  nos dois.

**Consequências.** Feature `geo` passa a ter código com `db` e com
`admin`: `geo,db` e `admin,geo` entram em `COMBINATIONS`. Dois
contratos:

- `admin_location_map.json` (`scripts/python_admin_location_map_fixtures.py`):
  `location_map` (`en`, sem política: acesso anônimo, dashboard com a
  seção "Maps", mapa com `city_limit`, a mesma página com filtros na query
  que o Python ignora, mapa com `where` e título acentuado, mapa vazio,
  mapa cuja contagem falha, mapa de tabela não registrada, slug
  desconhecido e o detalhe de uma linha com as colunas do mixin) e
  `location_map_denied` (`pt-BR`, `access_policy` que esconde a tabela:
  os mapas dela somem da barra lateral e respondem `403`, o da tabela não
  registrada fica). As linhas têm várias cidades no mesmo estado, estado
  sem código e código desconhecido.
- `geo_location.json` (`scripts/python_geo_location_fixtures.py`): a
  ordem das colunas, 17 entradas do `BRLocationSchema` (válidas, cidade
  desconhecida, vazia, só espaços, longa, UF inválida ou minúscula,
  campos faltando, tipos errados, não-objeto), sete passos do mixin numa
  linha (incluindo erro de digitação aceito por `typo_cutoff` e cutoff
  fora de `(0, 1]`) e quatro chamadas de `br_location_distribution`.

Com isto não sobra nada do mapa da D51 no admin. No `geo` seguem de fora
a grade, `estimate`, OSRM, Nominatim, `GeoPointMixin`, posição ao vivo,
tráfego e o vocabulário de viagem (D103).

## D105 — `geo`: grade decimal e estimativa de viagem offline (2026-12-14)

**Contexto.** A D103 deixou para a fatia seguinte `grid` e `estimate`, com
os schemas que eles usam (`GridCellSchema`, `TravelEstimate`,
`RouteThroughResult`). A grade do Python é de `decimal.Decimal`, com
`quantize(ROUND_HALF_UP)` sobre `Decimal(str(float))`, no contexto padrão de
28 dígitos; nenhum módulo do `geo` usa H3. O crate não depende de
`rust_decimal` (ele só aparece no `Cargo.lock` como opção do `sea-orm`, que
não a liga; D11).
Também eram candidatos `match_quality`, `trip_vocabulary` e `trip_intent`.

**Decisão.**

- **Entram** `grid` inteiro (`DEFAULT_GRID_DECIMAL_PLACES`, `round_to_grid`,
  `cell_for`, `generate_grid`, `neighbor_cells`), `GridCellSchema` com
  `to_coordinate`, `estimate` inteiro (`DEFAULT_CIRCUITY_FACTOR`,
  `DEFAULT_CAR_SPEED_KMH`, `DEFAULT_MODE_DURATION_FACTORS`,
  `duration_factor`, `estimate_travel`, `estimate_route_through`) e os
  schemas `TravelEstimate`, `RouteThroughResult` e `DistanceMatrix`, que é
  só dado (ninguém o preenche offline; o OSRM o devolve).
- **Ficam de fora.** `match_quality` importa `map_matching` e `road_graph`,
  que vêm com o tráfego. `trip_intent` (980 linhas) precisa do
  `difflib.SequenceMatcher`, que o crate não tem, e `trip_vocabulary` são
  só as constantes dele: os dois entram juntos, numa fatia própria.
- **Sem crate nova, e `h3o` sai do plano.** O Python não tem H3, então
  `h3o` deixa o `PLANNED_CRATES` e a coluna de crates da linha `geo`. Para o
  `Decimal`, `rust_decimal` entraria como dependência opcional só para
  quantizar e somar um passo; escrevemos à mão `GridDecimal`: sinal,
  coeficiente `u128` (até 38 dígitos) e expoente `i32`, com igualdade,
  ordem e `Hash` por valor (`1.0 == 1.00`, mesmo *hash*, como o Python) e o
  `str()` do Python como texto e serialização (`"-23.55"`, `"0E-8"`,
  `"-1E+1"`). A grade anda por inteiros no expoente `-decimal_places`, o
  que é exato e igual à soma do `Decimal` enquanto o valor cabe em 28
  dígitos (sempre, depois do `quantize`).
- **Tipos fechados (D3).** `decimal_places` é `u32`: o `ValueError` de
  `decimal_places < 0` deixa de existir. `float | Decimal` vira o trait
  `GridValue` (`f64` e `GridDecimal`). Os erros são `GridError`
  (`NotFinite`, `InvertedBox`, com as mensagens do Python, e
  `InvalidOperation`, o `decimal.InvalidOperation` de um resultado com mais
  de 28 dígitos ou expoente abaixo do `Etiny`) e `EstimateError`
  (`CarSpeed`, `CircuityFactor`, `TooFewPoints`). Os *kwargs* vão em
  `EstimateTravelOptions` e `EstimateRouteThroughOptions`, com `Default`;
  o `mode` fica posicional. O `dict[TravelModeEnum, float]` dos fatores
  vira `&[(TravelModeEnum, f64)]`; o modo ausente vale `1.0`, como o
  `.get(mode, 1.0)`.
- **`GridCellSchema` valida como o Pydantic, à mão.** O `derive(Schema)`
  compara limites com `as`, que não serve para um decimal, então
  `Schema`/`SchemaFields`/`FromInput` são escritos à mão: `decimal_type`,
  `decimal_parsing`, `finite_number`, `greater_than_equal` e
  `less_than_equal` com `ctx` em texto (`{"ge": "-180"}`), campo a campo.
  Os schemas de viagem usam o `derive`.
- **Somas como o Python.** `estimate_route_through` soma as pernas com o
  `python_sum` (Neumaier) da D103.

**Divergências.** Texto de `Decimal` com `_` ou com dígitos não ASCII, e
coeficiente acima de 38 dígitos, é `decimal_parsing` no Rust e aceito pelo
Python. Um inteiro JSON acima de `u64` chega como `f64` ao `serde_json` e
vira o `repr` do float, não o inteiro exato. A soma do `Decimal` arredonda
para 28 dígitos e a do Rust é exata: só diverge numa célula construída à
mão com mais de 28 dígitos em `neighbor_cells`. Os schemas de saída não
são revalidados: um fator de modo negativo, ou `NaN` na circuidade, dá
`TravelEstimate` com número negativo ou `NaN` onde o Python levanta
`ValidationError` (`ge=0`).

**Consequências.** Contrato `geo_grid.json`
(`scripts/python_geo_grid_fixtures.py`, registrado no
`python_fixtures.py`): `round_to_grid` em 20 floats × 11 resoluções (até 30
casas, com os `InvalidOperation`), especiais e entradas `Decimal`;
`cell_for`; `generate_grid` em nove caixas (a do mundo inteiro por
SHA-256, as invertidas e a de 28 casas); `neighbor_cells` nos polos, no
antimeridiano e nos cantos; `to_coordinate` pelos bits; igualdade e *hash*
de células; 16 entradas do `GridCellSchema` com a lista de erros inteira;
`duration_factor`, `estimate_travel` (196 casos), as opções e os erros, e
`estimate_route_through` com e sem geometria, floats pelos bits. Ficam
para as próximas fatias: OSRM, Nominatim e o cache (`geo` + `http`), os
mixins de banco, posição ao vivo, tráfego com `match_quality`, e
`trip_vocabulary` com `parse_trip_intent` (depois de portar o
`SequenceMatcher`).

## D106 — Admin: preset `manual_payout_admin` (2026-12-15)

**Contexto.** A D82 portou as duas ações (`make_mark_paid_action`,
`make_reject_action`) e as constantes de `admin/manual_payout.py` (v1.0.0),
mas deixou o preset `manual_payout_admin` esperando `choices` (D83),
`readonly_fields_for`/`validate_edit` (D84), `audit_model` (D92) e
`upload_fields` (D98). Com todas essas peças prontas, fecha-se o módulo.

**Decisão.**

- **Assinatura tipada com `ManualPayoutLedger<E>`.**
  `manual_payout_admin::<E>(upload_storage, options)` recebe o
  `upload_storage: Arc<dyn UploadStorage>` posicional obrigatório e
  `ManualPayoutAdminOptions<E>` (`Default`, `Clone`, `Debug`) com os
  *kwargs* opcionais do Python (`ledger`, `hooks`, `audit_model`,
  `display_timezone`, `verbose_name` = `"Saque manual"`,
  `verbose_name_plural` = `"Saques manuais"`, `actions`), devolvendo
  `Result<AdminModel, AdminConfigError>`. O `ledger_factory(session)` do
  Python vira `ManualPayoutLedger::new::<U, W>(WalletLedgerOptions)`,
  apagando os tipos de saldo e extrato atrás do `E` da tabela: quem não
  usa a ação "Recusar e devolver" passa `ledger: None` sem precisar
  nomear `<U, W>`.
- **`validate_edit` enxerga uploads.** Em `edit_submit`, o `FormValues`
  passado ao `AdminEditValidator` remove qualquer campo de texto que
  colida com `upload_fields` e preenche cada parte de arquivo enviada com
  seu `filename` não vazio (última parte vence; nome vazio remove),
  espelhando `getattr(form.get("receipt_key"), "filename", None)` do
  Starlette sem quebrar a assinatura pública `Fn(&AdminRow, &FormValues)`
  da D84. Assim `_receipt_locked` recusa troca de comprovante em saque
  finalizado com `400` antes do `save_uploads`, nada vai ao disco e um
  campo de texto forjado com nome `receipt_key` é ignorado.
- **Relógio nas transições do `ManualPayoutService`.**
  `ManualPayoutServiceOptions` ganha `clock: Option<UtcClock>` (default
  `None` → `Utc::now()`), e as ações `make_mark_paid_action` e
  `make_reject_action` passam `ctx.now`. As datas `completed_at`,
  `rejected_at` e `updated_at` passam a seguir o relógio do painel, como
  o `utcnow()` do Python.
- **Ordem das colunas dos tipos de tabela no `#[model]`.** Em
  `python_column_order`, as colunas de um `TableKind` (como
  `BaseManualPayoutModel`, que herda de `BaseModel`) vêm antes das
  colunas base (`id`, `is_active`, `created_at`, `updated_at`), igual ao
  mapper do SQLAlchemy no detalhe do painel.
- **Sem feature extra.** Como `UploadStorage` e `LocalUploadStorage` já
  moram na feature `admin` (D98), o preset não adiciona nova combinação
  em `scripts/check_features.sh`.

**Consequências.** Contrato `admin_manual_payout_preset.json`
(`scripts/python_admin_manual_payout_preset_fixtures.py`, 40 passos e 5
tabelas): lista com rótulos PT-BR e `<select name="filter_status">`,
busca por `correlation_id`, filtro por `status`, `can_create`/`can_delete`
e `deactivate` forjado recusados, formulário pendente (`accept`,
`enctype`, `rejection_reason`, colunas financeiras e `is_active` fora),
recusa de PDF falso/PNG/`text/plain`, upload válido, detalhe com link de
download, `audit_model` e `display_timezone` (`America/Sao_Paulo`),
download `303`, "Marcar como pago" (sem comprovante, com comprovante,
repetido, em linha recusada), bloqueio de comprovante e de
`rejection_reason` em linhas finalizadas (`completed` e `rejected`),
"Recusar e devolver" (com motivo, sem motivo, repetido, em linha paga,
e rollback isolado quando `on_rejected` falha). Testes unitários cobrem
o preset sem ledger, ações extras e colisão de nome, e o download local
`200` com `x-content-type-options: nosniff` e recusa de bytes PNG reais.

## D107 — `geo`: `GeoPointMixin` e busca por raio no banco (2026-12-20)

**Contexto.** A D103, a D104 e a D105 deixaram de fora o `geo/db.py`: o
`GeoPointMixin` (colunas `latitude`/`longitude` e o índice composto), o
`haversine_distance_sql` e os repositórios por raio `GeoRepositoryMixin`
(`nearby`, `paginate_nearby` com `NearbyMatch`) e `PostGISRepositoryMixin`.
O Python usa só `sin`, `cos`, `asin` e `sqrt` no SQL e nenhuma dependência
nova.

**Decisão.**

- **Entram** os quatro, atrás de `geo` + `db` (a combinação `geo,db` já
  está no `check_features.sh`). Sem crate nova.
- **O mixin de modelo é flag do `#[model]`**, como o `br_location` da
  D104: `#[model(..., geo_point)]` põe `latitude` e `longitude` (`f64`,
  não nulas) logo depois das colunas próprias, implementa o trait
  `GeoPointMixin` em `Entity` e gera `Model::coordinate`. A ordem do
  mapper segue o Python: próprias, `BRLocationMixin`, `GeoPointMixin`,
  base de usuário ou tipo de tabela, `BaseModel`, `MFAMixin`. O
  `__table_args__` vira a função `geo_point_index::<E>()`, que devolve o
  `CREATE INDEX ix_<tabela>_lat_lon`. O `make_geo_point_model` (classe
  criada em tempo de execução) não tem equivalente: o macro já é o atalho.
- **Os mixins de repositório são traits implementados em todo
  `BaseRepository`** (`GeoRepositoryMixin<E>`, `PostGisRepositoryMixin<E>`,
  D3: o acrônimo vira `PostGis`). Os dois têm `nearby`: com os dois
  importados, chame pelo trait. Os *kwargs* vão em `NearbyOptions`,
  `PaginateNearbyOptions<E>` (com `query: Option<Select<E>>` e
  `where_: Option<Where>`) e `PostGisNearbyOptions`, com `Default`.
  `paginate_nearby` devolve `BasePaginationSchema<NearbyMatch<E::Model>>`
  no lugar do `dict`.
- **Erro fechado.** `GeoDbError::InvalidArgument` é o `ValueError` (mesma
  mensagem: raio negativo, `page`/`page_size` abaixo de 1, coluna que o
  modelo não tem); `GeoDbError::Repository` leva o `AppError` do
  repositório (`PAGE_SIZE_TOO_LARGE`, filtro desconhecido, banco). Em
  `AppError`, o `InvalidArgument` vira `500`, como um `ValueError` não
  tratado no FastAPI.
- **SQLite sem funções matemáticas.** O SQLite que o `sqlx-sqlite` embute
  (`libsqlite3-sys` `bundled`) não é compilado com
  `SQLITE_ENABLE_MATH_FUNCTIONS`, e `paginate_nearby` falha com
  `no such function: sqrt`. Registrar as funções na conexão exige `unsafe`
  (`sqlite3_create_function_v2`), que o crate proíbe, e o `sqlx` não
  expõe API para isso. O repositório liga a opção em `.cargo/config.toml`
  (`[env] LIBSQLITE3_FLAGS`), e a doc diz à aplicação para fazer o mesmo.
  O `nearby` não depende disso: a distância dele é calculada em Rust.

**Divergências.** No `nearby`, uma linha com coordenada `NULL` (só possível
com colunas próprias anuláveis) é pulada; o Python levanta
`ValidationError` ao montar o `Coordinate`. `limit` é `usize`: o `limit`
negativo do Python (fatia `[:-n]`) não existe. O `PostGisRepositoryMixin`
põe o nome das colunas entre aspas no SQL e aplica o escopo de *tenant* do
repositório, que o Python não tem. Sem PostGIS no gate, o SQL do PostGIS é
conferido só por teste unitário (texto gerado e recusa de coluna); o
Python também não o testa (`pragma: no cover`).

**Consequências.** Contrato `geo_db.json`
(`scripts/python_geo_db_fixtures.py`, registrado no `python_fixtures.py`):
ordem do mapper com e sem colunas próprias, nome e colunas do índice,
`coordinate()`; `haversine_distance_sql` avaliado no SQLite em oito pares
(idênticos, curtos, longos, antípodas com o *clamp*, antimeridiano e
polos), igual pelos bits; `nearby` em 13 chamadas (cantos da caixa fora,
raio zero, `limit`, filtros extras, empates, antimeridiano, polo, globo
inteiro e erros); `paginate_nearby` em 17 (páginas, desempate por `id`,
`NULL` fora, `extra_filters`, `where_` com `Q`, `query` própria, página
vazia, `max_page_size` e erros de argumento), distâncias pelos bits; e as
mensagens de coluna do `PostGISRepositoryMixin`. Fica para depois: dar à
aplicação um jeito de ligar as funções matemáticas do SQLite sem mexer no
`.cargo/config.toml` (por exemplo, o *scaffold* da CLI gerar o arquivo).

## D108 — `integrations::subscriptions::revenuecat` (2026-12-15)

**Contexto.** Primeira fatia completa de provedor da fase `0.9.0 — Integrações`.
Base: `tempest_fastapi_sdk.integrations.subscriptions.revenuecat` da **v1.0.0**
(`events.py`, `schemas.py`, `snapshot.py`, `webhooks.py`, `client.py`).
`RevenueCatSettings` já existia em `settings` (D26), e o `WebhookInbox` já
estava em `db` (D62).

**Decisão.**

- **Feature `http`, o extra do Python, sem crate nova.** O Python não tem
  extra `revenuecat`: o módulo só precisa do `httpx`, que é o extra `http`
  (CLAUDE.md, regra 5). Por isso o módulo vive atrás de `http`, não de uma
  feature por provedor como o plano da fase previa. Tudo senta sobre
  `HttpClient` (`reqwest`), `WebhookSignatureVerifier` (`hmac` + `sha2`),
  `axum`, `sea-orm`, `serde` e `chrono`, já presentes no workspace. Os enums,
  os schemas, `normalize`, as funções puras de autenticação/parse e o
  `RevenueCatClient` compilam com `http` sozinha; a configuração do
  extractor (`RevenueCatWebhookVerification`, `SecretSource`) e o `FromRequest`
  de `RevenueCatWebhookDelivery` ficam atrás de `cfg(feature = "api")`; e
  `make_revenuecat_webhook_router` (com `WebhookInbox` e `OnRecordedCallback`)
  fica atrás de `cfg(all(feature = "api", feature = "db"))`. As combinações
  `http,api`, `http,api,db` e `http,settings` entram em
  `COMBINATIONS` de `scripts/check_features.sh`.
- **Interoperabilidade com `RevenueCatSettings`.** `HttpClientOptions` ganha
  `From<HttpClientKwargs>` atrás de `cfg(feature = "settings")`, então
  `HttpClient::new(settings.revenuecat_kwargs().into())` reproduz o
  `HTTPClient(**settings.revenuecat_kwargs())` do Python (e serve também para
  OpenPix e Mercado Pago nas próximas fatias).
- **Tradução D3/D15 da dependência de webhook.**
  `make_revenuecat_webhook_dependency` vira `RevenueCatWebhookVerification`
  colocada em `Extension` + `impl FromRequest for RevenueCatWebhookDelivery`
  (sem função wrapper pass-through), como `WebhookVerification`/`VerifiedWebhook`
  e `BearerTokenAuth`/`BearerToken` (D15). `SecretSource` vira o enum
  `Static(String)` / `Dynamic(Arc<dyn Fn(&Parts) -> String + Send + Sync>)`.
  Recusar ambos `secret` e `signing_secret` `None` devolve
  `RevenueCatWebhookConfigError` com a mesma mensagem do Python; segredos que
  resolvem para vazio ou só `"Bearer "` falham fechado com `401`.
- **Modelos abertos e redação de PII.** Todas as sete structs preservam campos
  desconhecidos via `#[serde(flatten)] pub extra: Map<String, Value>` e fazem
  strip de whitespace do Python nos campos `str`. `subscriber_attributes` em
  `RevenueCatEvent` e `RevenueCatSubscriber` leva `#[serde(skip_serializing)]`
  (legível em Rust, nunca serializado). Em `make_revenuecat_webhook_router`, o
  payload gravado no `WebhookInbox` filtra as chaves presentes no JSON cru
  sobre o valor serializado (já sem `subscriber_attributes`, com strings
  aparadas e coleções `null` convertidas em `[]`), igualando byte a byte o
  `delivery.webhook.model_dump(mode="json", exclude_unset=True)` do Python.
- **Divergências nominais e de tipo fechado.**
  - `RevenueCatEvent::event_type` (`#[serde(rename = "type")]`): `type` é
    palavra reservada em Rust.
  - `RevenueCatSubscription::store_transaction_id` usa o enum fechado
    `StoreTransactionId` (`String(String)` | `Int(i64)`) para o `str | int`
    da documentação do RevenueCat.
  - `tolerance_seconds` é `u64` (`0` desliga a janela de replay); o `now`
    injetável entra em `VerifySignatureOptions` e o relógio do extractor/router
    em `clock: Clock`.
  - `RevenueCatWebhookRouterOptions` omite `tags`, `include_in_schema` e
    `docs_locale` (metadados OpenAPI do FastAPI).
  - `RevenueCatClient::get_subscriber` devolve `RevenueCatClientError`
    (`InvalidAppUserId`, `Http`, `Status`, `Decode`), mantendo a mensagem exata
    `invalid app_user_id: '...'` para `""`, `"."` e `".."`.

**Consequências.** Contrato `revenuecat.json`
(`scripts/python_revenuecat_fixtures.py` registrado em `python_fixtures.py`,
testado em `tests/revenuecat_contract.rs`): constantes e 6 enums, 22 casos de
`verify_authorization`, 16 de `parse_signature_header`, 5 de `sign_payload` e
17 de `verify_signature`, 11 de `parse_webhook` (incluindo amostra documentada
e redação de `subscriber_attributes`), 36 de `normalize` (todos os 21 tipos de
evento, períodos `TRIAL`, todos os motivos de cancelamento/expiração, tipo
desconhecido), 23 requisições ao extractor `RevenueCatWebhookDelivery`, 8 passos
do `make_revenuecat_webhook_router` com `WebhookInbox` no SQLite (deduplicação,
redação, `on_recorded` falhando, HMAC-only) e `RevenueCatClient::get_subscriber`
contra `FakeHttp` (`200`, `201` com `%24`/`%3A`/`%2F`, `401` e ids inválidos).
Página bilíngue em `docs/revenuecat.md` / `docs/revenuecat.en.md`, com exemplos
rodando em `docs_examples`.

## D109 — `geo`: roteamento (OSRM), geocodificação (Nominatim), cache e helpers BR (2026-12-20)

**Contexto.** As fatias D103, D104 e D105 entregaram o núcleo offline, o mapa
do Brasil, `BRLocationMixin`/`BrLocationSchema`, a grade decimal e a estimativa
offline de `geo` (v1.0.0), deixando para a próxima fatia `geo/routing.py`
(OSRM), `geo/geocoding.py` (Nominatim), `geo/cache.py` (cache de geocodificação
em memória e no Redis) e o par `cep_to_coordinate`/`resolve_br_coordinate` de
`geo/br.py`.

**Decisão.**

- **Traits, schemas, cache em memória e helpers BR só com `geo`; clientes HTTP
  atrás de `http`; store Redis atrás de `cache`.**
  - Sempre sob `geo`: `GeocodeAddress`, `GeocodeResult`, `RoutingBackend`,
    `RoutingError`, `RoutingFuture`, `RouteOptions`, `RouteThroughOptions`,
    `DEFAULT_OSRM_BASE_URL`, `DEFAULT_MODE_PROFILES`, `DEFAULT_OSRM_MAX_POINTS`,
    `GeocodingBackend`, `GeocodingError`, `GeocodingFuture`,
    `DEFAULT_NOMINATIM_BASE_URL`, `GeocodeCacheStore`, `GeocodeCacheError`,
    `GeocodeCacheFuture`, `InMemoryGeocodeCacheStore`,
    `CachedGeocodingBackend`, `CachedGeocodingBackendOptions`,
    `DEFAULT_GEOCODE_CACHE_PRECISION`, `DEFAULT_GEOCODE_CACHE_TTL_SECONDS`,
    `DEFAULT_GEOCODE_CACHE_KEY_PREFIX`, `CepToCoordinateOptions`,
    `cep_to_coordinate`, `ResolveBrCoordinateOptions` e
    `resolve_br_coordinate`.
  - Sob `geo` + `http`: `OsrmBackend` (`OsrmBackendOptions`) e
    `NominatimBackend` (`NominatimBackendOptions`, `NominatimGeocodeOptions`),
    recebendo o `HttpClient` do próprio crate (D29), sem crate nova.
  - Sob `geo` + `cache`: `RedisGeocodeCacheStore`
    (`RedisGeocodeCacheStoreOptions`), sobre o `RedisClient` do
    `AsyncRedisManager::client_proxy`, exatamente como os outros stores Redis.
  - As três combinações `geo,http`, `geo,cache` e `geo,http,cache` entram em
    `COMBINATIONS` de `scripts/check_features.sh`.
- **Nomenclatura (D3).** `OSRMBackend` vira `OsrmBackend` pela regra de casing
  de acrônimo; os demais nomes (`RoutingBackend`, `GeocodingBackend`,
  `NominatimBackend`, `GeocodeAddress`, `GeocodeResult`, `GeocodeCacheStore`,
  `InMemoryGeocodeCacheStore`, `RedisGeocodeCacheStore`,
  `CachedGeocodingBackend`, `cep_to_coordinate`, `resolve_br_coordinate`)
  mantêm o nome exato do Python.
- **URLs e chaves byte a byte.**
  - Coordenadas nas URLs do OSRM e nos parâmetros `lat`/`lon` do Nominatim são
    formatadas com `python::repr_float` (`-23.0`, nunca `-23`), igualando
    `f"{p.longitude},{p.latitude}"` e `httpx`.
  - O arredondamento de `CachedGeocodingBackend::reverse` usa formatação
    decimal exata half-to-even (`format!("{v:.p$}").parse::<f64>() + 0.0`),
    colapsando `-0.0` em `0.0`, igualando `round(float, precision) + 0.0` do
    CPython inclusive em fronteiras como `2.675`, `1.005`, `1.125` e `1.375`.
  - A chave de busca normaliza com `python::strip` e `text::casefold` (tabelas
    Unicode 15.1 do Python) antes do SHA-256, igualando Python mesmo para
    `"Straße"`, `"İstanbul"` e separadores `\x1c`–`\x1f`.
  - `InMemoryGeocodeCacheStore` aceita relógio monotônico injetável
    (`with_clock`) para testes determinísticos sem `sleep`.
- **Per-call override no Nominatim.** `NominatimBackend::geocode_with_options`
  recebe `NominatimGeocodeOptions { country_codes, feature_type }`: `None`
  mantém o default do backend; `Some(vec![])` ou `Some("")` desabilita o
  filtro naquela chamada, espelhando `country_codes=""` / `feature_type=""` do
  Python.
- **Erros fechados.** `RoutingError::{InvalidInput, Backend}` separa o
  `ValueError` local (checado antes de qualquer I/O) do `RuntimeError` de
  transporte/resposta; `GeocodingError::Backend` representa falhas do
  geocodificador; `GeocodeCacheError` é sempre capturado e logado em `WARN`
  pelo `CachedGeocodingBackend`, degradando para *miss* enquanto erros do
  backend envolvido propagam intactos.

**Divergências conscientes.**

- **`User-Agent` padrão do `NominatimBackend`.** No Python o default é
  `"tempest-fastapi-sdk"`; no Rust é `"tempest-rust-sdk"`, seguindo a política
  de uso do Nominatim de identificar o cliente real (como
  `telemetry.sdk.language = "rust"` na D11). O contrato fixa o valor explícito
  byte a byte e afirma os dois defaults.
- **Textos de erro de transporte/parse.** As mensagens de `OSRM returned no
  route`, `OSRM returned no table`, `OSRM returned N legs for M points` e todos
  os `ValueError` são idênticas byte a byte; onde o Python embute a exceção do
  `httpx`/`KeyError`, o Rust mantém o mesmo prefixo (`"OSRM request failed: "`,
  `"OSRM table request failed: "`, `"OSRM answered an unexpected route: "`,
  `"Nominatim geocode failed: "`, `"Nominatim reverse failed: "`) com a causa
  do `HttpClient`/`serde_json`. `route_through` também captura polyline
  truncada como `RoutingError::Backend` (no Python, `except` de `route_through`
  omitira `IndexError`).
- **`precision` e `ttl_seconds` sem sinal.** `precision: u32` e
  `ttl_seconds: u64` impedem valores negativos na compilação.

**Consequências.** Contrato `geo_routing_geocoding.json`
(`scripts/python_geo_routing_geocoding_fixtures.py`, registrado em
`scripts/python_fixtures.py`): defaults, 20 casos de OSRM (config, `route`,
`route_through`, `matrix`, perfis/fatores customizados, geometria, limites e
erros), 18 casos de Nominatim (headers, filtros, overrides, desabilitação de
filtro, fallback de cidade/tipo, ISO 3166-2, 8 `boundingbox` malformadas,
`reverse` e erros), chaves de busca/reverso, 3 cenários em memória (TTL em
relógio falso, `cache_misses`, cura de payload corrompido), cenário real no
Redis descartável (dump completo de chaves, JSON e TTLs) e 15 casos de
`cep_to_coordinate` / `resolve_br_coordinate`. Ficam para as próximas fatias:
posição ao vivo, tráfego da frota e `match_quality`, e vocabulário de viagem
(`trip_vocabulary`, `parse_trip_intent`); o `GeoPointMixin` e os
repositórios por raio vieram na D107.

## D110 — `geo`: pedido de viagem em português (`parse_trip_intent`) (2026-12-21)

**Contexto.** `trip_vocabulary` e `trip_intent` ficaram de fora da D105 porque
dependem do `difflib.SequenceMatcher`, que o crate não tinha. São offline e
independentes do que falta no `geo` (posição ao vivo e tráfego).

**Decisão.**

- **`SequenceMatcher.ratio` portado, sem crate nova.** `text::sequence_ratio`
  (`pub(crate)`) segue o algoritmo do `difflib`, com o desempate do maior
  bloco e o `autojunk` a partir de 200 caracteres. As crates de *diff* usam
  outro algoritmo (Myers, Patience) e dariam outra razão.
- **`TripCityIndex` no lugar do argumento de três formas.** O Python recebe
  `Iterable[Municipality] | TripCityIndex | None`. No Rust o índice é sempre
  explícito: `TripCityIndex::country()` (o `None`, montado uma vez por
  processo) ou `build_trip_city_index(cidades)`. Montar um índice por frase
  era o erro fácil de cometer, e a assinatura agora o mostra.
- **Candidatos em `Arc<Municipality>`.** O índice aceita município que não é
  do IBGE (um distrito que o serviço atende), então não exige `&'static`.
- **Tipos fechados.** `WEEKDAYS` e `next_weekday` usam `chrono::Weekday`;
  `period` é `&'static str`, sempre uma chave de `PERIODS`; `unrecognized` é
  `BTreeMap<TripRoleEnum, String>`. Os conjuntos do vocabulário são *slices*.
- **`trip_vocabulary` é módulo público.** Nomes como `MONTHS` e `DAY_WORD` só
  fazem sentido com o módulo na frente, como no Python, que também não os
  re-exporta em `geo`.

**Divergências conscientes.**

- **Sem `fuzzy_cache` no índice.** No Python o cache de semelhança cresce sem
  limite, com chave vinda do texto do usuário, num índice que vive o processo
  inteiro. No Rust ele vive só durante a frase. O resultado é o mesmo.
- **Dia gigante não derruba.** `"dia 99999999999999999999"` levanta
  `OverflowError` no Python; no Rust vira `unresolved_date`.
- **Só dígito ASCII em data.** O `\d` do Python aceita dígito de outros
  alfabetos; `NUMERIC_DATE` e `"dia N"` leem `0-9` (o `normalize_text` já
  converte os de largura cheia em `"dia N"`).

**Consequências.** Contrato `geo_trip_intent.json`
(`scripts/python_geo_trip_intent_fixtures.py`): o vocabulário, os nomes
falados e a chave fonética dos 5571 municípios, `next_weekday` e
`day_of_month` numa grade de datas, e o `TripIntent` inteiro de cada frase:
as escritas à mão nos índices do país e restrito, uma amostra no vazio, e 400
montadas do vocabulário com semente fixa e erros de digitação. Faltam no `geo`:
posição ao vivo (`live`, `live_router`), tráfego (`osm`, `road_graph`,
`map_matching`, `traffic`, `traffic_router`, `match_quality`,
`road_inference`) e `places`.

## D111 — `geo`: posição ao vivo (`live`, `live_router`) (2026-12-21)

**Contexto.** O store junta três features que já existem: `cache` (Redis),
`sse` (broker) e `geo` (distância, matriz, estimativa). No Python o `sse` é
base e o cliente Redis é um protocolo.

**Decisão.**

- **Store e router atrás de `cache` + `sse`; schemas e constantes só com
  `geo`.** Sem feature nova. Um store só de Redis também pede `sse`: separar
  custaria campos condicionais nas opções para economizar uma feature sem
  crate pesada.
- **Combinação inválida não compila.** O Python levanta `ValueError` para
  `broker` sem `audience`, `eta_targets` sem `broker` e `routing` sem
  `eta_targets`. Aqui são tipos aninhados: `LivePositionDelivery { broker,
  audience, eta }` e `LivePositionEta { targets, routing }`. Sobram em
  `LivePositionStoreError` o TTL zero e o limiar negativo, com as mensagens
  do Python.
- **`authorize` e `channel_active` recebem `&Parts` e o canal**, como o
  `ChatCurrentUserId`. São argumentos posicionais: omitir não compila.
- **A ordem do FastAPI é contrato.** Corpo que não é JSON dá `422` antes do
  `authorize`; depois vêm `authorize`, `channel_active`, a validação do
  corpo, e só então o `409` do canal inativo.
- **`AwareDatetime` interno** (`pub(crate)`): o `FromInput` de
  `DateTime<Utc>` aceita data sem fuso como UTC, e o Pydantic aqui recusa com
  `timezone_aware`.

**Divergências conscientes.**

- **`recorded_at` sai em UTC.** O Python guarda e envia o offset recebido
  (`-03:00`); o crate usa `DateTime<Utc>` em todo schema. O instante é o
  mesmo, e um SDK lê a chave que o outro gravou.
- **`eta_targets` é `BTreeMap`.** Os destinos vão ao `matrix` em ordem de
  destinatário, não de inserção. Cada um recebe a mesma ETA.
- **O store é sempre o valor, não uma fábrica por requisição.** A fábrica do
  Python existe para ler `app.state`; aqui o `client_proxy` permite montar o
  store antes de o Redis conectar.
- **`tag`, `docs_locale`, `traffic` e `traffic_dimensions` ausentes.** Os dois
  primeiros documentam OpenAPI, que os routers do crate ainda não têm; os
  outros dois vêm com o tráfego da frota.

**Consequências.** Contrato `geo_live.json`
(`scripts/python_geo_live_fixtures.py`): cenários declarativos que o Rust
repete passo a passo (throttle, repetição, distância, renovação de TTL, 15
valores corrompidos ou estranhos no Redis, público, ETA com a matriz certa,
com erro, curta, vazia e negativa), comparando resposta, dump do Redis com
TTL, envelope SSE e pedido ao `matrix`; e 38 requisições ao router. Faltam no
`geo`: tráfego (`osm`, `road_graph`, `map_matching`, `traffic`,
`traffic_router`, `match_quality`, `road_inference`) e `places`.

## D112 — `geo`: rede viária e casamento de GPS (`road_graph`, `osm`, `map_matching`) (2026-12-21)

**Contexto.** O tráfego da frota são sete módulos. Três são offline e servem
de base aos outros quatro (`traffic`, `match_quality`, `road_inference`,
`traffic_router`), então vêm primeiro, sozinhos.

**Decisão.**

- **Sem crate nova.** As crates de grafo e de leitura do OSM fariam a parte
  fácil; o que é contrato aqui (ordem de desempate da grade, do Dijkstra e do
  Viterbi) teria de ser escrito de qualquer forma.
- **`MatchedFix<'g>` e `RoadTraversal<'g>` emprestam a aresta** do grafo. O
  Python guarda a referência ao objeto; o empréstimo dá o mesmo
  `found.edge.data["name"]` sem copiar o mapa de tags por ponto.
- **`RoadEdge::data` é `Arc<Map>`**: os segmentos de uma via dividem as tags.
- **`OsmHighways` no lugar de `frozenset | None`**: `Drivable`, `All` e
  `Only(..)` dizem o que o `None` do Python significa.
- **`ShortestPaths { dist, prev }`** no lugar da tupla, e `path_to` o recebe
  inteiro. `reverse_of` responde `Option`, não `-1`.
- **`math.hypot` do CPython portado** (`support::python_hypot`). Ele difere
  da libm no último bit, e o casamento compara distâncias e custos: um empate
  desfeito para o outro lado muda a rua.
- **As opções são conferidas em `match_to_roads`** (e em
  `RoadMatchOptions::validate`), não na construção: são campos públicos.

**Divergências conscientes.**

- **Extrato malformado tem erro próprio.** O Python levanta o que a leitura
  causar (`KeyError`, `TypeError`, `AttributeError`); aqui é
  `OsmError::Malformed` com a parte que falhou. Id de nó que não é inteiro
  (`1.5`, `true`) também é recusado; o `int()` do Python o aceitaria.
- **Índice negativo de nó** é recusado já em `RoadEdge::from_dict`, com a
  mensagem de `from`/`to`; no Python o erro vem ao montar o grafo.

**Consequências.** Contrato `geo_roads.json`
(`scripts/python_geo_roads_fixtures.py`), comparado `f64` a `f64`, sem
tolerância: uma cidade com semente fixa e a resposta de cada consulta, os
documentos OSM nos dois formatos (com os que o Python recusa), 20 rastros com
ruído sob cinco ajustes e os cenários de quarteirão da fixture de paridade do
próprio SDK Python. Faltam no `geo`: `traffic`, `traffic_router`,
`match_quality`, `road_inference` e `places`.

## D113 — `geo`: trânsito da frota (`traffic`, `match_quality`, `traffic_router`) (2026-12-21)

**Contexto.** Com a rede viária e o casamento prontos (D112), o agregador
soma a velocidade por trecho. As regras de privacidade são o contrato mais
importante: o que não pode sair, não sai.

**Decisão.**

- **`geo` passa a ligar `hmac` e `getrandom`**, crates que já eram opcionais
  aqui: o agregador compila só com `geo`. Sem crate nova.
- **`TrafficAggregator` usa `&self`**, com o estado atrás de um `Mutex` que
  nunca atravessa um `await`. O Python confia no event loop; aqui o router e
  a tarefa de `flush` podem rodar em threads diferentes.
- **O que só existe junto virou um tipo**: `TrafficDelivery` (`broker` +
  `audience`) e `LivePositionTraffic` (`aggregator` + `dimensions`). Os
  `ValueError` de "um sem o outro" deixam de ser possíveis.
- **`TrafficSnapshotStore` é um trait com `BoxFuture`**, usado como
  `Arc<dyn ..>`. A fábrica por requisição do Python não foi portada: serve
  para ler o `app.state`, e em axum o store já é clonado para o router.
- **As referências são funções** (`match_quality_references`), porque os
  textos são `String` e não cabem numa `const`.
- **`density` fica para a fatia do `road_inference`**, que define o tipo.

**Divergências conscientes.**

- **Viagem sem dimensões conta como `unknown`.** Com `dimensions` declaradas e
  uma viagem que não mandou nenhuma, o Python 1.0.0 guarda a célula vazia e,
  ao fechar a janela com k aparelhos, levanta `ValueError` (`zip() argument 2
  is shorter than argument 1`) em `process`, `snapshot` e `flush`. A docstring
  dele promete `"unknown"`, e é o que o port faz.
- **`maxspeed` negativo ou `nan` vira `None`**; no Python derruba o
  `snapshot` com `ValidationError`.
- **Datas do retrato lido do Redis saem em UTC (`Z`)**, como na D111.

**Correção no caminho.** O `#[derive(Schema)]` reportava todos os limites que
um valor falhava; o pydantic-core para no primeiro (`le`, `lt`, `ge`, `gt`).
Só `NaN` mostra a diferença.

**Consequências.** Contrato `geo_traffic.json`
(`scripts/python_geo_traffic_fixtures.py`), comparado `f64` a `f64`: 16
rastros com semente fixa, a resposta de cada posição, quanto cada `process`
solta e cada retrato, em 22 cenários; o Redis e os frames SSE do `flush`; 20
requisições aos routers; e o router ao vivo alimentando o agregador. O que o
contrato não vê (hash por trecho e por janela, sal esquecido) tem teste de
unidade. Faltam no `geo`: `road_inference` e `places`.

## D114 — `geo`: ruas inferidas da frota (`road_inference`) (2026-12-21)

**Contexto.** Última peça do tráfego: contar onde a frota anda fora do grafo e
transformar isso em linhas candidatas. Era o `density=` que a D113 deixou de
fora.

**Decisão.**

- **`OffRoadDensity` usa `&self`** e é entregue ao agregador num `Arc`. No
  Python o serviço e o agregador dividem o mesmo objeto; aqui o estado fica
  atrás de um `Mutex` próprio. `cells` vira o método `cells()`, que copia.
- **Dois módulos**: `off_road_density` (a contagem e a privacidade) e
  `road_inference` (a geometria).
- **`from_dict` responde `OffRoadDensityError`.** O Python levanta `KeyError`
  ou `TypeError`, conforme o que falta.

**Divergências conscientes.**

- `cell_m` e `off_road_m` com `nan` ou infinito são recusados na construção.
  No Python passam, e o erro aparece depois, longe da causa.
- `points` e `devices` são `u64`: negativo dá `int_parsing_size`, não
  `greater_than_equal` (regra geral da tabela de tipos).

**Consequências.** Contrato `geo_inference.json`
(`scripts/python_geo_inference_fixtures.py`), comparado `f64` a `f64`: 400
células, 7 densidades montadas à mão, 12 formas sob 5 conjuntos de opções e 3
frotas passando pelo agregador. Hash por bloco e por época, e sal apagado, têm
teste de unidade. Falta no `geo`: `places`.

## D115 — `geo`: pontos de interesse (`places`) (2026-12-21)

**Contexto.** Último módulo do `geo`. O `PlaceSchema` e o `PlacesBackend` são
também a base das integrações `google_places` e `gmaps_scraper` (0.9).

**Decisão.**

- **Dois módulos**: `places` (o schema, os traits, o parser puro) compila só
  com `geo`; `overpass` (o cliente) pede `http`, como o Nominatim (D109).
- **Um `HttpClient` só.** O Python aceita `httpx.AsyncClient` ou `HTTPClient` e
  repete o laço de tentativas para o primeiro. Aqui, sem `client`, o backend
  monta um `HttpClient` com a `retry_policy`, sem circuit breaker e sem o id
  da requisição. `aclose` e o context manager somem: o `Drop` fecha.
- **`PlacesError`**: `Invalid` (o `ValueError`, com a mesma mensagem), `Status`
  (o `HTTPStatusError`) e `Backend` (rede ou payload que não é objeto).
- **`timeout_s` fica fora do trait**, em `search_nearby_with_options`,
  `search_bbox_with_timeout` e `fetch_tags_with_timeout`.
- **`FakePlacesBackend` não entra**: os fakes de teste do Python são outra
  fatia, do módulo `testing`.

**Mantido por paridade.** `raw_data` sai com chaves e textos aparados, em
qualquer profundidade. No Python é efeito do `str_strip_whitespace` do
`BaseSchema`, embora a docstring diga que o payload é preservado.

**Divergências conscientes.** `radius_m` e `timeout_s` são `u32`: negativo não
compila, e `0` dá o erro do Python. Um `id` inteiro acima de `u64` é
descartado.

**Consequências.** Contrato `geo_places.json`
(`scripts/python_geo_places_fixtures.py`): as mesmas respostas roteirizadas nos
dois lados, e as requisições comparadas byte a byte (cabeçalhos e corpo).

## D116 — `integrations::places`: Google Places e Google Maps scraper (2026-12-21)

**Contexto.** Os dois provedores de `tempest_fastapi_sdk.integrations.places`
da **v1.0.0**, sobre o `PlaceSchema` e o `PlacesBackend` da D115. Os mixins
`GooglePlacesSettings` e `GmapsScraperSettings` já existiam.

**Decisão.**

- **Atrás de `geo` + `http`, sem crate nova.** O Python não tem extra para
  eles; o módulo precisa do schema (`geo`) e do cliente (`http`). Entram
  `geo,http,settings` e `geo,http,spreadsheet` em `COMBINATIONS`.
- **Um erro só, o `PlacesError`.** O trait já o devolve, então as duas exceções
  do Python viram variantes: `GooglePlaces(GooglePlacesException)` e
  `GmapsScraperJob(GmapsScraperJobError)`. `From<PlacesError> for AppError`
  mantém o `502` das duas; o resto é `500` com a causa só no log, como a
  exceção não tratada do Python.
- **O leitor de CSV é o da D58.** `spreadsheet::csv` (o `_csv.c` portado) passa
  a compilar também com `geo` + `http` e ganha `read_newline_records`, que
  quebra linha só em `\n`, como o `io.StringIO` do `parse_gmaps_csv`.
- **O `finally` do `scrape` vira uma guarda.** No caminho normal o `DELETE` é
  aguardado. Futuro largado no meio (o cancelamento do Python) dispara o
  `DELETE` numa task própria.
- **`clock` e `sleep` nas opções do cliente**, como no `HttpClientOptions`,
  para testar a espera sem esperar.
- **Opções e variantes com sufixo**: `search_nearby_with_options` e
  `get_place_details_with_field_mask`, como na D115.
- **Sem `transport=`**: o teste aponta a URL para um servidor local.
- **`FakePlacesBackend` e `FakeGmapsScraperClient` não entram**, pela razão da
  D115.

**Divergências conscientes.**

- `parse_gmaps_csv` devolve `Result`: o `csv.Error` do Python é
  `PlacesError::Backend`, com a mesma mensagem.
- `complete_address` com JSON aninhado demais só perde as partes do endereço.
  No Python, o `RecursionError` derruba o lote.
- `NaN` e `Infinity` num JSON são malformados aqui; o `json` do Python os aceita.
- Header extra substitui o padrão de mesmo nome em qualquer caixa. O Python só
  substitui com a grafia igual e, fora disso, manda os dois.
- `radius_m`, `zoom`, `depth` e `max_results` são `u32`: negativo não compila.
- Falha de transporte que não é conexão nem prazo de leitura aparece sempre
  como `RemoteProtocolError` na mensagem do Google: o `reqwest` não separa as
  classes do `httpx`.
- Numa mensagem que cita um valor (`job_id`, `place_id`), o `repr_str` do crate
  só escapa controle ASCII: um U+00A0 sai literal, e o Python escreve `\xa0`. A
  recusa é a mesma.

**Mantido por paridade.** Com a política padrão, um `POST /api/v1/jobs` que
estoura o prazo de leitura é repetido. Se o sidecar já tinha criado o primeiro
job, ele fica órfão: ninguém conhece o id para apagar.

**Consequências.** Contrato `places_integrations.json`
(`scripts/python_places_integrations_fixtures.py`): constantes, argumentos
padrão, recusas, parsers e chamadas com as mesmas respostas roteirizadas, as
requisições comparadas byte a byte e as esperas do polling num relógio falso.
Em Rust ficam o `DELETE` do futuro largado, o aviso de limpeza no log, o
`Debug` sem segredo e as settings. Página bilíngue `docs/places.md`.

## D117 — Integração Apify (`scraping`) (2026-12-21)

**Contexto.** `integrations/scraping/apify` do Python v1.0.0: um cliente de
execução síncrona de actors e um scraper do Instagram em cima dele.

**Decisão.**

- **Feature `http`**, o extra do Python. Nenhuma crate nova.
- **`apify_http_client(token, options)`** devolve o `HttpClient`; a recusa é
  `HttpClientConfigError`, com a mensagem do `ValueError`. `aclose` e o context
  manager somem: o `Drop` fecha.
- **`ApifyError`**: `Invalid` (o `ValueError`, `500` registrado no log) e
  `Request` (`ApifyRequestException`, `502`).
- **`ApifyClientProtocol` é um trait `dyn`**, e o scraper guarda
  `Arc<dyn ApifyClientProtocol>`: um double de teste entra no lugar do cliente.
- **`FakeApifyClient` não entra**: os fakes são do módulo `testing`.

**Mantido por paridade.** Prazo de leitura estourado não repete a execução,
que é paga; conexão recusada, `429` e `5xx` repetem. Toda falha é erro, nunca
lista vazia.

**Divergências conscientes.** `max_posts` é `u32`. Um host que só termina
parecido (`https://notinstagram.com/loja` dentro de um texto) não é perfil: o
Python devolve `loja`. URL com colchete solto devolve `None`: o Python levanta
`ValueError`. Conexão derrubada sem resposta não é repetida (D11): o Python
v1.0.0 repete e pode pagar uma segunda execução. Inteiro acima de `u64` é
descartado. Data só na forma ISO estendida.

**Consequências.** Contrato `apify.json` (`scripts/python_apify_fixtures.py`):
constantes, recusas, usernames e chamadas com as mesmas respostas roteirizadas,
comparando as requisições byte a byte. Em Rust ficam o prazo de leitura, a
conexão recusada, o double do trait e as settings. Página bilíngue
`docs/apify.md`.

## D118 — Integração LinkedIn (`social`) (2026-12-21)

**Contexto.** `integrations/social/linkedin` do Python v1.0.0: OAuth 2.0 do
membro e publicação pelas APIs REST versionadas.

**Decisão.**

- **Feature `http`**, o extra do Python. Nenhuma crate nova. O `str_enum!` de
  `locations` passa a ser exportado também com `http`.
- **`LinkedInError`** no lugar da hierarquia de exceções: `Unauthorized`,
  `Forbidden`, `RateLimit`, `Api`, `Disabled` e `Invalid` (o `ValueError`).
- **`LinkedInPostContent`** (`Article` ou `Media { media_urn, alt_text }`):
  `article` com `media_urn` e `alt_text` sem imagem não compilam em
  `publish_post`. O `LinkedInPostCreateSchema`, que valida entrada, mantém as
  duas recusas com a mensagem do Python.
- **`LinkedInMediaUploadSchema`** lê e escreve só as chaves do LinkedIn
  (`uploadUrl`, `image`): o `populate_by_name` do Python some.
- **Segredo fora do `Debug`**: `LinkedInTokenSchema`, as opções e o cliente
  OAuth, e a URL pré-assinada do upload.
- **`FakeLinkedInClient` não entra**: os fakes são do módulo `testing`.

**Mantido por paridade.** A política de tentativas padrão repete o
`POST /rest/posts` depois de prazo de leitura ou `5xx`, e pode publicar duas
vezes. A página avisa e mostra a política de uma tentativa só. O `commentary`
vai sem escapar os caracteres reservados do *little text format* do LinkedIn.

**Divergências conscientes.** Todo status fora de `2xx` é erro. O Python usa
`is_error` (`>= 400`): num `3xx`, `delete_post` responde sucesso e
`upload_image` devolve o URN de uma imagem que não subiu. `Retry-After` `nan`
ou `inf` é descartado: no Python chega a `details` e quebra o JSON da resposta.
Conexão derrubada sem resposta não é repetida (D11).

**Consequências.** Contrato `linkedin.json`
(`scripts/python_linkedin_fixtures.py`): constantes, exceções, recusas, URLs de
consentimento, schemas e chamadas com as mesmas respostas roteirizadas,
comparando as requisições byte a byte; os três `3xx` ficam marcados com
`redirect`. Em Rust ficam o `Debug` sem segredo e as settings. Página bilíngue
`docs/linkedin.md`.

## D119 — `integrations::storage::google_drive` (2026-12-21)

**Contexto.** Primeiro provedor de `integrations.storage`. Base:
`tempest_fastapi_sdk.integrations.storage.google_drive` da **v1.0.0**
(`auth.py`, `client.py`, `storage.py`). `GoogleDriveSettings` já existia.

**Decisão.**

- **Feature `google-drive`, o extra do Python, sem crate nova**: `http`,
  `http-body` e `rsa`. A assinatura RS256 saiu de `auth::google_account` para o
  módulo interno `google_jwt`, usado pelo Firebase e pelo Drive; muda só o
  espaçamento do JSON (`google-auth` × `PyJWT`).
- **`UploadStorage` e `UploadResult` saem de `admin`** para o módulo interno
  `upload_storage`, reexportados por `admin` (caminho antigo intacto) e por
  `integrations::storage`. Assim o backend implementa o trait sem o painel.
- **Um envio por tentativa.** `HttpClient::request_once` (interno) ignora a
  política de tentativas e o circuit breaker do cliente. Reenviar um pedaço sem
  antes perguntar à sessão quanto ela tem quebraria o protocolo resumível, e o
  Python recebe um `httpx.AsyncClient`, que não repete.
- **Stream é `http_body::Body`**, como em `LocalObjectStorageClient::write_stream`.
  O "fecha o gerador do chamador" do Python vira o `Drop` do corpo.
- **`GoogleDriveError`** tem uma variante por exceção do Python e converte em
  `AppError`; `Source` guarda o erro do stream do chamador, e um `AppError` lá
  dentro volta intacto. `GoogleDriveConfigError` é o `ValueError`/`OSError` da
  montagem.
- **`presigned_url`**: o método do tipo devolve sempre
  `PresignedUrlUnsupportedException` (`501`); o do trait responde `Ok(None)`,
  que é como o painel cai no `web_view_link`.

**Divergências conscientes.**

- **Bug do Python não reproduzido:** um `308` cujo `Range` passa do que foi
  enviado faz o Python descartar do buffer bytes nunca enviados e responder
  sucesso. Aqui é erro, `reason` `upload_range_overrun`. O caso está na fixture
  com `python_bug`.
- Resposta `200` sem JSON é `GoogleDriveException` com `malformed_response`; no
  Python escapa o `JSONDecodeError`.
- Falha de transporte sem equivalente exato aparece como `TransportError`, a
  classe-base do `httpx`; `ConnectError`, `ConnectTimeout` e `ReadTimeout`
  mantêm o nome. URL ou cabeçalho inválido e destino bloqueado falham na hora,
  sem repetir.
- O timeout do `HttpClient` cobre o envio inteiro do pedaço, e o do `httpx`,
  cada escrita. Em rede lenta, diminua o `chunk_size` ou aumente o timeout.
- `aclose` some (o `Drop` fecha) e `GOOGLE_DRIVE_EXTRA_HINT` também (a feature é
  resolvida na compilação). `max_retries` negativo não compila.
- `expires_in` e `size` booleanos não contam como número.

**Consequências.** Contrato `google_drive.json`
(`scripts/python_google_drive_fixtures.py`): 104 chamadas roteirizadas, com
requisições comparadas byte a byte (corpos grandes por SHA-256) e as esperas
entre tentativas; 25 cenários de token; 4 asserções iguais byte a byte; 18
credenciais e 11 configurações. A chave RSA é a descartável das fixtures de push.
Nada foi medido contra o Google real, como no Python. Combinações novas em
`check_features.sh`: `google-drive` com `settings`, `admin` e `firebase`.
Página bilíngue em `docs/google-drive.md`.

## D120 — `integrations`: WhatsApp pelo zap-api (`messaging/zap`) (2026-12-22)

**Contexto.** O Python traz o cliente gerado do OpenAPI do gateway, a
verificação do webhook, dois routers, o `ZapInbox` (duas tabelas) e o
`ZapStream`, um cliente WebSocket. O `ZapSettings` já existia aqui.

**Decisão.**

- **Features**: cliente, schemas, assinatura e frames com `http`; extractor e
  router de handlers com `api`; `ZapInbox` com `db`; router do inbox com os dois.
- **O `ZapInbox` não usa o `WebhookInbox`.** O `WebhookInbox` guarda o evento
  cru e o reprocessa por status da fila. O `ZapInbox` tem duas tabelas próprias,
  a escada de status da entrega e o registro do envio: outro contrato.
- **Tabelas** por `#[model]`, com os tipos `zap_inbound_message` e
  `zap_delivery`, como no `chat`. Os traits levam o nome dos mixins.
- **Extractor (D15)**: `make_zap_webhook_dependency` vira `ZapWebhookDelivery`
  com `Extension(ZapWebhookVerification)`. `secret` e `verifier` juntos não
  compilam. `or_verifier` aceita um segundo segredo durante a rotação.
- **`ZapWebhookContent`** é um enum fechado (`Inbound`, `Status`, `Unmodeled`):
  a entrega com os dois corpos não existe.
- **Validação antes do envio.** Os corpos são structs com `Validate`; o cliente
  valida, apara e só então envia. Os erros têm a forma do Pydantic.
- **`ZapStream` fica de fora** (portado depois, na D126). Pediria `tokio-tungstenite` como dependência
  direta: hoje ela só entra pelo `ws` do axum e como dev-dependency (0.29.0 no
  `Cargo.lock`). Pela D9 ela passa: `scripts/audit_crates.py` responde `ok`, com
  a 0.30.0 estável de 2026-07-11 em `github.com/snapview/tokio-tungstenite`.
  Portar o stream é uma decisão de dependência, não um impedimento.

**Divergências conscientes.**

- **A escada não regride sob concorrência.** O Python lê, decide e grava. Dois
  callbacks simultâneos podem levar `read` de volta a `delivered` (reproduzido
  na v1.0.0). Aqui o `UPDATE` filtra pelo status lido; se nada casar, relê e
  decide de novo, no máximo uma vez por degrau da escada. Os sinais `pre_save` e
  `post_save` continuam disparando; o `pre_save` dispara de novo a cada rodada.
- O corpo de `send_*` é obrigatório; o Python aceita `None` e manda um `POST`
  vazio. `limit` é `u32`.
- `upload_*` recebe `Upload*Form` e não valida, como o Python. O `Validate` do
  formulário fica com quem chama.
- `send_reply` pede o prefixo da chave; o padrão do Python é a constante
  `DEFAULT_REPLY_KEY_PREFIX`.
- `make_zap_inbox_router` recebe a conexão e o cliente prontos, no lugar de
  `session_factory` e `client_dependency`. O `on_reply` roda em `tokio::spawn`,
  com o id da requisição, e pode começar antes de a resposta sair.
- Os routers não têm `tags`, `include_in_schema` nem `docs_locale`.
- Status gravado que o enum não conhece é `500`.
- Nos frames, `action` e `type` são a variante do enum, e os enums de um membro
  só do Python não existem.
- O `Debug` de `ZapHttpKwargs`, `ZapHttpClientOptions` e `SocketHeaders` esconde
  a chave.

**Mantido por paridade.** `mediaType` desconhecido deixa a mensagem inteira sem
modelo: `200` e não gravada. Sem persistência no gateway, `outbound_id` recebe a
`idempotency_key`, que admite 255 caracteres numa coluna de 64.

**Consequências.** `python::dumps_ascii` passa a compilar também com `http`, e
`http,db` entra nas combinações do `check_features.sh`. Contratos `zap.json` (`scripts/python_zap_fixtures.py`) e
`zap_inbox.json` (`scripts/python_zap_inbox_fixtures.py`): as mesmas respostas
roteirizadas nos dois lados, com as requisições comparadas em caminho,
cabeçalhos e corpo, e as linhas das tabelas a cada passo. Ficam de fora o
`FakeZap` do módulo `testing` e o `ZapStream` (D126).

## D121 — `integrations.payment`: o contrato canônico (2026-12-21)

**Contexto.** O Rust só tinha a metade de payout do `payment/base.py`, usada
pela carteira e pelo admin. O resto (cobrança, estorno, cartão, roteador,
confirmação) é a base das fatias OpenPix e Mercado Pago.

**Decisão.**

- **Módulo-diretório sempre compilado**: `charge`, `refund`, `card`, `payout`,
  `routing`, `settlement` e `error`, todos reexportados em
  `integrations::payment`. Nenhum caminho público mudou.
- **Dinheiro é `i64` em centavos.** O construtor `new` das requisições valida
  como o Pydantic e devolve `ValidateError`; as respostas têm `new` com o que
  todo provedor informa. As estruturas novas são `#[non_exhaustive]`. As de
  payout seguem construíveis por literal.
- **`refund_provider()` é obrigatório no `PixProvider`.** O Python procura os
  métodos na hora do estorno; aqui o adapter responde `Some(self)` ou `None`.
- **`parse_webhook` fica em `PixWebhookProvider`**, com o evento como tipo
  associado. No Python o argumento é `object` e o tipo errado dá `TypeError`;
  aqui não compila. Mantém o `PixProvider` usável como `dyn`.
- **`PaymentError`** reúne o que o Python deixa subir: `Invalid`
  (`ValueError`), `Status` (`HTTPStatusError`), `RefundExceedsBalance`,
  `RefundReferenceConflict`, `UnknownProvider` (`KeyError`), `CannotRefund`
  (`TypeError`) e `Failed`. Em HTTP, as duas de estorno são 409; o resto é 500
  com log.
- **`timedelta` no `schemas::input`**, pelo `speedate`, com os erros do
  Pydantic.
- **`str_enum!`** do `locations` passa a servir a todo o crate.

**Divergências conscientes.** O percentual do `PixProviderRouter` não muda
depois de montado: monta-se outro. Não há a forma com mapa, então o erro de
chave diferente do `provider_name` não existe. `expires_at` e `paid_at` são
`DateTime<Utc>`: o mesmo instante, sem o offset original. As chaves do primeiro
nível de `raw` não são aparadas. `Debug` esconde `card_token` e o corpo da
resposta do provedor. `FakePixProvider` fica para o módulo `testing`.

**Consequências.** Contrato `payment.json`
(`scripts/python_payment_fixtures.py`). O trait foi conferido contra os
adapters de OpenPix e Mercado Pago: o estorno sem referência do Mercado Pago
vira método próprio do adapter.

## D122 — `integrations.payment.stripe` (2026-12-21)

**Contexto.** Cliente escrito à mão no Python (a spec da Stripe gera 3,3 MB de
schemas), com dinheiro por moeda e webhook assinado.

**Decisão.**

- **Feature `http`**; o extrator do webhook pede também `api`. Não há mixin de
  settings da Stripe na 1.0.0, então não há o que portar.
- **`StripeResource<T>`** com `create`, `retrieve`, `update`, `delete`, `list` e
  `auto_paginate` (um `StripePager` com `next()`). Parâmetros são `&Value`.
- **`Decimal` vira módulo próprio** (`crate::decimal`), movido do `geo`, que o
  reexporta como `GridDecimal`. Nenhuma crate nova.
- **`StripeEvent` é gerado** pelo script de fixtures e entra no `GENERATED` do
  `check_fixtures.py`.
- **A assinatura `t=,v1=`** fica num módulo interno só, usado também pelo
  RevenueCat. Comparação em tempo constante e janela de 300 s.
- **`make_stripe_webhook_dependency`** é `StripeWebhookVerification` mais o
  extrator `StripeWebhookEvent` (D15).
- **`StripeClientError`** separa recusa (`Api`), falta de resposta (`Http`),
  objeto trocado, id inválido e forma inesperada.

**Bugs do Python v1.0.0, corrigidos aqui e gravados na fixture (`bugs`).**

- `expand` falha na validação: o campo é `str`. Aqui é `StripeExpandable`.
- `status` ou `metadata` `null` derrubam a leitura. Aqui chegam vazios. Número
  `null` continua erro: valor ausente não é zero.
- `null` em `error.code`, `error.param` e no `id`/`type` do webhook vira o
  texto `"None"`. Aqui vira `""`. Como chave de deduplicação, `"None"` faria
  entregas distintas colidirem.
- `ugx` está entre as moedas sem casa decimal, mas a Stripe pede duas: 5 UGX
  são `500`. O Python cobra um centésimo.

**Divergências conscientes.** Float não compila em `to_minor_units`. `limit` e
cabeçalho extra repetido substituem o anterior. `Debug` não mostra
`client_secret`, payload, corpo nem segredo.

**Consequências.** Contrato `stripe.json`
(`scripts/python_stripe_fixtures.py`): as chamadas passam por um servidor local
e as requisições são comparadas com as do Python (método, URL, cabeçalhos e
corpo).

## D123 — `genai`: contratos de geração e provedores hospedados (2026-12-22)

**Contexto.** O `genai` do Python mistura três coisas: contratos que todo backend
compartilha, provedores por HTTP e inferência local (transformers, diffusers).
Agentes, Ollama, chat pipeline, MCP e os fakes dependem só dos contratos. No
Python eles são `Protocol`s, e o agente descobre se o backend chama ferramentas
com `isinstance` em tempo de execução.

**Decisão.**

- **A capacidade é um método, não um `isinstance`.** `ChatBackend` é
  object-safe e tem `tool_calling(&self) -> Option<&dyn ToolCallingBackend>`,
  `None` por padrão. O agente guarda um só `Arc<dyn ChatBackend>` e pergunta a
  ele. `TextBackend` faz o mesmo com `chat_streaming()` e `tool_streaming()`. Um
  invólucro repassa a pergunta ao backend de dentro, o que uma checagem de tipo
  não permitiria. Quem implementa `ToolCallingBackend` e esquece o método
  responde `None`: o esquecimento degrada para chat simples.
- **Futuros em caixa** (`GenAiFuture`) nos traits object-safe. Os dois de saída
  estruturada são genéricos no tipo da resposta, então usam `async fn` e ficam
  fora do `dyn`.
- **`GenAiStream` é do crate**, sem `futures` na API pública: `next()`,
  `collect()`, e um trait `StreamSource` para backends próprios. Nada sai antes
  do primeiro `next()`; descartar fecha a conexão.
- **`kwargs` vira `GenerationOptions { config, overrides }`.** `overrides` é um
  mapa JSON, porque cada provedor tem campos próprios.
- **Mensagens tipadas com escape.** `ChatMessage` e `ToolCall` têm os campos do
  contrato e um `extra` com o resto (`reasoning_content`), que volta ao fio.
- **JSON Schema no `derive(Schema)`.** A saída estruturada e as ferramentas
  precisam do `model_json_schema()`. O derive o gera com as mesmas chaves e a
  mesma ordem do Pydantic, comparado como texto.
- **Provedores atrás de `genai-hosted = ["http"]`.** `HostedGenerator` é um enum
  que implementa todos os traits e delega. O que não precisa de HTTP
  (`HostedProvider`, `resolve_provider`, URLs e modelos padrão) compila sempre em
  `genai::providers`, e as settings usam dali.
- **Uma leitura que estourou o tempo não é repetida** na geração, que já foi
  cobrada; no embedder é. A Anthropic também repete `529`. Como no Python.
- **Segredos.** A chave sai do `Debug` das opções, dos geradores e dos
  `*Kwargs`, e vira `***` se o provedor a repetir na mensagem de erro.

**Divergências conscientes.**

- **Erro no meio de um stream da API da OpenAI.** O Python v1.0.0 ignora
  `data: {"error": ...}`: a resposta cortada parece completa. Aqui é um
  `HostedApiError` com `mid_stream`, como o Python já faz com a Anthropic.
- **`tool_calls` vazio não vai para o fio.** O `chat_with_tools` do Python devolve
  `tool_calls: []`; guardado no histórico, ele volta à API, e há servidor que
  recusa a lista vazia.
- **Header extra de mesmo nome com outra caixa** (`X-API-Key`) é descartado. No
  Python ele se junta ao da chave (`"no, test-key"`), e o provedor recusa.
- Erros não mostram a resposta do modelo, o corpo cru nem as entradas da
  validação. O texto do `StructuredFormatError` perde a última saída.
- Uma resposta `200` que não é um objeto JSON é `GenAiError::NoJson`.
- `stop` vazio ou `None` na chamada não apaga o da configuração base; para
  apagar, mande `null` em `overrides`.
- Um só trait `GenerationCache`, assíncrono, no lugar do par síncrono e
  assíncrono.
- `NaN` e `Infinity` no JSON da resposta são recusados. `content` ausente e nulo
  são o mesmo.
- Cada span tem um evento de exceção, não dois.
- Dois structs de mesmo nome no mesmo schema viram `Nome` e `Nome__2`. Um tipo
  com `FromInput` escrito à mão e sem `json_schema` gera `{}`.
- Um `BatchScheduler` cujo lote entrou em pânico responde `BatchError::Cancelled`.
- `max_tokens` da Anthropic é `NonZeroU32`: o `ValueError` do Python não existe.
  `load`, `unload`, `is_loaded` e `aclose` não existem: não há o que carregar, e
  o `Drop` fecha as conexões. `metrics=` fica para a fatia do `GenAIMetrics`.
- As chaves de uma mensagem saem em ordem fixa, não na de inserção.

**Mantido por paridade.** Fragmentos de ferramenta sem `index` caem todos no
índice 0 e se misturam (`"xy"`, `"{}{}"`). O gerador compatível com a OpenAI não
abre span, embora a doc do Python diga que os geradores abrem. O embedder não
confere se vieram tantos vetores quantos textos. `count_message_tokens` conta
`"None"` quando o `content` é nulo.

**Consequências.** `tokio` ganha as features `sync` e `time` na base, por causa do
`BatchScheduler`. `genai-hosted,settings` e `genai-hosted,otel` entram no
`check_features.sh`. Contratos `genai.json` (`scripts/python_genai_fixtures.py`)
e `genai_hosted.json` (`scripts/python_genai_hosted_fixtures.py`): as requisições
são comparadas byte a byte, e cada stream é relido cortado de 1, 2 e 7 em 7
bytes. Ficam de fora: `ModelDtypeEnum`, `GPUInfo`, `HardwareInfo`,
`CapacityReport`, `precision_kwarg` e as configurações e resultados de imagem e
áudio (inferência local); `openai_compat_speech`; o `lmformatenforcer`;
`GenAIRequestLimits` (vai com o `make_genai_router`); `GenAIMetrics`;
`embedding_prefixes`; `SupportsImageGeneration`, `SupportsVisionGenerate` e
`SupportsWebRetrieve`.

## D124 — `genai::rag`: a parte sem inferência local (2026-12-22)

**Contexto.** O `tempest_fastapi_sdk.genai.rag` v1.0.0 mistura duas coisas: a
lógica de RAG (fatiar, buscar, fundir, montar o contexto) e modelos locais
(`transformers`, `onnxruntime`). A inferência local saiu do roadmap (D9). O
resto só precisa de um embedder, venha ele de onde vier.

**Decisão.**

- **Nenhuma crate nova.** O núcleo compila sem feature. `http` abre `search` e
  `extract`; `db` abre `pg_vectorstore` e `pg_memory`. Nenhum item pede as duas
  juntas.
- **Os traits são os do `genai` (D123).** `SupportsEmbed` e `SupportsRetrieve`
  vêm de `genai/protocols.rs`; o `rag` os reexporta porque o Python também os
  expõe em `genai.rag`. `VectorStore`, `SupportsRerank` e `WebSearchBackend` são
  daqui e devolvem `GenAiFuture`, a mesma convenção de erro.
- **`RagError`** existe ao lado do `GenAiError` porque o `Failed` deste prefixa
  "generation failed:", e a mensagem do Python tem de sair igual. O erro que vem
  de um trait chega inteiro em `RagError::GenAi`: um `HostedApiError` com seu
  status continua reconhecível. Na ida e volta por um trait, um `RagError` volta
  a ser ele mesmo. A conversão em `AppError` é a do `GenAiError`: `500` no log.
- **`SupportsEmbed::model_id`**, com default `None`, é o
  `getattr(embedder, "model_id", "rag")` do Python. O `Retriever` abre o span
  `retrieve <modelo>` com `gen_ai.request.top_k`. Para o `top_k` sair inteiro,
  como no Python, `GenAiSpan::attribute` passou a receber `impl Into<Value>`;
  quem passava texto não muda.
- **Caminhos do Python**: `cosine_similarity` e os prefixos ficam em `genai::`,
  sem cópia em `rag`. A aritmética mora em `genai/embeddings.rs`.
- **BM25 portado do `rank_bm25` 0.2.2** (`Bm25Okapi`), com as constantes
  nomeadas. A soma é a de Neumaier, a do `sum()` do CPython 3.12+: os escores
  batem no último bit.
- **`TextExtractor` no lugar do `trafilatura`.** Quem usa passa a função que tira
  o texto do HTML. O SDK não traz uma padrão: o Python também não tem plano B sem
  o `trafilatura`.
- **`ContentExtractor` cria o próprio cliente**, porque a proteção de rede é o
  resolvedor DNS dele (`EgressGuard`). O endereço conferido é o endereço
  conectado, e cada redirecionamento passa pela mesma checagem.
- **`PgVectorStore` e `PgChatMemory` recebem `DatabaseConnection`.** O nome da
  tabela é validado e citado; vetor e filtro vão como parâmetro. `AnnIndex` é um
  enum fechado: `lists` com HNSW não compila.
- **O schema é criado sob `pg_advisory_xact_lock`**, para processos que sobem
  juntos.
- **Contrato** em `genai_rag_contract.rs`, `genai_rag_http_contract.rs` e
  `genai_rag_pg_contract.rs`. O último usa um PostgreSQL 17 com pgvector 0.8.7
  descartável (`scripts/with_pgvector.sh`), que entrou no `make test` e no
  `make fixtures`.
- **Fora:** `chroma`, `pdf` e o reranker local. `PdfPage` existe como schema.

**Divergências conscientes.**

- Defeitos do Python v1.0.0 que não vieram:
  1. Duas primeiras buscas simultâneas no `SemanticNameIndex` indexam em dobro e
     dão `IndexError`. Aqui fica um resultado só.
  2. `HybridRetriever.index` de um acervo sem palavra nenhuma dá
     `ZeroDivisionError` depois de já ter gravado os vetores. Aqui é aceito.
  3. `title` ou `content` `null` do SearXNG vira o texto `"None"`. Aqui, vazio.
  4. Resposta do SearXNG que é uma lista estoura `AttributeError` cru. Aqui é
     `RagError::Failed`.
  5. Tabela com nome de 63 bytes: o índice `_source_idx` é truncado para o nome
     da própria tabela e nunca é criado, sem aviso. Aqui o corte é na parte da
     tabela.
  6. `extract_many(concurrency=0)` trava para sempre. Aqui é `NonZeroUsize`.
  7. O erro do SearXNG traz a URL, com a pergunta do usuário. Aqui só o status.
  8. Processos que sobem juntos disputam o `CREATE EXTENSION IF NOT EXISTS`:
     em 8 `ensure_schema` simultâneos, 7 deram `UniqueViolationError`. Aqui, o
     advisory lock.
- `ContentExtractor` recusa conteúdo que não é texto, `Content-Encoding` que não
  seja `identity` e charset fora de UTF-8, ASCII, Latin-1 e CP1252. O Python lê
  qualquer tipo.
- `SemanticNameIndex` soma em `f64`; o Python com NumPy usa `float32`.
- `top_k`, `ef_search` e `probes` não aceitam negativo nem zero onde não faz
  sentido. `rank_hits` é público.
- `user_agent` padrão é `tempest-rust-sdk/genai`.

**Consequências.**

- `make test` e `make fixtures` passam a subir mais um contêiner.
- No Python só o `Embedder` local tem `model_id`; os hospedados e o do Ollama
  têm `model`, e o span deles sai `retrieve rag`. O default mantém isso.

## D125 — `testing::fakes`: o cliente real, respondido dentro do processo (2026-12-22)

**Contexto.** No Python o fake substitui qualquer coisa por *duck typing*. Aqui
ele só serve se couber no tipo que a aplicação recebe. Metade das integrações
recebe um trait (`PlacesBackend`, `PushDispatcher`, `ApifyClientProtocol`). A
outra metade recebe um cliente concreto: `ZapInbox::new` pede um `ZapClient`, e
quem envia e-mail com anexo ou template guarda um `EmailUtils`.

**Decisão.**

- **Uma regra só.** Há trait: o fake o implementa. Há tipo concreto: o fake
  entrega o tipo real, por `client()` (`mailer()` no e-mail).
- **Transporte dentro do processo.** `http_client::Inner` ganha o campo
  `in_process`, que só existe com a feature `testing`. `Inner::send`, por onde
  toda requisição passa, chama o fake no lugar do `reqwest`. O construtor é
  `pub(crate)`: de fora do crate não há como ligar isso, e sem `testing` o
  código não compila junto.
- **Por que não um trait por cliente.** Criaria um segundo contrato público para
  cada cliente e tornaria genéricos `ZapInbox` e companhia, só por causa de
  teste.
- **Por que não um servidor em loopback.** Pede runtime, porta e encerramento, e
  uma falha de rede vira ruído no teste.
- **Efeito útil**: a validação, a URL e a leitura da resposta exercitadas no
  teste são as de produção.
- **E-mail**: o `EmailUtils` ganha um `outbox` com o mesmo `cfg`, porque o SMTP
  não passa pelo `HttpClient`.
- **Falhas**: `fail_next` recebe o erro do trait, ou `FakeHttpFailure`
  (`Status`, `ReadTimeout`, `Connect`) onde há cliente real. O `Connect` vem de
  um `reqwest` com um resolvedor que recusa todo nome, sem abrir socket. Uma
  tentativa por chamada e sem circuit breaker: uma falha na fila é uma chamada
  que falha.
- **Estado**: todo fake é `Clone` sobre `Arc<Mutex<_>>`. Os leitores devolvem
  cópias. O `Debug` não mostra o que foi guardado.
- **Features**: `testing` não liga integração nenhuma. Cada fake aparece com a
  feature da sua integração; as combinações estão em `check_features.sh`.
- **`assert_schema_metadata` lê o documento OpenAPI.** O derive `Schema` do crate
  não guarda descrição nem exemplo, e o Rust não lista os tipos de um módulo.

**Divergências conscientes.**

- **Argumento que o cliente real recusa não é registrado** e não gasta uma falha.
  O Python registra a chamada antes de validar. Vale para zap, LinkedIn,
  RevenueCat e para o `scrape` do Google Maps.
- **`title` não é exigido** por `assert_schema_metadata`: o `derive(ToSchema)` não
  aceita `title` em campo, e exigir reprovaria todo schema. Um enum registrado
  conta como schema: basta a descrição. Schema fora do documento não é visto.
- **`send_many` do fake guarda uma mensagem por endereço.** O Python tenta abrir
  SMTP (ver abaixo).
- `FakeEmailUtils` tem `calls()`; o do Python não registra chamadas.
- `FakeZapClient` não tem `persistent`: `status: None` já diz isso.
- As demais rotas do zap respondem `501` com o nome da rota; no Python dão
  `AttributeError`.
- Os `404` do zap e do RevenueCat levam no corpo a dica de como semear, que no
  Python está na mensagem da exceção.
- `FakeRoutingBackend::route` preenche a geometria quando pedida, com os dois
  pontos; o do Python não tem o parâmetro. Rota fixada volta como está.
- `scrape` e `fetch_tags`: o `FakeGmapsScraperClient` só tem `scrape` por
  `client()`, e o CSV no meio reescreve `source` e `raw_data` de um lugar montado
  à mão. Uma busca por `client()` entra em `calls()` como `scrape`.
- Os `timeout_s` de `search_bbox` e `fetch_tags` não existem no fake.
- No storage, objeto ausente é `StorageError::NotFound` e exclusão recusada é
  `StorageError::Io` com `PermissionDenied`. `put_object` recebe bytes.
- `admin_login` recebe o `axum::Router` e devolve o `cookie`: não há cliente HTTP
  com jar. `admin_login_sync` não existe.
- `aclose`, `closed` e o gerenciador de contexto não têm equivalente.

**Consequências.**

- Cliente HTTP novo ganha fake com um `client()` e uma função que responde
  rotas; não muda o cliente.
- Dois tipos concretos ficam sem substituto: `AsyncS3Client` (não passa pelo
  `HttpClient`) e `OverpassPlacesBackend`. Quem recebe o trait
  `SubjectStorageClient`, `DownloadableStore` ou `PlacesBackend` usa o fake.
- `download_overrides` saiu de `storage/s3` para `storage/download`; o caminho
  público é o mesmo e agora basta a feature `storage`.
- Fora: os fakes de pagamento (pausados), `genai` e `search`.

**Bug do Python v1.0.0 (reproduzido).** `FakeEmailUtils` herda o `send_many` de
`EmailUtils`, que não passa pelo `send` do fake: tenta resolver `fake.invalid` e
levanta `EmailDeliveryException`, com o `outbox` vazio.

## D126 — `integrations`: `ZapStream`, o WebSocket do zap-api (2026-12-22)

**Contexto.** A D120 portou os frames do `zap_ws` e deixou o `ZapStream` de fora,
porque pedia `tokio-tungstenite` como dependência direta. O usuário aprovou a
crate. No Python, o `ZapStream` usa o pacote `websockets` e herda os padrões do
`connect()` dele.

**Decisão.**

- **Features `http` + `websocket`.** No Python o extra é `[websocket]`
  (`websockets>=17.1`), o mesmo do hub, e o `httpx` é base. Aqui o equivalente é
  `websocket` para a crate e `http` para a conexão. Nenhuma feature nova: um nome
  próprio (`zap-ws`) não existiria no Python (regra 5 do `CLAUDE.md`). Quem usa
  só `http` não compila nada a mais.
- **Quem usa só `websocket` no servidor não paga nada.** O `axum/ws` já traz
  `tokio-tungstenite` 0.29 e `futures-util`. Comparado com o commit anterior, o
  `cargo tree` da feature `websocket` tem as mesmas 114 crates e as mesmas
  features. O código do `ZapStream` só compila com `http` junto.
- **`tokio-tungstenite` 0.29.0, não 0.30.0.** O axum 0.8.9 pede `^0.29`: a 0.30
  poria duas cópias de `tungstenite` na árvore. O que a 0.30 muda é a recusa de
  `Sec-WebSocket-Key` inválido no servidor e a versão de `rand` e `sha1`; nada
  disso serve a um cliente. Sobe junto com o axum. Só a feature `handshake`, sem
  `connect` e sem TLS.
- **Quem abre a conexão é o `reqwest`**, que faz o upgrade HTTP/1.1 e entrega o
  socket ao `tokio-tungstenite`. O TLS é o do `HttpClient`: rustls, com a
  verificação e as raízes do sistema (`rustls-platform-verifier`), sem OpenSSL e
  sem provider novo. O TLS do `tokio-tungstenite` foi descartado: ele monta o
  `ClientConfig` com o provider padrão do processo, e com `ring` e `aws-lc-rs` na
  mesma árvore, que é o caso com `otel` e `http`, o rustls não sabe escolher e
  entra em pânico. O `reqwest` usa o provider instalado pelo serviço ou, sem um,
  o `aws-lc-rs`. O preço é conferir aqui a resposta do upgrade (status,
  `Connection`, `Upgrade`, `Sec-WebSocket-Accept`), na ordem do `websockets`.
- **Uma task é dona do socket**, como o `websockets` faz por baixo. Responde
  ping mesmo sem ninguém lendo, manda ping a cada 20 s, fecha com `1011` sem pong
  em 20 s, com `1009` acima de 1 MiB, `1002` em quebra de protocolo e `1007` em
  texto que não é UTF-8. Guarda 16 mensagens e então para de ler. Escreve e lê ao
  mesmo tempo, então um gateway que também está escrevendo não trava o `send`.
- **`connect` no lugar do `async with`.** O `RuntimeError` de "not connected" não
  compila. `close(self)` consome o stream; descartar fecha em segundo plano, com
  o mesmo aperto de mãos e no máximo 10 s.
- **`next()`** é o `async for`: `None` no fim bom, um `Closed` e depois `None` nos
  outros. O laço que pula erros termina.
- **`ZapStreamError`** separa `Config`, `Connect`, `Timeout`, `Status`,
  `Handshake`, `Invalid`, `Frame` e `Closed`. O `ZapStreamClosed` tem os dois
  close frames e o texto do `ConnectionClosed`.

**Bug do Python v1.0.0, corrigido aqui e gravado na fixture (`redirect`).** O
`websockets` segue redirect e, ao mudar de origem, tira só `Authorization`,
`Cookie` e `Proxy-Authorization`. O `x-api-key` vai para o outro host. Aqui
redirect nenhum é seguido: é `Status(302)`.

**Divergências conscientes.**

- Sem `permessage-deflate`: o `tungstenite` não tem. O `websockets` oferece. A
  extensão é opcional no protocolo; não foi testado contra um zap-api real.
- Sem `User-Agent` próprio, como o `HttpClient`; e o `reqwest` manda
  `Accept: */*`.
- Close no meio de uma mensagem fragmentada: o Python responde `1002` e trata
  como erro. O `tungstenite` ecoa o código, e a conexão termina bem, sem a
  mensagem incompleta. Ele não informa que havia fragmentos pendentes.
- Close com código inválido: os dois respondem `1002`, mas aqui o `received` vem
  como `1002`, em vez de vazio.
- O motivo que este lado escreve nos closes de erro tem outro texto; o código é o
  mesmo.
- `ws://` ignora as variáveis de proxy: o `reqwest` não abre túnel `CONNECT` para
  `http://`. `wss://` usa `HTTPS_PROXY`, como no Python; `WSS_PROXY` não é lida.
- Header extra com o nome de um do handshake (`Host`, `Upgrade`...) é
  `Config`. O Python manda os dois. `X-Api-Key` com outra caixa substitui a
  chave, como no `zap_http_client`; no Python vão os dois.
- As mensagens de URL recusado não repetem o URL, que pode ter credencial.
- Frame binário em UTF-16 ou UTF-32, que o `json.loads` aceita, é erro.
- Dois `receive` ao mesmo tempo esperam a vez; o Python levanta
  `ConcurrencyError`.

**Mantido por paridade.** Não reconecta. Consumidor parado por mais tempo que o
keepalive perde a conexão, mas ainda recebe o que já estava na fila. A chave vai
em texto claro por `ws://`.

**Consequências.** `http,websocket` entra nas combinações do
`check_features.sh`. Contrato `zap_stream.json`
(`scripts/python_zap_stream_fixtures.py`): o mesmo servidor TCP roteirizado nos
dois lados, comparando o upgrade, os frames enviados, os eventos e os closes. Os
relógios têm teste com o tempo pausado do tokio. O `wss://` tem teste de
handshake TLS real em loopback, com `openssl s_server`: certificado aceito pela
raiz do `SSL_CERT_FILE`, recusado sem ela e recusado em outro endereço. A
suíte passa a precisar do comando `openssl` e do loopback `127.0.0.0/8` do
Linux, e o `tokio` de teste, da feature `process`.

## D127 — `genai::ollama`: gerador e embedder (2026-12-22)

**Contexto.** O `tempest_fastapi_sdk.genai.ollama` v1.0.0 fala com o daemon por
HTTP: `/api/generate`, `/api/chat`, `/api/embed` e `/api/ps`. É o caminho para
modelo local sem inferência no processo (D9). Os contratos já estavam em `genai`.

**Decisão.**

- **Feature `genai-ollama = ["http"]`**, o nome do extra do Python. Nenhuma crate
  nova. Os módulos novos ficam em `src/genai/ollama/`.
- **Um caminho por chamada: os traits.** `think`, `truncate` e `images`, que no
  Python são keywords, vão em `OllamaCallOptions`, que se converte em
  `GenerationOptions`. Funciona também atrás de `dyn TextBackend`. Só
  `generate_structured` é método próprio: não há trait para ele.
- **`ThinkLevel` e `KeepAlive` são enums fechados**, `num_ctx` é `NonZeroU32`.
- **Um `OllamaError` com `kind`** no lugar das subclasses, como no
  `HostedApiError`, na variante nova `GenAiError::Ollama`. O `httpx.HTTPStatusError`
  do Python vira `OllamaErrorKind::Status`, com a mensagem do daemon.
- **NDJSON lido de `stream_bytes`**, cortado só em `\n`. O `LineStream` corta
  como o `str.splitlines`, que também quebra em U+0085.
- **O stream guarda a requisição em andamento.** Cancelar um `next()` não reenvia
  nada; largar o stream fecha a conexão.

**Divergências conscientes.**

- Defeitos do Python v1.0.0 que não vieram (estão na fixture, com
  `python_bug`):
  1. `response` ou `message.content` `null` vira o texto `"None"`. Aqui, vazio.
  2. Stream que fecha sem a linha `done` termina como resposta completa. Aqui é
     `OllamaErrorKind::Interrupted`.
  3. U+0085 dentro de um pedaço corta a linha no meio do JSON e dá
     `JSONDecodeError`. Aqui o pedaço chega inteiro.
  4. `/api/embed` com menos vetores do que textos, ou `null`, devolve a
     lista curta, e o acervo desalinha calado. Aqui é `OllamaErrorKind::Malformed`.
- `images` fora do `generate`, e `format` no `generate_structured`, são erro. O
  Python manda os dois para as `options`, onde o daemon ignora.
- `error parsing tool call: raw='...'` repete o que o modelo escreveu. O `Display`
  corta antes do `raw=`; o texto inteiro fica em `detail`. O log do `500` leva só
  modelo e `kind`.
- Argumentos de ferramenta em texto JSON (a forma da OpenAI) vão como objeto, a
  única que o daemon lê.
- Resposta que não é JSON, ou não é objeto, é `Malformed`; no Python,
  `JSONDecodeError` ou `AttributeError`.
- `batch_size` zero é erro com mensagem própria.
- O span só leva tokens quando o daemon contou os dois lados: `set_usage` recebe
  o `TokenUsage` inteiro, e um zero diria que a chamada não gastou.
- `load`, `unload`, `is_loaded` e `aclose` somem: nada é carregado aqui e o `Drop`
  fecha. `transport` também: o teste passa um `HttpClient`.
- `metrics` chegou depois, com a D129.
- O alvo do aviso de corte é `tempest_rust_sdk::genai::ollama`.

**Mantido por paridade.** Sem `num_ctx`, a consulta ao `/api/ps` que falha se
repete a cada resposta. `format` no `chat` vai para as `options`.

**Consequências.** Contrato `genai_ollama.json`
(`scripts/python_genai_ollama_fixtures.py`): 147 chamadas roteirizadas, com as
requisições comparadas byte a byte e as respostas entregues inteiras, em pedaços
de 7 bytes e de 1; a faixa do aviso; as chaves de cache, as mesmas do Python; as
tentativas de uma leitura que estoura o tempo. `genai_ollama_transport.rs` cobre o
que o transporte falso não mostra: conexão fechada pelo `Drop`, queda no meio,
`next()` cancelado, spans. `ToolCall` passou a guardar as chaves desconhecidas de
`function` em `extra["function"]`: o Ollama 0.30.11 manda `index` ali. Página
bilíngue em `docs/ollama.md`. Fora: `ollama_speech`.

## D128 — `agents`: o laço, as ferramentas e o que fica (2026-12-22)

**Contexto.** O `tempest_fastapi_sdk.agents` v1.0.0 é um laço sobre um backend de
chat. Ele descobre os argumentos de uma ferramenta pela assinatura da função, passa
um contexto mutável e aceita quase tudo por `kwargs`. No Python o extra é o `genai`,
porque o backend padrão roda modelo local. Aqui a inferência local está fora (D9) e
o backend é um `Arc<dyn ChatBackend>` do `genai` (D123). Os argumentos das
ferramentas são escritos por um modelo que lê texto de terceiros.

**Decisão.**

- **Nenhuma crate nova, e o núcleo sem feature.** O laço só precisa do que já
  compila sempre, como o `genai`. Uma feature `agents` ou `genai` não ligaria crate
  nenhuma. `db` abre `DbFactStore` e `DbAgentRunSink`; `cache`, o `RedisFactStore`;
  `api` + `sse`, o router. Nada pede `http`: nenhuma ferramenta pronta faz uma
  requisição.
- **Ferramenta tipada = struct com `Schema` + handler async.** `typed_tool(nome,
  descrição, |args: T, ctx| async …)` substitui o `@tool` e o `typed_tool` do Python.
  O JSON Schema sai do mesmo derive que valida. O texto de argumento inválido é o do
  Python, item por item.
- **Erro de ferramenta.** `ToolError` guarda o nome do tipo e a causa, e o `?`
  converte qualquer `Error`. O modelo lê o texto de um `AgentToolError`; de qualquer
  outro, só o tipo (`tool failed: DbErr`). Ferramenta desconhecida, JSON inválido e
  argumento recusado saem com o texto exato do Python, inclusive a posição que o
  `json` do CPython aponta: por isso o leitor de JSON é próprio
  (`agents/json_text.rs`), com limite de 128 níveis.
- **Interrupção, sem aprovação.** O Python não tem passo de aprovação humana e o
  porte não inventa um. O que para uma execução: o `AgentBudget`, um
  `ToolResult::into_final()`, a moderação e largar o `AgentStream`.
- **`AgentContext` é um handle clonável.** Artefatos, estado, skills abertas e
  resposta ficam atrás de `Arc`; os campos simples são cópia, um conjunto por
  execução. O filho de uma delegação divide o estado, o dono e o prazo.
- **Eventos.** `AgentStream::next` dá `AgentEvent::Step` e, por último,
  `AgentEvent::Finished` com o `AgentRun`.
- **`Send + Sync`**: `Agent` (clone barato), `AgentTool`, `AgentContext`, `AgentRun`,
  todo trait de backend, de store e de sink, e todo handler. Um teste fixa.
- **Tabelas pelo `#[model]`**: kinds `agent_fact` e `agent_run`, com `BaseFactModel` e
  `BaseAgentRunModel` como marcadores. O `model.rs` dos macros virou `model/mod.rs` e
  `model/tables.rs`, e a lista de kinds dos erros sai da tabela de palavras.
- **`fact_tools` recebe o `subject` por posição.** Quem chama escreve `Some(id)` ou
  `None`; esquecer não compila.
- **Moderação em `genai/moderation.rs`**: `ModerationBackend`, `ModerationResult` e
  `RuleModerator`. O classificador local fica fora (D9). A lista de bloqueio é um
  conjunto de termos normalizados, não uma regex: a alternância com *lookaround* do
  `fancy-regex` estourava o limite de *backtracking* com 5 mil termos e uma mensagem
  de 2 mil caracteres, e como falha bloqueia, barrava qualquer texto. `new` devolve
  `Result`: acima de 16 MiB de termos é `GenAiError::Invalid`, sem mostrar nenhum.
- **Busca em listas.** `name_search_tool` recebe um `NameIndex` (`Fuzzy`, `Semantic`
  ou `Hybrid`), com `From` dos três índices. `municipality_search_tool` pede `geo` e
  roda fora do executor. Contrato em `agents_search_contract.rs`.
- **RAG nos agentes.** `WebSearch` implementa `SupportsWebRetrieve` (só os trechos do
  buscador) e `PgChatMemory` implementa `SupportsMemorySearch`; o usuário é
  argumento obrigatório e vai no `WHERE`.
- **Imagem, fala, visão e web** entram como traits em `genai/media.rs`, com bytes,
  nunca caminho.
- **Contrato** em `agents_contract.rs` e `agents_storage_contract.rs`, as tabelas em
  SQLite e PostgreSQL. O que o Python não faz está em `agents_limits.rs` e
  `agents_memory.rs`.
- **Fora:** `metrics` (`GenAIMetrics` não foi portado; o sink tem a duração).

**Divergências conscientes.**

- Defeitos do Python v1.0.0, todos reproduzidos, que não vieram:
  1. `BaseAgentRunModel` não tem `owner` nem `run_id`: a linha não diz de quem é a
     execução. A tabela ganhou as duas colunas, `NULL` aceito, para o Python seguir
     gravando nela.
  2. Do que o modelo escreve, a moderação só confere a resposta de uma execução
     completa. O texto de uma execução cortada por orçamento sai sem conferência. O
     passo vai para o stream antes de ser conferido e o texto barrado continua em
     `steps`. A chamada ao moderador ignora o orçamento (3 s com limite de 0,5 s).
     Aqui o objetivo e cada texto passam antes de aparecer, dentro do prazo, e falha
     bloqueia.
  3. O erro do backend sai cru em `output`, no trace e por HTTP, com a chave que
     estiver na URL. Aqui só o tipo; `expose_tool_errors` mostra o texto mascarado.
  4. Argumento de ferramenta ou resposta com JSON muito aninhado derruba o `run`
     com `RecursionError`. Aqui é um erro que o modelo lê.
  5. Uma `run_until` perde o dono e a profundidade da segunda volta em diante: a
     execução fica sem dono e o limite de delegação recomeça. `refine` não aceita
     dono. Aqui as duas recebem o contexto e o mantêm.
  6. Um `AgentContext` usado de novo guarda o prazo da primeira execução, e a segunda
     já começa em `timeout`.
  7. Dois fatos com a mesma chave (o `UNIQUE` é só recomendado na doc) fazem `get` e
     `put` levantarem `MultipleResultsFound` para sempre. Aqui a leitura é do mais
     novo, a escrita e o `forget` atingem todas as cópias, e `fact_indexes` cria o
     `UNIQUE`.
  8. O endpoint de artefato serve `text/html` inline, na origem da API, sem
     `nosniff`. Aqui vai `nosniff`, e um tipo ativo é download com
     `Content-Security-Policy: sandbox`.
  9. `facts_prompt` e `recall_prompt` põem quebra de linha de um valor guardado no
     system prompt. Aqui cada item ocupa uma linha.
  10. O modelo escolhe `../../etc/cron.d/x` como nome de artefato e `top_k` de um
      bilhão. Aqui o nome é um nome simples de arquivo e a busca vai até 50.
  11. `_mask_secrets` não mascara a senha de `redis://:senha@host`.
  12. `skill_from_markdown` corta no primeiro `---` em qualquer lugar: uma descrição
      `x --- y` perde o final, que vai para as instruções. Aqui o `---` é uma linha.
- **Um NUL não tira a execução da auditoria.** O PostgreSQL recusa `\0` em texto e em
  `jsonb`; basta um no objetivo ou no argumento de uma ferramenta para a linha não ser
  gravada. O sink grava `U+FFFD` no lugar.
- **Fato sem dono pode ter cópias**, e duas escritas que as travam em ordens
  diferentes dão deadlock no PostgreSQL. O `DbFactStore` trava as cópias na ordem do
  `id` e escreve só nelas; uma transação que o banco ainda assim desfizer é refeita.
- **Tamanhos que o Python não limita:** saída de ferramenta (100 mil caracteres),
  artefatos de uma execução (64 MiB), arquivo lido por `PathRoot` (64 MiB), chave de
  fato (255) e valor de fato (4000). Os limites de saída, de artefatos e de valor de
  fato são opções.
- **Buscas em listas:** o texto vai até 2000 caracteres e o `limit` do modelo até 50;
  o Python não limita nenhum dos dois, e o custo da busca de municípios cresce com
  cada palavra. Uma quebra de linha no nome ou no valor vira espaço.
- **`PathRoot` lê os bytes** depois de resolver o caminho. O Python devolve o caminho,
  que o backend abre mais tarde.
- `max_steps`, `max_tool_calls`, `max_rounds` e `max_runs` são `NonZeroUsize`; os
  `ValueError` do Python não compilam.
- Argumento inteiro malformado de uma ferramenta pronta diz `'top_k' must be an
  integer` em vez de `tool failed: ValueError`.
- `loop.py` é o módulo privado `repeat.rs`: `loop` é palavra reservada.
- `SupportsMemorySearch::search` devolve o texto das mensagens, que é tudo o que
  `recall_prompt` lê.
- No router, `owner` e a fábrica do agente rodam antes de o corpo ser lido. No Python
  um JSON malformado responde `422` antes da autenticação.

**Mantido por paridade.** Os textos que o modelo lê, os prompts padrão, o orçamento
(12 passos, 120 s), a profundidade 3, as chaves e os valores do Redis, os nomes de
artefato repetidos (`chart-1.png`), os eventos SSE com JSON em ASCII e os `404` do
router. Sem `owner`, o router mostra toda execução guardada a quem o alcança: está na
doc das duas línguas. Artefatos não vão para a tabela, só o nome.

**Consequências.** `agent_runs` criada pelo Python precisa de
`ALTER TABLE agent_runs ADD COLUMN run_id VARCHAR(64)` e
`ADD COLUMN owner VARCHAR(255)` antes de o Rust gravar nela. O `mcp` monta as
ferramentas dele sobre `AgentTool` e `genai::Tool`.

## D129 — `genai`: uso, métricas e fakes (2026-12-22)

**Contexto.** O `genai` do Python mede o consumo de dois jeitos: `usage.py`
grava uma linha por chamada, para a fatura e a tela do administrador;
`metrics.py` publica contadores no Prometheus, para a operação. Os fakes de
texto, saída estruturada e busca web dependiam dos traits da D123 e da D124.

**Decisão.**

- **Tabela por `#[model(..., ai_usage)]`**, com o trait `BaseAiUsageModel` e um
  acessor por coluna que as somas usam, como o `wallet_entry`.
  `make_ai_usage_model` não existe: o struct do serviço é a fábrica.
- **O alcance da leitura é um tipo.** No Python, `subject_id=None` quer dizer
  "todo mundo", e um id que se perdeu no caminho abre o relatório de um usuário
  para as linhas de todos. Aqui `UsageWindow` não tem `Default`: é
  `UsageWindow::subject(id)` ou `UsageWindow::everyone()`. Toda soma parte da
  mesma função, que aplica o filtro. `top_subjects` é a única que não recebe um
  dono, porque compara todos.
- **`since`** é `UsageSince::At` (instante) ou `UsageSince::Ago` (há quanto
  tempo), com `From` dos dois tipos do `chrono`.
- **A conta do custo é a do Python, na mesma ordem**, em `f64` e sem
  arredondar. A fatia de `by_service` usa o `round_to` que já existia
  (`round(x, 1)`).
- **Agregados em `i64`**, não em `u64`: uma linha de correção negativa gravada
  à mão é somada, como no Python.
- **`GenAiMetrics` recebe o `CollectorRegistry`**, como as outras métricas do
  crate; não há registro global. `status` é um enum. `track(model, op).run(...)`
  repete a forma do `GenAiSpan`: o `async with` do Python vira um futuro
  embrulhado, e um futuro descartado conta como `error`, como o cancelamento lá.
- **Uma métrica nunca derruba a chamada que ela mede**: a amostra que não pôde
  ser gravada vira log.
- **Fakes**: seguem a D125. A falha da fila é um `GenAiError`; num stream ela é
  o primeiro item, porque `stream()` não devolve `Result`.
- **`FakeStructuredBackend` guarda a resposta como JSON** e a lê pelo `Schema`
  na saída. O trait é genérico sem `'static`, então `Any` não serve, e o caminho
  é o mesmo da resposta de um modelo. O tipo pedido é conferido pelo nome do
  struct.
- **O `generate_structured` do fake é um método próprio**, com a assinatura do
  `OllamaGenerator::generate_structured`: não há trait para ele. `think` e
  `truncate` chegam nos `overrides`, como no gerador de verdade.

**Divergências conscientes.**

- **Quem recebe `metrics` grava toda chamada que não é stream.** Na v1.0.0 o
  `OpenAICompatGenerator` e o `OllamaEmbedder` aceitam `metrics=`, guardam e nunca
  usam (a fixture prova: `hosted_generator_records` e `embedder_records` são
  `false`), e o `OllamaGenerator` conta só `generate` e `chat`. Aqui contam também a
  chamada com ferramentas e a saída estruturada, como `op="chat"`, e o `embed`. Os
  nomes das operações são os do Python. Resposta que veio do cache e argumento
  recusado antes do envio não contam.
- **Preço `NaN` é recusado** com `AiUsageError::Invalid`. O Python só testa
  `< 0`, que é falso para `NaN`, e todo custo sairia `NaN`.
- **O dia é UTC também no PostgreSQL.** O Python promete "the UTC day", mas usa
  `date(created_at)` no fuso da sessão: num servidor em `America/Sao_Paulo`,
  uma chamada de `2026-01-11T00:00Z` cai no dia 10 (reproduzido na v1.0.0). Aqui
  o sqlx abre toda sessão em UTC, e há um teste num banco com outro fuso.
- `limit` de `top_subjects` é `NonZeroU64`: o `ValueError` de `limit < 1` não
  compila.
- Uma contagem que não cabe no `INTEGER` é recusada com `AiUsageError::Invalid`.
  O Python grava no SQLite e estoura no PostgreSQL.
- `queue` do `FakeStructuredBackend` recebe um struct por chamada.
- `flag(texto, category=…)` do `FakeModerationBackend` vira `flag` e `flag_as`.
- Ficam de fora `observe_inventory` e os medidores `*_models_loaded`,
  `*_models_known` e `*_gpu_vram_free_bytes`, que descrevem a inferência local
  removida pela D9.

**Mantido por paridade.** Chamada sem uso, ou com `total_tokens` zero, não grava
linha. A linha de duração tem `service` nulo e entra em `totals`, mas não nas
outras somas. Empate em `by_service` e `top_subjects` sai na ordem do banco. O
`chat` dos fakes guarda o prompt, mas não a conversa.

**Consequências.** `genai-hosted,prometheus` entra nas combinações do
`check_features.sh`. Contrato novo `genai_usage.json`
(`scripts/python_genai_usage_fixtures.py`); os fakes entram em
`testing_fakes.json` (`scripts/python_testing_fakes_genai_fixtures.py`). Página
nova `docs/genai-usage.md`.

## D130 — `mcp`: servidor e cliente sobre o `rmcp` (2026-12-22)

**Contexto.** O `tempest_fastapi_sdk.mcp` v1.0.0 é uma camada sobre o FastMCP: monta um
endpoint *streamable HTTP* num app, expõe as ferramentas do agente e rotas escolhidas, e
traz as ferramentas de outro servidor para um agente. Quem chama o endpoint é um modelo,
que lê texto de terceiros. Um servidor MCP remoto também é um terceiro.

**Decisão.**

- **Uma crate nova, `rmcp` 3.16.0** (SDK oficial, aprovada na D9), com cinco features:
  `client`, `server`, `transport-async-rw`, `transport-streamable-http-client-reqwest` e
  `transport-streamable-http-server`. Sem os macros dela: o schema sai do nosso
  `derive(Schema)`. Nenhum tipo público do SDK a menciona. A feature `mcp` liga `api`,
  `reqwest` e o processo do `tokio`.
- **Ferramentas compartilhadas.** `add_agent_tools` recebe `AgentTool`; uma `genai::Tool`
  entra por `AgentTool::from_tool`. O `McpToolset` devolve `AgentTool`.
- **`McpAccess` no lugar de `principal=`, `dependencies=` e
  `allow_unauthenticated=`.** O Python recusa em tempo de execução um endpoint sem nenhum
  dos três; aqui o argumento é obrigatório. Os guardas rodam antes do resolvedor, e
  `None` é `401`, menos em `optional_principal`. `mcp_principal::<T>()` devolve
  `Result<Arc<T>, _>`.
- **`add_axum_routes(server, router, documento, opções)` no lugar de
  `add_fastapi_routes`.** O axum não conhece as próprias rotas, então a seleção lê o
  documento OpenAPI 3.1. A chamada roda no `Router`, dentro do processo. As referências do
  schema são embutidas, como o FastMCP faz; só as recursivas mantêm `$defs`.
- **Credencial só de quem chamou.** `Authorization`, `Cookie` e o que estiver em
  `forward_headers` saem do request MCP. Um parâmetro com um desses nomes some do schema e
  é ignorado se o modelo o mandar.
- **Sem sessão.** Cada POST é independente, o padrão do Python (`stateless=True`). O
  `stateless=False`, com sessão presa ao dono, não foi portado.
- **`Host` e `Origin` conferidos.** Só loopback por padrão, e nenhum `Origin`: contra
  *DNS rebinding*. Um domínio entra em `allowed_hosts`.
- **Erros.** `AgentToolError` sai com o texto dele; o resto, só com o tipo. `panic` vira
  `tool failed: panic`. `McpToolsetError` é fechado e não leva URL, header nem corpo.
- **O log do `rmcp`.** Ele escreve em `ERROR` o erro do transporte, com a URL ou o corpo
  da resposta. O cliente HTTP daqui (`mcp/http.rs`) tira os dois antes. As mensagens
  inteiras só saem em `TRACE`. `tests/mcp_log.rs` fixa o que chega em `DEBUG`.
- **Subprocesso** com ambiente limpo (só `PATH`, `HOME` e afins, a lista do SDK Python do
  MCP), sem shell, e encerrado no `disconnect` ou no *drop*.
- **Redirecionamento** só `307`/`308` e na mesma origem: outro levaria o token junto.
- **Contrato** em `mcp_contract.rs` e `mcp_client_contract.rs`, gravado do servidor
  Python. O que ele não faz está em `mcp_limits.rs`.

**Divergências conscientes.**

- Defeitos do Python v1.0.0, reproduzidos, que não vieram:
  1. O `timeout` de `add_fastapi_routes` não tem efeito: o transporte ASGI do httpx o
     ignora, e uma rota de 0,6 s passa com limite de 0,2 s. Aqui vale, com
     `tool 'x' timed out after 0.2s`.
  2. Qualquer `Host` e qualquer `Origin` são aceitos.
  3. O nome de um arquivo vindo do servidor remoto não é tratado. Aqui `/`, `\`, `:` e
     caractere de controle viram `_`.
- **Limites novos:** corpo de 4 MiB (`413`) e resposta de rota de 16 MiB.
- **Recusado no registro:** corpo que não é JSON (formulário, upload) e OpenAPI 3.0.
- **Fica fora:** *resources*, *prompts*, *logging*, sessões e os metadados `_meta.fastmcp`
  e `x-fastmcp-*`. O `initialize` anuncia só `tools`.
- **Recusas do transporte** têm o texto do `rmcp`. O status muda em um caso: corpo sem
  `application/json` é `415`, e no Python `400`.
- `/` num argumento de caminho chega à rota do axum; o Starlette responde `404`.

**Mantido por paridade.** Os textos que o modelo lê, os nomes e títulos das ferramentas,
os limites de 30 s e 120 s, a segunda ferramenta de mesmo nome substitui a primeira (com
aviso no log) e toda rota que falha responde só `Error calling tool 'x'`, seja `401`,
`422` ou `500`. O status vai para o log.

**Consequências.** `mcp` sozinha soma 24 crates a `api` + `http`; com todas as features
são 11 novas no `Cargo.lock`. Subir a versão do `rmcp` pede rodar os quatro testes: textos
e status de recusa são dele.

## D131 — `genai`: pipeline de chat e router (2026-12-22)

**Contexto.** `genai/pipeline.py` junta moderação, memória, web, ferramentas e
resposta num turno de chat, e `_pipeline_router.py` o serve. `genai/router.py` serve
os backends puros. As duas superfícies gastam dinheiro por chamada e recebem texto
de quem chama.

**Decisão.**

- **O núcleo não tem feature**, como o resto do `genai`; os dois routers pedem `api`
  e `sse`. `web_search` é um campo que só existe com `http`.
- **A memória é um trait, `SupportsChatMemory`**, com `search` e `index` e os
  mesmos `MemorySearch` e `MemoryMessage` do `PgChatMemory`, que passam a existir sem
  `db`. O `SupportsMemorySearch` dos agentes só lê texto e não serve aqui.
- **O turno é um struct, `AiChatRequest`.** `chat_id` e `content` são dois textos,
  e trocá-los de lugar gravaria a mensagem como id. O corpo HTTP é outro tipo,
  `AiChatRequestSchema`, sem usuário: `into_request` recebe o dono.
- **`current_user_id` roda sobre os `Parts`**, antes de o corpo ser lido.
  `Ok(None)` é o visitante, que não tem memória. Memória sem `current_user_id` é
  `GenAiError::Invalid`, com o texto do Python.
- **O stream é um produtor que anda no passo do leitor.** `produce` faz o papel do
  `yield`: nada roda à frente, e descartar o stream descarta a chamada ao modelo. O
  turno abandonado não vai para a memória, como o gerador cancelado do Python.
- **Falha no meio do stream corta a conexão**, sem `done`, depois de registrada.
- **`AiChatToolError` mostra a ferramenta e o tipo da falha**, nunca o texto dela.
- **Os tetos são `NonZeroUsize`** e só os das rotas que existem: os de imagem, áudio,
  voz e upload ficam de fora com elas.

**Divergências conscientes.**

- **O turno `tool` leva o `tool_call_id`.** O pipeline do Python v1.0.0 não manda, e a
  API da OpenAI exige. O fixture guarda as conversas como o Python as escreve, e o teste
  acrescenta o id antes de comparar. Sem id na chamada (Ollama), nada muda.
- **Uma busca na web por turno.** O Python chama `retrieve` e depois `search`, com a
  mesma pergunta: paga duas buscas, e o contexto pode não bater com `sources`.
- Conteúdo nulo num turno com ferramentas é texto vazio. No Python vira a palavra
  `None`, no histórico e na resposta. Nenhum backend do SDK devolve nulo; um seu pode.
- O pedaço proibido derruba a chamada ao modelo antes de a mensagem de bloqueio sair, e
  não depois.
- Cliente que cai no meio do `/chat` cancela o turno; o Python termina e grava.
- Ferramenta que falha é sempre `500`. No Python uma `AppException` dela vira a
  resposta.
- O corpo segue o `DefaultBodyLimit` do axum (2 MB), que o Python não tem.

**Mantido por paridade.** Backend com ferramentas e sem stream delas roda o laço e
descarta o texto final, para gerar de novo em pedaços: uma chamada a mais. Se as
iterações acabam no `respond`, a resposta é o último texto do modelo, mesmo que ele
seja uma chamada em JSON. No `/chat` do `make_genai_router`, quem chama escreve
qualquer papel, `system` inclusive. O pipeline não grava uso: o Python também não, e
os traits de chat não devolvem `TokenUsage`. As métricas do backend contam cada
chamada uma vez.

**Consequências.** Contrato `genai_pipeline.json`
(`scripts/python_genai_pipeline_fixtures.py`): 24 pipelines e 23 pedidos ao router,
com o corpo das respostas, o que o modelo recebeu e o que a memória leu e gravou.
`genai_pipeline_safety.rs` cobre dono, autenticação antes do corpo, cliente que cai,
moderador fora do ar e segredo em erro. Página nova `docs/genai-chat.md`. Fora:
imagem, áudio, transcrição, voz e o inventário local (D9).

## D132 — `genai`: fala por HTTP (2026-12-22)

**Contexto.** `genai/openai_compat_speech.py` e `genai/ollama_speech.py` transcrevem e
sintetizam num servidor. O resto da fala do Python (`genai/audio/`) roda o modelo no
processo e está fora pela D9. A transcrição e a síntese custam dinheiro por chamada, e o
áudio é dado pessoal.

**Decisão.**

- **Sem feature nova.** `OpenAiCompatSpeech` fica em `genai-hosted` e `OllamaSpeech`, em
  `genai::ollama`. `genai-ollama` passa a ligar `futures-util`, que já era dependência,
  para o corpo do `speech_response`.
- **De `genai/audio/` vem só o que os dois usam**: os schemas de transcrição (agora com
  `Serialize`), `LanguageEnum`, `PCMAligner` (`PcmAligner`) e o protocolo
  `StreamingSpeechSynthesizer`. `whisper_language` é um método do `LanguageEnum`: o campo
  `language` é texto, e um código qualquer vai como está. Os presets de modelo local
  ficam fora.
- **`GenAiError::Refused` leva um `AppError`.** É a `ValidationException` e a
  `FileTooLargeException` do Python: vira a própria resposta, `422` ou `413`, sem log de
  erro. O resto continua `500`.
- **O áudio é `Bytes`.** O Python aceita caminho; aqui quem chama lê o arquivo e diz o
  nome em `TranscribeOptions::filename`, que ficou no trait porque o caminho faz parte do
  protocolo do Python. Só a última parte de um caminho é enviada, e aspas e quebras de
  linha são escapadas como no `httpx`. O `out_path` também sai.
- **`voice` e `speaker` são um campo só**, então a recusa por divergência não existe.
- **Leitura que estourou o tempo não é refeita**, como nos geradores.
- **`make_genai_router` ganha `/tts` e `/transcribe`**, sobre `Arc<dyn SpeechSynthesizer>`
  e `Arc<dyn SpeechTranscriber>`. `/tts` vem sempre com o router. `/transcribe` só existe
  com `storage`, que já traz o `multipart` do axum: nenhuma feature cresceu, e
  `api,sse,storage` entrou em `COMBINATIONS`.
- **O teto do upload vale durante a leitura.** O campo `file` é contado pedaço a pedaço:
  passou de `GenAiRequestLimits::max_upload_bytes`, a rota para de ler e responde `413
  UPLOAD_TOO_LARGE` sem chamar o backend. O `prompt` para do mesmo jeito, com `422`. O
  corpo inteiro tem o próprio teto (áudio, `prompt` e 64 KiB de folga) no lugar dos 2 MB
  do axum, então um campo desconhecido também não cresce sem limite. É esse segundo teto que vale
  para o que já chegou: o leitor do axum consome tudo o que está pronto antes de entregar
  um pedaço.
- **Tamanho declarado no WAV não é confiável.** `fix_streamed_wav_sizes` troca só o
  marcador `0xFFFFFFFF`, e um tamanho que passa do fim encerra a leitura.

**Divergências conscientes.**

- **`max_upload_bytes`** (25 MiB, o limite da OpenAI) recusa com `413` antes de enviar,
  inclusive o clipe de clonagem. O Python envia qualquer tamanho.
- **Corpo que não é o JSON documentado não entra no erro.** A mensagem é `HTTP 400`; o
  Python copia até 500 caracteres do corpo, ou 200 de uma transcrição malformada. A chave
  é mascarada na mensagem e no `server_code`.
- **Stream que termina no meio de uma amostra é erro.** O Python guarda o byte e termina
  como se estivesse completo.
- **Status que não é `2xx` é erro no Ollama.** O Python só olha `4xx` e `5xx`: devolve o
  corpo de um `302` como áudio.
- **`error` num `200` do Ollama é erro.** O Python devolve uma transcrição vazia.
- **`/transcribe` não lê o corpo todo antes de recusar.** O Python recebe o formulário
  inteiro, em disco, e só então mede. Quando `file` e `prompt` passam juntos, aqui vale o
  que chega primeiro; no Python, sempre o `prompt`. Um campo sem uso que estoura o corpo é
  `413`, e um corpo cortado no meio é `400`.
- `/transcribe` manda o nome do arquivo ao backend; o Python sempre manda `audio`.
- `/transcribe` com corpo urlencoded responde `422` com `file` como `missing`. O Python
  lê o formulário e responde `422` com `value_error`. O caso está fora da fixture.
- O `model` em `details` é o da chamada. O Python põe o de transcrição também na síntese.
- O stream não abre span: o do Ollama não abre no Python, e o da OpenAI só fecharia
  quando quem lê terminasse.
- Número que não é número na resposta vale `0`; o Python levanta `ValueError`.

**Mantido por paridade.** `stream_speech` repassa os pedaços do daemon sem alinhar, e o
WAV em stream mantém o marcador no cabeçalho. Áudio vazio é erro no `synthesize` da OpenAI
e não no do Ollama.

**Fora.** `audio/router.py` (`make_voice_router`): `/transcribe` pede um
`ConversationTranscriber`, que separa falantes, e as rotas de perfil pedem impressão de voz.
Nenhum dos dois existe sem modelo local (D9). As rotas de
imagem, áudio e inventário do `make_genai_router` continuam fora.

**Consequências.** Contrato `genai_speech.json`
(`scripts/python_genai_speech_fixtures.py`): 59 chamadas com a requisição inteira, 4
respostas de `speech_response`, 14 cabeçalhos de WAV e 30 pedidos às duas rotas. `genai_speech_transport.rs` cobre
conexão cortada, stream largado, tempo estourado, tamanho, nome de arquivo e segredo em
erro. `genai_speech_router.rs` prova, com um corpo sem fim, que a leitura para no teto.
`UploadTooLargeException` entrou em `exceptions`. Página nova `docs/genai-speech.md`.

## D133 — Rust mínimo 1.94, o que as dependências pedem (2026-12-22)

**Contexto.** O workspace declarava `rust-version = "1.88"`, mas o `uuid` 1.29 pede 1.89 e
o `sqlx` 0.9 e o `sea-orm` 2.0 pedem 1.94. Com 1.88 nada compilava, nem a base, e a 0.1.0
saiu assim.

**Decisão.** `rust-version = "1.94"` para as duas crates. O número acompanha a maior
exigência entre as dependências, com todas as features ligadas.

**Consequências.** Quem usa um Rust mais antigo recebe do cargo a versão que falta. A
conferência é por metadado do cargo: o gate roda no `stable`, não na 1.94. As menções a
1.88 em decisões anteriores valem para a data delas.

## D134 — `integrations.payment.openpix` e o gerador de clientes (2026-12-22)

**Contexto.** O Python gera `schemas.py` e `client.py` da OpenPix e do Mercado Pago a partir do
OpenAPI, com correções aplicadas sobre o documento. São quase mil tipos e 257 operações nos dois
provedores: digitar à mão não é revisável. O módulo da OpenPix traz ainda ambiente, eventos,
dinheiro e webhook, escritos à mão.

**Decisão.**

- **O Rust é gerado do Python v1.0.0**, não do documento: as correções do Python fazem parte do
  contrato. `scripts/generate_payment_clients.py` lê os modelos pelo Pydantic e os métodos pela
  árvore sintática, e para diante de qualquer construção que não conhece. As saídas entram no
  `GENERATED` do `check_fixtures.py`.
- **Uma feature por provedor**: `openpix = ["http", ...]`. Na base, todo usuário de `http`
  compilaria os tipos dos dois. O extrator do webhook pede também `api`.
- **Tipos por macro** (`wire_model!`, `wire_union!`, `wire_enum!`, em `integrations/wire`, que
  nasceu no zap): leitura com as regras do Pydantic, campo não definido fora do corpo enviado,
  `null` definido enviado como `null`, campo desconhecido guardado em `extra` quando o Python o
  guarda. Tipo enviado tem `new` com os obrigatórios e um método por campo, para que um campo
  novo não quebre quem usa.
- **Enum fechado como no Python**: valor desconhecido falha, exceto em `Charge.status` e
  `Payment.status`, que o Python tipa `E | str` e aqui são `OpenEnum<E>`.
- **`PaymentClientError`** separa o que não foi enviado (`InvalidPathSegment`, `InvalidBody`), o
  que foi respondido (`Status`) e o que ficou em aberto (`Http`, `UnexpectedBody`). Em
  `PaymentError`, só os dois primeiros viram `Invalid`; `Http` e `UnexpectedBody` viram
  `Failed`, com o erro como origem, porque a chamada pode ter sido aplicada. É a mesma divisão
  da carteira, que só devolve o débito em `PayoutError::Rejected`.
- **Envio único.** Um `POST`, `PUT` ou `PATCH` só é repetido quando o provedor documenta que
  reconhece a repetição, quando define um estado, ou quando só lê. O resto sai uma vez, mova
  dinheiro ou não, qualquer que seja a `RetryPolicy`; o circuit breaker conta a falha como
  sempre. As tabelas, com o motivo de cada operação, ficam em
  `scripts/payment_codegen/writes.py`, e o gerador para se uma escrita não estiver em exatamente
  uma delas. Na OpenPix são 27 operações de envio único, 5 que dependem de chave
  (`return_existing=true` ou o `correlationId`/`correlationID` preenchido) e 23 repetíveis.
  `create_payment`, `refund_charge` e `create_refund` ficam no envio único mesmo com
  `correlationID`: a receita do Python registra que ninguém mediu nem documentou a recusa de um
  valor repetido.
- **Segredo e dado pessoal**: o `Debug` esconde AppID, `client_secret`, certificado, senha, nome,
  documento, contato, endereço, conta, chave Pix, código de pagamento, link que abre sem login e
  texto livre. O dos `...Params` mostra só o nome dos argumentos usados. Texto de erro não traz
  corpo, URL nem valor recusado; dois textos do Pydantic que citam caracteres da entrada (UUID e
  e-mail) são cortados. Em `PaymentError::Status`, a `url` continua completa, como na D122.
- **`RsaWebhookSignatureVerifier`** entra em `webhooks`, com o crate `rsa` que já existia. A
  RUSTSEC-2023-0071 é sobre operações com a chave privada; aqui só entra a pública.
- **`OpenPixEnvironmentEnum`** é um tipo só, usado pelo cliente e pelo `OpenPixSettings`.

**Bugs do Python v1.0.0.**

- Doze rotas começam com `//` (na OpenPix, `get_receipt`; no Mercado Pago, onze). O `httpx`
  descarta o primeiro segmento, e o pedido sai sem `/api` ou `/v1`. Aqui a rota sai inteira; a
  fixture guarda o alvo errado em `python_target`.
- Toda chamada é repetida até três vezes depois de timeout, conexão cortada ou `503`, inclusive
  `create_payment` e `refund_charge`. Aqui, ver "Envio único".
- `event` igual a `null` vira o texto `"None"`. Aqui vira `""`, como na D122.
- `to_cents(True)` responde `1`. Aqui booleano é recusado.

**Divergências conscientes.**

- Envio único, acima. Inclui criação que não move dinheiro (`create_customer`, `create_webhook`):
  a repetição duplicaria o registro ou esconderia o primeiro resultado atrás de uma recusa.
- O verificador lê a chave ao ser criado: chave vazia, truncada, privada ou de outro algoritmo é
  erro ali. O Python responde `401` a toda entrega.
- Conexão cortada não é repetida, por decisão anterior do `HttpClient`; o Python repete.
- `upload_file` recebe `FilePart`: o Python tipa `bytes`, que sai como `upload` e
  `application/octet-stream`. `pcks12` é `String`: é texto base64, e `bytes` fora do UTF-8 estoura
  no Python.
- Data e hora são `DateTime<Utc>`. Valor acima de `i64` é `OutOfRange`.
- O corpo é validado ao enviar, não ao construir. A mensagem de `decode_public_key` não traz o
  detalhe do `binascii`.
- Na localização de um erro dentro de união, o enum aparece como `enum`; o Pydantic escreve o nome
  do validador Python.

**Mantido por paridade.** O base64 da assinatura é lido sem rigor: espaço, quebra de linha, símbolo
fora do alfabeto e último símbolo não canônico passam. Isso só reescreve a mesma assinatura, mas o
texto do cabeçalho não serve como chave de deduplicação. Com cabeçalho repetido, vale o primeiro.
Chaves de `dict[str, Any]` são aparadas como o Pydantic apara (`trim`), que **não** remove
`\x1c`–`\x1f`; duas chaves que ficam iguais guardam a primeira posição e o último valor.

**Limite conhecido.** O `serde_json` recusa um surrogate solto (`"\ud83d"`), que o Python aceita.
No webhook e nas respostas da OpenPix, `python::loads` (D136) lê o corpo de novo com `U+FFFD` no
lugar de cada metade sem par; `body` mantém os bytes. O Python guarda o surrogate. O resto da
crate ainda recusa esse JSON.

**Consequências.** `openpix_client.json` (`scripts/python_payment_client_fixtures.py`): as 125
operações em 282 chamadas (só obrigatórios, tudo, cada forma de união e `null` em cada campo que
aceita), comparadas byte a byte, e 686 tipos lidos e escritos, inclusive os erros. As mesmas 282
chamadas são refeitas contra um servidor que só responde `503`, contando os envios. `openpix.json`
(`scripts/python_openpix_fixtures.py`): o resto. Entram no `check_features.sh` `openpix,api` e
`openpix,settings`. Os adapters ficam para a D136.

## D135 — `integrations.payment.mercado_pago` (2026-12-22)

**Contexto.** No Python o módulo tem uma metade gerada do OpenAPI e uma escrita
à mão: dinheiro, tópicos, host e a assinatura do webhook, que a especificação
não descreve. A assinatura não cobre o corpo: cobre `data.id`, `x-request-id` e
`ts`.

**Decisão.**

- **Feature própria, `mercado-pago = ["http"]`**, sem extra equivalente no
  Python: os tipos gerados não podem pesar em quem só usa `http`. O extrator
  pede também `api`.
- **Verificador próprio, não o `t=,v1=` compartilhado** (D122): aqui se assina
  um manifesto e não o corpo, há várias versões de hash e o `ts` vem em segundos
  ou milissegundos. O HMAC e a comparação em tempo constante são os do crate.
- **`SignedIds { data_id, request_id }`** no lugar de dois `&str`: trocados,
  eles só apareceriam como assinatura que nunca confere.
- **`tolerance_seconds: Option<f64>`**: só `None` desliga a janela. `0.0` é a
  janela mais apertada, como no Python; na Stripe, `0` desliga.
- **`make_mercado_pago_webhook_dependency`** é `MercadoPagoWebhookVerification`
  mais o extrator (D15). Segredo vazio não falha na montagem: recusa toda
  entrega, como no Python.
- **A assinatura é conferida antes de ler o corpo**, como no Python.
- **`to_cents` aceita float** por `MercadoPagoAmount`, ao contrário de
  `to_minor_units`: a API declara dinheiro como `number`. As mensagens de erro
  são as do Python.

**Bugs do Python v1.0.0, corrigidos aqui e gravados na fixture (`differs`).**

- O manifesto é ambíguo. Com uma entrega capturada, sem o segredo e dentro da
  janela, `data.id=<id>;request-id:<rid>` sem o cabeçalho `x-request-id` dá o
  mesmo manifesto, e a rota recebe um `data_id` que ninguém assinou. O mesmo com
  `K` (U+212A), que em minúscula é `k`. O alcance é pequeno: o id não existe na
  API, mas fura uma deduplicação por `data_id`. Aqui, `data.id` com `;` ou fora
  do ASCII é recusado.
- Segredo só com espaços verifica. Aqui é recusado como o vazio.
- `ts` `²` dá `ValueError` e `ts` com centenas de dígitos dá `OverflowError`
  (ou `ValueError`), um 500. Só acontece com assinatura válida. Aqui é recusa.
- `to_cents` arredonda depois do 28º dígito significativo.

**Divergências conscientes.** Corpo que só o `json.loads` lê (BOM, UTF-16, mais
de 128 níveis) chega com `payload` vazio e o tópico da query. `to_cents` não
aceita `1_000` nem valor acima de `i64`. `sign_manifest` com segredo em branco é
erro. `ts` e versão só aceitam dígito ASCII. `Debug` não mostra segredo, hash,
payload nem corpo.

**Cliente gerado.**

- **`Debug` esconde dado de cartão e dado pessoal, não só token**: 201 campos
  de `schemas/`, contra só credenciais na primeira versão da entrada
  `mercado_pago` de `providers.py`. Entram número, validade, primeiros e
  últimos dígitos, portador, conta bancária, documento, nome, email, telefone,
  endereço, IP, links que abrem sem login, o digest do webhook e todo objeto sem
  schema (`metadata`, `payouts`, `documentation`). Ficam visíveis os endereços
  de loja, `description`, `external_reference` e o QR Code do Pix.
- **Os `...Params` também vazavam** (`email`, `payer_email`, `bin`). O `Debug`
  que lista só o nome dos argumentos está na base comum (D134).
- **`DEFAULT_BASE_URL` vem do gerador**; `environment.rs` saiu.
- **O que pode ser aplicado duas vezes sai uma vez** (divergência consciente;
  mecanismo da D134). As 60 escritas foram revistas uma a uma em
  `scripts/payment_codegen/writes.py`: 34 saem uma vez, 8 se repetem com a
  mesma `X-Idempotency-Key` (`create_advanced_payment` e as de `orders`) e 18
  mudam estado ou só leem. O Python repete todas até três vezes, inclusive
  `create_payout` depois de um timeout.
  - `update_subscription` saiu das repetíveis: o corpo aceita `card_token_id`,
    que vale uma vez.
  - `create_point_payment_intent` documenta `X-Idempotency-Key`, mas o cliente
    Python não o expõe: uma vez.
  - A repetição com a mesma chave só foi medida no `create_order`; nas outras
    sete, vale o cabeçalho exigido pela especificação.
  - `check_repetitions` fixa a lista das 34 e o número de envios de cada
    chamada gravada.
- **Bug do Python: onze rotas com `//`**, em que o `httpx` perde o primeiro
  segmento. Entre elas, `create_disbursement_refund` e
  `cancel_payout_transaction`. Aqui sai a rota documentada; o contrato fixa a
  lista.

**CLI.** `simulate-webhook` completo, inclusive `--fake-api` e `--transition`,
que só precisam de um servidor com as rotas `/_fake`. A montagem da entrega
(`build_mercado_pago_delivery`) é privada em `cli/mercado_pago.rs`: a fatia 3 a
move para `testing::fakes`. Como no Python, não há `--secret`, e o segredo não
aparece em mensagem nenhuma. Divergências: segredo só com espaços é erro de uso;
o id e a transição vão escapados na rota de controle; `fake-api` fora do ar é
`error: could not reach ...` com saída `1`, e não um traceback.

**Conexão derrubada sem resposta** (`Transport`): o `HttpClient` do Rust não
repete, o Python repete. Fica assim por decisão; a `docs/http-client.md`, que
dizia que nenhum dos dois repete, foi corrigida.

**Consequências.** Contratos `mercado_pago_client.json` (269 chamadas, 305
tipos), `mercado_pago_retry.json` e `cli_mercado_pago.json`, além de
`mercado_pago.json`
(`scripts/python_mercado_pago_fixtures.py`). O gravador entrega por
`httpx.ASGITransport`: o `TestClient` recodifica cabeçalho não ASCII em UTF-8 e
esconderia o caso. O mixin `MercadoPagoSettings` já batia com o Python e não
mudou; um teste fixa que os dois `DEFAULT_BASE_URL` são iguais.

## D136 — `integrations.payment.adapters.openpix` e os fakes de pagamento (2026-12-22)

**Contexto.** O contrato canônico (D121) e o cliente da OpenPix (D134) existiam sem ligação. O
adapter decide o que é pago, estornado e recusado: um erro aqui libera pedido sem dinheiro ou
paga um saque duas vezes. Os fakes substituem o adapter nos testes de quem usa o SDK.

**Decisão.**

- **Estado desconhecido é `Unknown`**, com a palavra da OpenPix em `provider_status`. Nunca
  vira pago nem pendente.
- **`2xx` sem `charge`, ou com valor ilegível, na criação é `Failed`**: a cobrança pode existir.
  A criação manda `return_existing=true`, então repetir a mesma referência é seguro.
- **`PayoutError::Rejected` só com prova de que não pagou**, porque é ele que devolve o saldo:
  `DENIED`, `FAILED` e os status `400` a `406`, `411`, `413` a `415`, `422` e `431`. Se a mensagem
  fala de `correlationID`, repetição ou "já", o resultado é `Failed`. Os casos olhados um a um:
  - `408`: o pedido foi cortado, talvez depois de encaminhado → `Failed`;
  - `409`: conflito de estado, que pode ser o próprio pagamento → `Failed`;
  - `425`: recusado como possível repetição de algo já enviado → `Failed`;
  - `429`: não documentado nessa rota, e não diz que nada foi feito → `Failed`;
  - outros `4xx` e `5xx` → `Failed`.
- **Estorno**: a lista é lida antes do envio e de novo quando ele falha. A garantia vem da lista,
  porque a OpenPix não documenta o que faz com `correlationID` repetido. Duas chamadas
  simultâneas com a mesma referência podem estornar duas vezes: está no rustdoc e no guia.
- **Fakes sem feature própria**: dependem só do contrato, que compila sempre. O módulo
  `testing::fakes` deixa de ser condicional.
- **Suíte de conformidade única** (`tests/pix_conformance/`): o trait `Stage` dá o provedor, a mão
  que move a cobrança, a contagem de estornos e a resposta perdida. Roda sobre o fake e sobre o
  adapter contra um servidor em loopback.
- **`python::loads`**: quando o `serde_json` recusa o corpo, troca cada escape `\ud800` a `\udfff`
  sem par por `\ufffd` e lê de novo. Usado em `openpix::parse_event`, nas respostas do cliente
  (`Answer::json`) e na mensagem de recusa do saque.

**Bugs do Python v1.0.0.** Todos gravados em `deviations` das fixtures.

- Todo `4xx` do pagamento vira recusa, inclusive `408`, `409`, `425`, `429` e "já existe": a
  carteira devolve o saldo de um saque que pode ter saído.
- A referência do estorno é enviada sem os espaços das pontas e comparada com eles: repetir
  `" r-1 "` estorna duas vezes. Aqui é comparada sem eles.
- Referência em branco é aceita. Aqui é `Invalid`, antes de qualquer pedido.
- `CHARGE_COMPLETED` com Pix menor que a cobrança chega como paga, com o valor cheio. Aqui evento
  e cobrança são `Unknown` (compara `pix.value` com `valueWithDiscount` ou `value`).
- Quando o envio do estorno falha e a segunda lista também, sobe o erro da lista. Um `400` ali
  parece recusa de um estorno que pode ter sido feito. Aqui sobe o primeiro erro.
- Estorno respondido `REJECTED` na hora é somado em `refunded_cents`, e some na repetição. Aqui
  não é somado.
- O `FakePixProvider` cancela cobrança paga.

**Divergências conscientes.**

- `FakePixProvider::cancel_pix_charge` recusa cobrança paga, estornada ou contestada.
- Id desconhecido no fake é `PaymentError::Status` 404, no lugar de `KeyError`.
- `OpenPixPayoutProvider::new` aceita qualquer `HttpClient`: o Python exige um sem repetição, e
  aqui `create_payment` já sai uma vez só (D134).
- `expires_at` e `paid_at` são sempre UTC. Booleano em `value` é recusado; o Python lê `True`
  como 1.
- Para lista ou objeto em `value`, o fim da mensagem de erro difere: o do Python é texto interno
  do `decimal`.

**Fica visível a quem usa.** Depois do estorno total o fake diz `Refunded` e a OpenPix continua
`Paid`; o cancelamento devolve a cobrança inteira no fake e só o id na OpenPix. O Python
é igual; está no rustdoc e no guia.

**Consequências.** `payment_adapters_openpix.json`
(`scripts/python_payment_adapters_openpix_fixtures.py`) compara resultado e pedidos enviados;
`payment_fakes.json` (`scripts/python_payment_fakes_fixtures.py`) compara os três fakes passo a
passo. `testing,openpix` entra no `check_features.sh`. Não medido, porque a documentação não
diz: o que a OpenPix responde a um `correlationID` de pagamento repetido, a `429` no pagamento e
a estorno acima do saldo. O adapter não depende dessas respostas.

## D137 — `integrations.payment.adapters.mercado_pago` e o simulador (2026-12-22)

**Contexto.** O adapter traduz a API de Orders para o contrato (D121). O Python
também traz um simulador com rotas que marcam pedido como pago. Os dois erros
que custam dinheiro são ler dúvida como recusa e deixar a simulação chegar em
produção.

**Decisão.**

- **Só recusa certa é recusa.** Em estorno, captura e cobrança de cartão, são
  recusa `400` a `406`, `411`, `413` a `415`, `422`, `431` e o `409` com
  `idempotency_key_already_used` ou `cannot_refund_order`. O resto é `Failed`:
  `408`, `425`, `429`, `5xx`, `409` com outro código, `2xx` ilegível, conexão
  perdida e a releitura que falha depois da operação. `cannot_capture_order`
  fica em dúvida: só o simulador o responde, ninguém o viu na API.
- **O primeiro erro incerto não some.** Se a API diz "ainda não" e a repetição
  com a mesma chave é recusada, sobe o primeiro erro. E `cannot_refund_order`
  num Pix que acabou de ser lido como pago é `Failed`: algo mudou no meio, e
  pode ter sido a tentativa cuja resposta se perdeu no transporte.
- **Criação e cancelamento de Pix mantêm o `Status` como veio**: a chave da
  criação sai da referência, e cancelar duas vezes não move dinheiro.
- **Chaves de idempotência iguais às do Python**: os mesmos namespaces UUID5,
  comparados na fixture.
- **Estado desconhecido é `Unknown`.** Pix `processed` com `paid_amount` menor
  que `total_amount`, ou ilegível, também. No cartão o valor do pagador fica em
  `payer_total_cents`, porque parcelas o mudam.
- **Estorno em estado desconhecido conta como feito** em `get_refunded_cents`,
  como no Python: nenhum estorno falho foi visto no sandbox, e contar a menos
  faria estornar de novo.
- **A simulação só existe com `testing`**, mais estrito que o Python. Um build
  sem a feature não tem as rotas, o simulador nem o campo `simulate`.
- **E ainda passa pelo `ENV`.** `ensure_simulation_allowed` lê o
  `EnvironmentSettings` do serviço (`environment`) ou, sem ele nem `settings`,
  o processo e o `.env`. Ausente é produção. A variável `ENV` do processo, se
  existe, também precisa ser `development` ou `test`, escrita exatamente assim.
- **`mercado-pago = ["http", "settings"]`**, porque a trava e
  `mercado_pago_provider_for` leem os settings. Para quem não usa settings, o
  custo é compilar o módulo: a feature não traz crate nenhuma, e nada lê o
  ambiente se você monta o adapter com `MercadoPagoPixProvider::new`.
- **A montagem da entrega saiu de `cli/mercado_pago.rs`** (a D135 a deixou lá,
  privada) para um módulo comum, reexportado em `testing::fakes`. Ele compila
  também só com `cli`, então o `simulate-webhook` não passa a exigir `testing`.
- **`fake-api` pede `cli`, `mercado-pago`, `api` e `testing`.** O arquivo de
  estado é o do Python nos dois sentidos.
- **Entrega em processo vai para um `Router`** dado em
  `MercadoPagoWebhookTarget::App`: o axum não tem `request.app`. As rotas
  montadas por `make_mercado_pago_router` já entregam na rota ao lado.
- **Ações do painel**: o webhook é entregue com a transação do painel aberta.
  Num pool de uma conexão a rota do serviço espera por ela até o pool desistir.
  Está no rustdoc e no guia.

**Suíte de conformidade.** O adapter passa em `tests/pix_conformance/` sobre o
simulador. O trait `Stage` ganhou a constante `SAME_REQUEST_ONLY` (padrão
`false`), porque o Mercado Pago amarra a chave ao corpo inteiro: mesma
referência com outro valor é `409` na criação, e repetir um estorno parcial com
`None` é `RefundReferenceConflict`. As cobranças da suíte agora levam email de
pagador.

**Bugs do Python v1.0.0.** Gravados em `deviations` da fixture.

- Qualquer status num estorno acima do saldo vira
  `PixRefundExceedsBalanceException`, inclusive `408`, `429` e `5xx`.
- Falha ao reler depois de captura ou estorno feitos sobe como
  `HTTPStatusError`, igual a uma recusa.
- `refund_reference` com espaço nas pontas gera uma chave, e o `PixRefund`
  devolve a referência limpa, que gera outra: repetir com a referência guardada
  estorna duas vezes. Em branco também é aceita. Aqui ela é limpa antes, e em
  branco é recusada.
- Pix pago com menos do que o pedido chega como pago, com o valor cheio.
- Estorno de cartão de zero centavos é enviado.
- O id do pedido entra na URL sem escape.

**Divergências conscientes.**

- `refund_pix_charge` sem referência não existe: o trait a exige.
- Recusa `402` cujo corpo não é JSON é `Status`; o Python levanta o erro do
  parser.
- Referência `.` ou `..` na simulação remota é pedido desconhecido.
- `502` da rota de simulação e "simulador indisponível" trazem o texto do erro,
  sem `repr`. Falha ao gravar o estado do `fake-api` é `500`.
- Criação com chave em branco sai uma vez só.
- Validade sempre em UTC.
- `mercado_pago_simulation_actions` recusa na montagem uma coluna que não
  existe.
- `tags`, `docs_locale` e `include_in_schema` não foram portados.

**Consequências.** `payment_adapters_mercado_pago.json`
(`scripts/python_payment_adapters_mercado_pago_fixtures.py`) compara resultado,
pedidos enviados e chaves, a partir das respostas do sandbox.
`fake_mercado_pago.json` (`scripts/python_fake_mercado_pago_fixtures.py`)
compara a API simulada, o arquivo de estado, as rotas, a simulação remota, as
mensagens do painel e a CLI. `mercado_pago_simulation_guard.rs` tenta montar a
simulação por seis caminhos, em processos filhos com `ENV` e `.env` trocados.
A rota de saque tem teste só no Rust (`mercado_pago_withdraw.rs`).
Não medido na API real: o que ela responde a uma captura repetida e a um
estorno que falha.
