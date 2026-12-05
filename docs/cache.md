# Cache e stores Redis

A feature `cache` traz o Redis para o crate: `AsyncRedisManager` cuida do
cliente, `cached` guarda o resultado de uma chamada `async` e
`CacheInvalidator` derruba as entradas quando o dado muda. O mesmo cliente
vira o store compartilhado do rate limit, do honeypot, da idempotência e do
throttle de tentativas. É o porte do `tempest_fastapi_sdk.cache` e dos stores
`Redis*` do Python.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["cache", "api"] }
```

A feature `cache` é o extra `[cache]` do Python. Os stores do HTTP
(`RedisRateLimitStore`, `RedisBanStore`, `RedisIdempotencyStore`) pedem
também `api`.

!!! tip "Um Redis, dois SDKs"
    Toda chave, todo valor e todo TTL saem como o Python grava: o mesmo
    script Lua no rate limit, o mesmo JSON na idempotência, a mesma chave no
    cache. Uma réplica Rust e uma Python dividem o mesmo Redis. O teste de
    contrato roda as mesmas operações nos dois SDKs contra um Redis de verdade
    e compara o que ficou gravado.

## O cliente

`AsyncRedisManager::new` recebe a URL e `connect` monta o cliente **sem abrir
conexão**, como o `Redis.from_url` do Python: o primeiro comando conecta, e
uma conexão que cai é reaberta pelo comando seguinte.

```rust
use tempest_rust_sdk::cache::AsyncRedisManager;

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
assert!(redis.client().is_err());

redis.connect().await.unwrap();
assert!(redis.client().is_ok());

redis.disconnect();
assert_eq!(
    redis.client().unwrap_err().to_string(),
    "AsyncRedisManager.connect() must be called before accessing the client."
);
# });
```

- `client()` devolve o `ConnectionManager` vivo, para comando que o SDK não
  embrulha. O crate `redis` sai re-exportado em
  `tempest_rust_sdk::cache::redis`, na versão certa.
- `client_proxy()` devolve um `RedisClient`: um handle que resolve o cliente
  vivo **a cada comando**. Os stores recebem ele, então podem ser montados
  antes do `connect` e continuam funcionando depois de um `disconnect` +
  `connect`.
- `health_check()` faz `PING` e devolve `bool`; erro vira `WARN` no log.

No `health` da API, ele entra como uma checagem nomeada:

```rust
use tempest_rust_sdk::api::{HealthRouterOptions, health_check};
use tempest_rust_sdk::cache::AsyncRedisManager;

# async fn run() {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();
let mut options: HealthRouterOptions = HealthRouterOptions::default();
let probe: AsyncRedisManager = redis.clone();
options.checks.insert(
    "redis".to_owned(),
    health_check(move || {
        let probe: AsyncRedisManager = probe.clone();
        async move { probe.health_check().await }
    }),
);
# }
```

!!! note "Redis fora do ar"
    `AsyncRedisManager::new` tenta reconectar duas vezes
    (`DEFAULT_CONNECTION_RETRIES`) antes de o comando falhar: cerca de 3,5 s
    contra um Redis que não responde, medido. O padrão do crate `redis` (seis
    tentativas) segurava cada comando 16,5 s, e um store *fail open* segura a
    requisição esse tempo todo. Para outra política, use
    `AsyncRedisManager::with_config` com um `ConnectionManagerConfig`.

## Guardar o resultado de uma chamada

Rust não tem decorator. `cached(&redis, CachedOptions { .. })` monta o cache
uma vez, e cada chamada passa por `call`, com o nome da função e os
argumentos que identificam o resultado:

```rust
use serde::{Deserialize, Serialize};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::cache::{AsyncRedisManager, CacheArgs, Cached, CachedOptions, cached};

#[derive(Serialize, Deserialize)]
struct Profile {
    id: i64,
    name: String,
}

async fn load_profile(user_id: i64) -> Result<Profile, AppError> {
    Ok(Profile { id: user_id, name: "Ana".to_owned() })
}

async fn get_profile(profiles: &Cached, user_id: i64) -> Result<Profile, AppError> {
    profiles
        .call("get_profile", &CacheArgs::new().kwarg("user_id", user_id), || {
            load_profile(user_id)
        })
        .await
}

