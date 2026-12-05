# Alertas

Quando a API responde um `5xx`, alguém precisa saber antes do cliente
reclamar. O módulo `alerts` manda um alerta para os admins, uma vez por
defeito e por janela, sem nunca virar um segundo erro. É o porte do
`tempest_fastapi_sdk.alerts`.

São três peças, cada uma trocável:

- `AlertNotifier` decide se o alerta sai: uma entrega por *fingerprint* por
  janela e um teto de entregas por origem por janela.
- `EmailAlertChannel` entrega como e-mail em texto puro, por qualquer
  `AdminMailer`. Outro `AlertChannel` (push, webhook de chat) entra no mesmo
  lugar.
- `static_recipients` (o `ALERT_EMAILS`) ou um provedor seu dizem quem
  recebe.

O módulo está sempre compilado. A parte que lê uma requisição que falhou
(`server_error_alert`, `make_server_error_alert`) pede a feature `api`, e o
`AlertSettings` pede a feature `settings`:

```toml
[dependencies]
tempest-rust-sdk = { version = "0.1", features = ["api", "settings"] }
```

## O mailer

O canal de e-mail não fala SMTP: ele chama um `AdminMailer`, um trait de um
método só. O utilitário de e-mail do SDK o implementa; num teste, um fake
basta:

```rust
use std::sync::{Arc, Mutex};
use tempest_rust_sdk::alerts::AdminMailer;
use tempest_rust_sdk::core::{BoxError, BoxFuture};

#[derive(Default)]
struct FakeMailer {
    sent: Mutex<Vec<(Vec<String>, String, String)>>,
}

impl AdminMailer for FakeMailer {
    fn send<'a>(&'a self, to: &'a [String], subject: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        self.sent.lock().unwrap().push((to.to_vec(), subject.to_owned(), body.to_owned()));
        Box::pin(async { Ok(()) })
    }
}
```

## Primeiro alerta

Monte o notifier com o canal e os destinatários, e passe o
`make_server_error_alert` como `on_server_error` do
`register_exception_handlers`:

```rust
use std::sync::{Arc, Mutex};
use axum::{Router, routing::get};
use tempest_rust_sdk::alerts::{
    AdminMailer, AlertNotifier, AlertNotifierOptions, EmailAlertChannel, EmailAlertChannelOptions,
    MakeServerErrorAlertOptions, make_server_error_alert, static_recipients,
};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, RequestIdMiddleware, register_exception_handlers};
use tempest_rust_sdk::core::{BoxError, BoxFuture};

# #[derive(Default)]
# struct FakeMailer {
#     sent: Mutex<Vec<(Vec<String>, String, String)>>,
# }
# impl AdminMailer for FakeMailer {
#     fn send<'a>(&'a self, to: &'a [String], subject: &'a str, body: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
#         self.sent.lock().unwrap().push((to.to_vec(), subject.to_owned(), body.to_owned()));
#         Box::pin(async { Ok(()) })
#     }
# }
let mailer: Arc<FakeMailer> = Arc::new(FakeMailer::default());
let notifier: AlertNotifier = AlertNotifier::new(
    Arc::new(EmailAlertChannel::new(mailer.clone(), EmailAlertChannelOptions::default())),
    static_recipients(&["ops@example.com"]),
    AlertNotifierOptions {
        environment: Some("production".to_owned()),
        ..AlertNotifierOptions::default()
    },
)
.unwrap();

async fn boom() -> &'static str {
    panic!("token=abc exploded")
}

let routes: Router = Router::new().route("/users/{user_id}", get(boom));
let app: Router = register_exception_handlers(
    routes,
    ExceptionHandlerOptions {
        on_server_error: Some(make_server_error_alert(notifier, MakeServerErrorAlertOptions::default())),
        ..ExceptionHandlerOptions::default()
    },
)
.layer(RequestIdMiddleware::default());
```

Um `GET /users/42` que entra em pânico responde o `500` de sempre ao
cliente e, numa task à parte, manda este e-mail:

```text
Assunto: [ALERT] [production] 500 GET /users/{user_id}: panic

500 GET /users/{user_id}: panic

token=[REDACTED] exploded

source: api_server_error
environment: production
occurred_at: 2026-03-04T05:06:07.000890+00:00
status: 500
method: GET
route: /users/{user_id}
exception: panic
request_id: 6f1c...
fingerprint: 3d22db07e424dd5e
```

`occurred_at` e `request_id` variam a cada requisição. O *fingerprint* é
`fingerprint_of(&["api", "panic", "GET", "/users/{user_id}"])`.

