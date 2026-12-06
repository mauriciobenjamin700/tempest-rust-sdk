# E-mail

`EmailUtils` sends e-mail over SMTP: one transactional message with `send`,
the same message to many addresses with `send_many`. It is the port of
`tempest-fastapi-sdk`'s `EmailUtils`, on top of `lettre`.

```toml
[dependencies]
tempest-rust-sdk = { version = "0.0.0", features = ["email", "settings"] }
```

The `email` feature is Python's `[email]` extra. The exceptions
(`IntegrationDisabledException`, `EmailDeliveryException`) and
`EmailSettings` do not need it: the former come with the crate root, the
latter with `settings`.

## The mailer comes from the settings

`EmailSettings` reads the `SMTP_*` and `EMAIL_ENABLED` variables, and
`email_utils()` builds the mailer they describe:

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

| Variable | Default | What it does |
| --- | --- | --- |
| `EMAIL_ENABLED` | `true` | `false` turns sending off: every call answers `503 INTEGRATION_DISABLED` |
| `SMTP_HOST` | `localhost` | SMTP server |
| `SMTP_PORT` | `587` | `587` with STARTTLS, `465` with direct TLS |
| `SMTP_USERNAME` / `SMTP_PASSWORD` | empty | login; no username means no login |
| `SMTP_FROM_ADDR` | `noreply@example.com` | default `From` |
| `SMTP_USE_TLS` | `true` | STARTTLS after connecting |
| `SMTP_USE_SSL` | `false` | TLS from the first byte |
| `SMTP_TIMEOUT_SECONDS` | `30.0` | timeout of each step |

With `ENV=production` the settings refuse a development setup:
Mailpit/MailHog as host, loopback on port 1025, `localhost` without a
username, an empty sender or one on a reserved domain (`example.com`,
`.test`, ...) and a TLS mode that contradicts the port. `EMAIL_ENABLED=false`
skips the rule and puts `"email"` in `disabled_integrations()`.

## Sending

`send` opens a connection, logs in when there is a username, sends and
closes. Plain text, alternative HTML, `cc`, `bcc`, `reply_to` and
attachments go in `SendOptions`:

```rust,no_run
use tempest_rust_sdk::email::{EmailAttachment, EmailUtils, EmailUtilsOptions, SendOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let mailer = EmailUtils::new("smtp.example.org", 587, "no-reply@example.org", EmailUtilsOptions::default());
let invoice = EmailAttachment::new("invoice.pdf", b"%PDF-1.4".to_vec(), None).unwrap();

mailer
    .send(
        ["ana@example.org"],
        "Your invoice",
        "Here is this month's invoice.",
        SendOptions {
            html: Some("<p>Here is this month's invoice.</p>".to_owned()),
            attachments: vec![invoice],
            ..SendOptions::default()
        },
    )
    .await
    .unwrap();
# }
```

Any failure of the operation (host down, timeout, TLS, login, sender or
every recipient refused, an address that cannot be parsed) becomes
`EmailDeliveryException`: `503 EMAIL_UNAVAILABLE`, with the detail in the
log and not in the response.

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
    .send(["ana@example.org"], "Hi", "Hello", SendOptions::default())
    .await
    .unwrap_err();
assert_eq!(error.status_code, 503);
assert_eq!(error.code, "INTEGRATION_DISABLED");
# }
```

!!! warning "STARTTLS is opportunistic"
    As in `aiosmtplib`, with `use_starttls` the mailer upgrades to TLS only
    when the server offers `STARTTLS`, so the development Mailpit works. In
    production, use port 465 with `SMTP_USE_SSL=true` when the network to the
    server is not trusted.

## Attachments

`EmailAttachment::new` validates as the Python dataclass does: an empty name,
a line break, NUL, `/` or `\` in the name are refused, and an explicit
`content_type` must be a `type/subtype` without parameters. Without
`content_type`, the type comes from the extension, through Python's built-in
`mimetypes` table:

```rust
use tempest_rust_sdk::email::EmailAttachment;

let pdf = EmailAttachment::new("Report.PDF", Vec::new(), None).unwrap();
assert_eq!(pdf.resolved_content_type(), "application/pdf");

let packed = EmailAttachment::new("dump.tar.gz", Vec::new(), None).unwrap();
assert_eq!(packed.resolved_content_type(), "application/octet-stream");

assert!(EmailAttachment::new("a\r\nBcc: x@y", Vec::new(), None).is_err());
```

`EmailAttachment::from_path` reads the file from disk.

## Bulk sending

`send_many` sends one message per recipient (nobody sees another address),
in batches of `batch_size` over one connection each, with at most
`max_concurrency` batches at once. A recipient's refusal does not fail the
call: it lands in the `BulkEmailReport`, `5xx` in `permanent` (remove the
address) and `4xx` in `transient` (try again).

```rust,no_run
use tempest_rust_sdk::email::{BulkEmailReport, EmailUtils, EmailUtilsOptions, SendManyOptions};

# #[tokio::main(flavor = "current_thread")]
# async fn main() {
let mailer = EmailUtils::new("smtp.example.org", 587, "no-reply@example.org", EmailUtilsOptions::default());
let report: BulkEmailReport = mailer
    .send_many(["ana@example.org", "bia@example.org"], "News", "...", SendManyOptions::default())
    .await
    .unwrap();
for failed in &report.permanent {
    println!("remove {}", failed.email);
}
# }
```

## Templates

`render_template` renders a Jinja template with `minijinja`, with Jinja2's
HTML escaping (`&#39;`, `&#34;`) for `.html`, `.htm` and `.xml`. It looks in
`template_dir/<locale>/` first, then `template_dir/`, then the bundled auth
e-mails (`activation.html`, `password_reset.html`, ...), the same files as
Python: the HTML comes out byte for byte the same.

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
        Some("en-US"),
    )
    .unwrap();
assert!(html.contains("Activate account"));
```

## Different from Python

- A display name with accents (`"Ana Ção <ana@example.org>"`) is sent. In
  Python, against a server without `SMTPUTF8`, `send` fails with `503`.
- An address `lettre` cannot parse never reaches the server: `send` answers
  `503`, `send_many` lists it in `permanent` with `501 5.1.3 Bad recipient
  address syntax`. Python hands it to the server as given.
- The `503` is logged at `ERROR` (the handler logs every `5xx` so); Python
  logs it at `WARNING`.
- The attachment type comes from the built-in table only; Python also reads
  the machine's `/etc/mime.types`.
- `batch_size` and `max_concurrency` are `NonZeroUsize`: the zero that is a
  `ValueError` in Python does not compile.
- An attachment is always bytes in memory (`from_path` reads the file);
  Python accepts a `Path` in place of the content.

## Recap

- `EmailSettings` reads `SMTP_*`; `email_utils()` builds the mailer.
- `send` for one message, `send_many` for many, with a report.
- A failed operation is `503 EMAIL_UNAVAILABLE`; a disabled integration is
  `503 INTEGRATION_DISABLED`.
- `EmailAttachment` validates the name and guesses the type from the
  extension.