# async fn run() -> Result<(), AppError> {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();
let profiles: Cached = cached(&redis, CachedOptions {
    ttl: 60,
    key_prefix: "users:".to_owned(),
    ..CachedOptions::default()
});
let profile: Profile = get_profile(&profiles, 7).await?;
# let _ = profile;
# Ok(())
# }
```

Na falta, a função roda, e o `Ok` é gravado como JSON com o TTL. No acerto, o
JSON guardado é lido e a função **não roda**. Um `Err` da função volta como
veio e nada é gravado.

| Opção | Padrão | O que faz |
| --- | --- | --- |
| `ttl` | `300` | segundos de vida da entrada; `0` grava sem expirar |
| `key_prefix` | `""` | prefixo de toda chave e de todo registro de rótulo |
| `key_builder` | `None` | troca a chave padrão |
| `skip_cache` | `None` | `true` pula o cache (leitura e escrita) naquela chamada |
| `namespace` | `None` | rótulo grosso de toda entrada deste cache |
| `tags` | `TagSpec::None` | rótulos finos: fixos (`Static`) ou por chamada (`PerCall`) |

### A chave

A chave padrão é `<key_prefix><nome>:<32 hex>`, o começo de um SHA-256 dos
argumentos em JSON, com os nomeados em ordem alfabética. `default_key_builder`
a calcula, para quem precisa da chave exata (no `invalidate_keys`, por
exemplo):

```rust
use tempest_rust_sdk::cache::{CacheArgs, default_key_builder};

let args: CacheArgs = CacheArgs::new().arg("BR").kwarg("lang", "pt-BR");
let key: String = default_key_builder("lookup", &args);
assert!(key.starts_with("lookup:"));
assert_eq!(key.len(), "lookup:".len() + 32);
```

Os argumentos são JSON (`serde_json::Value`): texto, número, booleano,
`null`, lista e objeto dão a mesma chave que o Python dá para `str`, `int`,
`float`, `bool`, `None`, `list` e `dict`.

!!! warning "UUID, data e `Decimal`"
    O Python marca esses tipos na chave (`{"__t__": "UUID", "v": ...}`). Em
    Rust eles chegam como texto, então a chave é a da chamada Python com
    `str(valor)`. Para dividir a entrada com um serviço Python, passe texto
    dos dois lados.

### Derrubar entradas por rótulo

Com `namespace` e `tags`, cada entrada entra num conjunto do Redis por rótulo
(`users:__ns__:profiles`, `users:__tag__:user:42`). Quando o dado muda,
`CacheInvalidator` apaga de uma vez toda entrada que depende dele:

```rust
use std::sync::Arc;
use tempest_rust_sdk::cache::{
    AsyncRedisManager, CacheArgs, CacheInvalidator, CacheInvalidatorOptions, Cached,
    CachedOptions, TagSpec, cached,
};

# async fn run() -> Result<(), tempest_rust_sdk::cache::CacheError> {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await?;
let profiles: Cached = cached(&redis, CachedOptions {
    key_prefix: "users:".to_owned(),
    namespace: Some("profiles".to_owned()),
    tags: TagSpec::PerCall(Arc::new(|args: &CacheArgs| {
        vec![format!("user:{}", args.kwargs["user_id"])]
    })),
    ..CachedOptions::default()
});

let invalidator: CacheInvalidator = CacheInvalidator::new(
    &redis,
    CacheInvalidatorOptions { key_prefix: "users:".to_owned() },
);
let deleted: u64 = invalidator.invalidate_tag("user:42").await?;
# let _ = (profiles, deleted);
# Ok(())
# }
```

- `invalidate_namespace` apaga tudo do namespace; `invalidate_tag` e
  `invalidate_tags` apagam por rótulo, contando uma vez a entrada que tem
  vários.
- `invalidate_keys` apaga chaves exatas, com o prefixo.
- O registro ganha o TTL da entrada a cada escrita, então expira depois do
  membro mais novo. Use o mesmo `key_prefix` no cache e no invalidador.

## Os stores Redis

Os middlewares guardam estado num store. O de memória serve um processo só;
com várias réplicas, todas precisam ver o mesmo estado. Cada store abaixo
recebe o `client_proxy()`:

```rust
use std::sync::Arc;
use tempest_rust_sdk::api::{
    IdempotencyMiddleware, IdempotencyOptions, IdempotencyStore, RateLimitStore, RedisBanStore,
    RedisBanStoreOptions, RedisIdempotencyStore, RedisIdempotencyStoreOptions,
    RedisRateLimitStore, RedisRateLimitStoreOptions,
};
use tempest_rust_sdk::cache::AsyncRedisManager;
use tempest_rust_sdk::throttle::{AttemptThrottle, AttemptThrottleOptions};

