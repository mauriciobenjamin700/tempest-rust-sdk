# Feature flags

Feature flag liga e desliga um pedaço do sistema sem deploy: o checkout novo
só para quando estiver pronto, um *kill switch* para a rota antiga. O módulo
`tempest_rust_sdk::flags` é o porte do `tempest_fastapi_sdk.flags`: um
serviço (`FeatureFlags`) sobre um backend plugável, e uma guarda de rota
(`make_flag_dependency`).

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "cache"] }
```

O núcleo (backends em memória, de ambiente e em camadas, e o serviço) não
pede feature nenhuma, como no Python, onde `flags` não é extra. O backend
Redis pede `cache`; a guarda de rota pede `api`.

!!! info "Uma flag é um booleano por nome"
    Como no Python, não existe rollout percentual nem regra por usuário ou
    atributo: a flag está ligada ou desligada para todo mundo. Quem precisar
    de rollout gradual liga a flag e decide o resto no próprio código.

## O serviço

`FeatureFlags::new` recebe o backend e as opções. `is_enabled` responde o
valor gravado ou, quando a flag não existe no backend, o padrão:

```rust
use std::sync::Arc;
use tempest_rust_sdk::flags::{
    FeatureFlags, FeatureFlagsOptions, IsEnabledOptions, MemoryFeatureFlagBackend,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let flags: FeatureFlags = FeatureFlags::new(
    Arc::new(MemoryFeatureFlagBackend::default()),
    FeatureFlagsOptions::default(),
);

assert!(!flags.is_enabled("new_checkout", IsEnabledOptions::default()).await.unwrap());
assert!(flags
    .is_enabled("new_checkout", IsEnabledOptions { default: Some(true) })
    .await
    .unwrap());

flags.enable("new_checkout").await.unwrap();
assert!(flags.is_enabled("new_checkout", IsEnabledOptions::default()).await.unwrap());

flags.set("new_checkout", false).await.unwrap();
assert_eq!(flags.all().await.unwrap().get("new_checkout"), Some(&false));
# });
```

| Python | Rust |
| --- | --- |
| `FeatureFlags(backend, default=False)` | `FeatureFlags::new(Arc<dyn FeatureFlagBackend>, FeatureFlagsOptions { default })` |
| `await flags.is_enabled(name, default=None)` | `flags.is_enabled(name, IsEnabledOptions { default }).await?` |
| `enable` / `disable` / `set` / `all` | os mesmos nomes, `async`, com `Result` |

`FeatureFlags` é barato de clonar: os clones dividem o backend. Todo método
devolve `Result<_, FeatureFlagError>`, e o `?` num handler converte o erro
em `500` (logado), como a exceção não tratada do Python.

## Os backends

Todo backend implementa o trait `FeatureFlagBackend` (`get`, `set`, `all`),
o `Protocol` do Python. Os métodos devolvem futuro em caixa, então o backend
vive em `Arc<dyn FeatureFlagBackend>` e as camadas se montam em runtime.

### Em memória

`MemoryFeatureFlagBackend` guarda as flags no processo: bom para teste e
para um worker só.

```rust
use tempest_rust_sdk::flags::{FeatureFlagBackend, MemoryFeatureFlagBackend};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let backend: MemoryFeatureFlagBackend = MemoryFeatureFlagBackend::new([("beta", true)]);
assert_eq!(backend.get("beta").await.unwrap(), Some(true));
assert_eq!(backend.get("other").await.unwrap(), None);
# });
```

### Variáveis de ambiente

`EnvFeatureFlagBackend` lê a flag `new_checkout` da variável
`FEATURE_NEW_CHECKOUT`: o prefixo mais o nome em maiúsculas, com as regras
Unicode do `str.upper()` (`straße` lê `FEATURE_STRASSE`). É só leitura:
`set` responde `FeatureFlagError::ReadOnly("EnvFeatureFlagBackend is
read-only")`, o `NotImplementedError` do Python.

```rust
use std::collections::HashMap;
use tempest_rust_sdk::flags::{
    EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions, FeatureFlagBackend, FeatureFlagError,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let backend: EnvFeatureFlagBackend = EnvFeatureFlagBackend::new(EnvFeatureFlagBackendOptions {
    environ: Some(HashMap::from([
        ("FEATURE_NEW_CHECKOUT".to_owned(), "true".to_owned()),
        ("FEATURE_DARK_MODE".to_owned(), " 0 ".to_owned()),
    ])),
    ..EnvFeatureFlagBackendOptions::default()
});
assert_eq!(backend.get("new_checkout").await.unwrap(), Some(true));
assert_eq!(backend.get("dark_mode").await.unwrap(), Some(false));
assert!(matches!(backend.set("beta", true).await, Err(FeatureFlagError::ReadOnly(_))));
# });
```

Com `environ: None` (o padrão) o backend lê o ambiente do processo a cada
chamada, como o `os.environ`. `all` devolve toda variável que começa com o
prefixo, com o resto do nome em minúsculas.

O texto vira booleano por `coerce_flag`: `"1"`, `"true"`, `"yes"`, `"on"`,
`"t"` e `"y"`, sem diferença de caixa e sem os espaços das bordas (os do
`str.strip()` do Python, que incluem `\x1c`..`\x1f` e os espaços Unicode).
Qualquer outro texto é `false`.

### Redis

`RedisFeatureFlagBackend` (feature `cache`) guarda todas as flags num hash
só. Um `enable` aparece na hora para toda réplica, Rust ou Python, sem
deploy:

```rust
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::flags::{
    FeatureFlags, FeatureFlagsOptions, RedisFeatureFlagBackend, RedisFeatureFlagBackendOptions,
};
use std::sync::Arc;

# async fn run() {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();
let flags: FeatureFlags = FeatureFlags::new(
    Arc::new(RedisFeatureFlagBackend::new(
        redis.client_proxy(),
        RedisFeatureFlagBackendOptions::default(),
    )),
    FeatureFlagsOptions::default(),
);
flags.enable("new_checkout").await.unwrap();
# }
```

| Chave | Tipo | Valor | TTL |
| --- | --- | --- | --- |
| `feature_flags` (`key`) | hash, um campo por flag | `"1"` ou `"0"`; campo escrito à mão passa pelo `coerce_flag` | nenhum |

É o que o Python grava, campo por campo: o teste de contrato roda as mesmas
operações nos dois SDKs contra um Redis de verdade e compara o hash que
ficou.

### Em camadas

`CompositeFeatureFlagBackend` empilha backends; o primeiro valor que não é
`None` vence. O arranjo clássico é Redis por cima do ambiente: o override de
runtime ganha do padrão estático.

```rust
use std::collections::HashMap;
use std::sync::Arc;
use tempest_rust_sdk::flags::{
    CompositeFeatureFlagBackend, EnvFeatureFlagBackend, EnvFeatureFlagBackendOptions,
    FeatureFlagBackend, MemoryFeatureFlagBackend,
};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let env: EnvFeatureFlagBackend = EnvFeatureFlagBackend::new(EnvFeatureFlagBackendOptions {
    environ: Some(HashMap::from([("FEATURE_BETA".to_owned(), "1".to_owned())])),
    ..EnvFeatureFlagBackendOptions::default()
});
let layered: CompositeFeatureFlagBackend = CompositeFeatureFlagBackend::new([
    Arc::new(MemoryFeatureFlagBackend::default()) as Arc<dyn FeatureFlagBackend>,
    Arc::new(env),
]);

assert_eq!(layered.get("beta").await.unwrap(), Some(true));
layered.set("beta", false).await.unwrap();
assert_eq!(layered.get("beta").await.unwrap(), Some(false));
# });
```

- `set` grava no primeiro backend que aceita escrita, pulando os que
  respondem `ReadOnly`. Nenhum aceitou: `ReadOnly("no writable backend in the
  composite")`. Outro erro para a busca e volta como veio.
- `all` junta as camadas, com a de cima vencendo.

## Guardar uma rota

`make_flag_dependency(flags, nome, opções)` devolve um `FlagDependency`, um
`tower::Layer`. Ele entra com `.route_layer(...)` numa rota ou num router
inteiro, o lugar do `dependencies=[Depends(...)]` do FastAPI:

```rust
use std::sync::Arc;
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::flags::{
    FeatureFlags, FeatureFlagsOptions, FlagDependencyOptions, MemoryFeatureFlagBackend,
    make_flag_dependency,
};

let flags: FeatureFlags = FeatureFlags::new(
    Arc::new(MemoryFeatureFlagBackend::new([("legacy_export", true)])),
    FeatureFlagsOptions::default(),
);

let checkout: Router = Router::new()
    .route("/", get(|| async { "checkout v2" }))
    .route_layer(make_flag_dependency(
        flags.clone(),
        "new_checkout",
        FlagDependencyOptions::default(),
    ));

let export: Router = Router::new().route(
    "/export",
    get(|| async { "csv" }).route_layer(make_flag_dependency(
        flags,
        "legacy_export",
        FlagDependencyOptions {
            enabled: false,
            status_code: 403,
            detail: "The legacy export was retired".to_owned(),
            code: "EXPORT_RETIRED".to_owned(),
        },
    )),
);

let app: Router = register_exception_handlers(
    Router::new().nest("/checkout", checkout).merge(export),
    ExceptionHandlerOptions::default(),
);
# let _ = app;
```

Enquanto o estado da flag difere de `enabled`, a rota responde o envelope de
erro do SDK, sem chamar o handler:

```json
{"detail":"Feature not available","code":"FEATURE_DISABLED","details":{}}
```

| Opção | Padrão | O que faz |
| --- | --- | --- |
| `enabled` | `true` | o estado que abre a rota; `false` faz um *kill switch* |
| `status_code` | `404` | a recusa; `404` esconde a feature, `403` diz que existe |
| `detail` | `"Feature not available"` | o `detail` do envelope; vazio vira `"Internal server error"`, como no Python |
| `code` | `"FEATURE_DISABLED"` | o `code` do envelope |

A flag é lida a cada requisição: um `enable` vale na próxima. Backend que
falha responde `500` e loga a causa. Para checar fora do router,
`FlagDependency::check()` roda a mesma regra e devolve `Result<(), AppError>`.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `make_flag_dependency` | Dependência do FastAPI. | `tower::Layer` (`FlagDependency`), com `.route_layer(...)` (D32). |
| JSON malformado numa rota guardada | O FastAPI lê o corpo antes da dependência: `422`, e a rota desligada se revela. | A guarda roda antes do handler: `404`, igual às outras requisições. |
| Ordem de `all()` | A do `dict` (inserção, ou a do ambiente / do hash). | `BTreeMap`: ordem alfabética. Mesmo conteúdo. |
| Erro do backend | `NotImplementedError` para só leitura; qualquer outra exceção. | `FeatureFlagError::ReadOnly(mensagem)` e `FeatureFlagError::Backend(erro)`. |
| Variável de ambiente com nome que não é UTF-8 | Entra no `all()` com *surrogate escape*. | Fica de fora do `all()`; valor que não é UTF-8 é `false`, como no Python. |

## Recapitulando

- `FeatureFlags::new(backend, FeatureFlagsOptions)` lê e troca flags;
  `is_enabled` cai no padrão quando a flag não existe.
- Memória para teste, ambiente para padrão estático, Redis para toggle em
  runtime, `CompositeFeatureFlagBackend` para empilhar.
- O Redis guarda um hash `feature_flags` com `"1"`/`"0"`, sem TTL, igual ao
  Python.
- `make_flag_dependency(...)` + `.route_layer(...)` guarda uma rota; `404` e
  `FEATURE_DISABLED` por padrão.
