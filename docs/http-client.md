# Cliente HTTP

`HttpClient` chama outros serviços com retry, circuit breaker por host e o
request id da requisição atual no header. É o porte do `HTTPClient` do
`tempest-fastapi-sdk`, sobre o `reqwest` com `rustls`. A política de retry
(`RetryPolicy`, `async_retry`) e o guard de egress (`EgressGuard`,
`is_public_address`) vêm junto.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["http"] }
```

A feature `http` é o extra `[http]` do Python. O módulo `retry` não pede
feature: no Python ele também não pede extra.

## Primeira chamada

O cliente é barato de clonar: os clones dividem o pool de conexões e os
breakers. Monte um no startup e guarde no estado da aplicação.

```rust,no_run
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions {
    base_url: "https://api.example.com/v1".to_owned(),
    timeout: 5.0,
    default_headers: vec![("Authorization".to_owned(), "Bearer abc".to_owned())],
    ..HttpClientOptions::default()
})?;

let response = client.get("/users/me", RequestOptions::default()).await?;
if response.is_success() {
    let me: serde_json::Value = response.json()?;
    println!("{me}");
}
# Ok(())
# }
```

Qualquer status volta como resposta: o `404` é seu para tratar. O cliente só
devolve `Err` quando não houve resposta (conexão recusada, timeout), quando o
breaker do host está aberto ou quando a URL não serve.

O caminho relativo entra no `base_url` como no `httpx`: o caminho base
termina sempre em `/`, e a barra inicial do relativo cai. Com base
`https://api.example.com/v1`, tanto `"/users"` quanto `"users"` vão para
`https://api.example.com/v1/users`.

## Corpo, query e headers

`RequestOptions` junta o que o `httpx` recebe por keyword:

```rust,no_run
use serde_json::json;
use tempest_rust_sdk::http_client::{FilePart, HttpClient, HttpClientOptions, RequestBody, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions::default())?;

client
    .post(
        "https://api.example.com/orders",
        RequestOptions {
            body: Some(RequestBody::Json(json!({"sku": "A-1", "qty": 2}))),
            headers: vec![("Idempotency-Key".to_owned(), "k-1".to_owned())],
            ..RequestOptions::default()
        },
    )
    .await?;

client
    .get(
        "https://api.example.com/search",
        RequestOptions {
            params: Some(vec![("q".to_owned(), "café com leite".to_owned())]),
            timeout: Some(2.0),
            ..RequestOptions::default()
        },
    )
    .await?;

client
    .post(
        "https://api.example.com/upload",
        RequestOptions {
            body: Some(RequestBody::Multipart {
                data: vec![("title".to_owned(), "Relatório".to_owned())],
                files: vec![("file".to_owned(), FilePart::new("q1.pdf", b"%PDF-1.4".to_vec()))],
            }),
            ..RequestOptions::default()
        },
    )
    .await?;
# Ok(())
# }
```

| Python | Rust |
| --- | --- |
| `json=` | `RequestBody::Json`: JSON compacto, acento sem escape, `application/json` |
| `data=` | `RequestBody::Form`: `application/x-www-form-urlencoded` |
| `data=` + `files=` | `RequestBody::Multipart`: o tipo de cada arquivo sai da extensão |
| `content=` | `RequestBody::Content` (`Bytes`, ou `Stream` para um corpo que só se lê uma vez) |
| `params=` | `params`: **substitui** a query que já vinha na URL, como no `httpx` 0.28 |
| `timeout=` | `timeout`, em segundos |

!!! warning "`params` troca a query inteira"
    `client.get("/search?page=2", RequestOptions { params: Some(vec![...]), .. })`
    manda só os `params`: o `page=2` some. É o que o `httpx` 0.28 faz, e o
    contrato fixa. Ponha tudo em `params`, ou tudo na URL.

## Retry e backoff

`RetryPolicy` diz quantas tentativas e quanto esperar entre elas:
`backoff_initial_seconds * 2 ** (tentativa - 1)`, com teto em
`backoff_max_seconds`.

```rust
use std::num::NonZeroU32;
use tempest_rust_sdk::retry::RetryPolicy;

let policy: RetryPolicy = RetryPolicy::default();
assert_eq!(policy.max_attempts, NonZeroU32::new(3).unwrap());
let waits: Vec<f64> = (1..=6).map(|attempt| policy.sleep_for(attempt)).collect();
assert_eq!(waits, [0.5, 1.0, 2.0, 4.0, 8.0, 8.0]);
assert!(policy.retries_status(503));
assert!(!policy.retries_status(404));
```

O cliente tenta de novo quando:

- a conexão não abriu (`HttpClientError::Connect`);
- a resposta não chegou no `timeout` (`HttpClientError::ReadTimeout`), se
  `retry_on_read_timeout` estiver ligado;
- o status está em `retry_statuses` (`429`, `500`, `502`, `503`, `504` por
  padrão). Na última tentativa, a resposta com esse status volta como
  resposta.

