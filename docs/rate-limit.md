# Limite de requisições

Três peças, as mesmas do Python:

- `RateLimitMiddleware` limita o app inteiro, por IP ou por quem você
  escolher (usuário, tenant, chave de API).
- `make_rate_limit_dependency` limita **uma** rota, e pode contar por um
  campo do corpo (o e-mail convidado, o telefone que recebe o SMS).
- `AttemptThrottle` conta **falhas** de uma ação de domínio (login, código de
  verificação) e bloqueia depois de N.

Os dois primeiros respondem o mesmo `429`, com os mesmos headers, e o
cliente não sabe qual dos dois recusou:

```json
{"detail":"Too many requests","code":"TOO_MANY_REQUESTS","details":{"retry_after_seconds":8,"limit":3}}
```

Um teste de contrato roda os mesmos cenários nos dois SDKs com um relógio
falso e compara status, corpo e headers: 56 requisições em 14 cenários do
middleware, 31 requisições nas rotas limitadas, 220 chaves de `key_by_*`, 80
de `key_by_body_field` e 50 operações do throttle
(`cargo test --all-features --test rate_limit_contract --test throttle_contract`).

## O app inteiro

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{RateLimitMiddleware, RateLimitOptions};

let limiter = RateLimitMiddleware::new(RateLimitOptions {
    max_requests: 100,
    window_seconds: 60.0,
    trusted_ip_header: Some("x-real-ip".to_owned()),
    exempt_paths: vec!["/health/liveness".to_owned(), "/health/readiness".to_owned()],
    ..RateLimitOptions::default()
})
.unwrap();

let app: Router = Router::new()
    .route("/api/items", get(|| async { "ok" }))
    .layer(limiter);
```

A janela é **deslizante**: cada chave guarda o instante das últimas
requisições, e a que passaria de `max_requests` nos últimos `window_seconds`
é recusada. O padrão é 60 por 60 s.

- A resposta aceita leva `RateLimit-Limit` e `RateLimit-Remaining`.
- O `429` leva também `RateLimit-Reset` e `Retry-After`, os dois com os
  segundos até a requisição mais antiga sair da janela (no mínimo `1`).
- `limit_headers: false` tira os `RateLimit-*`; `retry_after_header: false`
  tira o `Retry-After`. `error_message` e `error_code` trocam o `detail` e o
  `code` do envelope.
- `exempt_paths` compara por igualdade; `exempt_prefixes`, por prefixo de
  texto (`/api/sse` cobre `/api/sse-legacy` também). Caminho isento não
  conta e não leva header.
- O layer roda antes do roteamento, então caminho que dá `404` também conta.
- `max_requests` menor que 1 ou `window_seconds` que não é positivo é
  `RateLimitConfigError`, com a mensagem do `ValueError` do Python.

!!! warning "Atrás de proxy, diga de onde vem o IP"
    Sem `trusted_ip_header`, a chave é o par da conexão TCP, que vira o
    proxy assim que um fica na frente do app: todo cliente cai num balde só.
    Nomeie o header que o **seu** proxy escreve (`proxy_set_header X-Real-IP
    $remote_addr`), nunca o `X-Forwarded-For` que o cliente manda.

## Quem conta: as chaves

`key_func` troca o IP por outra identidade. As fábricas `key_by_*` devolvem um
`RateLimitKeyFn`, que lê o cabeçalho da requisição:

| Fábrica | Chave | Sem identidade |
| --- | --- | --- |
| `key_by_ip(trusted_header)` | `ip:<addr>` | `ip:unknown` |
| `key_by_header(nome, is_known, ...)` | `<scope>:<valor>` | `ip:<addr>` ou `<scope>:anonymous` |
| `key_by_jwt_claim(jwt, claim, ...)` | `<scope>:<valor da claim>` | `ip:<addr>` ou `<scope>:anonymous` |
| `key_by_jwt_subject(jwt, ...)` | `user:<sub>` | `ip:<addr>` ou `user:anonymous` |

```rust
use std::sync::Arc;
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    KeyByJwtSubjectOptions, RateLimitMiddleware, RateLimitOptions, key_by_jwt_subject,
};
use tempest_rust_sdk::auth::{JwtOptions, JwtUtils};

