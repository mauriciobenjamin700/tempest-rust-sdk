# Core: logging, redação e request id

O módulo `core` vem sempre compilado, sem feature, como o pacote `core` do
Python vem sempre instalado. Ele traz quatro coisas:

- **logging JSON** sobre `tracing`, com a mesma linha do `JSONFormatter`
  Python: mesmas chaves, mesma ordem, mesmo timestamp, mesmos separadores;
- **redação** de e-mail, token, JWT e credenciais de URL antes que cheguem
  ao log;
- o **request id** do request em andamento, que toda linha de log carrega;
- o `before_send` do **Sentry**, que esconde credencial pelo valor.

Um teste de contrato compara cada linha com a que o Python grava, byte a
byte.

## Primeiro log

Chame `configure_logging` uma vez, no início do `main`, e use as macros do
`tracing` normalmente:

```rust
use tempest_rust_sdk::core::{LoggingOptions, configure_logging};

configure_logging(LoggingOptions {
    file_output: false,
    ..LoggingOptions::default()
})
.unwrap();

tracing::info!(order_id = 7, "Pedido criado");
```

A saída no stdout:

```json
{"timestamp": "2026-12-05T20:09:57.280555Z", "level": "INFO", "logger": "meu_servico", "message": "Pedido criado", "order_id": 7}
```

- `logger` é o *target* do evento: o caminho do módulo, ou o que você passar
  em `target: "..."`.
- Cada campo do evento (`order_id = 7`) vira uma chave no topo do JSON, como
  o `extra=` do Python.
- Os separadores são os do `json.dumps` do Python (`", "` e `": "`), e um
  float sai como o `repr` do Python (`1e-05`, `2.0`).

!!! info "Mesmos padrões do Python"
    Sem `file_output: false`, a chamada também grava em `logs/`: um arquivo
    por nível (`debug.log` … `critical.log`, cada um só com o seu nível) e
    `500.log` só com as falhas que o handler de 500 marca com o campo
    `http_500`. Os arquivos giram a cada ~10 MB e guardam 5 cópias
    (`DEFAULT_LOG_MAX_BYTES`, `DEFAULT_LOG_BACKUP_COUNT`), na mesma regra do
    `RotatingFileHandler`.

### As opções

`LoggingOptions` tem os mesmos nomes dos kwargs do Python:

| Campo | Padrão | O que faz |
| --- | --- | --- |
| `level` | `LogLevel::Info` | Nível mínimo. |
| `json_output` | `true` | `false` troca o stdout por `"<hora> <NÍVEL> <logger> <mensagem>"`. Os arquivos continuam JSON. |
| `logger_name` | `None` | Configura só os eventos daquele target e dos filhos (`nome.filho`, `nome::filho`). |
| `log_dir` | `Some("logs")` | Onde ficam os arquivos. |
| `stdout` / `file_output` | `true` / `true` | Os dois desligados é erro: o serviço ficaria cego. |
| `max_bytes` / `backup_count` | `10_000_000` / `5` | Rotação por tamanho; `max_bytes: 0` desliga. |
| `rotate_when` / `rotate_interval` | `None` / `1` | Rotação por tempo, no lugar da de tamanho. |
| `redact` | `None` | Uma `RedactionPolicy` aplicada a todo evento. |

Chamar de novo para o mesmo `logger_name` **substitui** a configuração
anterior e fecha os arquivos dela. `configure_root_once` só configura na
primeira vez; `reinitialize_logging` zera essa trava.

!!! warning "Uma pasta que não abre não derruba o boot"
    Se `log_dir` não pode ser criada (disco somente leitura, container
    endurecido), os arquivos ficam de fora, um aviso sai no stdout e o
    serviço segue. É o comportamento do Python.

## O request id em toda linha

