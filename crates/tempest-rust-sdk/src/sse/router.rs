//! Authenticated SSE streams through a short-lived ticket: Python's
//! `make_sse_router`.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::Request;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{get, post};
use chrono::TimeDelta;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::broker::SseBroker;
use super::stream::SseResponseOptions;
use crate::auth::{JwtUtils, STREAM_TOKEN_TYPE};
use crate::authz::UserGetter;
use crate::exceptions::{AppError, UnauthorizedException};
use crate::schemas::link_headers::unquote_plus;

/// How long a ticket opens a stream: Python's `DEFAULT_SSE_TICKET_TTL`.
pub const DEFAULT_SSE_TICKET_TTL: Duration = Duration::from_secs(60);

/// The ticket claim naming the broker channel it opens.
pub const SSE_CHANNEL_CLAIM: &str = "ch";

/// `detail` of the `401` the stream route answers without a usable
/// credential.
pub const SSE_TICKET_ERROR: &str = "SSE ticket is missing or invalid";

/// The answer of `POST <prefix>/ticket`: Python's `SSETicketResponseSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseTicketResponseSchema {
    /// The signed ticket, for the stream's query string.
    pub ticket: String,
    /// Seconds until the ticket can no longer open a stream.
    pub expires_in: u64,
}

/// Maps the authenticated user to the broker channel it subscribes to.
pub type ChannelFor<U> = Arc<dyn Fn(&U) -> String + Send + Sync>;

/// The keyword arguments of Python's `make_sse_router(...)`.
pub struct SseRouterOptions<U> {
    /// A soft user (`Ok(None)` when absent) the stream route asks when no
    /// ticket came; `None` makes the ticket the only way in.
    pub fallback_user: Option<UserGetter<U>>,
    /// URL prefix.
    pub prefix: String,
    /// Lifetime of a ticket; `None` is [`DEFAULT_SSE_TICKET_TTL`]. Whole
    /// seconds count, as Python's `int(total_seconds())`.
    pub ticket_ttl: Option<Duration>,
    /// Query parameter the stream route reads the ticket from.
    pub ticket_param: String,
}

impl<U> Default for SseRouterOptions<U> {
    fn default() -> Self {
        Self {
            fallback_user: None,
            prefix: "/sse".to_owned(),
            ticket_ttl: None,
            ticket_param: "ticket".to_owned(),
        }
    }
}

impl<U> fmt::Debug for SseRouterOptions<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SseRouterOptions")
            .field("fallback_user", &self.fallback_user.is_some())
            .field("prefix", &self.prefix)
            .field("ticket_ttl", &self.ticket_ttl)
            .field("ticket_param", &self.ticket_param)
            .finish()
    }
}

/// `ticket_ttl` shorter than one second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseRouterConfigError;

impl fmt::Display for SseRouterConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ticket_ttl must be at least one second.")
    }
}

impl std::error::Error for SseRouterConfigError {}

fn unauthorized(message: Option<&str>) -> AppError {
    UnauthorizedException {
        message: message.map(ToOwned::to_owned),
        ..UnauthorizedException::default()
    }
    .into()
}

/// The last value of `name` in the query, as Starlette reads it.
fn query_value(parts: &Parts, name: &str) -> Option<String> {
    parts
        .uri
        .query()?
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (unquote_plus(key) == name).then(|| unquote_plus(value))
        })
        .next_back()
}

struct RouterState<U> {
    broker: SseBroker,
    tokens: Arc<JwtUtils>,
    current_user: UserGetter<U>,
    fallback_user: Option<UserGetter<U>>,
    channel_for: ChannelFor<U>,
    ttl_seconds: u64,
    ticket_param: String,
}