let jwt = Arc::new(JwtUtils::new("s3cret-key-with-at-least-32-bytes!!", JwtOptions::default()));
let limiter = RateLimitMiddleware::new(RateLimitOptions {
    max_requests: 30,
    key_func: Some(key_by_jwt_subject(jwt, KeyByJwtSubjectOptions {
        trusted_ip_header: Some("x-real-ip".to_owned()),
        ..KeyByJwtSubjectOptions::default()
    })),
    ..RateLimitOptions::default()
})
.unwrap();
let app: Router = Router::new().route("/api/me", get(|| async { "ok" })).layer(limiter);
```

O token é decodificado sem erro: ausente, inválido ou sem a claim, a chave
volta para o IP, e o tráfego anônimo continua limitado. O decodificador é o
trait `JwtDecoder`, que o `JwtUtils` implementa com a feature `auth`.

!!! warning "Chave de API inventada não ganha balde novo"
    `key_by_header` roda antes de qualquer autenticação, então o header é o
    que o cliente mandou. Só o valor que `is_known` aceita ganha balde
    próprio; o resto cai no balde do IP. Sem isso, um cliente que manda uma
    chave nova a cada requisição teria um orçamento novo a cada vez.

```rust
use tempest_rust_sdk::api::{KeyByHeaderOptions, key_by_header};

let issued: Vec<String> = vec!["key-a".to_owned()];
let key = key_by_header(
    "x-api-key",
    move |value: &str| issued.iter().any(|known| known == value),
    KeyByHeaderOptions { scope: "apikey".to_owned(), ..KeyByHeaderOptions::default() },
);
# let _ = key;
```

## Uma rota só

O middleware só estreita por subtração (`exempt_paths`) e não lê o corpo.
`make_rate_limit_dependency` cobre o resto: limita a rota em que você o
pendura, com `route_layer`, e conta por quantas chaves quiser.

```rust
use std::sync::Arc;
use axum::{Router, routing::post};
use tempest_rust_sdk::api::{
    KeyByBodyFieldOptions, MemoryRateLimitStore, RateLimitDependencyOptions, RateLimitStore,
    key_by_body_field, key_by_ip, make_rate_limit_dependency,
};

let store: Arc<dyn RateLimitStore> = Arc::new(MemoryRateLimitStore::new());
let limit = make_rate_limit_dependency(store, 5, 3600.0, RateLimitDependencyOptions {
    key: Some(vec![
        key_by_ip(Some("x-real-ip")).into(),
        key_by_body_field("email", KeyByBodyFieldOptions::default()),
    ]),
    ..RateLimitDependencyOptions::default()
})
.unwrap();

let app: Router = Router::new()
    .route("/api/invites", post(|| async { "sent" }))
    .route_layer(limit);
```

- Cada requisição conta contra **toda** chave produzida, na ordem. A
  primeira que estoura recusa com `429`, e as chaves depois dela não gastam
  orçamento.
- A resposta aceita leva `RateLimit-Limit` e o **menor**
  `RateLimit-Remaining` entre as chaves. Resposta de erro (um `AppError` ou o
  `422` de validação) não leva, como no Python, em que o handler de exceção
  monta outra resposta.
- O balde tem o prefixo `"<MÉTODO> <template do caminho>"` (`POST
  /api/invites`): duas rotas com o mesmo limite têm orçamentos separados, e
  `/users/1` e `/users/2` dividem um. `scope: Some("...")` igual em várias
  rotas faz elas dividirem o orçamento.
- A recusa é um `AppError` (`TooManyRequestsException` com o seu
  `error_code`): com catálogo, o `register_exception_handlers` traduz o
  `detail`. O `429` do middleware não passa por tradução, como no Python.
- `key: None` conta pelo IP de `trusted_ip_header`; `key: Some(vec![])` não
  produz chave e não limita nada. Passar `key` **e** `trusted_ip_header` é
  `RateLimitConfigError`: o header seria ignorado.

`key_by_body_field` lê um campo do JSON do corpo. Com `normalize` (padrão),
tira espaço e põe em minúsculas, então `" Ana@X.com"` e `"ana@x.com"` dividem
o balde; com `hash_value` (padrão), a chave guarda o SHA-256 do valor, e o
store nunca vê o e-mail. Corpo que não é JSON, não é objeto ou não tem o campo
como texto ou número não produz chave: a validação do handler responde, e as
outras chaves ainda contam a requisição. O layer só lê o corpo quando alguma
chave pede.

## Token bucket e cotas por plano

A janela deslizante responde "passou de N nos últimos W segundos?". API paga
precisa de mais duas coisas:

- **rajada**: um `RateLimitRule` com `burst` é um *token bucket*. A taxa
  sustentada (`max_requests` por `window_seconds`) fica separada da rajada
  que ele absorve (a capacidade);
- **cotas por plano**: `free` com 60/min e um teto diário, `pro` com
  10/s e rajada de 50. Várias regras na mesma requisição, checadas
  **juntas**: a recusa pelo teto diário não gasta token do balde por
  minuto.

`RateLimitOptions::policy` troca `max_requests`/`window_seconds` pela lista
que a política escolhe (`StaticRateLimitPolicy` ou `PlanRateLimitPolicy`), e
`quota_store` guarda os contadores: `MemoryQuotaStore` num processo, o
`RedisQuotaStore` da feature `cache` entre réplicas (o script Lua do Python,
no relógio do servidor Redis). O plano vem de `plan_by_header` ou
`plan_by_jwt_claim`; `key_by_plan_principal` prefixa a chave com o plano,
para quem troca de plano começar do zero.

```rust
use std::sync::Arc;
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    MemoryQuotaStore, PlanRateLimitPolicy, QuotaStore, RateLimitMiddleware, RateLimitOptions,
    RateLimitRule, key_by_ip, key_by_plan_principal, plan_by_header,
};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let free = vec![
    RateLimitRule::new(60, 60.0, None, "").unwrap(),
    RateLimitRule::new(1000, 86_400.0, None, "day").unwrap(),
];
let pro = vec![RateLimitRule::new(10, 1.0, Some(50), "").unwrap()];
let policy = Arc::new(
    PlanRateLimitPolicy::new(
        vec![("free".to_owned(), free), ("pro".to_owned(), pro)],
        plan_by_header("x-plan"),
        "free",
    )
    .unwrap(),
);
let limiter = RateLimitMiddleware::new(RateLimitOptions {
    key_func: Some(key_by_plan_principal(Arc::clone(&policy), key_by_ip(Some("x-real-ip")))),
    policy: Some(policy),
    quota_store: Some(Arc::new(MemoryQuotaStore::new())),
    ..RateLimitOptions::default()
})
.unwrap();
let app: Router = Router::new().route("/items", get(|| async { "ok" })).layer(limiter);
# let _ = app;

