//! Transactional e-mail over SMTP.
//!
//! Port of `tempest_fastapi_sdk.utils.email`, behind the `email` feature, as
//! the Python `[email]` extra. [`EmailUtils`] sends one message
//! ([`send`](EmailUtils::send)) or the same message to many recipients over
//! a few reused connections ([`send_many`](EmailUtils::send_many)). The
//! MIME message is built by `lettre`; the SMTP conversation is the one
//! `aiosmtplib` holds, compared command by command with the Python SDK in
//! `tests/email_contract.rs`.
//!
//! Every transport failure answers `503 EMAIL_UNAVAILABLE`
//! ([`EmailDeliveryException`]); a mailer
//! built with `enabled: false` answers `503 INTEGRATION_DISABLED`
//! ([`IntegrationDisabledException`])
//! before building anything.

mod attachment;
mod bundled;
mod message;
mod smtp;
mod templates;

use std::fmt;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Semaphore;
use tokio::task::JoinSet;

pub use attachment::{AttachmentError, DEFAULT_ATTACHMENT_CONTENT_TYPE, EmailAttachment};
pub use templates::{EmailTemplates, TemplateError};

use crate::exceptions::{AppError, EmailDeliveryException, IntegrationDisabledException};
use message::{Draft, Outgoing};
use smtp::{Endpoint, Outcome, Refusal, Session, TransportFailure};

/// Recipients served by one SMTP connection in [`EmailUtils::send_many`].
///
/// Larger means fewer handshakes and a longer-lived connection, which some
/// providers close on a schedule of their own.
pub const DEFAULT_BULK_BATCH_SIZE: usize = 500;

/// Connections open at once during [`EmailUtils::send_many`]: what a
/// provider answers with throttling when unbounded.
pub const DEFAULT_BULK_CONCURRENCY: usize = 32;

/// SMTP codes at or above this are permanent (`5xx`) refusals.
const PERMANENT_FLOOR: u16 = 500;

/// The reply a server gives to an address it cannot parse (Postfix's),
/// used when the address is refused before the connection.
const BAD_ADDRESS: (u16, &str) = (501, "5.1.3 Bad recipient address syntax");

/// The constructor arguments of [`EmailUtils`] after the host, port and
/// sender: the Python keyword arguments, with their defaults.
#[derive(Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the flags are the Python keyword arguments, one each"
)]
pub struct EmailUtilsOptions {
    /// Auth username. Both [`send`](EmailUtils::send) and
    /// [`send_many`](EmailUtils::send_many) log in whenever it is set (with
    /// an empty password if none).
    pub username: Option<String>,
    /// Auth password.
    pub password: Option<String>,
    /// TLS from the first byte (SMTPS, port 465). Default `false`.
    pub use_tls: bool,
    /// Upgrade with `STARTTLS` after connecting (port 587). Opportunistic
    /// unless `require_tls` is set. Ignored with `use_tls`. Default `true`.
    pub use_starttls: bool,
    /// Refuse to send when the server does not negotiate TLS. Default
    /// `false`.
    pub require_tls: bool,
    /// Socket timeout of each step. Default 30 seconds.
    pub timeout: Duration,
    /// `false` builds a mailer for an integration switched off by
    /// `EMAIL_ENABLED=false`: every send answers
    /// [`IntegrationDisabledException`]. Default `true`.
    pub enabled: bool,
    /// Directory of the project's templates, searched before the bundled
    /// auth e-mails by [`render_template`](EmailUtils::render_template).
    /// Default `None`.
    pub template_dir: Option<PathBuf>,
}

impl Default for EmailUtilsOptions {
    fn default() -> Self {
        Self {
            username: None,
            password: None,
            use_tls: false,
            use_starttls: true,
            require_tls: false,
            timeout: Duration::from_secs(30),
            enabled: true,
            template_dir: None,
        }
    }
}

