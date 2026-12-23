# Webhooks

Dois lados do mesmo HMAC. Na entrada, `WebhookSignatureVerifier` confere a
assinatura que o provedor (Stripe, GitHub, um parceiro) manda num header, e o
extractor `VerifiedWebhook` faz isso na rota do axum. Na saída,
`WebhookSender` assina um evento JSON com o mesmo verificador e entrega com
retry. É o porte do `tempest_fastapi_sdk.api.webhooks`; assinatura, headers
e corpo são comparados byte a byte com o Python.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["api", "http"] }
```

O verificador vem com qualquer uma das duas features. O extractor pede `api`;
o sender pede `http`.

## Assinar e conferir

O verificador guarda o segredo e a forma da assinatura: algoritmo
(`Sha256` por padrão), codificação (hex minúsculo ou base64), header e um
prefixo opcional, como o `sha256=` do GitHub.

```rust
use tempest_rust_sdk::webhooks::{
    SignatureEncoding, WebhookAlgorithm, WebhookSignatureVerifier, WebhookSignatureVerifierOptions,
};

let github = WebhookSignatureVerifier::new(
    "whsec_test_secret",
    WebhookSignatureVerifierOptions {
        header_name: "X-Hub-Signature-256".to_owned(),
        prefix: "sha256=".to_owned(),
        ..WebhookSignatureVerifierOptions::default()
    },
)
.unwrap();
let body: &[u8] = br#"{"event":"order.paid"}"#;
let signature: String = github.expected(body);
assert_eq!(signature, "168070fde1db7be3dd8accc0ec5b217f25e62ef13f3809f7c44d3166bf15a59e");
assert!(github.verify(body, &format!("sha256={signature}")));
assert!(github.verify(body, &signature));
assert!(!github.verify(body, &signature.to_uppercase()));

let base64 = WebhookSignatureVerifier::new(
    "whsec_test_secret",
    WebhookSignatureVerifierOptions {
        algorithm: WebhookAlgorithm::Sha512,
        encoding: SignatureEncoding::Base64,
        ..WebhookSignatureVerifierOptions::default()
    },
)
.unwrap();
assert!(base64.expected(body).ends_with("=="));
```

A comparação é em tempo constante. Segredo vazio ou só com espaço é recusado
na construção: um HMAC com chave vazia é um valor que qualquer um calcula, e
um verificador montado de uma variável de ambiente esquecida aceitaria toda
entrega forjada.

```rust
use tempest_rust_sdk::webhooks::{WebhookSignatureVerifier, WebhookSignatureVerifierOptions};

let error = WebhookSignatureVerifier::new("  ", WebhookSignatureVerifierOptions::default()).unwrap_err();
assert_eq!(error.to_string(), "webhook signing secret must not be empty");
```

## Na rota: `VerifiedWebhook`

O `verifier.dependency(...)` do Python vira um extractor. A configuração vai
numa `Extension(WebhookVerification)` e o handler recebe os bytes crus do
corpo, já conferidos, para ele mesmo interpretar:

```rust
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Extension, Router};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::webhooks::{
    VerifiedWebhook, WebhookSignatureVerifier, WebhookSignatureVerifierOptions, WebhookVerification,
    WebhookVerificationOptions,
};
use tower::ServiceExt;

async fn paid(VerifiedWebhook(body): VerifiedWebhook) -> String {
    format!("{} bytes", body.len())
}

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let verifier = WebhookSignatureVerifier::new("whsec_test_secret", WebhookSignatureVerifierOptions::default()).unwrap();
let signature: String = verifier.expected(b"{}");
let app: Router = register_exception_handlers(
    Router::new()
        .route("/hooks/payments", post(paid))
        .layer(Extension(WebhookVerification::new(verifier, WebhookVerificationOptions::default()))),
    ExceptionHandlerOptions::default(),
);

let signed = Request::post("/hooks/payments").header("X-Signature", signature).body(Body::from("{}")).unwrap();
assert_eq!(app.clone().oneshot(signed).await.unwrap().status(), StatusCode::OK);

let forged = Request::post("/hooks/payments").header("X-Signature", "abc").body(Body::from("{}")).unwrap();
assert_eq!(app.oneshot(forged).await.unwrap().status(), StatusCode::UNAUTHORIZED);
# });
```

Assinatura ausente, vazia ou errada responde `401 UNAUTHORIZED` com
`"Invalid webhook signature"` (troque em `error_message`). O corpo passa pelo
extractor `Bytes` do axum, então o `DefaultBodyLimit` do router vale. Sem a
`Extension`, a rota responde `500`: é erro de montagem, não do cliente.

## Janela de replay

A assinatura cobre só o corpo: uma entrega capturada continua válida para
sempre. Com `timestamp_header`, o extractor também exige um timestamp Unix
(segundos, lido como o `float()` do Python) a no máximo `max_age_seconds`
(padrão `300`) do relógio, para os dois lados, absorvendo diferença de
relógio:

```rust
use tempest_rust_sdk::webhooks::WebhookVerificationOptions;

let options = WebhookVerificationOptions {
    timestamp_header: Some("X-Webhook-Timestamp".to_owned()),
    max_age_seconds: 300,
    ..WebhookVerificationOptions::default()
};
assert_eq!(options.error_message, "Invalid webhook signature");
```

!!! warning "O timestamp não é assinado"
    O header do timestamp também não entra no HMAC, então a janela barra o
    replay oportunista, não quem reescreve o header. Provedor que assina
    `timestamp.corpo` (o Stripe) se confere com `verifier.verify(...)` sobre
    esses bytes, no handler.

## Enviar: `WebhookSender`

O sender serializa o payload como o `json.dumps(..., separators=(",", ":"))`
do Python (não ASCII escapado), assina com o verificador e faz o `POST` com
os headers de evento, id da entrega e timestamp:

```rust
use serde_json::json;
use tempest_rust_sdk::webhooks::{
    WebhookSendOptions, WebhookSender, WebhookSenderOptions, WebhookSignatureVerifier,
    WebhookSignatureVerifierOptions,
};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let signer = WebhookSignatureVerifier::new("whsec_test_secret", WebhookSignatureVerifierOptions::default())?;
let sender = WebhookSender::new(WebhookSenderOptions {
    signer: Some(signer),
    ..WebhookSenderOptions::default()
})?;

