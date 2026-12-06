//! Contract tests: the e-mail layer behaves as the Python SDK.
//!
//! `tests/fixtures/email.json` is recorded by
//! `scripts/python_email_fixtures.py`. The scenarios run `EmailUtils`
//! against the same scripted SMTP server on both sides (`tests/email/
//! fake_smtp.rs` here) and compare the outcome, every connection's command
//! transcript and every message received, reduced to what a mail client
//! shows. The reduction leaves out, on both sides, what is not
//! deterministic or is the transport's choice: `Date`, `Message-ID`,
//! `MIME-Version`, the boundary, the transfer encoding, CRLF versus LF, the
//! `EHLO` name and the `MAIL FROM` parameters.
#![cfg(feature = "email")]

#[path = "email/fake_smtp.rs"]
mod fake_smtp;

use std::num::NonZeroUsize;
use std::time::Duration;

use fake_smtp::{FakeSmtp, decode_base64, encode_base64, free_port};
use mail_parser::{Address, MessageParser, MessagePart, MimeHeaders, PartType};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::alerts::AdminMailer;
use tempest_rust_sdk::email::{
    BulkEmailReport, EmailAttachment, EmailUtils, EmailUtilsOptions, FailedRecipient,
    SendManyOptions, SendOptions,
};

const FIXTURES: &str = include_str!("fixtures/email.json");

/// Scenarios where the Rust result differs from Python's on purpose (D11).
const DEVIATIONS: [&str; 1] = ["non_ascii_display_name"];

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("string").to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn attachment(spec: &Value) -> EmailAttachment {
    EmailAttachment::new(
        spec["filename"].as_str().expect("filename"),
        decode_base64(spec["base64"].as_str().expect("base64")),
        text(&spec["content_type"]),
    )
    .expect("valid attachment")
}

fn mailer(scenario: &Value, port: u16) -> EmailUtils {
    let options: &Value = &scenario["mailer"];
    EmailUtils::new(
        "127.0.0.1",
        port,
        "noreply@tempest.dev",
        EmailUtilsOptions {
            username: text(&options["username"]),
            password: text(&options["password"]),
            timeout: Duration::from_secs_f64(options["timeout"].as_f64().unwrap_or(30.0)),
            enabled: options["enabled"].as_bool().unwrap_or(true),
            ..Default::default()
        },
    )
}

fn failed(rows: &[FailedRecipient]) -> Value {
    let mut rows: Vec<Value> = rows
        .iter()
        .map(|row| json!({"email": row.email, "code": row.code, "message": row.message}))
        .collect();
    rows.sort_by_key(|row| row["email"].as_str().unwrap_or_default().to_owned());
    Value::Array(rows)
}

fn error(error: &AppError) -> Value {
    json!({"error": {
        "status": error.status_code,
        "code": error.code,
        "detail": error.message,
        "details": error.details,
    }})
}