# async fn run() {
let redis: AsyncRedisManager = AsyncRedisManager::new("redis://127.0.0.1:6379/0");
redis.connect().await.unwrap();

let rate_limit: Arc<dyn RateLimitStore> = Arc::new(RedisRateLimitStore::new(
    redis.client_proxy(),
    RedisRateLimitStoreOptions::default(),
));
let bans: RedisBanStore = RedisBanStore::new(redis.client_proxy(), RedisBanStoreOptions::default());
let idempotency: Arc<dyn IdempotencyStore> = Arc::new(RedisIdempotencyStore::new(
    redis.client_proxy(),
    RedisIdempotencyStoreOptions::default(),
));
let middleware = IdempotencyMiddleware::new(idempotency, IdempotencyOptions::default()).unwrap();
let throttle: AttemptThrottle = AttemptThrottle::new(
    Arc::new(redis.client_proxy()),
    5,
    900,
    AttemptThrottleOptions::default(),
)
.unwrap();
# let _ = (rate_limit, bans, middleware, throttle);
# }
```

| Store | Chave | Valor | Falha do Redis |
| --- | --- | --- | --- |
| `RedisRateLimitStore` | `ratelimit:<chave>` (`namespace`) | sorted set de timestamps do relógio do Redis, um script Lua atômico | deixa passar (`fail_open: true`); `false` responde `500` |
| `AttemptThrottle` sobre `RedisClient` | `throttle:<chave>` (`namespace`) | contador com `INCR`/`EXPIRE` | deixa passar (`fail_open` do throttle) |
| `RedisBanStore` | `honeypot:ban:<ip>` (`prefix`) | o alvo que rendeu o ban, com `EX` | o middleware deixa passar e loga `WARN` |
| `RedisIdempotencyStore` | `idem:<chave>` (`prefix`) | JSON `status_code`, `headers`, `body_b64`, `media_type`, `fingerprint` | a requisição responde `500` |

O rate limit lê a hora do **servidor Redis** dentro do script, então réplicas
com relógios diferentes dividem a mesma janela.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `@cached` | Decorator sobre a função. | `cached(...)` devolve um `Cached`; cada chamada passa por `call(nome, &args, \|\| futuro)`. |
| Argumento da chave | Qualquer valor; UUID, data, `Decimal`, `bytes`, dataclass e model Pydantic ganham marca de tipo; objeto sem codificação roda sem cache. | JSON (`CacheArgs`); tipo rico vira texto antes. |
| Receptor do método | `self`/`cls` sai da chave. | Não existe: os argumentos da chave são os que você passa. |
| `serializer` / `deserializer` | Plugáveis (`json.dumps`/`json.loads`). | `serde_json` no formato do `json.dumps` do Python; valor que não decodifica como `T` é recalculado. |
| `decode_responses`, `**client_kwargs` | Repassados ao `redis-py`. | `with_config(url, ConnectionManagerConfig)`; o valor é lido como bytes ou texto conforme o tipo pedido. |
| `disconnect` | `async`, fecha o pool. | Síncrono: solta o cliente; os comandos em curso terminam nele. `connect` continua `async`. |
| Tentativas de reconexão | As do `redis-py` (~5 s até falhar). | `DEFAULT_CONNECTION_RETRIES` (2, ~3,5 s até falhar). |
| `rediss://` (TLS) | Suportado. | Ainda não: o crate `redis` entra sem pilha TLS (D28). |
| `get_client_context`, `client_dependency` | Dependências do FastAPI. | `client()` ou `client_proxy()`. |
| `RedisIdempotencyStore`, `media_type` | Lido e usado na repetição. | Gravado `null`, ignorado na leitura: o `Content-Type` já vem em `headers`. |

## Recapitulando

- `AsyncRedisManager::new(url)` + `connect()`; os stores recebem
  `client_proxy()`.
- `cached` + `call` guardam o resultado; `CacheInvalidator` derruba por
  namespace, tag ou chave.
- `RedisRateLimitStore`, `RedisBanStore`, `RedisIdempotencyStore` e o
  `AttemptThrottle` sobre `RedisClient` dividem estado entre réplicas, e com
  as réplicas Python.