let store = MemoryQuotaStore::new();
let bucket = [RateLimitRule::new(2, 1.0, Some(4), "").unwrap()];
let first = store.consume("ip:1.1.1.1", &bucket).await.unwrap();
assert_eq!((first.allowed, first.remaining, first.scope.as_str()), (true, 3, "2/1s+b4"));
# }
```

A resposta aceita leva `RateLimit-Reset` também (no modo de política o
reset é sempre conhecido); a regra que manda nos headers é a mais apertada
(menos restantes, depois o reset mais longo), e na recusa, a de espera mais
longa. `store` e `policy` juntos é erro.

## O store e a falha

`MemoryRateLimitStore` guarda as janelas na memória do processo: certo para
um worker só. Com várias réplicas, use o `RedisRateLimitStore` da feature
`cache`: um script Lua atômico sobre um sorted set, no relógio do servidor
Redis (veja [Cache e stores Redis](cache.md#os-stores-redis)).

Store que falha responde `500`: limitador que não conta não protege. Para a
rota em que perder a requisição é pior (o endpoint que recebe relatório de
erro), embrulhe o store:

```rust
use std::sync::Arc;
use tempest_rust_sdk::api::{FailOpenRateLimitStore, MemoryRateLimitStore, RateLimitStore};

let shared: Arc<dyn RateLimitStore> = Arc::new(MemoryRateLimitStore::new());
let store: Arc<dyn RateLimitStore> = Arc::new(FailOpenRateLimitStore::new(shared));
# let _ = store;
```

Cada falha sai no log em `WARN` com a chave, para "o limite não está valendo"
continuar visível.

## Teste com relógio na mão

`MemoryRateLimitStore::with_clock` e `InMemoryThrottleBackend::with_clock`
recebem um `Clock` (`Arc<dyn Fn() -> f64>`, segundos). O teste avança o tempo
sem dormir:

```rust
use std::sync::{Arc, Mutex};
use tempest_rust_sdk::Clock;
use tempest_rust_sdk::api::{MemoryRateLimitStore, RateLimitStore};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let now: Arc<Mutex<f64>> = Arc::new(Mutex::new(0.0));
let reading: Arc<Mutex<f64>> = Arc::clone(&now);
let clock: Clock = Arc::new(move || *reading.lock().unwrap());
let store = MemoryRateLimitStore::with_clock(clock);

assert!(store.hit("ip:1.1.1.1", 1, 10.0).await.unwrap().allowed);
let refused = store.hit("ip:1.1.1.1", 1, 10.0).await.unwrap();
assert_eq!((refused.allowed, refused.retry_after), (false, 10));

*now.lock().unwrap() = 10.5;
assert!(store.hit("ip:1.1.1.1", 1, 10.0).await.unwrap().allowed);
# }
```

## Tentativas de login: `AttemptThrottle`

O rate limit conta toda requisição. O throttle conta só o que você manda
contar, por uma chave que você escolhe, numa janela **fixa** que começa na
primeira falha.

```rust
use std::sync::Arc;
use tempest_rust_sdk::throttle::{
    AttemptThrottle, AttemptThrottleOptions, InMemoryThrottleBackend, login_throttle_key,
};
use tempest_rust_sdk::AppError;