impl fmt::Debug for EmailUtilsOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailUtilsOptions")
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("use_tls", &self.use_tls)
            .field("use_starttls", &self.use_starttls)
            .field("require_tls", &self.require_tls)
            .field("timeout", &self.timeout)
            .field("enabled", &self.enabled)
            .field("template_dir", &self.template_dir)
            .finish()
    }
}

/// Options of [`EmailUtils::send`]: the Python keyword arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendOptions {
    /// HTML alternative of the body.
    pub html: Option<String>,
    /// `Cc` recipients.
    pub cc: Vec<String>,
    /// `Bcc` recipients: in the envelope, never in the headers.
    pub bcc: Vec<String>,
    /// Files to attach. Read one from disk with
    /// [`EmailAttachment::from_path`].
    pub attachments: Vec<EmailAttachment>,
    /// The `Reply-To` header.
    pub reply_to: Option<String>,
    /// Overrides the mailer's sender for this message.
    pub from_addr: Option<String>,
}

/// Options of [`EmailUtils::send_many`]: the Python keyword arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendManyOptions {
    /// HTML alternative of the body.
    pub html: Option<String>,
    /// The `Reply-To` header.
    pub reply_to: Option<String>,
    /// Overrides the mailer's sender.
    pub from_addr: Option<String>,
    /// Recipients per connection. Default [`DEFAULT_BULK_BATCH_SIZE`].
    pub batch_size: NonZeroUsize,
    /// Connections open at once. Default [`DEFAULT_BULK_CONCURRENCY`].
    pub max_concurrency: NonZeroUsize,
}

impl Default for SendManyOptions {
    fn default() -> Self {
        Self {
            html: None,
            reply_to: None,
            from_addr: None,
            batch_size: NonZeroUsize::new(DEFAULT_BULK_BATCH_SIZE).unwrap_or(NonZeroUsize::MIN),
            max_concurrency: NonZeroUsize::new(DEFAULT_BULK_CONCURRENCY)
                .unwrap_or(NonZeroUsize::MIN),
        }
    }
}

/// One address a bulk send could not deliver to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedRecipient {
    /// The address, as given.
    pub email: String,
    /// SMTP reply code, when the server gave one.
    pub code: Option<u16>,
    /// The server's reply text, verbatim.
    pub message: String,
}

/// What a bulk send did, split by what the caller should do next: `5xx`
/// means the mailbox does not exist (prune), `4xx` means full or
/// greylisted (requeue).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkEmailReport {
    /// Messages the server accepted.
    pub delivered: usize,
    /// `5xx` refusals: prune these addresses.
    pub permanent: Vec<FailedRecipient>,
    /// `4xx` refusals (and refusals without a code): retry these.
    pub transient: Vec<FailedRecipient>,
}

impl BulkEmailReport {
    /// How many recipients did not receive the message.
    #[must_use]
    pub fn failed(&self) -> usize {
        self.permanent.len() + self.transient.len()
    }

    /// File a refusal by its code. A missing code is transient: retrying a
    /// dead address is the safe error, pruning a live one is not.
    fn classify(&mut self, failure: FailedRecipient) {
        if failure.code.is_some_and(|code| code >= PERMANENT_FLOOR) {
            self.permanent.push(failure);
        } else {
            self.transient.push(failure);
        }
    }
}

/// Send transactional e-mail over SMTP: the Python `EmailUtils`.
///
/// Each [`send`](Self::send) opens its own connection (connect, optional
/// `STARTTLS`, login, quit). [`send_many`](Self::send_many) reuses one
/// connection per batch.
///
/// ```no_run
/// use tempest_rust_sdk::email::{EmailUtils, EmailUtilsOptions, SendOptions};
///
/// # async fn run() -> Result<(), tempest_rust_sdk::AppError> {
/// let mailer = EmailUtils::new(
///     "smtp.gmail.com",
///     587,
///     "noreply@example.com",
///     EmailUtilsOptions {
///         username: Some("me@gmail.com".to_owned()),
///         password: Some("app-password".to_owned()),
///         ..Default::default()
///     },
/// );
/// mailer
///     .send(["ana@example.com"], "Welcome", "Hello, Ana!", SendOptions::default())
///     .await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct EmailUtils {
    /// SMTP server hostname.
    pub host: String,
    /// SMTP port: 25 (plain), 465 (TLS), 587 (`STARTTLS`).
    pub port: u16,
    /// Default sender, the `From` header.
    pub from_addr: String,
    options: EmailUtilsOptions,
    templates: EmailTemplates,
    #[cfg(feature = "testing")]
    outbox: Option<crate::testing::fakes::Outbox>,
}

