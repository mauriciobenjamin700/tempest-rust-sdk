# Operação: checks, métricas e logs

Três peças para operar um serviço em produção, portadas do
`tempest_fastapi_sdk` 0.385.0:

- **system checks** (`tempest_rust_sdk::checks`): validação de configuração
  no boot, no estilo do Django;
- **métricas Prometheus** (`/metrics`, feature `prometheus`): contagem,
  latência e requisições em andamento por rota, mais as métricas do seu
  domínio;
- **router de logs** (`/logs`, feature `api`): leitura paginada e limpeza
  dos arquivos JSON que o `configure_logging` grava.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "prometheus", "settings"] }
```

Os checks não pedem feature, como no Python; ler um struct de settings pede
`settings`. O `/health` já existe desde a 0.1 (`make_health_router`, na
página [API](api.md)).

## System checks

Um check recebe o contexto (normalmente os settings) e devolve mensagens com
nível, texto, dica e id estável. O `default_registry()` já vem com os cinco
checks do Python: segredos vazios, curtos ou ainda no valor padrão do
fragmento (`security.W001`, `W002`, `W004`), debug ligado
(`deployment.I001`), CORS `*` com credenciais (`security.W003`), SQLite com
debug desligado (`database.W001`) e bind em `0.0.0.0` (`deployment.I002`).

Chame `run_system_checks` no boot: ele falha quando alguma mensagem chega ao
`fail_level` (`Error` por padrão), e aviso não bloqueia.

```rust
use tempest_rust_sdk::checks::{CheckContext, CheckLevelEnum, RunSystemChecksOptions, run_system_checks};
use tempest_rust_sdk::settings::{BaseAppSettings, JwtSettings, ServerSettings, Settings, SettingsSources};

#[derive(Debug, Settings)]
struct AppSettings {
    #[settings(flatten)]
    server: ServerSettings,
    #[settings(flatten)]
    jwt: JwtSettings,
}

let settings: AppSettings = AppSettings::load_from(SettingsSources::new()).unwrap();
let messages = run_system_checks(Some(&settings as &dyn CheckContext), RunSystemChecksOptions::default())
    .expect("só avisos: o boot segue");
assert_eq!(messages[0].id.as_deref(), Some("security.W004"));

let failure = run_system_checks(
    Some(&settings as &dyn CheckContext),
    RunSystemChecksOptions { fail_level: CheckLevelEnum::Warning, ..RunSystemChecksOptions::default() },
)
.unwrap_err();
assert!(failure.to_string().starts_with("System checks failed:\nWARNING: (security.W004) JWT_SECRET"));
```

O contexto é o trait `CheckContext`: `attribute(nome)` é o `getattr` do
Python e `declared_default(nome)` o default que o fragmento declara. Todo
struct de settings o implementa; um objeto JSON (`serde_json::Map`) também,
o `SimpleNamespace` de um teste.

Check seu entra no registry com tags, e a execução filtra por elas:

```rust
use tempest_rust_sdk::checks::{CheckMessageOptions, CheckRegistry, error};

let registry = CheckRegistry::new();
registry.register(
    |_context| vec![error("Fila sem consumidor.", CheckMessageOptions { id: Some("queue.E001".to_owned()), ..CheckMessageOptions::default() })],
    &["queue"],
);
assert_eq!(registry.run(None, Some(&["queue"])).len(), 1);
assert!(registry.run(None, Some(&[])).is_empty());
```

| Python | Rust |
| --- | --- |
| `@check("tag")` | `register_check(fn, &["tag"])` |
| `run_checks(ctx, tags=..., registry=...)` | `run_checks(ctx, RunChecksOptions { tags, registry })` |
| `run_system_checks(ctx, fail_level=...)` | `run_system_checks(ctx, RunSystemChecksOptions { .. })?` |
| `warning(msg, hint=..., id=...)` | `warning(msg, CheckMessageOptions { hint, id })` |

## Métricas Prometheus

`PrometheusMiddleware` registra três séries no registry compartilhado:
`http_requests_total{method, path, status}`,
`http_request_duration_seconds{method, path}` e
`http_requests_in_progress{method}`. O `path` é o template da rota
(`/orders/{order_id}`); requisição que não casou rota nenhuma vira
`<unmatched>`, e método fora do RFC 9110 vira `OTHER`. Aplique com
`Router::layer` depois das rotas: é assim que o layer vê o `MatchedPath`.

```rust
use axum::{Router, routing::get};
use tempest_rust_sdk::api::{
    BusinessMetrics, BusinessMetricsOptions, PrometheusMiddleware, PrometheusMiddlewareOptions,
    PrometheusRouterOptions, TokenAuth, TokenOptions, make_prometheus_registry, make_prometheus_router,
};