async fn run(scenario: &Value) -> (Value, Vec<Vec<String>>, Vec<Vec<u8>>) {
    let server: FakeSmtp = FakeSmtp::start(
        scenario["server"]["auth"].as_bool().unwrap_or(true),
        scenario["server"]["silent"].as_bool().unwrap_or(false),
    )
    .await;
    let port: u16 = if scenario["server"]["closed"] == true {
        free_port().await
    } else {
        server.port
    };
    let mailer: EmailUtils = mailer(scenario, port);
    let args: &Value = &scenario["args"];
    let outcome: Value = if scenario["method"] == "send" {
        let options: SendOptions = SendOptions {
            html: text(&args["html"]),
            cc: strings(&args["cc"]),
            bcc: strings(&args["bcc"]),
            attachments: args["attachments"]
                .as_array()
                .map(|items| items.iter().map(attachment).collect())
                .unwrap_or_default(),
            reply_to: text(&args["reply_to"]),
            from_addr: text(&args["from_addr"]),
        };
        match mailer
            .send(
                strings(&args["to"]),
                args["subject"].as_str().expect("subject"),
                args["body"].as_str().expect("body"),
                options,
            )
            .await
        {
            Ok(()) => json!({"ok": null}),
            Err(failure) => error(&failure),
        }
    } else {
        let mut options: SendManyOptions = SendManyOptions {
            html: text(&args["html"]),
            reply_to: text(&args["reply_to"]),
            from_addr: text(&args["from_addr"]),
            ..Default::default()
        };
        for (key, slot) in [
            ("batch_size", &mut options.batch_size),
            ("max_concurrency", &mut options.max_concurrency),
        ] {
            if let Some(value) = args[key].as_u64() {
                *slot = NonZeroUsize::new(usize::try_from(value).expect("fits")).expect("positive");
            }
        }
        match mailer
            .send_many(
                strings(&args["recipients"]),
                args["subject"].as_str().expect("subject"),
                args["body"].as_str().expect("body"),
                options,
            )
            .await
        {
            Ok(BulkEmailReport {
                delivered,
                permanent,
                transient,
            }) => json!({"report": {
                "delivered": delivered,
                "permanent": failed(&permanent),
                "transient": failed(&transient),
            }}),
            Err(failure) => error(&failure),
        }
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let recorded = server.recorded.lock().expect("lock");
    (
        outcome,
        recorded.connections.clone(),
        recorded.messages.clone(),
    )
}

fn needs_quotes(name: &str) -> bool {
    name.chars()
        .any(|character| "()<>@,;:\\\".[]".contains(character))
}

fn addresses(address: Option<&Address<'_>>) -> Value {
    let Some(address) = address else {
        return Value::Null;
    };
    let rendered: Vec<String> = address
        .iter()
        .map(|addr| {
            let email: &str = addr.address.as_deref().unwrap_or_default();
            match addr.name.as_deref() {
                Some(name) if needs_quotes(name) => format!("\"{name}\" <{email}>"),
                Some(name) => format!("{name} <{email}>"),
                None => email.to_owned(),
            }
        })
        .collect();
    Value::from(rendered.join(", "))
}

fn part(message: &mail_parser::Message<'_>, node: &MessagePart<'_>) -> Value {
    let content_type: String = node.content_type().map_or_else(
        || "text/plain".to_owned(),
        |kind| format!("{}/{}", kind.ctype(), kind.subtype().unwrap_or_default()).to_lowercase(),
    );
    if let PartType::Multipart(children) = &node.body {
        let parts: Vec<Value> = children
            .iter()
            .map(|id| part(message, message.part(*id).expect("child")))
            .collect();
        return json!({"content_type": content_type, "parts": parts});
    }
    let disposition: Option<String> = node
        .content_disposition()
        .map(|value| value.ctype().to_lowercase());
    let mut entry: Map<String, Value> = Map::new();
    entry.insert("content_type".to_owned(), content_type.clone().into());
    entry.insert(
        "charset".to_owned(),
        node.content_type()
            .and_then(|kind| kind.attribute("charset"))
            .map(str::to_lowercase)
            .into(),
    );
    entry.insert("disposition".to_owned(), disposition.clone().into());
    entry.insert(
        "filename".to_owned(),
        node.attachment_name().map(str::to_owned).into(),
    );
    if content_type.starts_with("text/") && disposition.as_deref() != Some("attachment") {
        let decoded: String = String::from_utf8(node.contents().to_vec()).expect("utf-8");
        entry.insert("text".to_owned(), decoded.replace("\r\n", "\n").into());
    } else {
        entry.insert("base64".to_owned(), encode_base64(node.contents()).into());
    }
    Value::Object(entry)
}

fn normalize(raw: &[u8]) -> Value {
    let message = MessageParser::default().parse(raw).expect("parses");
    json!({
        "headers": {
            "From": addresses(message.from()),
            "To": addresses(message.to()),
            "Cc": addresses(message.cc()),
            "Bcc": addresses(message.bcc()),
            "Reply-To": addresses(message.reply_to()),
            "Subject": message.subject(),
        },
        "body": part(&message, message.root_part()),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn scenarios_match_python() {
    let fixtures: Value = fixtures();
    let scenarios: &Vec<Value> = fixtures["scenarios"].as_array().expect("scenarios");
    let mut failures: Vec<String> = Vec::new();
    for scenario in scenarios {
        let name: &str = scenario["name"].as_str().expect("name");
        if DEVIATIONS.contains(&name) {
            continue;
        }
        let (outcome, mut connections, raw) = run(scenario).await;
        let mut messages: Vec<Value> = raw.iter().map(|content| normalize(content)).collect();
        if ["bulk", "bulk_parallel"].contains(&name) {
            connections.sort();
            messages.sort_by_key(|message| message["headers"]["To"].to_string());
        }
        let mut expected_outcome: Value = json!({});
        for key in ["ok", "report", "error"] {
            if let Some(value) = scenario.get(key) {
                expected_outcome[key] = value.clone();
            }
        }
        let expected_connections: Vec<Vec<String>> =
            serde_json::from_value(scenario["connections"].clone()).expect("connections");
        if outcome != expected_outcome {
            failures.push(format!(
                "{name} outcome\n  python: {expected_outcome}\n  rust:   {outcome}"
            ));
        }
        if connections != expected_connections {
            failures.push(format!(
                "{name} transcript\n  python: {expected_connections:?}\n  rust:   {connections:?}"
            ));
        }
        if Value::Array(messages.clone()) != scenario["messages"] {
            failures.push(format!(
                "{name} messages\n  python: {}\n  rust:   {}",
                scenario["messages"],
                Value::Array(messages)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// D11: Python passes the raw `"Ana Ção <ana@example.com>"` to
/// `aiosmtplib`, which sees a non-ASCII recipient and refuses to send
/// without `SMTPUTF8` (`503 EMAIL_UNAVAILABLE`, nothing sent). Rust takes
/// the address out of the mailbox, as `RCPT TO` needs, and encodes the
/// display name in the header: the message goes out.
#[tokio::test(flavor = "multi_thread")]
async fn deviation_non_ascii_display_name_is_sent() {
    let fixtures: Value = fixtures();
    let scenario: &Value = fixtures["scenarios"]
        .as_array()
        .expect("scenarios")
        .iter()
        .find(|scenario| scenario["name"] == "non_ascii_display_name")
        .expect("scenario");
    assert_eq!(scenario["error"]["code"], "EMAIL_UNAVAILABLE");
    let (outcome, connections, raw) = run(scenario).await;
    assert_eq!(outcome, json!({"ok": null}));
    assert_eq!(
        connections,
        vec![vec![
            "EHLO",
            "MAIL FROM:<noreply@tempest.dev>",
            "RCPT TO:<ana@example.com>",
            "DATA",
            "QUIT"
        ]]
    );
    assert_eq!(
        normalize(&raw[0])["headers"]["To"],
        "Ana Ção <ana@example.com>"
    );
}

/// D11: an address `lettre` cannot parse never reaches the server. `send`
/// answers the same `503`; `send_many` files it as the `501` a server
/// gives to bad syntax.
#[tokio::test(flavor = "multi_thread")]
async fn deviation_unparseable_addresses_are_refused_before_the_server() {
    let server: FakeSmtp = FakeSmtp::start(true, false).await;
    let mailer: EmailUtils = EmailUtils::new(
        "127.0.0.1",
        server.port,
        "noreply@tempest.dev",
        EmailUtilsOptions::default(),
    );
    let sent: Result<(), AppError> = mailer
        .send(["not an address"], "s", "b", SendOptions::default())
        .await;
    assert_eq!(sent.expect_err("refused").code, "EMAIL_UNAVAILABLE");
    let report: BulkEmailReport = mailer
        .send_many(
            ["not an address", "a@example.com"],
            "s",
            "b",
            SendManyOptions::default(),
        )
        .await
        .expect("report");
    assert_eq!(report.delivered, 1);
    assert_eq!(
        report.permanent,
        vec![FailedRecipient {
            email: "not an address".to_owned(),
            code: Some(501),
            message: "5.1.3 Bad recipient address syntax".to_owned(),
        }]
    );
    assert_eq!(report.failed(), 1);
    let recorded = server.recorded.lock().expect("lock");
    assert_eq!(recorded.connections.len(), 1);
}

/// The alert e-mail channel takes the SDK mailer: `AdminMailer::send`
/// delivers one plain-text message, as Python's structural `AdminMailer`.
#[tokio::test(flavor = "multi_thread")]
async fn email_utils_is_the_alerts_admin_mailer() {
    let server: FakeSmtp = FakeSmtp::start(true, false).await;
    let mailer: EmailUtils = EmailUtils::new(
        "127.0.0.1",
        server.port,
        "noreply@tempest.dev",
        EmailUtilsOptions::default(),
    );
    let admin: &dyn AdminMailer = &mailer;
    admin
        .send(&["ops@example.com".to_owned()], "[ALERT] down", "body")
        .await
        .expect("sent");
    let recorded = server.recorded.lock().expect("lock");
    assert_eq!(recorded.messages.len(), 1);
    let message: Value = normalize(&recorded.messages[0]);
    assert_eq!(message["headers"]["Subject"], "[ALERT] down");
}

#[test]
fn content_types_are_guessed_as_python() {
    for case in fixtures()["guess"].as_array().expect("guess") {
        let filename: &str = case["filename"].as_str().expect("filename");
        let attachment: EmailAttachment =
            EmailAttachment::new(filename, Vec::new(), None).expect("valid");
        assert_eq!(
            attachment.resolved_content_type(),
            case["expected"].as_str().expect("expected"),
            "{filename}"
        );
    }
}

#[test]
fn attachments_are_validated_as_python() {
    for case in fixtures()["attachments"].as_array().expect("attachments") {
        let outcome = EmailAttachment::new(
            case["filename"].as_str().expect("filename"),
            Vec::new(),
            text(&case["content_type"]),
        );
        assert_eq!(
            outcome.err().map(|error| error.to_string()),
            text(&case["error"]),
            "{case}"
        );
    }
}

#[test]
fn attachments_read_from_disk() {
    let path = std::env::temp_dir().join(format!("tempest-email-{}.pdf", std::process::id()));
    std::fs::write(&path, b"%PDF").expect("writes");
    let attachment: EmailAttachment = EmailAttachment::from_path(&path).expect("reads");
    let _ = std::fs::remove_file(&path);
    assert_eq!(attachment.content(), b"%PDF");
    assert_eq!(attachment.content_type(), None);
    assert_eq!(attachment.resolved_content_type(), "application/pdf");
    assert!(attachment.filename().starts_with("tempest-email-"));
    assert!(EmailAttachment::from_path(path).is_err());
}
