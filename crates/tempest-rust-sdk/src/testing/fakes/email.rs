//! An outbox instead of an SMTP connection: the port of
//! `testing/fakes/email.py`.

use std::path::PathBuf;

use super::control::{Shared, Steering, steerable};
use crate::AppError;
use crate::email::{
    BulkEmailReport, EmailAttachment, EmailUtils, EmailUtilsOptions, SendManyOptions, SendOptions,
};

/// One message the fake accepted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SentEmail {
    /// The recipients.
    pub to: Vec<String>,
    /// The subject line.
    pub subject: String,
    /// The plain-text body.
    pub body: String,
    /// The HTML alternative, when one was given.
    pub html: Option<String>,
    /// Carbon copies.
    pub cc: Vec<String>,
    /// Blind carbon copies.
    pub bcc: Vec<String>,
    /// The attached files.
    pub attachments: Vec<EmailAttachment>,
    /// The `Reply-To`, when set.
    pub reply_to: Option<String>,
    /// The sender override of this message, when set.
    pub from_addr: Option<String>,
}

#[derive(Default)]
struct State {
    steering: Steering<AppError>,
    outbox: Vec<SentEmail>,
}

/// Where an [`EmailUtils`] of the fake puts its messages.
#[derive(Clone)]
pub(crate) struct Outbox(Shared<State>);

impl Outbox {
    /// Python's `FakeEmailUtils.send`.
    pub(crate) fn accept(
        &self,
        to: Vec<String>,
        subject: &str,
        body: &str,
        options: SendOptions,
    ) -> Result<(), AppError> {
        let mut state = self.0.lock();
        state.steering.record("send")?;
        state.outbox.push(SentEmail {
            to,
            subject: subject.to_owned(),
            body: body.to_owned(),
            html: options.html,
            cc: options.cc,
            bcc: options.bcc,
            attachments: options.attachments,
            reply_to: options.reply_to,
            from_addr: options.from_addr,
        });
        Ok(())
    }

    /// One message per address, all of them delivered.
    pub(crate) fn accept_many(
        &self,
        recipients: Vec<String>,
        subject: &str,
        body: &str,
        options: &SendManyOptions,
    ) -> Result<BulkEmailReport, AppError> {
        let mut state = self.0.lock();
        state.steering.record("send_many")?;
        let delivered: usize = recipients.len();
        state
            .outbox
            .extend(recipients.into_iter().map(|address| SentEmail {
                to: vec![address],
                subject: subject.to_owned(),
                body: body.to_owned(),
                html: options.html.clone(),
                reply_to: options.reply_to.clone(),
                from_addr: options.from_addr.clone(),
                ..SentEmail::default()
            }));
        Ok(BulkEmailReport {
            delivered,
            ..BulkEmailReport::default()
        })
    }
}

/// The keyword arguments of [`FakeEmailUtils::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeEmailUtilsOptions {
    /// The mailer's default sender.
    pub from_addr: String,
    /// The project's templates, so `render_template` renders the HTML that
    /// production renders. `None` keeps the bundled ones.
    pub template_dir: Option<PathBuf>,
}

impl Default for FakeEmailUtilsOptions {
    fn default() -> Self {
        Self {
            from_addr: "fake@example.test".to_owned(),
            template_dir: None,
        }
    }
}

/// An [`EmailUtils`] whose messages land in [`outbox`](Self::outbox).
///
/// [`mailer`](Self::mailer) is the real type, so it goes wherever the
/// application takes an [`EmailUtils`], an `AuthMailer` or an `AdminMailer`,
/// and renders the real templates.
///
/// ```
/// use tempest_rust_sdk::email::{EmailUtils, SendOptions};
/// use tempest_rust_sdk::testing::fakes::FakeEmailUtils;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let fake = FakeEmailUtils::default();
/// let mailer: EmailUtils = fake.mailer();
/// mailer.send(["ana@example.test"], "Activation", "Your link", SendOptions::default()).await?;
/// assert_eq!(fake.outbox()[0].subject, "Activation");
/// # Ok::<(), tempest_rust_sdk::AppError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakeEmailUtils {
    state: Shared<State>,
    mailer: EmailUtils,
}

steerable!(FakeEmailUtils, AppError);

impl Default for FakeEmailUtils {
    fn default() -> Self {
        Self::new(FakeEmailUtilsOptions::default())
    }
}

impl FakeEmailUtils {
    /// A mailer that never opens a socket.
    #[must_use]
    pub fn new(options: FakeEmailUtilsOptions) -> Self {
        let state: Shared<State> = Shared::default();
        let mailer: EmailUtils = EmailUtils::new(
            "fake.invalid",
            0,
            options.from_addr,
            EmailUtilsOptions {
                template_dir: options.template_dir,
                ..EmailUtilsOptions::default()
            },
        )
        .with_outbox(Outbox(state.clone()));
        Self { state, mailer }
    }

    /// The [`EmailUtils`] to give to the application.
    #[must_use]
    pub fn mailer(&self) -> EmailUtils {
        self.mailer.clone()
    }

    /// The messages accepted, in order. `send_many` leaves one per address.
    #[must_use]
    pub fn outbox(&self) -> Vec<SentEmail> {
        self.state.lock().outbox.clone()
    }

    /// The messages with `address` in `to`, `cc` or `bcc`, in order.
    #[must_use]
    pub fn sent_to(&self, address: &str) -> Vec<SentEmail> {
        self.state
            .lock()
            .outbox
            .iter()
            .filter(|message| {
                [&message.to, &message.cc, &message.bcc]
                    .into_iter()
                    .flatten()
                    .any(|recipient| recipient == address)
            })
            .cloned()
            .collect()
    }
}
