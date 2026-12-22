//! The HTTP client under a [`McpToolset`](super::McpToolset).

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use axum::http::{HeaderName, HeaderValue};
use rmcp::model::ClientJsonRpcMessage;
use rmcp::transport::common::client_side_sse::BoxedSseResponse;
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, HttpStatusError, InsufficientScopeError, StreamableHttpClient,
    StreamableHttpError, StreamableHttpPostResponse, StreamableHttpResponseLimits,
};

/// How many redirects one request follows.
const MAX_REDIRECTS: usize = 10;

/// A request that got no answer.
#[derive(Debug)]
pub(super) struct NoAnswer(&'static str);

impl fmt::Display for NoAnswer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for NoAnswer {}

/// `reqwest`, with errors that carry neither the URL nor what the server
/// answered. `rmcp` writes the errors of its transport to the log, and
/// either one can hold a credential.
#[derive(Clone)]
pub(super) struct QuietClient(reqwest::Client);

type Failure = StreamableHttpError<NoAnswer>;

/// Follow a redirect only where the credentials were meant to go: the same
/// origin, with the method and the body kept.
fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let keeps_body: bool = matches!(attempt.status().as_u16(), 307 | 308);
        let same_origin: bool = attempt
            .previous()
            .first()
            .is_some_and(|first| first.origin() == attempt.url().origin());
        if keeps_body && same_origin && attempt.previous().len() <= MAX_REDIRECTS {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

fn no_answer(error: &reqwest::Error) -> NoAnswer {
    NoAnswer(if error.is_timeout() {
        "the request timed out"
    } else if error.is_connect() {
        "the connection failed"
    } else {
        "the request failed"
    })
}

/// The status `rmcp` writes at the start of a refusal it does not know:
/// `HTTP 404 Not Found: <body>`.
fn refused_status(text: &str) -> Option<u16> {
    text.strip_prefix("HTTP ")?.get(..3)?.parse().ok()
}

fn quiet(error: StreamableHttpError<reqwest::Error>) -> Failure {
    match error {
        StreamableHttpError::Client(error) => match error.status() {
            Some(status) => HttpStatusError::new(status.as_u16(), None).into(),
            None => StreamableHttpError::Client(no_answer(&error)),
        },
        StreamableHttpError::HttpStatus(error) => StreamableHttpError::HttpStatus(error),
        StreamableHttpError::UnexpectedServerResponse(text) => refused_status(&text).map_or(
            StreamableHttpError::UnexpectedServerResponse(Cow::Borrowed("not an MCP message")),
            |status| HttpStatusError::new(status, None).into(),
        ),
        StreamableHttpError::ResponseBodyTooLarge { max_size } => {
            StreamableHttpError::ResponseBodyTooLarge { max_size }
        }
        StreamableHttpError::UnexpectedContentType(_) => {
            StreamableHttpError::UnexpectedContentType(None)
        }
        StreamableHttpError::ServerDoesNotSupportSse => {
            StreamableHttpError::ServerDoesNotSupportSse
        }
        StreamableHttpError::ServerDoesNotSupportDeleteSession => {
            StreamableHttpError::ServerDoesNotSupportDeleteSession
        }
        StreamableHttpError::AuthRequired(_) => {
            StreamableHttpError::AuthRequired(AuthRequiredError::new(String::new()))
        }
        StreamableHttpError::InsufficientScope(_) => {
            StreamableHttpError::InsufficientScope(InsufficientScopeError::new(String::new(), None))
        }
        StreamableHttpError::ReservedHeaderConflict(name) => {
            StreamableHttpError::ReservedHeaderConflict(name)
        }
        StreamableHttpError::SessionExpired => StreamableHttpError::SessionExpired,
        _ => StreamableHttpError::Client(NoAnswer("the answer could not be read")),
    }
}

impl QuietClient {
    pub(super) fn new() -> Result<Self, reqwest::Error> {
        reqwest::Client::builder()
            .pool_max_idle_per_host(0)
            .redirect(redirect_policy())
            .build()
            .map(Self)
    }
}

impl StreamableHttpClient for QuietClient {
    type Error = NoAnswer;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, Failure> {
        self.post_message_with_response_limits(
            uri,
            message,
            session_id,
            auth_header,
            custom_headers,
            StreamableHttpResponseLimits::default(),
        )
        .await
    }

    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        limits: StreamableHttpResponseLimits,
    ) -> Result<StreamableHttpPostResponse, Failure> {
        self.0
            .post_message_with_response_limits(
                uri,
                message,
                session_id,
                auth_header,
                custom_headers,
                limits,
            )
            .await
            .map_err(quiet)
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), Failure> {
        self.0
            .delete_session(uri, session_id, auth_header, custom_headers)
            .await
            .map_err(quiet)
    }

    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxedSseResponse, Failure> {
        self.0
            .get_stream(uri, session_id, last_event_id, auth_header, custom_headers)
            .await
            .map_err(quiet)
    }
}

/// The status a transport failed with, when it failed with one.
pub(super) fn status_of(error: &(dyn std::error::Error + 'static)) -> Option<u16> {
    match error.downcast_ref::<Failure>()? {
        StreamableHttpError::HttpStatus(failure) => Some(failure.status),
        StreamableHttpError::AuthRequired(_) => Some(401),
        StreamableHttpError::InsufficientScope(_) => Some(403),
        StreamableHttpError::SessionExpired => Some(404),
        _ => None,
    }
}
