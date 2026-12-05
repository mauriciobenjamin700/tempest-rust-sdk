# Rastreamento (OpenTelemetry)

O `request_id` correlaciona **logs**; o OpenTelemetry correlaciona **spans**.
Com a feature `otel`, um trace segue a requisição do cliente até a última
camada do serviço, e cada linha de log escrita no caminho leva o `trace_id` e
o `span_id` do span em que nasceu. É o extra `[otel]` do
`tempest-fastapi-sdk`, com os mesmos nomes de span, os mesmos atributos e o
mesmo `traceparent`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["otel"] }
```

A feature `otel` liga a `api` junto. As crates do OpenTelemetry vêm
reexportadas (`tempest_rust_sdk::api::opentelemetry` e
`tempest_rust_sdk::api::opentelemetry_sdk`), na versão que o SDK usa.

## Ligar o tracing

`setup_tracing` monta o provider de traces, instala como provider global e
devolve o router embrulhado no span da requisição:

```rust
use axum::Router;
use axum::routing::get;
use tempest_rust_sdk::api::{
    ExceptionHandlerOptions, TracingOptions, register_exception_handlers, setup_tracing,
};

let routes: Router = Router::new().route("/items/{item_id}", get(|| async { "ok" }));
let app: Router = register_exception_handlers(routes, ExceptionHandlerOptions::default());

let mut options: TracingOptions = TracingOptions::new("orders");
options.resource_attributes.push(("deployment.environment".to_owned(), "prod".to_owned()));
let (app, provider) = setup_tracing(app, options).unwrap();
# let _ = (app, provider);
```

O que ele instala:

- **Resource**: `service.name` (como o serviço aparece no Jaeger, Tempo ou
  Honeycomb), um `service.instance.id` aleatório, os atributos do SDK
  (`telemetry.sdk.*`, `OTEL_RESOURCE_ATTRIBUTES`) e os seus
  `resource_attributes`, que vencem.
- **Sampler**: `ParentBased(TraceIdRatioBased(sample_ratio))`. `1.0` (padrão)
  grava toda requisição, `0.1` cerca de uma em dez; um pai vindo do
  `traceparent` decide pelos filhos. Fora de `[0, 1]` é
  `TracingConfigError::SampleRatio`, com a mensagem do Python:
  `sample_ratio must be between 0.0 and 1.0`.
- **Exportador**: sem `otlp_endpoint`, o `ConsoleSpanExporter`, que imprime
  cada span no stdout no formato do Python. Para depurar sem collector.

!!! tip "Chame por último"
    O `OpenTelemetryMiddleware` entra como a camada mais de fora do router no
    momento da chamada. Chame `setup_tracing` depois das outras camadas
    (`register_exception_handlers`, access log, CORS) para o span cobrir
    todas elas.

Um provider por processo, como no Python: a segunda chamada reaproveita o
provider da primeira e ignora as opções novas, mas embrulha o router que
recebeu.

## O span da requisição

Cada requisição abre um span `SERVER` no escopo
`opentelemetry.instrumentation.fastapi`, o mesmo nome que o
`FastAPIInstrumentor` do Python usa: um dashboard que filtra por escopo vê os
dois SDKs.

- **Nome**: `"<MÉTODO> <rota>"`, com o template da rota (`GET /items/{item_id}`).
  Sem rota casada, só o método (`GET`); método fora da lista HTTP vira
  `HTTP`.
- **Pai**: o `traceparent` W3C da requisição (`extract_traceparent`, com as
  regras do propagador Python: hex minúsculo, id zerado recusado, versão
  `ff` recusada). Sem pai válido, começa um trace novo.
- **Atributos**: as convenções HTTP que o Python grava por padrão:
  `http.scheme`, `http.host`, `net.host.port`, `http.flavor`,
  `http.target` (path decodificado), `http.url` (usuário e senha viram
  `REDACTED:REDACTED`, e `sig`, `Signature`, `AWSAccessKeyId` e
  `X-Goog-Signature` viram `REDACTED`), `http.method`, `http.server_name`,
  `http.user_agent`, `user_agent.synthetic.type` (`bot` ou `test`),
  `net.peer.ip`, `net.peer.port`, `http.route` e `http.status_code`.
- **Status**: `5xx` marca o span como `ERROR`; `4xx` não.

`http.host` e `net.host.port` vêm do endereço em que o servidor escuta, o
`ServerAddress` que o `run_server` põe em cada requisição (o `scope["server"]`
do ASGI). Sem ele, valem `0.0.0.0` e `80`, o padrão do Python. `net.peer.*`
vem do `ConnectInfo<SocketAddr>`, que o `run_server` também entrega.

## Spans das camadas

Com a feature ligada, `Timed::run` abre um span filho `"<camada>.<op>"` no
escopo `tempest.timing`, com `tempest.layer` e `tempest.op`. Um `Err` grava o
evento `exception` (`exception.type`, `exception.message`) e o status `ERROR`
`"<Tipo>: <mensagem>"`:

```rust
use tempest_rust_sdk::core::Timed;

#[derive(Debug)]
struct OutOfStock;