Dentro de um request que passou pelo
[`RequestIdMiddleware`](api.md#request-id), toda linha ganha `request_id`
logo depois de `message`, sem você passar nada. Fora do middleware, use
`with_request_id`:

```rust
use tempest_rust_sdk::core::{get_request_id, with_request_id};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let id: Option<String> = with_request_id("req-42".to_owned(), async {
    tracing::info!("dentro do escopo");
    get_request_id()
})
.await;
assert_eq!(id.as_deref(), Some("req-42"));
# });
```

!!! tip "Tarefa nova não herda o id"
    O id mora num task-local do tokio. Um `tokio::spawn` começa sem ele:
    embrulhe o futuro do spawn em `with_request_id`.

## Escondendo segredos

Um serviço que lida com dado pessoal não pode deixar e-mail, token ou código
de verificação no log, inclusive nos logs que ele não escreveu. Ligue a
redação com a política padrão:

```rust
use tempest_rust_sdk::core::{LoggingOptions, RedactionPolicy, configure_logging};

configure_logging(LoggingOptions {
    file_output: false,
    redact: Some(RedactionPolicy::default()),
    ..LoggingOptions::default()
})
.unwrap();

tracing::info!(password = "hunter2", "Login de a@b.com");
```

```json
{"timestamp": "...", "level": "INFO", "logger": "meu_servico", "message": "Login de [REDACTED]", "password": "[REDACTED]"}
```

A política faz duas coisas juntas:

- **Chaves sensíveis.** Campo cujo nome, em minúsculas e com `-` virando
  `_`, *contém* um fragmento de `DEFAULT_REDACT_KEYS` (`password`, `token`,
  `secret`, `authorization`, `email`…) tem o valor trocado inteiro. As
  mesmas chaves valem no texto livre: `password=hunter2` vira
  `password=[REDACTED]`.
- **Padrões de texto.** JWT, `Bearer <credencial>`, e-mail e o token das
  rotas de capacidade do SDK (`/password-reset/<token>`) somem de qualquer
  string.

### Ajustando ao seu domínio

```rust
use fancy_regex::Regex;
use tempest_rust_sdk::core::{RedactionPolicy, RedactionPolicyOptions};

let policy: RedactionPolicy = RedactionPolicy::new(RedactionPolicyOptions {
    extra_keys: vec!["cpf".to_owned()],
    exact_keys: vec!["code".to_owned()],
    extra_patterns: vec![Regex::new(r"\d{3}\.\d{3}\.\d{3}-\d{2}").unwrap()],
    ..RedactionPolicyOptions::default()
});

assert_eq!(policy.redact_text("cpf 123.456.789-01"), "cpf [REDACTED]");
assert_eq!(policy.redact_text("code=9 status_code=200"), "code=[REDACTED] status_code=200");
```

- `extra_keys` e `extra_patterns` **somam** aos padrões; `keys` e `patterns`
  os substituem.
- `exact_keys` compara por igualdade: `code` esconde `code`, mas não
  `status_code`. Use para nome curto que um fragmento pegaria demais.
- Os padrões são `fancy_regex::Regex` (o crate é reexportado em
  `tempest_rust_sdk::core::fancy_regex`), então aceitam *lookaround* como o
  `re` do Python.

### Fora do log

A política também serve para um payload que vai sair do processo:

```rust
use serde_json::{Value, json};
use tempest_rust_sdk::core::RedactionPolicy;

let policy: RedactionPolicy = RedactionPolicy::default();
let event: Value = json!({"user": {"email": "a@b.com", "id": 1}});
assert_eq!(policy.redact_value(&event), json!({"user": {"email": "[REDACTED]", "id": 1}}));

let mut payload: Value = json!({"headers": {"Authorization": "Bearer abc"}});
policy.redact_in_place(&mut payload);
assert_eq!(payload, json!({"headers": {"Authorization": "[REDACTED]"}}));
```

`redact_value` devolve uma cópia e, abaixo de oito níveis, redige o resto
como texto. `redact_in_place` altera o valor e não tem limite de
profundidade.

### URLs de capacidade

`redact_capability_url` esconde só o que o próprio SDK põe em URL: o token de
`/activate/{token}`, `/password-reset/{token}`, `/email-change/{token}` e
`/email-verify/{token}`, e o valor de `signature=` e `*token=` na query.

```rust
use tempest_rust_sdk::core::{RedactCapabilityUrlOptions, redact_capability_url};

let options: RedactCapabilityUrlOptions = RedactCapabilityUrlOptions::default();
assert_eq!(redact_capability_url("/auth/password-reset/abc123", &options), "/auth/password-reset/[REDACTED]");
assert_eq!(redact_capability_url("/auth/password-reset/request", &options), "/auth/password-reset/request");
assert_eq!(redact_capability_url("expires=60&signature=deadbeef", &options), "expires=60&signature=[REDACTED]");
```

O [`AccessLogMiddleware`](api.md#access-log) aplica essa função ao path e à
query de todo request.

## Usando só o formatter

`JsonFormatter` também funciona sem `configure_logging`, como um layer do
`tracing_subscriber`, para quem já monta o próprio subscriber:

```rust
use tracing_subscriber::Registry;
use tracing_subscriber::layer::SubscriberExt;
use tempest_rust_sdk::core::{JsonFormatter, RedactionFilter};

let layer = JsonFormatter::with_redaction(RedactionFilter::default()).layer(std::io::stdout);
let subscriber = Registry::default().with(layer);
tracing::subscriber::with_default(subscriber, || {
    tracing::warn!(token = "abc", "Cuidado");
});
```

## Tempo por camada

`Timed` é o `@timed` do Python: mede uma operação de uma camada, soma a
duração no acumulador da requisição e loga
`"<camada>.<op> <resultado> <ms>ms"` com os campos `layer`, `op`,
`duration_ms` (3 casas), `outcome` (`"ok"` ou `"error"`) e, no erro,
`error` com o nome do tipo do erro. Sucesso abaixo do `threshold_ms` é
somado mas não logado; erro sempre é.

```rust
use tempest_rust_sdk::core::{Timed, with_layer_timings};

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let service: Timed = Timed::new("service").unwrap().threshold_ms(5.0).unwrap();
let ((), timings) = with_layer_timings(async {
    let total: Result<u64, std::io::Error> = service.run("count", async { Ok(3) }).await;
    assert_eq!(total.unwrap(), 3);
})
.await;
assert_eq!(timings[0].0, "service");
# });
```

Com a feature `otel`, cada `run` abre também um span `"<camada>.<op>"` do
OpenTelemetry, e a linha do log leva o `trace_id` e o `span_id` dele: veja
[Rastreamento](otel.md).

Com `AccessLogOptions { include_layer_timings: true, .. }`, o access log
liga o acumulador em cada requisição e acrescenta à linha
`"layers": {"service_ms": 2.5, "repository_ms": 0.375}`. Um teste de
contrato compara as linhas com as do Python, com o relógio fixo nos dois
lados.

!!! tip "Campo JSON aninhado"
    Campo do `tracing` é escalar. Um campo `<chave>_json` com um documento
    JSON válido sai aninhado em `<chave>`: é assim que o `layers` chega ao
    JSON. Use o mesmo sufixo para um `extra=` estruturado seu.

## Rotação por tempo

`rotate_when` troca a rotação por tamanho pela de tempo, como o
`TimedRotatingFileHandler` do Python com `utc=True`: `S`, `M`, `H`, `D`,
`midnight` ou `W0`–`W6` (`W0` é segunda), em qualquer caixa, a cada
`rotate_interval` unidades. O arquivo girado leva o início do intervalo no
nome (`info.log.2026-12-05`) e só os `backup_count` mais novos ficam.

```rust
use tempest_rust_sdk::core::{LoggingOptions, validate_rotate_when};

let options: LoggingOptions = LoggingOptions {
    rotate_when: Some("midnight".to_owned()),
    rotate_interval: 1,
    ..LoggingOptions::default()
};
assert_eq!(options.max_bytes, 10_000_000);
assert!(validate_rotate_when("w7").is_err());
```

Valor fora da lista faz o `configure_logging` devolver
`LoggingConfigError::InvalidRotateWhen` antes de abrir arquivo. Um teste de
contrato gira os arquivos com o relógio fixo e compara nomes e conteúdo com
os que o Python deixa no disco, em dez cenários.

## Sentry

O scrubber do Sentry esconde um valor pelo **nome da chave**. Credencial sem
chave própria passa: com as variáveis de frame ligadas, os headers de um
request aparecem nos `vars` como lista de pares, e o token chega ao Sentry
em texto claro. `make_sentry_before_send` monta um `before_send` que passa
uma `RedactionPolicy` por **toda string** do evento, em qualquer
profundidade, sem mudar o formato do evento:

```rust
use serde_json::{Value, json};
use tempest_rust_sdk::core::{SENTRY_FILTERED, make_sentry_before_send};

let before_send = make_sentry_before_send(None);
let event: Value = before_send.call(json!({
    "message": "Authorization: Bearer abc123",
    "exception": {"values": [{"stacktrace": {"frames": [{"vars": {
        "headers": [["b'authorization'", "b'Bearer eyJ0eXAi.eyJzdWIi.c2ln'"]],
        "token": "abc",
    }}]}}]},
    "_meta": {"token": {"": {"rem": [["!limit", "x"]]}}},
}));
assert_eq!(event["message"], "Authorization: [Filtered]");
let vars: &Value = &event["exception"]["values"][0]["stacktrace"]["frames"][0]["vars"];
assert_eq!(vars["headers"][0][1], "b'Bearer [Filtered]'");
assert_eq!(vars["token"], SENTRY_FILTERED);
assert_eq!(event["_meta"]["token"][""]["rem"][0][0], "!limit");
```

- O padrão é a política default (e-mail, `Bearer`, JWT, URL de capacidade)
  mais o `SECRET_KEY_PATTERN` (`sk_live_...`), escrita como `[Filtered]`, o
  mesmo texto do scrubber do Sentry. Passe `Some(policy)` para trocar.
- O `_meta` do topo (as anotações do SDK do Sentry) fica intocado e volta
  por último, como no Python.
- `call` recebe e devolve o evento em JSON. Para um tipo `serde`, como o
  `Event` do crate `sentry`, use `redact`, que serializa, redige e lê de
  volta; no `before_send`, descarte o evento quando ele falhar, em vez de
  mandar sem redação: `before_send.redact(event).ok()`.

O crate não depende do `sentry`, assim como o Python não importa o
`sentry_sdk`: o callback só precisa do formato do evento. Um teste de
contrato compara onze eventos, com a ordem das chaves, com a saída do
Python.

`AppErrorSeverityEnum` (`info` < `warning` < `error` < `fatal`) e os
defaults `DEFAULT_ALERT_*` também moram no `core`; quem os usa é a página
[Alertas](alerts.md).

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| Níveis | `CRITICAL`; sem `TRACE`. | O `tracing` não tem `CRITICAL` e tem `TRACE`. `WARN` sai como `"WARNING"`, `TRACE` como `"TRACE"`; `LogLevel::Critical` existe para um `LogRecord` montado à mão. |
| `replacement` da redação | Passa pelo `re.sub` como modelo: `\o` derruba a chamada e `\n` vira quebra de linha em parte do texto. | Literal: `$` e `\` não significam nada. |
| `set_request_id` / `clear_request_id` | Liga e desliga uma `ContextVar`. | `with_request_id(id, futuro)`: o task-local só existe num escopo. |
| `\w`, `\s` e `\b` dos padrões | Os do `re` do Python. | Os padrões do SDK escrevem as classes do Python por extenso (letra, número ou `_`; espaço Unicode mais `\x1c`–`\x1f`). Num padrão seu, valem as classes do `fancy-regex`. |
| Padrão que estoura o *backtracking* | Trava a thread. | O `fancy-regex` desiste, e o texto inteiro vira `[REDACTED]`. |
| `@timed` / `instrument_layer` | Decorator de função e de classe (envolve todo método público, inclusive os herdados). | `Timed::run` em volta de cada futuro; Rust não tem decorator de classe. O span do OpenTelemetry vem com a feature `otel` ([Rastreamento](otel.md)); o erro precisa de `Display`. |
| `error` do `@timed` | Nome da classe da exceção. | Nome do tipo do `Err`. |
| `make_sentry_before_send` | Genérico em qualquer `Mapping`; `tuple`, `set` e `bytes` mantêm o tipo. | Recebe `serde_json::Value`; `redact` cobre qualquer tipo `serde` pelo JSON. |

## O que ainda não veio

- A chave `exception` com o traceback: chega com a camada de operação
  (0.5). O `trace_id` / `span_id` do OpenTelemetry já vêm com a feature
  `otel` ([Rastreamento](otel.md)).
- `enums`, `docs_locale` e `typed`.

## Recapitulando

- `configure_logging(LoggingOptions::default())` no início do `main`: stdout
  JSON, um arquivo por nível, `500.log` e rotação.
- Campo do evento vira chave do JSON; `request_id` entra sozinho dentro de um
  request.
- `redact: Some(RedactionPolicy::default())` esconde e-mail, token, JWT e
  chave sensível de toda linha.
- `Timed` mede uma camada; `include_layer_timings` põe o resumo no access log.
- `RedactionPolicy` também redige um `serde_json::Value` fora do log.
