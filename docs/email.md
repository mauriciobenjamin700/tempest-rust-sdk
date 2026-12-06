# E-mail

`EmailUtils` envia e-mail por SMTP: uma mensagem transacional com `send`, a
mesma mensagem para muitos endereços com `send_many`. É o porte do
`EmailUtils` do `tempest-fastapi-sdk`, sobre o `lettre`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["email", "settings"] }
```

A feature `email` é o extra `[email]` do Python. As exceções
(`IntegrationDisabledException`, `EmailDeliveryException`) e o
`EmailSettings` não pedem a feature: o primeiro vem com a raiz do crate, o
segundo com a `settings`.

## O mailer vem do settings

`EmailSettings` lê as variáveis `SMTP_*` e `EMAIL_ENABLED`, e
`email_utils()` monta o mailer que elas descrevem:

```rust
use tempest_rust_sdk::settings::{BaseAppSettings, EmailSettings, SettingsSources};

let settings = EmailSettings::load_from(
    SettingsSources::new()
        .with_env("SMTP_HOST", "smtp.example.org")
        .with_env("SMTP_PORT", "465")
        .with_env("SMTP_USE_SSL", "true")
        .with_env("SMTP_USE_TLS", "false")
        .with_env("SMTP_FROM_ADDR", "no-reply@example.org")
        .without_env_file(),
)
.unwrap();

