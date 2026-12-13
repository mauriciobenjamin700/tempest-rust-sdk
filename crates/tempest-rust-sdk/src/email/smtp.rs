//! One SMTP connection, driven command by command as `aiosmtplib` drives
//! it.
//!
//! `lettre`'s `AsyncSmtpConnection::send` closes the connection on the
//! first refused recipient and refuses a partial delivery. `aiosmtplib`
//! sends `RSET` and keeps the connection, and delivers when at least one
//! recipient was accepted. The transaction is therefore written here over
//! `lettre`'s commands.

use std::error::Error as _;
use std::future::Future;
use std::time::Duration;

use lettre::Address;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{AsyncSmtpConnection, TlsParameters};
use lettre::transport::smtp::commands::{Data, Mail, Quit, Rcpt, Rset};
use lettre::transport::smtp::extension::ClientId;
use lettre::transport::smtp::response::Response;

use crate::email::message::Outgoing;

/// A failure of the operation: the connection, TLS, the login, the
/// session. Never one recipient's refusal.
#[derive(Debug)]
pub(super) struct TransportFailure {
    /// The error class, for the log (`timeout`, `smtp`).
    pub(super) kind: &'static str,
    /// The SMTP reply code, when the server answered.
    pub(super) code: Option<u16>,
}

/// A negative reply to one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refusal {
    /// The SMTP reply code.
    pub(super) code: u16,
    /// The reply text, lines joined with `\n`.
    pub(super) message: String,
}

/// How one mail transaction ended.
#[derive(Debug)]
pub(super) enum Outcome {
    /// The server took the message for at least one recipient.
    Delivered,
    /// `MAIL FROM`, `DATA` or the content was refused
    /// (`SMTPResponseException`).
    Refused(Refusal),
    /// Every `RCPT TO` was refused (`SMTPRecipientsRefused`), in order.
    RecipientsRefused(Vec<(Address, Refusal)>),
}

/// Where to connect and how.
pub(super) struct Endpoint<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
    pub(super) use_tls: bool,
    pub(super) use_starttls: bool,
    pub(super) require_tls: bool,
    pub(super) timeout: Duration,
}

/// An open, greeted connection.
pub(super) struct Session {
    connection: AsyncSmtpConnection,
    timeout: Duration,
}

enum Reply {
    Positive,
    Negative(Refusal),
}

fn failure(error: &lettre::transport::smtp::Error) -> TransportFailure {
    TransportFailure {
        kind: if error.is_timeout() {
            "timeout"
        } else {
            "smtp"
        },
        code: error.status().map(u16::from),
    }
}

const TIMED_OUT: TransportFailure = TransportFailure {
    kind: "timeout",
    code: None,
};

async fn within<T>(
    timeout: Duration,
    future: impl Future<Output = Result<T, lettre::transport::smtp::Error>>,
) -> Result<T, TransportFailure> {
    match tokio::time::timeout(timeout, future).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(failure(&error)),
        Err(_) => Err(TIMED_OUT),
    }
}

impl Session {
    /// Connect, read the greeting, `EHLO`, and upgrade with `STARTTLS`
    /// when `use_starttls` is on, `use_tls` off and the server offers it
    /// (opportunistic, as `aiosmtplib`'s `start_tls=None`).
    pub(super) async fn open(endpoint: &Endpoint<'_>) -> Result<Self, TransportFailure> {
        let tls = || TlsParameters::new(endpoint.host.to_owned()).map_err(|error| failure(&error));
        let hello: ClientId = ClientId::default();
        let implicit: Option<TlsParameters> = if endpoint.use_tls { Some(tls()?) } else { None };
        let mut connection: AsyncSmtpConnection = within(
            endpoint.timeout,
            AsyncSmtpConnection::connect_tokio1(
                (endpoint.host, endpoint.port),
                Some(endpoint.timeout),
                &hello,
                implicit,
                None,
            ),
        )
        .await?;
        if endpoint.use_starttls && !endpoint.use_tls {
            if connection.can_starttls() {
                within(endpoint.timeout, connection.starttls(tls()?, &hello)).await?;
            } else if endpoint.require_tls {
                return Err(TransportFailure {
                    kind: "smtp",
                    code: None,
                });
            }
        } else if endpoint.require_tls && !endpoint.use_tls {
            return Err(TransportFailure {
                kind: "smtp",
                code: None,
            });
        }
        Ok(Self {
            connection,
            timeout: endpoint.timeout,
        })
    }

    /// `AUTH` with `PLAIN`, or `LOGIN` when that is all the server offers.
    pub(super) async fn login(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<(), TransportFailure> {
        let credentials: Credentials = Credentials::new(username.to_owned(), password.to_owned());
        within(
            self.timeout,
            self.connection
                .auth(&[Mechanism::Plain, Mechanism::Login], &credentials),
        )
        .await
        .map(|_| ())
    }

    async fn command(
        &mut self,
        command: impl std::fmt::Display,
    ) -> Result<Reply, TransportFailure> {
        Self::reply(tokio::time::timeout(self.timeout, self.connection.command(command)).await)
    }

    fn reply(
        result: Result<
            Result<Response, lettre::transport::smtp::Error>,
            tokio::time::error::Elapsed,
        >,
    ) -> Result<Reply, TransportFailure> {
        match result {
            Err(_) => Err(TIMED_OUT),
            Ok(Ok(_)) => Ok(Reply::Positive),
            Ok(Err(error)) => match error.status() {
                Some(code) => Ok(Reply::Negative(Refusal {
                    code: u16::from(code),
                    message: error.source().map(ToString::to_string).unwrap_or_default(),
                })),
                None => Err(failure(&error)),
            },
        }
    }

    /// `RSET` after a refusal; its own failure is ignored, as `aiosmtplib`
    /// ignores it.
    async fn reset(&mut self) {
        let _ = self.command(Rset).await;
    }

    /// One mail transaction: `MAIL FROM`, every `RCPT TO`, `DATA` and the
    /// content. A refused recipient is skipped while another is accepted;
    /// any refusal that ends the transaction is followed by `RSET`.
    pub(super) async fn transact(
        &mut self,
        message: &Outgoing,
    ) -> Result<Outcome, TransportFailure> {
        if let Reply::Negative(refusal) = self
            .command(Mail::new(Some(message.sender.clone()), Vec::new()))
            .await?
        {
            self.reset().await;
            return Ok(Outcome::Refused(refusal));
        }
        let mut refused: Vec<(Address, Refusal)> = Vec::new();
        for recipient in &message.recipients {
            if let Reply::Negative(refusal) = self
                .command(Rcpt::new(recipient.clone(), Vec::new()))
                .await?
            {
                refused.push((recipient.clone(), refusal));
            }
        }
        if refused.len() == message.recipients.len() {
            self.reset().await;
            return Ok(Outcome::RecipientsRefused(refused));
        }
        if let Reply::Negative(refusal) = self.command(Data).await? {
            self.reset().await;
            return Ok(Outcome::Refused(refusal));
        }
        let sent =
            tokio::time::timeout(self.timeout, self.connection.message(&message.content)).await;
        if let Reply::Negative(refusal) = Self::reply(sent)? {
            self.reset().await;
            return Ok(Outcome::Refused(refusal));
        }
        Ok(Outcome::Delivered)
    }

    /// `QUIT`, ignoring the outcome.
    pub(super) async fn quit(mut self) {
        let _ = tokio::time::timeout(self.timeout, self.connection.command(Quit)).await;
    }
}