impl std::fmt::Display for OutOfStock {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("sku A-1 is out of stock")
    }
}

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let service: Timed = Timed::new("service").unwrap();
let reserved: Result<(), OutOfStock> = service.run("reserve", async { Err(OutOfStock) }).await;
assert!(reserved.is_err());
# });
```

O erro precisa de `Display`: é o `str(exc)` que o Python grava como
`exception.message`.

## `trace_id` e `span_id` no log

O `JsonFormatter` acrescenta `trace_id` (32 hex) e `span_id` (16 hex) logo
depois do `request_id` quando um span válido e gravado está ativo. Uma linha
escrita dentro do handler leva o span da requisição; uma escrita dentro de
`Timed::run`, o span da camada:

```json
{"timestamp": "2026-12-05T12:00:00.123456Z", "level": "INFO", "logger": "svc", "message": "handler", "trace_id": "0af7651916cd43dd8448eb211c80319c", "span_id": "53995c3f42cd8ad8"}
```

Span descartado pelo sampler, ou processo sem `setup_tracing`, não grava as
duas chaves, como no Python.

!!! note "O contexto é do OpenTelemetry, não do `tracing`"
    O span ativo vive no `Context` do OpenTelemetry, que o middleware e o
    `Timed` ligam enquanto o futuro roda. Um `tokio::spawn` não herda o
    contexto: leve-o com `opentelemetry::context::FutureExt::with_context`.

## Exportar para um collector

Com `otlp_endpoint`, os spans saem por OTLP/gRPC em lote. Um endpoint
`https://` sempre usa TLS (raízes do sistema); fora isso, `insecure: true`
(padrão) é texto puro, o comum num collector dentro do cluster. O exportador
precisa de um runtime Tokio rodando:

```rust,no_run
use axum::Router;
use tempest_rust_sdk::api::{ServerOptions, TracingOptions, run_server, setup_tracing};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut options: TracingOptions = TracingOptions::new("orders");
    options.otlp_endpoint = Some("http://otel-collector:4317".to_owned());
    options.sample_ratio = 0.1;
    let (app, provider) = setup_tracing(Router::new(), options).expect("tracing");
    run_server(app, &ServerOptions::default()).await?;
    let _ = provider.shutdown();
    Ok(())
}
```

!!! warning "Encerre o provider"
    O exportador em lote guarda spans na memória. Chame
    `provider.shutdown()` depois que o servidor parar, ou os últimos spans se
    perdem; o Python faz isso num `atexit`.

## Testar com um exportador em memória

O provider do Rust fecha quando é montado, então o que o Python faz com
`provider.add_span_processor(...)` depois entra antes, por
`configure_provider`. Com `opentelemetry_sdk` e a feature `testing` dele nas
`dev-dependencies`:

```rust
use axum::Router;
use tempest_rust_sdk::api::opentelemetry_sdk::trace::InMemorySpanExporter;
use tempest_rust_sdk::api::{TracingOptions, setup_tracing};

let memory: InMemorySpanExporter = InMemorySpanExporter::default();
let exporter: InMemorySpanExporter = memory.clone();
let mut options: TracingOptions = TracingOptions::new("orders");
options.configure_provider = Some(Box::new(move |builder| builder.with_simple_exporter(exporter)));
let app: Router = Router::new();
let (app, _provider) = setup_tracing(app, options).unwrap();
# let _ = app;
assert!(memory.get_finished_spans().unwrap().is_empty());
```

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `setup_tracing` | Recebe o `app`, instrumenta no lugar e devolve o provider; avisa (`RuntimeWarning`) quando chamado do lifespan. | Recebe o `Router` e devolve `(Router, SdkTracerProvider)`; o router é um valor, então não existe "tarde demais". Processor extra entra por `configure_provider`. |
| Spans `http send` / `http receive` | Dois spans `INTERNAL` por requisição, um por evento ASGI. | Não existem: o tower não tem eventos ASGI. |
| Fim do span da requisição | Depois do último pedaço do corpo. | Quando a resposta (cabeçalho) volta; streaming longo fica fora da duração. |
| Propagador | O global (`OTEL_PROPAGATORS`, padrão `tracecontext,baggage`). | Sempre o `traceparent` W3C, com as regras do Python; `baggage` não é lido. |
| Evento `exception` | Com `exception.stacktrace`; o tipo leva o módulo fora dos builtins. | Sem stacktrace; o tipo é o nome curto do tipo Rust. Pânico que chega ao layer é `exception.type = "panic"`. |
| `ConsoleSpanExporter` | Atributos do resource na ordem de inserção. | Em ordem de chave: o resource do SDK Rust é um mapa de hash. `telemetry.sdk.language` é `rust`. |

## O que ainda não veio

- `sqlalchemy_engine` e `instrument_sqlalchemy_engine`: o SeaORM não tem
  instrumentação OpenTelemetry das consultas.
- `instrument_httpx`: o crate ainda não tem cliente HTTP.
- O tracing de `genai` e de `queue`: chegam com os módulos.

## Recapitulando

- `setup_tracing(app, TracingOptions::new("svc"))`, por último, liga o
  provider global e o span `SERVER` de cada requisição.
- O pai vem do `traceparent`; nome, atributos e status são os do Python.
- `Timed::run` abre o span da camada; o erro vira evento `exception`.
- Toda linha do `JsonFormatter` dentro de um span gravado leva `trace_id` e
  `span_id`.
- Sem `otlp_endpoint`, os spans vão para o stdout; com ele, para o collector.
  Chame `provider.shutdown()` no fim.
