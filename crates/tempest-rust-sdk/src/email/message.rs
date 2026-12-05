//! The MIME message: the Python `EmailUtils._build_message`.

use std::str::FromStr;

use lettre::Address;
use lettre::address::Envelope;
use lettre::message::header::{ContentTransferEncoding, ContentType};
use lettre::message::{Attachment, Body, Mailbox, MultiPart, SinglePart};

use crate::email::EmailAttachment;

/// One message ready for the wire: the sender and recipient addresses of
/// the SMTP envelope, and the formatted content.
pub(super) struct Outgoing {
    /// `MAIL FROM`: the address of the `From` header.
    pub(super) sender: Address,
    /// `RCPT TO`, in order: `To`, then `Cc`, then `Bcc`.
    pub(super) recipients: Vec<Address>,
    /// The RFC 5322 message, CRLF line endings.
    pub(super) content: Vec<u8>,
}

/// What a message is made of.
pub(super) struct Draft<'a> {
    pub(super) from_addr: &'a str,
    pub(super) to: &'a [String],
    pub(super) cc: &'a [String],
    pub(super) bcc: &'a [String],
    pub(super) reply_to: Option<&'a str>,
    pub(super) subject: &'a str,
    pub(super) body: &'a str,
    pub(super) html: Option<&'a str>,
    pub(super) attachments: &'a [EmailAttachment],
}

/// Why a message could not be built: an address lettre cannot parse, or
/// no recipient at all.
#[derive(Debug)]
pub(super) struct DraftError;

/// Python's `set_content` line handling: the UTF-8 text split on `\r\n`,
/// `\r` and `\n`, joined with `\n`, ending in `\n` (an empty body is
/// `"\n"`).
pub(super) fn normalize_text(text: &str) -> String {
    let mut normalized: String = text.replace("\r\n", "\n").replace('\r', "\n");
    if !normalized.ends_with('\n') {
        normalized.push('\n');
    }
    normalized
}

/// The `text/plain` part of a message without HTML nor attachments.
///
/// `lettre` ends a lone part with a CRLF of its own, which a multipart
/// boundary absorbs but a lone body keeps as one more line; the last `\n`
/// of the text gives way to it, so the recipient reads Python's body. The
/// encoding is 7-bit, or quoted-printable when `lettre` refuses 7-bit,
/// never base64, where that CRLF would not be a line.
fn lone_text(body: &str) -> Result<SinglePart, DraftError> {
    let normalized: String = normalize_text(body);
    let text: &str = normalized.strip_suffix('\n').unwrap_or(&normalized);
    let content: Body = Body::new_with_encoding(text.to_owned(), ContentTransferEncoding::SevenBit)
        .or_else(|_| {
            Body::new_with_encoding(text.to_owned(), ContentTransferEncoding::QuotedPrintable)
        })
        .map_err(|_| DraftError)?;
    Ok(SinglePart::builder()
        .header(ContentType::TEXT_PLAIN)
        .body(content))
}

fn mailbox(value: &str) -> Result<Mailbox, DraftError> {
    Mailbox::from_str(value).map_err(|_| DraftError)
}

impl Draft<'_> {
    /// Assemble the message: a `text/plain` part, a `multipart/alternative`
    /// with the HTML, and a `multipart/mixed` around them when there are
    /// attachments, as Python's `EmailMessage` nests them. The `Bcc`
    /// recipients go only to the envelope.
    pub(super) fn build(&self) -> Result<Outgoing, DraftError> {
        let from: Mailbox = mailbox(self.from_addr)?;
        let mut builder = lettre::Message::builder()
            .from(from.clone())
            .subject(self.subject);
        let mut recipients: Vec<Address> = Vec::new();
        for value in self.to {
            let parsed: Mailbox = mailbox(value)?;
            recipients.push(parsed.email.clone());
            builder = builder.to(parsed);
        }
        for value in self.cc {
            let parsed: Mailbox = mailbox(value)?;
            recipients.push(parsed.email.clone());
            builder = builder.cc(parsed);
        }
        for value in self.bcc {
            recipients.push(mailbox(value)?.email);
        }
        if let Some(reply_to) = self.reply_to.filter(|value| !value.is_empty()) {
            builder = builder.reply_to(mailbox(reply_to)?);
        }
        let envelope: Envelope =
            Envelope::new(Some(from.email.clone()), recipients.clone()).map_err(|_| DraftError)?;
        builder = builder.envelope(envelope);
        let text: SinglePart = SinglePart::plain(normalize_text(self.body));
        let content: Result<lettre::Message, lettre::error::Error> =
            match (self.html, self.attachments.is_empty()) {
                (None, true) => builder.singlepart(lone_text(self.body)?),
                (Some(html), true) => builder.multipart(Self::alternative(text, html)),
                (html, false) => {
                    let mut mixed: MultiPart = match html {
                        Some(html) => MultiPart::mixed().multipart(Self::alternative(text, html)),
                        None => MultiPart::mixed().singlepart(text),
                    };
                    for attachment in self.attachments {
                        let content_type: ContentType =
                            ContentType::parse(&attachment.resolved_content_type())
                                .map_err(|_| DraftError)?;
                        mixed = mixed.singlepart(
                            Attachment::new(attachment.filename().to_owned())
                                .body(attachment.content().to_vec(), content_type),
                        );
                    }
                    builder.multipart(mixed)
                }
            };
        let message: lettre::Message = content.map_err(|_| DraftError)?;
        Ok(Outgoing {
            sender: from.email,
            recipients,
            content: message.formatted(),
        })
    }

    fn alternative(text: SinglePart, html: &str) -> MultiPart {
        MultiPart::alternative()
            .singlepart(text)
            .singlepart(SinglePart::html(normalize_text(html)))
    }
}
