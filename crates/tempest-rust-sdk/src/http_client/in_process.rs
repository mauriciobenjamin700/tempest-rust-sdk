//! A client answered in process, for the fakes of the `testing` feature.

use std::num::NonZeroU32;
use std::sync::Arc;

use super::{HttpClient, HttpClientError, HttpClientOptions, Inner};
use crate::core::BoxFuture;
use crate::retry::RetryPolicy;

/// Answers a request instead of the network.
pub(crate) type InProcess = Arc<
    dyn Fn(reqwest::Request) -> BoxFuture<'static, Result<reqwest::Response, HttpClientError>>
        + Send
        + Sync,
>;

impl HttpClient {
    /// A client that hands every request to `answer` and opens no
    /// connection, with one attempt per call and no circuit breaker.
    ///
    /// # Panics
    ///
    /// When `base_url` does not parse or the TLS backend does not start.
    pub(crate) fn in_process(base_url: &str, answer: InProcess) -> Self {
        let options: HttpClientOptions = HttpClientOptions {
            base_url: base_url.to_owned(),
            retry_policy: RetryPolicy {
                max_attempts: NonZeroU32::MIN,
                ..RetryPolicy::default()
            },
            failure_threshold: 0,
            ..HttpClientOptions::default()
        };
        Self::in_process_with(options, answer)
    }

    /// As [`in_process`](Self::in_process), with the retries and the breaker
    /// of `options`.
    ///
    /// # Panics
    ///
    /// When [`HttpClient::new`] refuses `options`.
    pub(crate) fn in_process_with(options: HttpClientOptions, answer: InProcess) -> Self {
        let client: Self =
            Self::new(options).unwrap_or_else(|error| panic!("in-process client: {error}"));
        let Some(inner) = Arc::into_inner(client.inner) else {
            unreachable!("the client was just built");
        };
        Self {
            inner: Arc::new(Inner {
                in_process: Some(answer),
                ..inner
            }),
        }
    }
}