O que entra e o que fica de fora:

- **A rota, não o path.** O alerta leva o template `/users/{user_id}`, nunca
  `/users/42`: o path concreto carrega identificador (às vezes um token) e
  partiria um defeito num *fingerprint* por id.
- **A mensagem passa pela redação.** E-mail, `Bearer`, JWT e pares
  `chave=valor` sensíveis viram `[REDACTED]`. Troque a política com
  `MakeServerErrorAlertOptions::policy`.
- **Nunca entram** headers, query string, corpo e endereço do cliente.
- **Texto puro de propósito.** O corpo carrega a mensagem do erro;
  renderizar como HTML transformaria uma mensagem montada por um atacante
  em markup na caixa do admin.

O `on_server_error` dispara nos três caminhos de `5xx` (pânico, `AppError`
com status `5xx`, status `5xx` sem corpo) e nunca num `4xx`. Ele roda depois
da resposta, numa task própria: não atrasa nem altera o que o cliente
recebe, e um `Err` dele só vai para o log.

## Só alguns status

`statuses` limita os status que alertam. Um `502` de um gateway que cai toda
madrugada pode ficar de fora:

```rust
use std::collections::HashSet;
use tempest_rust_sdk::alerts::MakeServerErrorAlertOptions;

let options = MakeServerErrorAlertOptions {
    statuses: Some(HashSet::from([500, 503])),
    ..MakeServerErrorAlertOptions::default()
};
```

## Deduplicação e teto

Dois contadores decidem se o alerta sai:

- **Por *fingerprint*.** A primeira ocorrência dentro de `window_seconds`
  (15 minutos por padrão) é entregue; as outras são contadas e chegam como
  `suppressed` na próxima entrega do mesmo *fingerprint*: "suppressed: 37
  earlier occurrence(s) of this fingerprint were not e-mailed".
- **Por origem.** No máximo `max_per_window` (20) entregas por janela,
  somando todos os *fingerprints* da mesma `AlertSourceEnum`. Um incidente
  que derruba cem rotas manda vinte e-mails, não cem. O teto é por origem de
  propósito: o endpoint de erro do app é público, e um teto compartilhado
  deixaria qualquer um gastar a janela com relatórios `fatal` e calar o
  próximo `5xx` de verdade da API.

O *fingerprint* de um `5xx` é tipo do erro + método + template da rota: o
mesmo bug na mesma rota deduplica; o mesmo erro em outra rota é outro
alerta.

Os contadores moram num `ThrottleBackend`. O padrão é em memória, que conta
**por processo**: com vários workers, cada um entrega a sua primeira
ocorrência. Passe um backend compartilhado em `AlertNotifierOptions::backend`
para dividir os contadores. Quando esse backend falha, o notifier passa a
contar na memória dele em vez de perder o alerta ou mandar um e-mail por
erro: o momento em que o Redis cai é o momento em que toda requisição falha.

Nada no notifier falha para fora. `notify` devolve `true` quando o canal
aceitou e `false` quando estava desligado, deduplicado, sem destinatário ou
quando algo falhou (logado no target `tempest.alerts`).

## Um alerta seu

Uma falha que o SDK não vê (uma task, um consumidor de fila) monta o próprio
`AlertSchema`. `dispatch` agenda a entrega sem esperar; `drain` espera as
pendentes, num teste ou no desligamento:

```rust
use std::sync::{Arc, Mutex};
use tempest_rust_sdk::alerts::{
    AlertChannel, AlertNotifier, AlertNotifierOptions, AlertSchema, AlertSourceEnum, fingerprint_of,
    static_recipients,
};
use tempest_rust_sdk::core::{BoxError, BoxFuture};

#[derive(Default)]
struct Keep(Mutex<Vec<AlertSchema>>);

impl AlertChannel for Keep {
    fn send<'a>(&'a self, alert: &'a AlertSchema, _recipients: &'a [String]) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0.lock().unwrap().push(alert.clone());
        Box::pin(async { Ok(()) })
    }
}

# tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
let channel: Arc<Keep> = Arc::new(Keep::default());
let notifier = AlertNotifier::new(
    channel.clone(),
    static_recipients(&["ops@example.com"]),
    AlertNotifierOptions::default(),
)
.unwrap();
let mut alert = AlertSchema::new(
    AlertSourceEnum::ApiServerError,
    fingerprint_of(&["import", "nightly"]),
    "Nightly import failed",
    "3 files rejected",
)
.unwrap();
alert.details.insert("job".to_owned(), "nightly-import".to_owned());
notifier.dispatch(alert.clone()).unwrap();
notifier.dispatch(alert).unwrap();
notifier.drain().await;
assert_eq!(channel.0.lock().unwrap().len(), 1);
# });
```

