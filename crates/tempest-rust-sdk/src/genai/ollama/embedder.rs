//! The embedder.

use std::fmt;

use serde_json::Value;

use super::daemon::{Connection, Daemon};
use super::{Body, DEFAULT_OLLAMA_URL, DEFAULT_TIMEOUT, KeepAlive, OllamaError};
#[cfg(feature = "prometheus")]
use crate::genai::GenAiMetrics;
use crate::genai::{GenAiError, GenAiFuture, GenAiSpan, SupportsEmbed};
use crate::http_client::HttpClient;
use crate::retry::RetryPolicy;

/// Texts per request when the caller does not say.
const DEFAULT_BATCH_SIZE: usize = 32;

/// The arguments of [`OllamaEmbedder`].
#[derive(Clone)]
pub struct OllamaEmbedderOptions {
    /// The embedding model tag, already pulled (`nomic-embed-text`).
    pub model: String,
    /// Where the daemon is. Default [`DEFAULT_OLLAMA_URL`].
    pub base_url: String,
    /// Seconds a connect, and each read, may take. Default `120`.
    pub timeout: f64,
    /// How long the model stays in memory; `None` is the daemon's default.
    pub keep_alive: Option<KeepAlive>,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
    /// The retries. Default: the client's, without repeating a read that
    /// timed out.
    pub retry_policy: Option<RetryPolicy>,
    /// Put before each text of `embed_query`, for a model trained with a
    /// prefix (`"search_query: "`). Another prefix is another vector: the
    /// index has to be built again.
    pub query_prefix: String,
    /// Put before each text of `embed_passages` (`"search_document: "`).
    pub passage_prefix: String,
    /// Where to record each call, as `embed`.
    #[cfg(feature = "prometheus")]
    pub metrics: Option<GenAiMetrics>,
}

impl OllamaEmbedderOptions {
    /// The defaults for `model`.
    #[must_use]
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            base_url: DEFAULT_OLLAMA_URL.to_owned(),
            timeout: DEFAULT_TIMEOUT,
            keep_alive: None,
            http_client: None,
            retry_policy: None,
            query_prefix: String::new(),
            passage_prefix: String::new(),
            #[cfg(feature = "prometheus")]
            metrics: None,
        }
    }
}

impl fmt::Debug for OllamaEmbedderOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OllamaEmbedderOptions")
            .field("model", &self.model)
            .field("timeout", &self.timeout)
            .field("keep_alive", &self.keep_alive)
            .field("query_prefix", &self.query_prefix)
            .field("passage_prefix", &self.passage_prefix)
            .finish_non_exhaustive()
    }
}

/// Turns texts into vectors on an Ollama daemon: Python's
/// `OllamaEmbedder`.
///
/// [`embed`](SupportsEmbed::embed) sends the texts as they are;
/// `embed_query` and `embed_passages` put the prefixes on them. 32 texts go
/// in each request unless the call says otherwise.
pub struct OllamaEmbedder {
    daemon: Daemon,
    query_prefix: String,
    passage_prefix: String,
    #[cfg(feature = "prometheus")]
    metrics: Option<GenAiMetrics>,
}

impl fmt::Debug for OllamaEmbedder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OllamaEmbedder")
            .field("model", &self.daemon.model)
            .field("query_prefix", &self.query_prefix)
            .field("passage_prefix", &self.passage_prefix)
            .finish_non_exhaustive()
    }
}

fn prefixed(prefix: &str, texts: &[String]) -> Vec<String> {
    texts.iter().map(|text| format!("{prefix}{text}")).collect()
}

/// The `embeddings` of a reply, `None` when one of them is not a list of
/// numbers.
fn vectors(reply: &Body) -> Option<Vec<Vec<f64>>> {
    match reply.get("embeddings") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(embeddings) => embeddings
            .as_array()?
            .iter()
            .map(|vector| vector.as_array()?.iter().map(Value::as_f64).collect())
            .collect(),
    }
}

impl OllamaEmbedder {
    /// Build the embedder. Nothing is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] when the HTTP client cannot be built.
    pub fn new(options: OllamaEmbedderOptions) -> Result<Self, GenAiError> {
        Ok(Self {
            daemon: Daemon::new(Connection {
                model: options.model,
                base_url: options.base_url,
                timeout: options.timeout,
                keep_alive: options.keep_alive,
                http_client: options.http_client,
                retry_policy: options.retry_policy,
            })?,
            query_prefix: options.query_prefix,
            passage_prefix: options.passage_prefix,
            #[cfg(feature = "prometheus")]
            metrics: options.metrics,
        })
    }

    /// The model tag.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.daemon.model
    }

    async fn embed_batches(
        &self,
        texts: &[String],
        batch_size: usize,
    ) -> Result<Vec<Vec<f64>>, GenAiError> {
        let mut embedded: Vec<Vec<f64>> = Vec::with_capacity(texts.len());
        for batch in texts.chunks(batch_size) {
            embedded.extend(self.embed_batch(batch).await?);
        }
        Ok(embedded)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f64>>, GenAiError> {
        let mut payload: Body = Body::from_iter([
            ("model".to_owned(), Value::from(self.model())),
            ("input".to_owned(), Value::from(texts)),
        ]);
        self.daemon.apply_keep_alive(&mut payload);
        let reply: Body = self.daemon.post("/api/embed", payload).await?;
        let vectors: Vec<Vec<f64>> = vectors(&reply).ok_or_else(|| {
            OllamaError::malformed(self.model(), "the embeddings are not lists of numbers")
        })?;
        if vectors.len() != texts.len() {
            return Err(OllamaError::malformed(
                self.model(),
                format!("{} vectors for {} texts", vectors.len(), texts.len()),
            )
            .into());
        }
        Ok(vectors)
    }
}

impl SupportsEmbed for OllamaEmbedder {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            if texts.is_empty() {
                return Ok(Vec::new());
            }
            let batch_size: usize = batch_size.unwrap_or(DEFAULT_BATCH_SIZE);
            if batch_size == 0 {
                return Err(GenAiError::Invalid(
                    "batch_size must be at least 1".to_owned(),
                ));
            }
            GenAiSpan::new("embed", self.model())
                .run(async {
                    #[cfg(feature = "prometheus")]
                    if let Some(metrics) = &self.metrics {
                        return metrics
                            .track(self.model(), "embed")
                            .run(self.embed_batches(texts, batch_size))
                            .await;
                    }
                    self.embed_batches(texts, batch_size).await
                })
                .await
        })
    }

    fn embed_query<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            let texts: Vec<String> = prefixed(&self.query_prefix, texts);
            self.embed(&texts, batch_size).await
        })
    }

    fn embed_passages<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            let texts: Vec<String> = prefixed(&self.passage_prefix, texts);
            self.embed(&texts, batch_size).await
        })
    }
}