Outro `4xx` nunca é repetido. Um corpo `RequestContent::Stream` vai uma vez
só: repetir mandaria um corpo já consumido. O `Retry-After` não é lido; quem
manda é a política, como no Python.

`async_retry` aplica a mesma curva a qualquer operação assíncrona. Quem diz
o que é transitório é você:

```rust
use std::num::NonZeroU32;
use tempest_rust_sdk::retry::{AsyncRetryOptions, RetryPolicy, async_retry};

# tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
let policy: RetryPolicy = RetryPolicy {
    max_attempts: NonZeroU32::new(4).unwrap(),
    backoff_initial_seconds: 0.001,
    ..RetryPolicy::default()
};
let mut calls: u32 = 0;
let connected: Result<&str, std::io::Error> = async_retry(
    &policy,
    |error: &std::io::Error| error.kind() == std::io::ErrorKind::ConnectionRefused,
    &AsyncRetryOptions::named("broker"),
    || {
        calls += 1;
        let attempt: u32 = calls;
        async move {
            if attempt < 3 {
                Err(std::io::ErrorKind::ConnectionRefused.into())
            } else {
                Ok("up")
            }
        }
    },
)
.await;
assert_eq!(connected.unwrap(), "up");
assert_eq!(calls, 3);
# });
```

Cada nova tentativa loga um `WARNING`
(`async_retry: broker failed on attempt 1/4 (...); retrying in 0.00s`) e a
desistência um `ERROR`, as linhas do Python. O erro devolvido é o último, não
um embrulho.

!!! tip "Teste sem esperar"
    `HttpClientOptions::sleep` e `AsyncRetryOptions::sleep` recebem o sleep
    do backoff, e `HttpClientOptions::clock` o relógio do breaker. Num teste,
    injete um sleep que só anota o tempo pedido: o contrato do SDK roda
    assim, sem esperar backoff nenhum.

## Circuit breaker

Cada host tem um breaker. Depois de `failure_threshold` chamadas seguidas
que falharam (padrão `5`), ele abre e recusa chamadas para aquele host por
`recovery_seconds` (padrão `30`), com `HttpClientError::CircuitOpen`, sem
tocar a rede. Passado o tempo, a próxima chamada vai (meio-aberto): sucesso
fecha o circuito e zera a conta; falha abre de novo na hora.

Conta como falha a chamada que terminou sem resposta e a que terminou num
status de `retry_statuses` depois de esgotar as tentativas. `404` e outros
`4xx` não contam: o host respondeu. `failure_threshold: 0` desliga o breaker.

```rust,no_run
use tempest_rust_sdk::http_client::{HttpClient, HttpClientError, HttpClientOptions, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions {
    failure_threshold: 3,
    recovery_seconds: 10.0,
    ..HttpClientOptions::default()
})?;
match client.get("https://flaky.example.com/", RequestOptions::default()).await {
    Err(HttpClientError::CircuitOpen(open)) => eprintln!("{open}"),
    Err(other) => eprintln!("falhou: {other}"),
    Ok(response) => println!("{}", response.status),
}
# Ok(())
# }
```

## Request id

Dentro de `with_request_id` (o `RequestIdMiddleware` do `api` já faz isso
por requisição), toda chamada leva o id em `X-Request-ID`, para o log do
serviço chamado bater com o seu. Header explícito na chamada vence;
`propagate_request_id: false` desliga; `request_id_header` troca o nome.

## Streaming

`stream` devolve as linhas do corpo (NDJSON, SSE cru); `stream_bytes`, os
pedaços como chegam (áudio, download). A abertura passa pelo mesmo retry e
breaker; status final fora de `2xx` vira `HttpClientError::Status`, com o
corpo de um `4xx`/`5xx`.

```rust,no_run
use serde_json::json;
use tempest_rust_sdk::http_client::reqwest::Method;
use tempest_rust_sdk::http_client::{HttpClient, HttpClientOptions, RequestBody, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let client: HttpClient = HttpClient::new(HttpClientOptions::default())?;
let mut lines = client
    .stream(
        Method::POST,
        "https://llm.example.com/generate",
        RequestOptions {
            body: Some(RequestBody::Json(json!({"prompt": "oi"}))),
            ..RequestOptions::default()
        },
    )
    .await?;
while let Some(line) = lines.next_line().await {
    println!("{}", line?);
}
# Ok(())
# }
```

Uma falha antes da primeira linha entregue reabre a requisição; depois dela,
a falha volta para você, porque repetir duplicaria o que já foi lido.

## Guard de egress

URL que outra pessoa escolheu (webhook de assinante, imagem por link, feed)
não pode apontar para dentro da sua rede: `169.254.169.254` é o endpoint de
metadados da nuvem, `10.0.0.5:6379` é o seu Redis. `is_public_address` diz o
que é público, com as tabelas do `ipaddress` do Python 3.13:

```rust
use tempest_rust_sdk::http_client::is_public_address;

assert_eq!(is_public_address("8.8.8.8"), Ok(true));
assert_eq!(is_public_address("169.254.169.254"), Ok(false));
assert_eq!(is_public_address("100.64.0.1"), Ok(false));
assert_eq!(is_public_address("::ffff:127.0.0.1"), Ok(false));
assert!(is_public_address("localhost").is_err());
```

`EgressGuard` aplica a regra a uma URL. `pin_destination` é a checagem que o
Python repete em cada consumidor (`_pin_destination`): esquema `http`/`https`,
IP literal público, e nome cujo DNS responde **só** com endereços públicos.

```rust
use std::net::IpAddr;
use std::sync::Arc;
use tempest_rust_sdk::http_client::reqwest::Url;
use tempest_rust_sdk::http_client::{EgressGuard, EgressGuardOptions, Resolver};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let resolver: Resolver = Arc::new(|host: String| {
    Box::pin(async move {
        let address: &str = if host == "internal.example.com" { "10.0.0.5" } else { "93.184.216.34" };
        Ok(vec![address.parse::<IpAddr>().unwrap()])
    })
});
let guard = EgressGuard::new(EgressGuardOptions { allow_private_networks: false, resolver });

let public = Url::parse("https://example.com/feed").unwrap();
assert_eq!(guard.pin_destination(&public).await.unwrap(), Some("93.184.216.34".parse().unwrap()));

let internal = Url::parse("http://internal.example.com/").unwrap();
assert!(guard.pin_destination(&internal).await.is_err());
assert!(guard.pin_destination(&Url::parse("file:///etc/passwd").unwrap()).await.is_err());
# });
```

No Rust o guard também entra no cliente: com `HttpClientOptions::egress`, ele
vira o resolvedor de DNS do `reqwest`. Toda conexão vai para um endereço que
o guard acabou de validar, da mesma resposta de DNS: um DNS que muda entre a
checagem e a conexão (DNS rebinding) não chega a abrir socket. IP literal
privado é recusado antes de qualquer conexão, e o cliente com guard ignora
proxy de ambiente.

```rust,no_run
use tempest_rust_sdk::http_client::{EgressGuard, HttpClient, HttpClientError, HttpClientOptions, RequestOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let untrusted: HttpClient = HttpClient::new(HttpClientOptions {
    egress: Some(EgressGuard::default()),
    ..HttpClientOptions::default()
})?;
let outcome = untrusted.get("http://169.254.169.254/latest/meta-data", RequestOptions::default()).await;
assert!(matches!(outcome, Err(HttpClientError::BlockedDestination(_))));
# Ok(())
# }
```

!!! danger "As lacunas das tabelas do Python"
    As tabelas são as do Python, inclusive as lacunas: NAT64
    (`64:ff9b::a9fe:a9fe` chega em `169.254.169.254` por um gateway NAT64),
    IPv4-compatível (`::127.0.0.1`) e site-local (`fec0::/10`) passam como
    públicos nos dois SDKs. A correção sai nos dois juntos, para a tabela
    continuar igual.

## Diferente do Python

- `max_attempts` é `NonZeroU32`: o `HTTPClient(max_attempts=0)` que no Python
  é `AssertionError` não compila.
- Timeout de conexão é `Connect`: repetido e contado no breaker. No Python o
  `ConnectTimeout` não é repetido nem conta, então um host que engole o SYN
  nunca abre o breaker.
- Conexão derrubada sem resposta (`RemoteProtocolError` e afins no `httpx`,
  `HttpClientError::Transport` aqui) não é repetida em nenhum dos dois, mas
  no Rust conta no breaker.
- O breaker usa o host da URL já montada. No Python ele concatena
  `base_url + url`: `"health"` com base que tem porta dá `InvalidURL`, e sem
  porta a chave vira `api.x.comhealth`.
- `stream` com `404` não conta no breaker, como no `request`; no Python
  conta.
- O corpo é um enum (`RequestBody`), um tipo por vez; o `httpx` aceita
  quatro keywords e usa a primeira.
- `stream` decodifica sempre UTF-8 (com substituição); o `httpx` lê o
  `charset` do `Content-Type`.
- `HttpClientError` agrupa as classes do `httpx`: `Connect` (`ConnectError`,
  `ConnectTimeout`), `ReadTimeout`, `Transport` (o resto do
  `TransportError`), `Status` (`HTTPStatusError`), `InvalidUrl`.
- `egress` no cliente é superfície nova: no Python cada consumidor chama o
  `_pin_destination` privado à mão e o `HTTPClient` não tem guard.
- O parâmetro `transport=` do Python não existe; o teste de contrato usa um
  servidor HTTP falso em processo.

## Recapitulando

- `HttpClient` com `base_url`, headers padrão, timeout e `RequestOptions`
  por chamada.
- `RetryPolicy` dá a curva; `async_retry` a aplica a qualquer operação.
- O breaker por host abre depois de `failure_threshold` falhas seguidas.
- `stream`/`stream_bytes` para corpo longo.
- URL de terceiro passa pelo `EgressGuard`.