let mailer = settings.email_utils();
assert_eq!(mailer.host, "smtp.example.org");
assert_eq!(mailer.port, 465);
assert!(mailer.use_tls());
assert!(!mailer.use_starttls());
```

| Variável | Default | O que faz |
| --- | --- | --- |
| `EMAIL_ENABLED` | `true` | `false` desliga o envio: toda chamada responde `503 INTEGRATION_DISABLED` |
| `SMTP_HOST` | `localhost` | servidor SMTP |
| `SMTP_PORT` | `587` | `587` com STARTTLS, `465` com TLS direto |
| `SMTP_USERNAME` / `SMTP_PASSWORD` | vazio | login; sem usuário não há login |
| `SMTP_FROM_ADDR` | `noreply@example.com` | `From` padrão |
| `SMTP_USE_TLS` | `true` | STARTTLS depois de conectar |
| `SMTP_USE_SSL` | `false` | TLS desde o primeiro byte |
| `SMTP_TIMEOUT_SECONDS` | `30.0` | timeout de cada passo |

Com `ENV=production` o settings recusa a configuração de desenvolvimento:
Mailpit/MailHog no host, loopback na porta 1025, `localhost` sem usuário,
remetente vazio ou em domínio reservado (`example.com`, `.test`, ...) e modo
TLS que contradiz a porta. `EMAIL_ENABLED=false` pula a regra e põe `"email"`
em `disabled_integrations()`.

## Enviar

`send` abre uma conexão, faz login se houver usuário, envia e fecha. Texto
puro, HTML alternativo, `cc`, `bcc`, `reply_to` e anexos vão no
`SendOptions`:

```rust,no_run
use tempest_rust_sdk::email::{EmailAttachment, EmailUtils, EmailUtilsOptions, SendOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let mailer = EmailUtils::new("smtp.example.org", 587, "no-reply@example.org", EmailUtilsOptions::default());
let invoice = EmailAttachment::new("fatura.pdf", b"%PDF-1.4".to_vec(), None).unwrap();

mailer
    .send(
        ["ana@example.org"],
        "Sua fatura",
        "Segue a fatura do mês.",
        SendOptions {
            html: Some("<p>Segue a fatura do mês.</p>".to_owned()),
            attachments: vec![invoice],
            ..SendOptions::default()
        },
    )
    .await
    .unwrap();
# }
```

Qualquer falha da operação (host fora, timeout, TLS, login, remetente ou
todos os destinatários recusados, endereço que não se lê) vira
`EmailDeliveryException`: `503 EMAIL_UNAVAILABLE`, com o detalhe no log e
não na resposta.

```rust
use tempest_rust_sdk::email::{EmailUtils, EmailUtilsOptions, SendOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let mailer = EmailUtils::new(
    "smtp.example.org",
    587,
    "no-reply@example.org",
    EmailUtilsOptions { enabled: false, ..EmailUtilsOptions::default() },
);
let error = mailer
    .send(["ana@example.org"], "Oi", "Olá", SendOptions::default())
    .await
    .unwrap_err();
assert_eq!(error.status_code, 503);
assert_eq!(error.code, "INTEGRATION_DISABLED");
# }
```

!!! warning "STARTTLS é oportunista"
    Como no `aiosmtplib`, com `use_starttls` o mailer só sobe para TLS se o
    servidor oferecer `STARTTLS` — assim o Mailpit de desenvolvimento
    funciona. Em produção, use a porta 465 com `SMTP_USE_SSL=true` se a rede
    até o servidor não é confiável.

## Anexos

`EmailAttachment::new` valida como o dataclass do Python: nome vazio, quebra
de linha, NUL, `/` ou `\` no nome são recusados, e o `content_type`
explícito precisa ser um `type/subtype` sem parâmetro. Sem `content_type`, o
tipo sai da extensão, pela tabela embutida do `mimetypes` do Python:

```rust
use tempest_rust_sdk::email::EmailAttachment;

let pdf = EmailAttachment::new("Relatorio.PDF", Vec::new(), None).unwrap();
assert_eq!(pdf.resolved_content_type(), "application/pdf");

let packed = EmailAttachment::new("dump.tar.gz", Vec::new(), None).unwrap();
assert_eq!(packed.resolved_content_type(), "application/octet-stream");

assert!(EmailAttachment::new("a\r\nBcc: x@y", Vec::new(), None).is_err());
```

`EmailAttachment::from_path` lê o arquivo do disco.

## Envio em massa

`send_many` manda uma mensagem por destinatário (ninguém vê o endereço do
outro), em lotes de `batch_size` sobre uma conexão cada, com no máximo
`max_concurrency` lotes ao mesmo tempo. A recusa de um destinatário não
derruba a chamada: vai para o `BulkEmailReport`, `5xx` em `permanent`
(remova o endereço) e `4xx` em `transient` (tente de novo).

```rust,no_run
use tempest_rust_sdk::email::{BulkEmailReport, EmailUtils, EmailUtilsOptions, SendManyOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let mailer = EmailUtils::new("smtp.example.org", 587, "no-reply@example.org", EmailUtilsOptions::default());
let report: BulkEmailReport = mailer
    .send_many(["ana@example.org", "bia@example.org"], "Novidades", "...", SendManyOptions::default())
    .await
    .unwrap();
for failed in &report.permanent {
    println!("remover {}", failed.email);
}
# }
```

## Templates

`render_template` renderiza um template Jinja com o `minijinja`, com o escape
de HTML do Jinja2 (`&#39;`, `&#34;`) para `.html`, `.htm` e `.xml`. Procura
primeiro em `template_dir/<locale>/`, depois em `template_dir/`, depois nos
e-mails de auth embutidos (`activation.html`, `password_reset.html`, ...), os
mesmos arquivos do Python: o HTML sai igual byte a byte.

```rust
use serde_json::json;
use tempest_rust_sdk::email::{EmailUtils, EmailUtilsOptions};

let mailer = EmailUtils::new(
    "localhost".to_owned(),
    25,
    "noreply@example.org".to_owned(),
    EmailUtilsOptions::default(),
);
let html: String = mailer
    .render_template(
        "activation.html",
        &json!({"user": {"email": "ana@example.org"}, "activation_url": "https://app.io/a", "expires_at_str": "x"}),
        Some("pt-BR"),
    )
    .unwrap();
assert!(html.contains("Ativar conta"));
```

## Diferente do Python

- Nome de exibição com acento (`"Ana Ção <ana@example.org>"`) é enviado. No
  Python, contra servidor sem `SMTPUTF8`, o `send` falha com `503`.
- Endereço que o `lettre` não lê não chega ao servidor: `send` responde
  `503`, `send_many` o lista em `permanent` com `501 5.1.3 Bad recipient
  address syntax`. O Python o entrega ao servidor como veio.
- O `503` sai no log em `ERROR` (o handler loga todo `5xx` assim); o Python
  loga em `WARNING`.
- O tipo do anexo vem só da tabela embutida; o Python também lê o
  `/etc/mime.types` da máquina.
- `batch_size` e `max_concurrency` são `NonZeroUsize`: o zero que no Python é
  `ValueError` não compila.
- Anexo é sempre bytes em memória (`from_path` lê o arquivo); o Python
  aceita um `Path` no lugar do conteúdo.

## Recapitulando

- `EmailSettings` lê `SMTP_*`; `email_utils()` monta o mailer.
- `send` para uma mensagem, `send_many` para muitas, com relatório.
- Falha da operação é `503 EMAIL_UNAVAILABLE`; integração desligada é
  `503 INTEGRATION_DISABLED`.
- `EmailAttachment` valida o nome e adivinha o tipo pela extensão.
