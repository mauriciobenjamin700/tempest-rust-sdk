//! The fake SMTP server of `scripts/python_email_fixtures.py` (`FakeSmtp`),
//! reply for reply, so the Rust client faces what the Python one faced.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// What the server saw.
#[derive(Debug, Default)]
pub struct Recorded {
    /// Normalized commands per connection, in accept order.
    pub connections: Vec<Vec<String>>,
    /// Every `DATA` content, dot-unstuffed, CRLF kept.
    pub messages: Vec<Vec<u8>>,
    /// Lines that are not SMTP.
    unexpected: Vec<String>,
}

/// A running fake server.
pub struct FakeSmtp {
    /// The port it listens on.
    pub port: u16,
    /// What it saw so far.
    pub recorded: Arc<Mutex<Recorded>>,
}

impl FakeSmtp {
    /// Start a server: `auth` offers `AUTH PLAIN`, `silent` never greets.
    pub async fn start(auth: bool, silent: bool) -> Self {
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let port: u16 = listener.local_addr().expect("address").port();
        let recorded: Arc<Mutex<Recorded>> = Arc::new(Mutex::new(Recorded::default()));
        let shared: Arc<Mutex<Recorded>> = Arc::clone(&recorded);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let index: usize = {
                    let mut recorded = shared.lock().expect("lock");
                    recorded.connections.push(Vec::new());
                    recorded.connections.len() - 1
                };
                let shared: Arc<Mutex<Recorded>> = Arc::clone(&shared);
                tokio::spawn(serve(stream, shared, index, auth, silent));
            }
        });
        Self { port, recorded }
    }
}

/// A client that does not speak SMTP is not the one under test: fail it.
impl Drop for FakeSmtp {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let recorded = self.recorded.lock().expect("lock");
            assert!(
                recorded.unexpected.is_empty(),
                "commands outside the script: {:?}",
                recorded.unexpected
            );
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one branch per SMTP verb, as the Python FakeSmtp"
)]
async fn serve(
    stream: TcpStream,
    recorded: Arc<Mutex<Recorded>>,
    index: usize,
    auth: bool,
    silent: bool,
) {
    if silent {
        tokio::time::sleep(Duration::from_secs(5)).await;
        return;
    }
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let log = |entry: String| recorded.lock().expect("lock").connections[index].push(entry);
    let mut accepted: Vec<String> = Vec::new();
    macro_rules! reply {
        ($text:expr) => {
            if writer
                .write_all(format!("{}\r\n", $text).as_bytes())
                .await
                .is_err()
            {
                return;
            }
        };
    }
    reply!("220 fake.test ESMTP");
    loop {
        let mut raw: Vec<u8> = Vec::new();
        if reader.read_until(b'\n', &mut raw).await.unwrap_or(0) == 0 {
            return;
        }
        let line: String = String::from_utf8_lossy(&raw)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        let verb: String = line.split(' ').next().unwrap_or_default().to_uppercase();
        let upper: String = line.to_uppercase();
        if verb == "EHLO" || verb == "HELO" {
            log(verb);
            let mut lines: Vec<String> =
                vec!["250-fake.test".to_owned(), "250-8BITMIME".to_owned()];
            if auth {
                lines.push("250-AUTH PLAIN".to_owned());
            }
            let last: String = lines.pop().expect("line");
            lines.push(format!("250 {}", &last[4..]));
            reply!(lines.join("\r\n"));
        } else if verb == "AUTH" {
            log(line.clone());
            let parts: Vec<&str> = line.split(' ').collect();
            if parts.len() != 3 || !parts[1].eq_ignore_ascii_case("PLAIN") {
                reply!("504 5.5.4 Unrecognized authentication type");
                continue;
            }
            let decoded: Vec<u8> = decode_base64(parts[2]);
            let user: &[u8] = decoded.split(|byte| *byte == 0).nth(1).unwrap_or_default();
            reply!(if user == b"wrong" {
                "535 5.7.8 Authentication failed"
            } else {
                "235 2.7.0 Authenticated"
            });
        } else if upper.starts_with("MAIL FROM:") {
            let address: String = angle(&line[10..]);
            log(format!("MAIL FROM:<{address}>"));
            accepted.clear();
            reply!(if address.starts_with("badsender") {
                "553 5.1.8 Sender rejected"
            } else {
                "250 2.1.0 Ok"
            });
        } else if upper.starts_with("RCPT TO:") {
            let address: String = angle(&line[8..]);
            log(format!("RCPT TO:<{address}>"));
            if address.starts_with("drop") {
                return;
            }
            if address.starts_with("perm") {
                reply!("550 5.1.1 No such user");
            } else if address.starts_with("temp") {
                reply!("450 4.2.1 Mailbox busy");
            } else {
                accepted.push(address);
                reply!("250 2.1.5 Ok");
            }
        } else if verb == "DATA" {
            log("DATA".to_owned());
            reply!("354 End data with <CR><LF>.<CR><LF>");
            let mut content: Vec<u8> = Vec::new();
            loop {
                let mut chunk: Vec<u8> = Vec::new();
                if reader.read_until(b'\n', &mut chunk).await.unwrap_or(0) == 0 || chunk == b".\r\n"
                {
                    break;
                }
                if chunk.starts_with(b"..") {
                    content.extend_from_slice(&chunk[1..]);
                } else {
                    content.extend_from_slice(&chunk);
                }
            }
            recorded.lock().expect("lock").messages.push(content);
            let failed: bool = accepted
                .iter()
                .any(|address| address.starts_with("datafail"));
            reply!(if failed {
                "554 5.6.0 Message rejected"
            } else {
                "250 2.0.0 Queued"
            });
        } else if verb == "RSET" || verb == "NOOP" {
            log(verb);
            reply!("250 2.0.0 Ok");
        } else if verb == "QUIT" {
            log("QUIT".to_owned());
            reply!("221 2.0.0 Bye");
            return;
        } else {
            recorded.lock().expect("lock").unexpected.push(line);
            reply!("500 5.5.2 Unknown command");
        }
    }
}

/// The address between `<` and `>`, parameters dropped.
fn angle(rest: &str) -> String {
    rest.split('>')
        .next()
        .unwrap_or_default()
        .trim_start_matches('<')
        .to_owned()
}

/// Standard base64, padding optional.
pub fn decode_base64(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits: u32 = 0;
    let mut count: u32 = 0;
    let mut decoded: Vec<u8> = Vec::new();
    for symbol in text.bytes().filter(|byte| *byte != b'=') {
        let Some(value) = ALPHABET.iter().position(|letter| *letter == symbol) else {
            continue;
        };
        bits = (bits << 6) | u32::try_from(value).expect("fits");
        count += 6;
        if count >= 8 {
            count -= 8;
            decoded.push(u8::try_from((bits >> count) & 0xff).expect("byte"));
        }
    }
    decoded
}

/// Standard base64 with padding.
pub fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded: String = String::new();
    for chunk in bytes.chunks(3) {
        let block: u32 = chunk.iter().enumerate().fold(0, |acc, (index, byte)| {
            acc | (u32::from(*byte) << (16 - 8 * index))
        });
        for position in 0..4 {
            if position <= chunk.len() {
                encoded.push(char::from(
                    ALPHABET[((block >> (18 - 6 * position)) & 0x3f) as usize],
                ));
            } else {
                encoded.push('=');
            }
        }
    }
    encoded
}