## Configuração

O `AlertSettings` é o fragmento de settings dos alertas:

| Variável | Default | O quê |
| --- | --- | --- |
| `ALERT_ENABLED` | `false` | Liga os alertas. |
| `ALERT_EMAILS` | `[]` | Destinatários, em JSON (`'["ops@example.com"]'`). |
| `ALERT_WINDOW_SECONDS` | `900` | Janela de silêncio por *fingerprint* (`> 0`). |
| `ALERT_MAX_PER_WINDOW` | `20` | Teto por janela, por origem (`>= 1`). |
| `ALERT_SUBJECT_PREFIX` | `[ALERT]` | Começo de todo assunto, para filtro de e-mail. |
| `ALERT_APP_MIN_SEVERITY` | `fatal` | Menor severidade de relatório do app que alerta. |

`alert_kwargs()` e `email_alert_kwargs()` levam os valores para as opções
do notifier e do canal; complete o resto com a sintaxe de atualização de
struct:

```rust
use std::sync::Arc;
use tempest_rust_sdk::alerts::{
    AdminMailer, AlertNotifier, AlertNotifierOptions, EmailAlertChannel, static_recipients,
};
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::settings::{AlertSettings, BaseAppSettings, SettingsSources};

struct Discard;

impl AdminMailer for Discard {
    fn send<'a>(&'a self, _to: &'a [String], _subject: &'a str, _body: &'a str) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

let settings: AlertSettings = AlertSettings::load_from(
    SettingsSources::new()
        .with_env("ALERT_ENABLED", "true")
        .with_env("ALERT_EMAILS", r#"["ops@example.com"]"#),
)
.unwrap();
let notifier = AlertNotifier::new(
    Arc::new(EmailAlertChannel::new(Arc::new(Discard), settings.email_alert_kwargs().into())),
    static_recipients(&settings.alert_emails),
    AlertNotifierOptions {
        environment: Some("production".to_owned()),
        ..settings.alert_kwargs().into()
    },
)
.unwrap();
assert!(notifier.enabled());
```

Com `ALERT_ENABLED` desligado, `disabled_integrations()` lista `"alerts"`.

## Sentry

O `make_sentry_before_send` mora no `core` e é assunto da página
[Core](core.md#sentry): ele esconde credencial **pelo valor** em todo evento
que vai para o Sentry.

## Diferente do Python

| Onde | Python | Rust |
| --- | --- | --- |
| `kind` do erro (`exception` e *fingerprint*) | Nome pontuado da classe da exceção (`app.errors.PaymentError`). | Rust não tem classe de exceção: `"panic"` num pânico, o `code` num `AppError`, `"HTTPException"` num status `5xx` sem corpo. A mensagem segue o `str(exc)` do Python (`"502: Gateway down"`). |
| `traceback` do alerta | Até 20 frames `arquivo:linha in função` (`frames_of`). | Vazio: o pânico não traz backtrace utilizável. `frames_of` e `ALERT_TRACEBACK_MAX_FRAMES` não existem. |
| `redact_exception` | Troca o texto de erro de banco antes de ler a mensagem. | Não existe: o `AppError` que chega ao handler já é a mensagem pública. |
| `on_server_error` | Recebe `(request, exc)`. | Recebe um `ServerError`: método, path, template da rota, status, tipo, mensagem e request id. |
| `dispatch` fora de um loop | `RuntimeError`. | `Err(TryCurrentError)`. |
| `window_seconds` negativo | `ValueError`. | O tipo é `u64`: não compila. |

## O que ainda não veio

- `app_error_alert` e o `ALERT_APP_MIN_SEVERITY` em uso: chegam com o
  `app_errors`.
- `admin_recipients`, que lê os admins ativos da tabela de usuários: chega
  com o model de usuário.
- O `EmailUtils` concreto (SMTP) que implementa `AdminMailer`.

## Recapitulando

- `AlertNotifier` + `EmailAlertChannel` + `static_recipients`, e o
  `make_server_error_alert` como `on_server_error`.
- Um alerta por *fingerprint* por janela; as repetições chegam como
  `suppressed`; teto por origem.
- A rota vai como template e a mensagem passa pela redação.
- Backend compartilhado para vários workers; se ele cair, conta na memória.
- `AlertSettings` traz o `ALERT_*` do `.env`.
