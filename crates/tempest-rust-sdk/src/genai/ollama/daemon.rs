//! The connection to the daemon.

use axum::http::Method;
use serde_json::Value;

use super::{Body, KeepAlive, OllamaError};
use crate::genai::GenAiError;
use crate::http_client::{
    ByteStream, HttpClient, HttpClientError, HttpClientOptions, HttpResponse, RequestBody,
    RequestOptions,
};
use crate::retry::RetryPolicy;

/// How to reach the daemon: what a generator and an embedder share.
pub(super) struct Connection {
    pub(super) model: String,
    pub(super) base_url: String,
    pub(super) timeout: f64,
    pub(super) keep_alive: Option<KeepAlive>,
    pub(super) http_client: Option<HttpClient>,
    pub(super) retry_policy: Option<RetryPolicy>,
}

/// One model on one daemon.
pub(super) struct Daemon {
    pub(super) model: String,
    base_url: String,
    keep_alive: Option<KeepAlive>,
    client: HttpClient,
}

impl Daemon {
    /// A connection over the caller's client, or over one of its own. The
    /// own one does not repeat a read that timed out: the daemon aborts the
    /// generation when the client gives up, so a retry starts it over.
    pub(super) fn new(connection: Connection) -> Result<Self, GenAiError> {
        let client: HttpClient = match connection.http_client {
            Some(client) => client,
            None => HttpClient::new(HttpClientOptions {
                timeout: connection.timeout,
                retry_policy: connection.retry_policy.unwrap_or(RetryPolicy {
                    retry_on_read_timeout: false,
                    ..RetryPolicy::default()
                }),
                ..HttpClientOptions::default()
            })
            .map_err(|error| GenAiError::Invalid(error.to_string()))?,
        };
        Ok(Self {
            model: connection.model,
            base_url: connection.base_url.trim_end_matches('/').to_owned(),
            keep_alive: connection.keep_alive,
            client,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    /// Add the `keep_alive` field, when there is one.
    pub(super) fn apply_keep_alive(&self, body: &mut Body) {
        if let Some(keep_alive) = &self.keep_alive {
            body.insert("keep_alive".to_owned(), Value::from(keep_alive));
        }
    }

    pub(super) fn failure(&self, error: HttpClientError) -> GenAiError {
        match error {
            HttpClientError::Status(response) => {
                OllamaError::from_status(&self.model, response.status, &response.content).into()
            }
            other => GenAiError::Failed(Box::new(other)),
        }
    }

    /// Read the JSON object of a reply, or of a line of a stream, and
    /// refuse the one that is an error.
    pub(super) fn decode(&self, json: &[u8]) -> Result<Body, OllamaError> {
        let decoded: Value = serde_json::from_slice(json).or_else(|_| {
            serde_json::from_str(&String::from_utf8_lossy(json)).map_err(|error| {
                OllamaError::malformed(&self.model, format!("the reply is not JSON: {error}"))
            })
        })?;
        let Value::Object(body) = decoded else {
            return Err(OllamaError::malformed(
                &self.model,
                "the reply is not a JSON object",
            ));
        };
        OllamaError::check(&self.model, &body)?;
        Ok(body)
    }

    fn read(&self, response: Result<HttpResponse, HttpClientError>) -> Result<Body, GenAiError> {
        let response: HttpResponse = response.map_err(|error| self.failure(error))?;
        if !response.is_success() {
            return Err(
                OllamaError::from_status(&self.model, response.status, &response.content).into(),
            );
        }
        Ok(self.decode(&response.content)?)
    }

    fn options(body: RequestBody) -> RequestOptions {
        RequestOptions {
            body: Some(body),
            ..RequestOptions::default()
        }
    }

    pub(super) async fn get(&self, path: &str) -> Result<Body, GenAiError> {
        let url: String = self.url(path);
        self.read(self.client.get(&url, RequestOptions::default()).await)
    }

    pub(super) async fn post(&self, path: &str, body: Body) -> Result<Body, GenAiError> {
        self.read(
            self.send(path, RequestBody::Json(Value::Object(body)))
                .await,
        )
    }

    /// Send `body` and read the reply, whatever its status.
    pub(super) async fn send(
        &self,
        path: &str,
        body: RequestBody,
    ) -> Result<HttpResponse, HttpClientError> {
        self.client.post(&self.url(path), Self::options(body)).await
    }

    /// Send `body` and wait for the reply to start.
    pub(super) async fn open(
        &self,
        path: &str,
        body: RequestBody,
    ) -> Result<ByteStream, HttpClientError> {
        self.client
            .stream_bytes(Method::POST, &self.url(path), Self::options(body))
            .await
    }

    /// Send the JSON `body` and wait for the reply to start.
    pub(super) async fn stream(&self, path: &str, body: Body) -> Result<ByteStream, GenAiError> {
        self.open(path, RequestBody::Json(Value::Object(body)))
            .await
            .map_err(|error| self.failure(error))
    }
}