impl<U: Send + 'static> RouterState<U> {
    async fn issue_ticket(&self, mut parts: Parts) -> Result<Response, AppError> {
        let user: U = (self.current_user)(&mut parts)
            .await?
            .ok_or_else(|| unauthorized(None))?;
        let mut claims: Map<String, Value> = Map::new();
        claims.insert("typ".to_owned(), Value::from(STREAM_TOKEN_TYPE));
        claims.insert(
            SSE_CHANNEL_CLAIM.to_owned(),
            Value::String((self.channel_for)(&user)),
        );
        let ttl: TimeDelta =
            TimeDelta::seconds(i64::try_from(self.ttl_seconds).unwrap_or(i64::MAX));
        let ticket: String = self.tokens.encode(&claims, Some(ttl));
        Ok(Json(SseTicketResponseSchema {
            ticket,
            expires_in: self.ttl_seconds,
        })
        .into_response())
    }

    async fn stream(&self, mut parts: Parts) -> Result<Response, AppError> {
        let channel: String = if let Some(ticket) = query_value(&parts, &self.ticket_param) {
            let payload: Option<Map<String, Value>> = self.tokens.decode_or_none(&ticket);
            let channel: Option<String> = payload.as_ref().and_then(|claims| {
                let typed: bool =
                    claims.get("typ").and_then(Value::as_str) == Some(STREAM_TOKEN_TYPE);
                claims
                    .get(SSE_CHANNEL_CLAIM)
                    .and_then(Value::as_str)
                    .filter(|_| typed)
                    .map(ToOwned::to_owned)
            });
            channel.ok_or_else(|| unauthorized(Some(SSE_TICKET_ERROR)))?
        } else {
            let fallback: Option<U> = match &self.fallback_user {
                Some(getter) => getter(&mut parts).await?,
                None => None,
            };
            let user: U = fallback.ok_or_else(|| unauthorized(Some(SSE_TICKET_ERROR)))?;
            (self.channel_for)(&user)
        };
        self.broker
            .response(&channel, SseResponseOptions::default())
            .map_err(|error| {
                tracing::error!(target: "tempest_rust_sdk.sse", "{error}");
                AppError::default()
            })
    }
}

/// Build the router that issues SSE tickets and serves the stream: Python's
/// `make_sse_router`.
///
/// - `POST <prefix>/ticket` authenticates with `current_user` (`Ok(None)`
///   is a `401`) and answers a [`SseTicketResponseSchema`]: a JWT with
///   `typ="stream"` and the channel `channel_for(user)` in
///   [`SSE_CHANNEL_CLAIM`]. The access-token guards refuse that `typ`, so a
///   ticket lifted from a log opens one stream until it expires and calls
///   nothing else.
/// - `GET <prefix>/stream?<ticket_param>=...` checks signature, expiry and
///   `typ`, and answers [`SseBroker::response`] for the channel inside the
///   ticket. Without a ticket it asks `fallback_user`; with neither it is a
///   `401` [`SSE_TICKET_ERROR`].
///
/// Python's `channel_for` defaults to `str(user.id)`; Rust has no `id` to
/// read, so it is a required argument.
///
/// # Errors
///
/// [`SseRouterConfigError`] when `ticket_ttl` is under one second.
pub fn make_sse_router<U: Send + 'static>(
    broker: SseBroker,
    tokens: Arc<JwtUtils>,
    current_user: UserGetter<U>,
    channel_for: ChannelFor<U>,
    options: SseRouterOptions<U>,
) -> Result<Router, SseRouterConfigError> {
    let ttl_seconds: u64 = options
        .ticket_ttl
        .unwrap_or(DEFAULT_SSE_TICKET_TTL)
        .as_secs();
    if ttl_seconds < 1 {
        return Err(SseRouterConfigError);
    }
    let state: Arc<RouterState<U>> = Arc::new(RouterState {
        broker,
        tokens,
        current_user,
        fallback_user: options.fallback_user,
        channel_for,
        ttl_seconds,
        ticket_param: options.ticket_param,
    });
    let ticket_state: Arc<RouterState<U>> = Arc::clone(&state);
    let routes: Router = Router::new()
        .route(
            "/ticket",
            post(move |request: Request| {
                let state: Arc<RouterState<U>> = Arc::clone(&ticket_state);
                async move { state.issue_ticket(request.into_parts().0).await }
            }),
        )
        .route(
            "/stream",
            get(move |request: Request| {
                let state: Arc<RouterState<U>> = Arc::clone(&state);
                async move { state.stream(request.into_parts().0).await }
            }),
        );
    Ok(Router::new().nest(&options.prefix, routes))
}