async fn login(throttle: &AttemptThrottle, email: &str, password_ok: bool) -> Result<(), AppError> {
    let key: String = login_throttle_key(email);
    throttle.reserve(&key, Default::default()).await?;
    if !password_ok {
        return Err(AppError { status_code: 401, ..AppError::default() });
    }
    throttle.reset(&key).await?;
    Ok(())
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let throttle = AttemptThrottle::new(
    Arc::new(InMemoryThrottleBackend::new()),
    5,
    900,
    AttemptThrottleOptions::default(),
)
.unwrap();
for _ in 0..5 {
    assert_eq!(login(&throttle, "ana@x.com", false).await.unwrap_err().status_code, 401);
}
let refused: AppError = login(&throttle, "ana@x.com", false).await.unwrap_err();
assert_eq!(refused.status_code, 429);
assert_eq!(refused.headers, vec![("Retry-After".to_owned(), "900".to_owned())]);
# }
```

- `reserve` **conta antes** de verificar: o incremento é a checagem, então
  no máximo `max_attempts` chamadas concorrentes passam. Recusa também conta,
  e a chave que insiste bloqueada continua bloqueada até a janela acabar.
- `raise_if_blocked` só **lê**. Seguido de um `hit` depois de uma
  verificação lenta, não segura rajada concorrente; prefira `reserve`.
- `release` devolve a vaga quando a tentativa não era falha; `reset` zera a
  chave depois do sucesso.
- `ThrottleRefusalOptions` troca a mensagem e a fábrica da recusa
  (`exception`), para um `429` com código próprio (`LOGIN_THROTTLED`).
- `login_throttle_key` é `login:<sha256>` do identificador sem espaço e em
  minúsculas: o backend nunca guarda o e-mail.
- Backend que falha deixa passar (`fail_open: true`, padrão), para uma queda
  do cache não trancar todo mundo fora. Com `fail_open: false`, o erro volta
  como `ThrottleError::Backend`, que vira `500` com `?`.

O backend é o trait `ThrottleBackend` (`incr`, `expire`, `ttl`, `get`,
`delete` e, opcional, `decr`), com as respostas do Redis.
`InMemoryThrottleBackend` serve num processo só: com vários workers, o
orçamento vira `max_attempts * workers`. Com a feature `cache`, o
`RedisClient` do `AsyncRedisManager` é um `ThrottleBackend`:
`AttemptThrottle::new(Arc::new(redis.client_proxy()), ...)`.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| Limite por rota | Uma dependência (`Depends`). | Um `tower::Layer` para `route_layer`: extractor não escreve header na resposta aceita. |
| Rota que devolve `Response` próprio | Os `RateLimit-*` da dependência somem. | O layer escreve os headers em toda resposta que não é envelope de erro. |
| JSON malformado na rota limitada | O FastAPI responde `422` antes de rodar a dependência: a requisição não conta. | O layer roda antes do handler: a requisição conta, e o `422` sai sem `RateLimit-*`. |
| Função de chave | Síncrona ou `async`, recebendo o `Request`. | Síncrona: `RateLimitKeyFn` lê o cabeçalho; `RateLimitKeyFunc::Body` recebe também o corpo inteiro. |
| `store` da dependência | O store ou uma fábrica chamada por requisição. | O store (`Arc<dyn RateLimitStore>`): o router é montado com ele já pronto. |
| `window_seconds` `NaN` | Aceito; a janela nunca expira. | `RateLimitConfigError("window_seconds must be > 0")`. |
| Corpo com `NaN`, `Infinity` ou inteiro gigante em `key_by_body_field` | `json.loads` aceita e vira chave. | `serde_json` recusa `NaN`/`Infinity` (sem chave); inteiro fora de `u64`/`i64` vira `f64`. |
| Relógio | `time.monotonic` (o teste troca o módulo). | `Clock` injetável em `with_clock`. |

## Recapitulando

- `RateLimitMiddleware` por fora das rotas, com `trusted_ip_header` atrás de
  proxy.
- `key_by_*` troca o IP por usuário, tenant ou chave de API verificada.
- `make_rate_limit_dependency` + `route_layer` limita uma rota, inclusive
  por campo do corpo.
- `FailOpenRateLimitStore` quando perder a requisição é pior que passar do
  limite.
- `AttemptThrottle::reserve` antes de verificar a senha; `reset` no sucesso.
- `policy` + `quota_store` para token bucket e cotas por plano.
