//! Embeddings over the `OpenAI` API.

use std::fmt;

use serde_json::Value;

use super::http::{Body, Connection, HostedHttp};
use crate::genai::{DEFAULT_OPENAI_URL, GenAiError, GenAiFuture, SupportsEmbed};
use crate::http_client::HttpClient;
use crate::retry::RetryPolicy;

/// Texts per call when the caller does not say.
const DEFAULT_BATCH_SIZE: usize = 256;

/// Texts per call the API accepts.
const MAX_BATCH_SIZE: usize = 2048;

/// The arguments of [`OpenAiCompatEmbedder`].
#[derive(Clone)]
pub struct OpenAiCompatEmbedderOptions {
    /// The model id.
    pub model: String,
    /// The key, sent as `Authorization: Bearer`.
    pub api_key: String,
    /// The API root. Default [`DEFAULT_OPENAI_URL`].
    pub base_url: String,
    /// Seconds each read may take. Default `60`.
    pub timeout: f64,
    /// Length of the vectors, for a model that can shorten them.
    pub dimensions: Option<u32>,
    /// Headers on every request, under `Authorization`.
    pub extra_headers: Vec<(String, String)>,
    /// A client of yours; `timeout` and `retry_policy` are then its own.
    pub http_client: Option<HttpClient>,
    /// The retries. Default: the client's; a read that timed out is
    /// repeated, since an embedding is cheap and always the same.
    pub retry_policy: Option<RetryPolicy>,
    /// The name in the errors. Default `"openai-compatible"`.
    pub provider: String,
    /// Put before each query, for a model trained with one
    /// (`"search_query: "`).
    pub query_prefix: String,
    /// Put before each passage (`"search_document: "`).
    pub passage_prefix: String,
}

impl OpenAiCompatEmbedderOptions {
    /// The defaults for `model`.
    #[must_use]
    pub fn new(model: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            api_key: api_key.into(),
            base_url: DEFAULT_OPENAI_URL.to_owned(),
            timeout: 60.0,
            dimensions: None,
            extra_headers: Vec::new(),
            http_client: None,
            retry_policy: None,
            provider: "openai-compatible".to_owned(),
            query_prefix: String::new(),
            passage_prefix: String::new(),
        }
    }
}

impl fmt::Debug for OpenAiCompatEmbedderOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiCompatEmbedderOptions")
            .field("model", &self.model)
            .field("api_key", &"***")
            .field("base_url", &self.base_url)
            .field("timeout", &self.timeout)
            .field("dimensions", &self.dimensions)
            .field("provider", &self.provider)
            .field("query_prefix", &self.query_prefix)
            .field("passage_prefix", &self.passage_prefix)
            .finish_non_exhaustive()
    }
}

/// Turns texts into vectors over an `OpenAI`-compatible API: Python's
/// `OpenAICompatEmbedder`.
pub struct OpenAiCompatEmbedder {
    options: OpenAiCompatEmbedderOptions,
    url: String,
    http: HostedHttp,
}

impl fmt::Debug for OpenAiCompatEmbedder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("OpenAiCompatEmbedder")
            .field(&self.options)
            .finish()
    }
}

fn prefixed(prefix: &str, texts: &[String]) -> Vec<String> {
    texts.iter().map(|text| format!("{prefix}{text}")).collect()
}

/// The vectors of one answer, in the order of the texts.
fn vectors(payload: &Body) -> Vec<Vec<f64>> {
    let mut items: Vec<&Value> = payload
        .get("data")
        .and_then(Value::as_array)
        .map(|data| data.iter().collect())
        .unwrap_or_default();
    items.sort_by_key(|item| item.get("index").and_then(Value::as_i64).unwrap_or(0));
    items
        .into_iter()
        .map(|item| {
            item.get("embedding")
                .and_then(Value::as_array)
                .map(|vector| vector.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default()
        })
        .collect()
}

impl OpenAiCompatEmbedder {
    /// Build the embedder. Nothing is sent.
    ///
    /// # Errors
    ///
    /// [`GenAiError::Invalid`] for an empty `api_key`.
    pub fn new(mut options: OpenAiCompatEmbedderOptions) -> Result<Self, GenAiError> {
        if options.api_key.is_empty() {
            return Err(GenAiError::Invalid(
                "OpenAICompatEmbedder requires an api_key; it was empty.".to_owned(),
            ));
        }
        let http: HostedHttp = HostedHttp::new(Connection {
            provider: options.provider.clone(),
            api_key: options.api_key.clone(),
            http_client: options.http_client.take(),
            timeout: options.timeout,
            retry_policy: options.retry_policy.clone().unwrap_or_default(),
            extra_headers: std::mem::take(&mut options.extra_headers),
            own_headers: vec![(
                "Authorization".to_owned(),
                format!("Bearer {}", options.api_key),
            )],
        })?;
        Ok(Self {
            url: format!("{}/embeddings", options.base_url.trim_end_matches('/')),
            options,
            http,
        })
    }

    /// The model id.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.options.model
    }
}

impl SupportsEmbed for OpenAiCompatEmbedder {
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            let batch_size: usize = batch_size.unwrap_or(DEFAULT_BATCH_SIZE);
            if !(1..=MAX_BATCH_SIZE).contains(&batch_size) {
                return Err(GenAiError::Invalid(
                    "batch_size must be between 1 and 2048".to_owned(),
                ));
            }
            let mut embedded: Vec<Vec<f64>> = Vec::with_capacity(texts.len());
            for batch in texts.chunks(batch_size) {
                let mut body: Body = Body::from_iter([
                    ("model".to_owned(), Value::from(self.options.model.as_str())),
                    ("input".to_owned(), Value::from(batch)),
                ]);
                if let Some(dimensions) = self.options.dimensions {
                    body.insert("dimensions".to_owned(), Value::from(dimensions));
                }
                embedded.extend(vectors(&self.http.post(&self.url, body).await?));
            }
            Ok(embedded)
        })
    }

    fn embed_query<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            let texts: Vec<String> = prefixed(&self.options.query_prefix, texts);
            self.embed(&texts, batch_size).await
        })
    }

    fn embed_passages<'a>(
        &'a self,
        texts: &'a [String],
        batch_size: Option<usize>,
    ) -> GenAiFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            let texts: Vec<String> = prefixed(&self.options.passage_prefix, texts);
            self.embed(&texts, batch_size).await
        })
    }
}