let delivery = sender
    .send(
        "https://subscriber.example.com/hooks",
        "order.paid",
        &json!({"id": "8c5e", "total": 4200}),
        WebhookSendOptions::default(),
    )
    .await;
if !delivery.delivered {
    eprintln!("{} falhou após {} tentativas: {:?}", delivery.delivery_id, delivery.attempts, delivery.error);
}

let results = sender
    .send_many(
        vec![
            ("https://a.example.com/hook".to_owned(), json!({"n": 1})),
            ("https://b.example.com/hook".to_owned(), json!({"n": 2})),
        ],
        "batch",
    )
    .await;
assert_eq!(results.len(), 2);
# Ok(())
# }
```

| Header | Padrão | Conteúdo |
| --- | --- | --- |
| `event_header` | `X-Webhook-Event` | o tipo do evento |
| `id_header` | `X-Webhook-Id` | `uuid4().hex`, o mesmo em toda tentativa |
| `timestamp_header` | `X-Webhook-Timestamp` | segundos Unix, inteiro |
| `header_name` do `signer` | `X-Signature` | prefixo + assinatura |

Erro de conexão, timeout, `5xx` e `429` são repetidos até `max_attempts`
(padrão `3`), esperando `backoff_base * 2 ** (tentativa - 1)` segundos
(`0.5`, `1.0`, ...). Outro `4xx` e qualquer `3xx` encerram a entrega na hora;
redirect nunca é seguido. O `send` não devolve `Err`: o `WebhookDelivery`
diz se entregou, o último status e o último erro (`"HTTP 503"`,
`"ConnectError: ..."`), para você enfileirar de novo.

Header extra em `WebhookSendOptions::headers` vai junto, menos o que tiver o
nome de um header do próprio sender, em qualquer caixa: um extra não troca o
evento, o tipo do corpo nem a assinatura.

## Assinante não escolhe a sua rede

A URL de entrega é do assinante, e o sender a chama de dentro da sua rede.
Por isso o sender nasce com o guard de egress ligado
(`allow_private_networks: false`): IP literal privado nem é tentado
(`attempts == 0`), e nome é resolvido pelo guard, que recusa a resposta com
qualquer endereço privado e entrega ao `reqwest` só o endereço validado. Um
DNS que troca de resposta entre a checagem e a conexão não muda o destino.

```rust
use serde_json::json;
use tempest_rust_sdk::webhooks::{WebhookSendOptions, WebhookSender, WebhookSenderOptions};

# tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
let sender = WebhookSender::new(WebhookSenderOptions::default()).unwrap();
let delivery = sender
    .send("http://169.254.169.254/latest/meta-data", "e", &json!({}), WebhookSendOptions::default())
    .await;
assert!(!delivery.delivered);
assert_eq!(delivery.attempts, 0);
assert_eq!(
    delivery.error.as_deref(),
    Some("destination not allowed: http://169.254.169.254/latest/meta-data")
);
# });
```

`allow_private_networks: true` desliga a checagem de endereço, para
entregar a serviços internos que você mesmo cadastra. As regras de endereço
estão em [Cliente HTTP](http-client.md#guard-de-egress).

## Diferente do Python

- `WebhookAlgorithm` fecha os algoritmos em SHA-1 e SHA-2 (`sha1`, `sha224`,
  `sha256`, `sha384`, `sha512`), o que os provedores usam. O Python aceita
  qualquer nome do `hashlib` (MD5, SHA-3, BLAKE2).
- Assinatura com caractere não ASCII responde `401`. No Python o
  `hmac.compare_digest` levanta `TypeError`: `500`.
- O sender nasce com guard de egress. O do Python posta em qualquer
  endereço, inclusive no endpoint de metadados da nuvem, e o cliente `httpx`
  injetado pode seguir redirect.
- O sender é dono do seu cliente HTTP (é onde o guard mora); o Python recebe
  um `httpx.AsyncClient`.
- Header extra com o nome de um header do sender em outra caixa
  (`x-webhook-event`, `content-type`, `X-SIGNATURE`) é descartado. No Python
  ele vai **junto**, antes do header verdadeiro, e o receptor que lê o
  primeiro valor vê o falso.
- O texto do erro de transporte é o do `reqwest`; a classe segue o `httpx`
  (`ConnectError`, `ReadTimeout`), e o resto sai como `TransportError`.
- O `RSAWebhookSignatureVerifier` é `RsaWebhookSignatureVerifier` e pede a
  feature `openpix`, a única que o usa. A chave é lida ao criar o verificador:
  uma chave inválida falha ali, e não como assinatura que nunca bate. A
  RUSTSEC-2023-0071 do crate `rsa` é sobre a chave privada, que não entra aqui.

## Recapitulando

- `WebhookSignatureVerifier`: `expected` assina, `verify` confere em tempo
  constante.
- `VerifiedWebhook` + `Extension(WebhookVerification)` protege a rota; o
  timestamp limita o replay.
- `WebhookSender` assina, entrega com retry e devolve um `WebhookDelivery`.
- O guard de egress do sender protege a sua rede da URL do assinante.
