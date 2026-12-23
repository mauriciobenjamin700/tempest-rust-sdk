//! What the fakes behind a real client share: the failure a provider can
//! cause, and a client answered in process.

use std::sync::Arc;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use reqwest::Method;
use reqwest::dns::{Name, Resolve, Resolving};
use serde::de::DeserializeOwned;
use serde_json::Value;

#[cfg(feature = "mercado-pago")]
use crate::http_client::HttpClientOptions;
use crate::http_client::{HttpClient, HttpClientError, InProcess};

/// How a provider fails, for the `fail_next` of the fakes that hand out a
/// real client.
///
/// The client turns it into its own error, so the branch under test is the
/// one production takes: a `401` of `FakeLinkedInClient` comes out as
/// `LinkedInError::Unauthorized`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum FakeHttpFailure {
    /// The provider answers this status.
    Status {
        /// The HTTP status.
        status: u16,
        /// The headers, such as `retry-after`.
        headers: Vec<(String, String)>,
        /// The JSON body.
        body: Value,
    },
    /// No answer arrives in time.
    ReadTimeout,
    /// No connection can be made.
    Connect,
}

impl FakeHttpFailure {
    /// The provider answers `status` with `body`, and no header.
    #[must_use]
    pub const fn status(status: u16, body: Value) -> Self {
        Self::Status {
            status,
            headers: Vec::new(),
            body,
        }
    }

    /// What the client sees of this failure.
    pub(super) fn outcome(self) -> Outcome {
        match self {
            Self::Status {
                status,
                headers,
                body,
            } => Outcome::Answer(FakeAnswer {
                status,
                headers,
                body: Bytes::from(body.to_string()),
            }),
            Self::ReadTimeout => Outcome::Transport(HttpClientError::ReadTimeout),
            Self::Connect => Outcome::Unreachable,
        }
    }
}

/// A request as a fake reads it.
pub(super) struct FakeRequest {
    pub(super) method: Method,
    /// The path, still percent-encoded.
    pub(super) path: String,
    pub(super) headers: HeaderMap,
    pub(super) body: Bytes,
}

impl FakeRequest {
    /// The JSON body, when it is a `T`.
    pub(super) fn json<T: DeserializeOwned>(&self) -> Option<T> {
        serde_json::from_slice(&self.body).ok()
    }

    /// The header, as text.
    pub(super) fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
    }

    /// The `501` of a route the fake does not play, naming it.
    pub(super) fn unplayed(&self, fake: &str) -> Outcome {
        Outcome::json(
            501,
            &Value::from(format!(
                "{fake} does not play {} {}",
                self.method, self.path
            )),
        )
    }
}

/// An answer of a fake.
pub(super) struct FakeAnswer {
    pub(super) status: u16,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Bytes,
}

/// What comes back from a request to a fake.
pub(super) enum Outcome {
    Answer(FakeAnswer),
    Transport(HttpClientError),
    Unreachable,
}

impl Outcome {
    pub(super) fn json(status: u16, body: &Value) -> Self {
        Self::bytes(status, Bytes::from(body.to_string()))
    }

    pub(super) fn bytes(status: u16, body: Bytes) -> Self {
        Self::Answer(FakeAnswer {
            status,
            headers: Vec::new(),
            body,
        })
    }
}

/// A resolver that knows no host, so a connect fails before any socket.
struct NoHost;

impl Resolve for NoHost {
    fn resolve(&self, _: Name) -> Resolving {
        Box::pin(async { Err("the fake is unreachable, as fail_next asked".into()) })
    }
}

/// The error of a connection that could not be made. Only `reqwest` can
/// build one, so it is asked to reach a name that resolves to nothing.
async fn unreachable_host() -> HttpClientError {
    let client = reqwest::Client::builder()
        .no_proxy()
        .dns_resolver(Arc::new(NoHost))
        .build();
    let failure: Option<reqwest::Error> = match client {
        Ok(client) => client.get("http://fake.invalid/").send().await.err(),
        Err(error) => Some(error),
    };
    failure.map_or(HttpClientError::ReadTimeout, HttpClientError::from_reqwest)
}

fn response(answer: FakeAnswer) -> reqwest::Response {
    let mut response: axum::http::Response<Bytes> = axum::http::Response::new(answer.body);
    *response.status_mut() =
        StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (name, value) in answer.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            response.headers_mut().append(name, value);
        }
    }
    response.into()
}

/// Answer every request with `answer`.
fn in_process(answer: impl Fn(&FakeRequest) -> Outcome + Send + Sync + 'static) -> InProcess {
    Arc::new(move |request: reqwest::Request| {
        let body: Bytes = request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .map(Bytes::copy_from_slice)
            .unwrap_or_default();
        let outcome: Outcome = answer(&FakeRequest {
            method: request.method().clone(),
            path: request.url().path().to_owned(),
            headers: request.headers().clone(),
            body,
        });
        Box::pin(async move {
            match outcome {
                Outcome::Answer(answer) => Ok(response(answer)),
                Outcome::Transport(error) => Err(error),
                Outcome::Unreachable => Err(unreachable_host().await),
            }
        })
    })
}

/// A client whose every request is answered by `answer`, in process.
///
/// One attempt per call and no circuit breaker: a queued failure fails one
/// call, and no number of them closes the fake.
pub(super) fn fake_http_client(
    base_url: &str,
    answer: impl Fn(&FakeRequest) -> Outcome + Send + Sync + 'static,
) -> HttpClient {
    HttpClient::in_process(base_url, in_process(answer))
}

/// As [`fake_http_client`], with the retries and the breaker of `options`.
#[cfg(feature = "mercado-pago")]
pub(super) fn fake_http_client_with(
    options: HttpClientOptions,
    answer: impl Fn(&FakeRequest) -> Outcome + Send + Sync + 'static,
) -> HttpClient {
    HttpClient::in_process_with(options, in_process(answer))
}