let registry = make_prometheus_registry();
let shop = BusinessMetrics::new(&registry, BusinessMetricsOptions { namespace: "shop".to_owned() });
let orders = shop.counter("orders_total", "Orders placed", &["status"]).unwrap();
orders.labels(&["paid"]).unwrap().inc(1.0).unwrap();

let scrape = TokenAuth::new("scrape-secret", TokenOptions::default()).unwrap();
let app: Router = Router::new()
    .route("/orders/{order_id}", get(|| async { "ok" }))
    .merge(make_prometheus_router(registry.clone(), &PrometheusRouterOptions::default()).route_layer(scrape))
    .layer(PrometheusMiddleware::new(&registry, PrometheusMiddlewareOptions::default()).unwrap());

assert!(registry.generate_latest().contains("shop_orders_total{status=\"paid\"} 1.0\n"));
```

!!! warning "O `/metrics` nasce aberto"
    Como no Python, o router não tem gate próprio, e os labels revelam a
    estrutura das rotas. Ponha um `TokenAuth` (ou o seu auth) com
    `route_layer`, como acima.

O formato de exposição é o do `prometheus_client` byte a byte: as séries
`_created` de contador e histograma, os floats no `repr` do Python
(`1.0`, `1.7650656e+09`), o escape de label e de HELP. O relógio do
`_created` é injetável (`CollectorRegistry::with_clock`), e o da latência
também (`PrometheusMiddlewareOptions::clock`).

## Router de logs

`make_logs_router` serve `GET /logs` (página dos registros, mais novos
primeiro, com `source`, `q`, `start`, `end`, `page` e `page_size`) e
`DELETE /logs` (trunca os arquivos; `delete_backups=true` apaga também os
backups rotacionados). Os dois ficam atrás do mesmo gate: o segredo no
`X-Token`, as suas `dependencies`, ou os dois somados. Sem nenhum, a
construção falha, a não ser com `allow_unauthenticated`.

```rust
use tempest_rust_sdk::api::{LogsRouterOptions, make_logs_router, route_dependency};
use tempest_rust_sdk::ForbiddenException;

let admin_only = route_dependency(|parts| {
    let admin: bool = parts.headers.get("x-role").is_some_and(|role| role == "admin");
    async move { if admin { Ok(()) } else { Err(ForbiddenException::default().into()) } }
});
let logs = make_logs_router(LogsRouterOptions {
    token_secret: "ops-secret".to_owned(),
    dependencies: vec![admin_only],
    ..LogsRouterOptions::default()
})
.unwrap();
# let _ = logs;

let refused = make_logs_router(LogsRouterOptions::default()).unwrap_err();
assert!(refused.to_string().starts_with("make_logs_router() needs a non-empty token_secret"));
```

A leitura vem das funções públicas (`read_log_entries`, `clear_log_files`,
`resolve_log_files`, `rotated_log_files`, `render_entries_markdown`,
`render_entries_json`), para quem precisar de outro contrato de resposta.
Cada arquivo de nível é lido junto com os backups (`info.log.1`,
`info.log.2026-10-20`), no máximo `max_records_per_file` registros (20 000
por padrão) entre eles: um diretório de gigabytes não vai inteiro para a
memória.

## Diferenças do Python

- Um registro que não cabe no `LogEntrySchema` (sem `logger`, `level` que
  não é texto), um timestamp sem fuso com filtro de data e uma linha que não
  é UTF-8 são pulados; no Python, cada um derruba a página com `500`.
- O `/metrics` atrás de `TokenAuth` responde com `Cache-Control: no-store`;
  no Python o header do `make_token_dependency` se perde.
- `BusinessMetrics` recusa um nome já usado por outro tipo de métrica; o
  Python devolve a métrica errada.