#[cfg_attr(
    feature = "testing",
    expect(
        clippy::missing_fields_in_debug,
        reason = "the outbox of a fake is not a setting of the mailer"
    )
)]
impl fmt::Debug for EmailUtils {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailUtils")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("from_addr", &self.from_addr)
            .field("options", &self.options)
            .field("templates", &self.templates)
            .finish()
    }
}

impl EmailUtils {
    /// A mailer for `host:port`, sending as `from_addr`.
    #[must_use]
    pub fn new(
        host: impl Into<String>,
        port: u16,
        from_addr: impl Into<String>,
        options: EmailUtilsOptions,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            from_addr: from_addr.into(),
            templates: EmailTemplates::new(options.template_dir.as_deref()),
            options,
            #[cfg(feature = "testing")]
            outbox: None,
        }
    }

    /// The same mailer, handing every message to `outbox` instead of
    /// connecting.
    #[cfg(feature = "testing")]
    pub(crate) fn with_outbox(self, outbox: crate::testing::fakes::Outbox) -> Self {
        Self {
            outbox: Some(outbox),
            ..self
        }
    }

    /// Render a template from `template_dir`, or a bundled auth e-mail:
    /// the Python `render_template`. See [`EmailTemplates`] for the lookup
    /// order; the environment of each locale is built once.
    ///
    /// # Errors
    ///
    /// [`TemplateError`] when the template is missing or fails to render.
    pub fn render_template(
        &self,
        template_name: &str,
        context: &serde_json::Value,
        locale: Option<&str>,
    ) -> Result<String, TemplateError> {
        self.templates.render(template_name, context, locale)
    }

    /// Whether the integration is on.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.options.enabled
    }

    /// Implicit TLS (SMTPS).
    #[must_use]
    pub fn use_tls(&self) -> bool {
        self.options.use_tls
    }

    /// Opportunistic `STARTTLS`.
    #[must_use]
    pub fn use_starttls(&self) -> bool {
        self.options.use_starttls
    }

    /// Whether a session without TLS is refused.
    #[must_use]
    pub fn require_tls(&self) -> bool {
        self.options.require_tls
    }

    /// Refuse to go on when the integration is switched off. Called first by
    /// [`send`](Self::send) and [`send_many`](Self::send_many); code that has
    /// to decide before a side effect whether a mail can go out calls it
    /// directly.
    ///
    /// # Errors
    ///
    /// [`IntegrationDisabledException`] (`503`,
    /// `details.integration = "email"`) when built with `enabled: false`.
    pub fn require_enabled(&self) -> Result<(), AppError> {
        if self.options.enabled {
            Ok(())
        } else {
            Err(IntegrationDisabledException::new("email").into())
        }
    }

    fn endpoint(&self) -> Endpoint<'_> {
        Endpoint {
            host: &self.host,
            port: self.port,
            use_tls: self.options.use_tls,
            use_starttls: self.options.use_starttls,
            require_tls: self.options.require_tls,
            timeout: self.options.timeout,
        }
    }

    /// Log a transport failure once and build the `503`.
    ///
    /// The record names the SMTP host and port, never a recipient or a
    /// credential, nor the server's reply text, which can quote the refused
    /// address.
    fn delivery_failed(&self, kind: &str, code: Option<u16>) -> AppError {
        tracing::error!(
            smtp_host = self.host,
            smtp_port = self.port,
            smtp_error = kind,
            smtp_code = code,
            "SMTP delivery failed on {}:{} ({kind})",
            self.host,
            self.port,
        );
        EmailDeliveryException.into()
    }

    fn transport_failed(&self, failure: &TransportFailure) -> AppError {
        self.delivery_failed(failure.kind, failure.code)
    }

    /// Send one message.
    ///
    /// `to` fills the `To` header; `cc` the `Cc` header; `bcc` only the
    /// envelope. The body is always sent; with `html` the two go as a
    /// `multipart/alternative`. A recipient the server refuses is skipped
    /// while another one is accepted, as `aiosmtplib` does.
    ///
    /// # Errors
    ///
    /// [`IntegrationDisabledException`] when built with `enabled: false`,
    /// before anything else; [`EmailDeliveryException`] when the host does
    /// not answer, the connection times out, TLS or the login fails, the
    /// server refuses the sender, every recipient or the content, or an
    /// address cannot be parsed.
    pub async fn send<I, S>(
        &self,
        to: I,
        subject: &str,
        body: &str,
        options: SendOptions,
    ) -> Result<(), AppError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.require_enabled()?;
        let to: Vec<String> = to.into_iter().map(Into::into).collect();
        #[cfg(feature = "testing")]
        if let Some(outbox) = &self.outbox {
            return outbox.accept(to, subject, body, options);
        }
        let draft: Draft<'_> = Draft {
            from_addr: options.from_addr.as_deref().unwrap_or(&self.from_addr),
            to: &to,
            cc: &options.cc,
            bcc: &options.bcc,
            reply_to: options.reply_to.as_deref(),
            subject,
            body,
            html: options.html.as_deref(),
            attachments: &options.attachments,
        };
        let outgoing: Outgoing = draft
            .build()
            .map_err(|_| self.delivery_failed("address", None))?;
        let mut session: Session = Session::open(&self.endpoint())
            .await
            .map_err(|failure| self.transport_failed(&failure))?;
        if let Some(username) = &self.options.username {
            let password: &str = self.options.password.as_deref().unwrap_or_default();
            session
                .login(username, password)
                .await
                .map_err(|failure| self.transport_failed(&failure))?;
        }
        let outcome: Outcome = session
            .transact(&outgoing)
            .await
            .map_err(|failure| self.transport_failed(&failure))?;
        session.quit().await;
        match outcome {
            Outcome::Delivered => Ok(()),
            Outcome::Refused(refusal) => Err(self.delivery_failed("refused", Some(refusal.code))),
            Outcome::RecipientsRefused(refusals) => Err(self.delivery_failed(
                "recipients_refused",
                refusals.first().map(|(_, refusal)| refusal.code),
            )),
        }
    }

    /// Send one message to many recipients and report what happened.
    ///
    /// Each recipient gets a message of their own (nobody sees another
    /// address). Recipients are split in batches of `batch_size`; each batch
    /// is sent in order over **one** connection, and at most
    /// `max_concurrency` batches run at once. Empty addresses are dropped.
    /// A refusal that belongs to one recipient never fails the call: it
    /// lands in the report, `5xx` apart from `4xx`.
    ///
    /// # Errors
    ///
    /// [`IntegrationDisabledException`] when built with `enabled: false`;
    /// [`EmailDeliveryException`] when the operation itself fails (the
    /// connection, TLS, the login, a dropped session). The report of the
    /// batches already delivered is lost then, as in Python; the other
    /// batches still run to the end.
    pub async fn send_many<I, S>(
        &self,
        recipients: I,
        subject: &str,
        body: &str,
        options: SendManyOptions,
    ) -> Result<BulkEmailReport, AppError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.require_enabled()?;
        let targets: Vec<String> = recipients
            .into_iter()
            .map(Into::into)
            .filter(|address: &String| !address.is_empty())
            .collect();
        if targets.is_empty() {
            return Ok(BulkEmailReport::default());
        }
        #[cfg(feature = "testing")]
        if let Some(outbox) = &self.outbox {
            return outbox.accept_many(targets, subject, body, &options);
        }
        let shared: Arc<(Self, String, String, SendManyOptions)> = Arc::new((
            self.clone(),
            subject.to_owned(),
            body.to_owned(),
            options.clone(),
        ));
        let limit: Arc<Semaphore> = Arc::new(Semaphore::new(options.max_concurrency.get()));
        let mut tasks: JoinSet<(usize, Result<BulkEmailReport, TransportFailure>)> = JoinSet::new();
        for (index, batch) in targets.chunks(options.batch_size.get()).enumerate() {
            let shared: Arc<(Self, String, String, SendManyOptions)> = Arc::clone(&shared);
            let limit: Arc<Semaphore> = Arc::clone(&limit);
            let batch: Vec<String> = batch.to_vec();
            tasks.spawn(async move {
                let _permit = limit.acquire_owned().await;
                let (mailer, subject, body, options) = &*shared;
                (
                    index,
                    mailer.send_batch(&batch, subject, body, options).await,
                )
            });
        }
        let mut outcomes: Vec<(usize, BulkEmailReport)> = Vec::new();
        let mut first_failure: Option<TransportFailure> = None;
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, Ok(report))) => outcomes.push((index, report)),
                Ok((_, Err(failure))) => {
                    first_failure.get_or_insert(failure);
                }
                Err(error) => std::panic::resume_unwind(error.into_panic()),
            }
        }
        if let Some(failure) = first_failure {
            return Err(self.transport_failed(&failure));
        }
        outcomes.sort_by_key(|(index, _)| *index);
        let mut report: BulkEmailReport = BulkEmailReport::default();
        for (_, batch) in outcomes {
            report.delivered += batch.delivered;
            report.permanent.extend(batch.permanent);
            report.transient.extend(batch.transient);
        }
        Ok(report)
    }

    /// Deliver one batch over a single connection.
    async fn send_batch(
        &self,
        batch: &[String],
        subject: &str,
        body: &str,
        options: &SendManyOptions,
    ) -> Result<BulkEmailReport, TransportFailure> {
        let mut report: BulkEmailReport = BulkEmailReport::default();
        let mut session: Session = Session::open(&self.endpoint()).await?;
        if let Some(username) = &self.options.username {
            let password: &str = self.options.password.as_deref().unwrap_or_default();
            session.login(username, password).await?;
        }
        for address in batch {
            let to: [String; 1] = [address.clone()];
            let draft: Draft<'_> = Draft {
                from_addr: options.from_addr.as_deref().unwrap_or(&self.from_addr),
                to: &to,
                cc: &[],
                bcc: &[],
                reply_to: options.reply_to.as_deref(),
                subject,
                body,
                html: options.html.as_deref(),
                attachments: &[],
            };
            let Ok(outgoing) = draft.build() else {
                report.classify(FailedRecipient {
                    email: address.clone(),
                    code: Some(BAD_ADDRESS.0),
                    message: BAD_ADDRESS.1.to_owned(),
                });
                continue;
            };
            match session.transact(&outgoing).await? {
                Outcome::Delivered => report.delivered += 1,
                Outcome::Refused(Refusal { code, message }) => report.classify(FailedRecipient {
                    email: address.clone(),
                    code: Some(code),
                    message,
                }),
                Outcome::RecipientsRefused(refusals) => {
                    for (_, Refusal { code, message }) in refusals {
                        report.classify(FailedRecipient {
                            email: address.clone(),
                            code: Some(code),
                            message,
                        });
                    }
                }
            }
        }
        session.quit().await;
        Ok(report)
    }
}

impl crate::alerts::AdminMailer for EmailUtils {
    /// Plain-text [`EmailUtils::send`] with default options: the Python
    /// `EmailUtils` satisfies `AdminMailer` structurally, so the alert
    /// e-mail channel takes the SDK mailer as is.
    fn send<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
    ) -> crate::core::BoxFuture<'a, Result<(), crate::core::BoxError>> {
        Box::pin(async move {
            Self::send(
                self,
                to.iter().cloned(),
                subject,
                body,
                SendOptions::default(),
            )
            .await
            .map_err(|error: AppError| -> crate::core::BoxError { Box::new(error) })
        })
    }
}
