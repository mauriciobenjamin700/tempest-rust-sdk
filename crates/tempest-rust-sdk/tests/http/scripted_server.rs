//! A local server that writes a reply a few bytes at a time, cuts it, or keeps
//! it open to see the client leave.

use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// What the server does with a connection.
#[derive(Clone)]
pub enum Act {
    /// Answers, writing the body `split` bytes at a time.
    Reply { reply: Value, split: usize },
    /// Never answers.
    Hang,
    /// Promises more than it sends, then closes.
    Cut(String),
    /// Sends this much of a stream and waits for the client to leave.
    Hold(String),
}

/// A local server that acts out `acts`, one for each connection.
pub struct Server {
    pub url: String,
    sent: Arc<Mutex<Vec<Value>>>,
    pub left: mpsc::UnboundedReceiver<()>,
}

const SENT_HEADERS: [&str; 5] = [
    "authorization",
    "x-api-key",
    "anthropic-version",
    "content-type",
    "x-extra",
];

async fn read_request(socket: &mut TcpStream) -> Value {
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let mut buffer: [u8; 4096] = [0; 4096];
        let read: usize = socket.read(&mut buffer).await.expect("read");
        bytes.extend_from_slice(&buffer[..read]);
        let whole: String = String::from_utf8_lossy(&bytes).into_owned();
        let Some((head, body)) = whole.split_once("\r\n\r\n") else {
            assert_ne!(read, 0, "closed early");
            continue;
        };
        let mut lines = head.split("\r\n");
        let start: Vec<&str> = lines.next().expect("start").split(' ').collect();
        let headers: Vec<(String, &str)> = lines
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_lowercase(), value))
            .collect();
        let length: usize = headers
            .iter()
            .find(|(name, _)| name == "content-length")
            .map_or(0, |(_, value)| value.parse().expect("length"));
        if body.len() < length {
            continue;
        }
        let kept: Map<String, Value> = headers
            .iter()
            .filter(|(name, _)| SENT_HEADERS.contains(&name.as_str()))
            .map(|(name, value)| (name.clone(), Value::from(*value)))
            .collect();
        return json!([start[0], start[1], kept, body]);
    }
}

async fn act(mut socket: TcpStream, act: Act, left: mpsc::UnboundedSender<()>) {
    match act {
        Act::Reply { reply, split } => {
            let mut head: String =
                format!("HTTP/1.1 {} X\r\nconnection: close\r\n", reply["status"]);
            for (name, value) in reply["headers"].as_object().into_iter().flatten() {
                for piece in [name, ": ", value.as_str().expect("string"), "\r\n"] {
                    head.push_str(piece);
                }
            }
            head.push_str("\r\n");
            let _ = socket.write_all(head.as_bytes()).await;
            for piece in reply["body"]
                .as_str()
                .expect("string")
                .as_bytes()
                .chunks(split)
            {
                let _ = socket.write_all(piece).await;
                let _ = socket.flush().await;
                tokio::task::yield_now().await;
            }
        }
        Act::Hang => {
            let _ = socket.read(&mut [0; 1]).await;
        }
        Act::Cut(body) => {
            let head: String = format!("HTTP/1.1 200 X\r\ncontent-length: 9999\r\n\r\n{body}");
            let _ = socket.write_all(head.as_bytes()).await;
        }
        Act::Hold(body) => {
            let head: String = format!("HTTP/1.1 200 X\r\ncontent-length: 9999\r\n\r\n{body}");
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.read(&mut [0; 1]).await;
            let _ = left.send(());
        }
    }
}

impl Server {
    pub async fn start(acts: Vec<Act>) -> Self {
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let kept: Arc<Mutex<Vec<Value>>> = Arc::clone(&sent);
        let (leave, left) = mpsc::unbounded_channel();
        let listener: TcpListener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        tokio::spawn(async move {
            for next in acts {
                let (mut socket, _) = listener.accept().await.expect("accept");
                socket.set_nodelay(true).expect("nodelay");
                let request: Value = read_request(&mut socket).await;
                kept.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request);
                tokio::spawn(act(socket, next, leave.clone()));
            }
        });
        Self {
            url: format!("http://{address}"),
            sent,
            left,
        }
    }

    pub async fn replies(case: &Value, split: usize) -> Self {
        let replies: Vec<Act> = case["replies"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|reply| Act::Reply {
                reply: reply.clone(),
                split,
            })
            .collect();
        Self::start(replies).await
    }

    pub fn sent(&self) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
