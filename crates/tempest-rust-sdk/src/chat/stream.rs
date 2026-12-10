//! The per-member SSE stream of the chat router: the `_member_stream`,
//! `_removed_user_id` and `_scope_frame` of
//! `tempest_fastapi_sdk.chat.router`.
//!
//! The broker sends every subscriber of a conversation the same frames;
//! each member's stream then closes when that member is removed, re-checks
//! the membership on an interval, and hides what predates the member's
//! history window.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::chat::service::PARTICIPANT_REMOVED_EVENT;
use crate::core::BoxFuture;
use crate::python::{dumps_ascii, splitlines};
use crate::schemas::parse_utc;
use crate::sse::EventStream;

/// SSE events whose payload is a `MessageResponseSchema`.
const MESSAGE_EVENTS: [&str; 4] = [
    "message",
    "message.edited",
    "message.revoked",
    "message.reaction",
];

/// The `data:` lines of `lines`, joined as the frame's payload.
fn payload(lines: &[&str]) -> String {
    lines
        .iter()
        .filter_map(|line| line.strip_prefix("data: "))
        .collect::<Vec<&str>>()
        .join("\n")
}

/// Python's `str()` of a JSON scalar, for the ids a payload carries.
fn python_str(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        Value::Bool(true) => Some("True".to_owned()),
        Value::Bool(false) => Some("False".to_owned()),
        other => Some(dumps_ascii(other, false)),
    }
}

/// Python's truthiness of a JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// The `user_id` of a [`PARTICIPANT_REMOVED_EVENT`] frame, or `None` for
/// any other frame.
#[must_use]
pub fn removed_user_id(chunk: &str) -> Option<String> {
    let lines: Vec<&str> = splitlines(chunk);
    let marker: String = format!("event: {PARTICIPANT_REMOVED_EVENT}");
    if !lines.iter().any(|line| *line == marker) {
        return None;
    }
    let data: Value = serde_json::from_str(&payload(&lines)).ok()?;
    data.as_object()
        .and_then(|object| object.get("user_id"))
        .and_then(python_str)
}

/// An ISO instant, or `None` for anything else.
fn instant(value: Option<&Value>) -> Option<DateTime<Utc>> {
    value.and_then(Value::as_str).and_then(parse_utc)
}

/// `chunk` as a member whose history starts at `history_from` may see it.
///
/// A message from before `history_from` is dropped (`None`); a reply to
/// one keeps its preview without the excerpt. Any other frame passes
/// unchanged.
#[must_use]
pub fn scope_frame(chunk: &str, history_from: DateTime<Utc>) -> Option<String> {
    let lines: Vec<&str> = splitlines(chunk);
    let first_event: Option<&str> = lines.iter().find_map(|line| line.strip_prefix("event: "));
    if !first_event.is_some_and(|event| MESSAGE_EVENTS.contains(&event)) {
        return Some(chunk.to_owned());
    }
    let Ok(Value::Object(mut data)) = serde_json::from_str::<Value>(&payload(&lines)) else {
        return Some(chunk.to_owned());
    };
    if instant(data.get("created_at")).is_some_and(|created_at| created_at < history_from) {
        return None;
    }
    let Some(Value::Object(reply)) = data.get("reply_to") else {
        return Some(chunk.to_owned());
    };
    if !truthy(reply.get("excerpt")) {
        return Some(chunk.to_owned());
    }
    match instant(reply.get("created_at")) {
        Some(quoted_at) if quoted_at < history_from => {}
        _ => return Some(chunk.to_owned()),
    }
    let mut scoped: Map<String, Value> = reply.clone();
    scoped.insert("excerpt".to_owned(), Value::String(String::new()));
    data.insert("reply_to".to_owned(), Value::Object(scoped));
    let mut kept: Vec<String> = lines
        .iter()
        .filter(|line| !line.is_empty() && !line.starts_with("data: "))
        .map(|line| (*line).to_owned())
        .collect();
    kept.push(format!(
        "data: {}",
        dumps_ascii(&Value::Object(data), false)
    ));
    Some(format!("{}\n\n", kept.join("\n")))
}

/// Whether the member may still read the conversation: a fresh
/// `is_participant` on a new service.
pub(crate) type StillMember = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// What one member's stream carries between frames.
struct MemberState {
    frames: EventStream,
    me: String,
    history_from: Option<DateTime<Utc>>,
    recheck: Option<(Duration, StillMember)>,
    checked_at: Instant,
    closed: bool,
}

impl MemberState {
    /// The next frame the member receives, or `None` when the stream ends.
    async fn next(&mut self) -> Option<Bytes> {
        loop {
            if self.closed {
                return None;
            }
            let frame: Bytes = self.frames.next_frame().await?;
            let mut chunk: String = String::from_utf8_lossy(&frame).into_owned();
            if removed_user_id(&chunk).as_deref() == Some(self.me.as_str()) {
                self.closed = true;
                return Some(frame);
            }
            if let Some((interval, still_member)) = &self.recheck
                && self.checked_at.elapsed() >= *interval
            {
                let allowed: bool = still_member().await;
                self.checked_at = Instant::now();
                if !allowed {
                    return None;
                }
            }
            if let Some(history_from) = self.history_from {
                match scope_frame(&chunk, history_from) {
                    None => continue,
                    Some(scoped) => chunk = scoped,
                }
            }
            return Some(Bytes::from(chunk));
        }
    }
}

/// The response body of one member's stream over `frames`.
pub(crate) fn member_body(
    frames: EventStream,
    user_id: &str,
    history_from: Option<DateTime<Utc>>,
    recheck: Option<(Duration, StillMember)>,
) -> Body {
    let state: MemberState = MemberState {
        frames,
        me: user_id.to_owned(),
        history_from,
        recheck,
        checked_at: Instant::now(),
        closed: false,
    };
    Body::from_stream(futures_util::stream::unfold(
        state,
        |mut state| async move {
            let frame: Bytes = state.next().await?;
            Some((Ok::<Bytes, Infallible>(frame), state))
        },
    ))
}
