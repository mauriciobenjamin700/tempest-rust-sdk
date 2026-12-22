//! The connection of a hosted generator: one URL, its headers, the typed
//! errors and the event stream.

use std::sync::Arc;

use axum::http::Method;
use serde_json::{Map, Value};

use crate::genai::{
    GenAiError, GenAiFuture, HostedApiError, StreamSource, hosted_error, raise_for_hosted_status,
    sse_data,
};
use crate::http_client::{
    ByteStream, HttpClient, HttpClientError, HttpClientOptions, HttpResponse, LineStream,
    RequestBody, RequestOptions,
};
use crate::retry::RetryPolicy;

/// The body of a call.
pub(super) type Body = Map<String, Value>;

/// What a generator and an embedder need to call their provider. It has no
/// `Debug`: `api_key` and the headers are secrets.
pub(super) struct HostedHttp {
    client: HttpClient,
    provider: String,
    api_key: String,
    headers: Vec<(String, String)>,
}

/// How to reach a provider.
pub(super) struct Connection {
    pub(super) provider: String,
    pub(super) api_key: String,
    pub(super) http_client: Option<HttpClient>,
    pub(super) timeout: f64,
    pub(super) retry_policy: RetryPolicy,
    pub(super) extra_headers: Vec<(String, String)>,
    pub(super) own_headers: Vec<(String, String)>,
}

impl HostedHttp {
    /// A connection over the caller's client, or over one of its own. The
    /// provider's headers win over the extra ones.
    pub(super) fn new(connection: Connection) -> Result<Self, GenAiError> {
        let client: HttpClient = match connection.http_client {
            Some(client) => client,
            None => HttpClient::new(HttpClientOptions {
                timeout: connection.timeout,
                retry_policy: connection.retry_policy,
                ..HttpClientOptions::default()
            })
            .map_err(|error| GenAiError::Invalid(error.to_string()))?,
        };
        let mut headers: Vec<(String, String)> = connection.extra_headers;
        headers.retain(|(name, _)| {
            !connection
                .own_headers
                .iter()
                .any(|(own, _)| own.eq_ignore_ascii_case(name))
        });
        headers.extend(connection.own_headers);
        Ok(Self {
            client,
            provider: connection.provider,
            api_key: connection.api_key,
            headers,
        })
    }

    fn options(&self, body: RequestBody) -> RequestOptions {
        RequestOptions {
            body: Some(body),
            headers: self.headers.clone(),
            ..RequestOptions::default()
        }
    }

    /// The typed error, with the key masked: a provider may repeat the one
    /// it refused.
    fn masked(&self, error: HostedApiError) -> GenAiError {
        error.masking(&self.api_key).into()
    }

    fn failure(&self, error: HttpClientError) -> GenAiError {
        match error {
            HttpClientError::Status(response) => self.refusal(&response),
            other => GenAiError::Failed(Box::new(other)),
        }
    }

    /// The name in the errors.
    pub(super) fn provider(&self) -> &str {
        &self.provider
    }

    /// `text` without the key.
    pub(super) fn mask(&self, text: &str) -> String {
        text.replace(&self.api_key, "***")
    }

    /// The typed error of a reply that is not `2xx`.
    pub(super) fn refusal(&self, response: &HttpResponse) -> GenAiError {
        self.masked(hosted_error(&self.provider, response))
    }

    /// Send `body` and read the answer, whatever its status.
    pub(super) async fn send(
        &self,
        url: &str,
        body: RequestBody,
    ) -> Result<HttpResponse, GenAiError> {
        self.client
            .post(url, self.options(body))
            .await
            .map_err(|error| self.failure(error))
    }

    /// Send `body` and wait for the answer to start.
    pub(super) async fn open(
        &self,
        url: &str,
        body: RequestBody,
    ) -> Result<ByteStream, HttpClientError> {
        self.client
            .stream_bytes(Method::POST, url, self.options(body))
            .await
    }

    /// Send `body` and read the JSON object of the answer.
    pub(super) async fn post(&self, url: &str, body: Body) -> Result<Body, GenAiError> {
        let response: HttpResponse = self
            .send(url, RequestBody::Json(Value::Object(body)))
            .await?;
        raise_for_hosted_status(&self.provider, &response).map_err(|error| self.masked(error))?;
        response
            .json()
            .map_err(|_| GenAiError::NoJson("the provider's answer is not a JSON object"))
    }
}

/// What an event of the stream means.
pub(super) enum Step<T> {
    /// Nothing for the caller.
    Skip,
    /// A piece of the reply.
    Piece(T),
    /// The provider said the reply is over.
    Stop,
}

/// Reads the events of one provider.
pub(super) trait EventReader<T>: Send {
    /// What `event` means.
    fn read(&mut self, event: Body) -> Result<Step<T>, HostedApiError>;

    /// A last piece, when the stream ended.
    fn finish(&mut self) -> Option<T> {
        None
    }
}

/// A reply read from an event stream. The request goes out on the first
/// `next`, and dropping it closes the connection.
pub(super) struct EventStream<R> {
    http: Arc<HostedHttp>,
    url: String,
    body: Option<Result<Body, GenAiError>>,
    lines: Option<LineStream>,
    reader: R,
}

impl<R> EventStream<R> {
    /// The reply to `body`; a `body` that could not be built is the error
    /// of the first `next`.
    pub(super) const fn new(
        http: Arc<HostedHttp>,
        url: String,
        body: Result<Body, GenAiError>,
        reader: R,
    ) -> Self {
        Self {
            http,
            url,
            body: Some(body),
            lines: None,
            reader,
        }
    }

    /// Send the request, once. The body stays until the answer came, so a
    /// cancelled `next` can be called again.
    async fn open(&mut self) -> Result<(), GenAiError> {
        if let Some(Err(error)) = self.body.take_if(|body| body.is_err()) {
            return Err(error);
        }
        let Some(Ok(body)) = &self.body else {
            return Ok(());
        };
        let lines: LineStream = self
            .http
            .client
            .stream(
                Method::POST,
                &self.url,
                self.http
                    .options(RequestBody::Json(Value::Object(body.clone()))),
            )
            .await
            .map_err(|error| self.http.failure(error))?;
        self.lines = Some(lines);
        self.body = None;
        Ok(())
    }
}

impl<T: Send, R: EventReader<T>> StreamSource<T> for EventStream<R> {
    fn next(&mut self) -> GenAiFuture<'_, Option<T>> {
        Box::pin(async move {
            self.open().await?;
            while let Some(lines) = &mut self.lines {
                let Some(line) = lines.next_line().await else {
                    self.lines = None;
                    return Ok(self.reader.finish());
                };
                let line: String = line.map_err(|error| self.http.failure(error))?;
                let Some(event) = sse_data(&line) else {
                    continue;
                };
                match self
                    .reader
                    .read(event)
                    .map_err(|error| self.http.masked(error))?
                {
                    Step::Skip => {}
                    Step::Piece(piece) => return Ok(Some(piece)),
                    Step::Stop => {
                        self.lines = None;
                        return Ok(self.reader.finish());
                    }
                }
            }
            Ok(None)
        })
    }
}
