//! Web search: the port of `tempest_fastapi_sdk.genai.rag.search`.

use std::fmt;
use std::sync::Arc;

use serde_json::Value;

use super::context::{ContextOptions, build_context};
use super::error::RagError;
use super::extract::{ContentExtractor, DEFAULT_EXTRACT_CONCURRENCY, ExtractionResult};
use super::schemas::SearchResult;
use crate::genai::{GenAiFuture, SupportsWebRetrieve};
use crate::http_client::{HttpClient, HttpClientError, HttpResponse, RequestOptions};
use crate::python::{is_truthy, str_value};
use crate::schemas::parse_input;

/// A source of web results: Python's `WebSearchBackend`.
pub trait WebSearchBackend: Send + Sync {
    /// Up to `max_results` sources for `query`.
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
    ) -> GenAiFuture<'a, Vec<SearchResult>>;
}

/// The keyword arguments of `SearxngBackend(...)`.
#[derive(Debug, Clone, PartialEq)]
pub struct SearxngBackendOptions {
    /// Search language (`"auto"`, `"pt-BR"`).
    pub language: String,
    /// Seconds each read of a call may take.
    pub timeout: f64,
}

impl Default for SearxngBackendOptions {
    fn default() -> Self {
        Self {
            language: "auto".to_owned(),
            timeout: 10.0,
        }
    }
}

/// Web search over a self-hosted `SearXNG`, through its JSON API.
///
/// The [`HttpClient`] is yours, with its pool, retries and circuit breaker.
/// Its `SearXNG` needs `json` among the `formats` of `settings.yml`.
#[derive(Debug, Clone)]
pub struct SearxngBackend {
    base_url: String,
    options: SearxngBackendOptions,
    http: HttpClient,
}

/// What a failed call says. The URL carries the query, so it stays out, and
/// so does the transport error that would print it.
fn failure(error: &HttpClientError) -> String {
    match error {
        HttpClientError::CircuitOpen(open) => open.to_string(),
        HttpClientError::Connect(_) => "could not connect".to_owned(),
        HttpClientError::ReadTimeout => "read timed out".to_owned(),
        HttpClientError::BlockedDestination(_) => "destination not allowed".to_owned(),
        HttpClientError::InvalidUrl(_) => "invalid URL".to_owned(),
        _ => "transport error".to_owned(),
    }
}

/// `str(value)`, empty for a missing or `null` field.
fn text_field(item: &Value, name: &str) -> String {
    item.get(name)
        .filter(|value| !value.is_null())
        .map(str_value)
        .unwrap_or_default()
        .trim()
        .to_owned()
}

impl SearxngBackend {
    /// A backend for the instance at `base_url`, without `/search`.
    #[must_use]
    pub fn new(base_url: &str, http: HttpClient, options: SearxngBackendOptions) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            options,
            http,
        }
    }

    /// Run `query` and return the first `max_results` entries, in the order
    /// of `SearXNG`. An entry without a URL is skipped, after the cut.
    ///
    /// # Errors
    ///
    /// [`RagError::Failed`] when the call fails, answers a status outside
    /// `2xx`, or a body that is not the expected JSON. The message never
    /// carries the query.
    pub async fn search(
        &self,
        query: &str,
        max_results: usize,
    ) -> Result<Vec<SearchResult>, RagError> {
        let params: Vec<(String, String)> = [
            ("q", query),
            ("format", "json"),
            ("language", self.options.language.as_str()),
            ("safesearch", "0"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
        let options: RequestOptions = RequestOptions {
            params: Some(params),
            timeout: Some(self.options.timeout),
            ..RequestOptions::default()
        };
        let failed = |reason: String| RagError::Failed(format!("SearXNG request failed: {reason}"));
        let response: HttpResponse = self
            .http
            .get(&format!("{}/search", self.base_url), options)
            .await
            .map_err(|error| failed(failure(&error)))?;
        if !response.is_success() {
            return Err(failed(format!("HTTP {}", response.status)));
        }
        let payload: Value = response.json().map_err(|_| {
            RagError::Failed(
                "SearXNG returned a non-JSON payload (is `format: json` enabled in \
                 settings.yml?)."
                    .to_owned(),
            )
        })?;
        let Value::Object(mut payload) = payload else {
            return Err(RagError::Failed(
                "SearXNG returned a JSON payload that is not an object.".to_owned(),
            ));
        };
        let items: Vec<Value> = match payload.remove("results") {
            None => Vec::new(),
            Some(Value::Array(items)) => items,
            Some(_) => {
                return Err(RagError::Failed(
                    "SearXNG `results` field is not a list.".to_owned(),
                ));
            }
        };
        items
            .iter()
            .take(max_results)
            .filter(|item| item.get("url").is_some_and(is_truthy))
            .map(|item| {
                let score: Option<f64> = match item.get("score") {
                    None => None,
                    Some(value) => parse_input::<Option<f64>>(value, &[]).map_err(|_| {
                        RagError::Failed("SearXNG `score` field is not a number.".to_owned())
                    })?,
                };
                Ok(SearchResult {
                    title: text_field(item, "title"),
                    url: text_field(item, "url"),
                    snippet: text_field(item, "content"),
                    content: String::new(),
                    score,
                })
            })
            .collect()
    }
}

impl WebSearchBackend for SearxngBackend {
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
    ) -> GenAiFuture<'a, Vec<SearchResult>> {
        Box::pin(async move { Ok(Self::search(self, query, max_results).await?) })
    }
}

/// The keyword arguments of [`WebSearch::retrieve`].
#[derive(Debug, Clone)]
pub struct WebRetrieveOptions {
    /// Most sources in the block.
    pub max_results: usize,
    /// Fetch each result and use its page body; `None` uses the snippets.
    pub extractor: Option<ContentExtractor>,
    /// How each source is rendered.
    pub context: ContextOptions,
}

impl Default for WebRetrieveOptions {
    fn default() -> Self {
        Self {
            max_results: 5,
            extractor: None,
            context: ContextOptions::default(),
        }
    }
}

/// Web search in front of any [`WebSearchBackend`].
#[derive(Clone)]
pub struct WebSearch {
    backend: Arc<dyn WebSearchBackend>,
}

impl fmt::Debug for WebSearch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("WebSearch").finish_non_exhaustive()
    }
}

impl WebSearch {
    /// A search over `backend`.
    #[must_use]
    pub fn new(backend: Arc<dyn WebSearchBackend>) -> Self {
        Self { backend }
    }

    /// Up to `max_results` sources for `query`.
    ///
    /// # Errors
    ///
    /// What the backend raised.
    pub async fn search(
        &self,
        query: &str,
        max_results: usize,
    ) -> Result<Vec<SearchResult>, RagError> {
        Ok(self.backend.search(query, max_results).await?)
    }

    /// From a question to a context block: search, fetch the pages when
    /// there is an extractor, render with [`build_context`].
    ///
    /// A page that cannot be read falls back to its snippet.
    ///
    /// # Errors
    ///
    /// What the backend raised. A page never fails the call.
    pub async fn retrieve(
        &self,
        query: &str,
        options: WebRetrieveOptions,
    ) -> Result<String, RagError> {
        let mut results: Vec<SearchResult> = self.search(query, options.max_results).await?;
        if let Some(extractor) = &options.extractor {
            let urls: Vec<String> = results.iter().map(|result| result.url.clone()).collect();
            let outcomes: Vec<ExtractionResult> = extractor
                .extract_many(&urls, DEFAULT_EXTRACT_CONCURRENCY)
                .await;
            for (result, outcome) in results.iter_mut().zip(outcomes) {
                outcome.text.trim().clone_into(&mut result.content);
            }
        }
        Ok(build_context(query, &results, options.context))
    }
}

/// The snippets of the search engine, with the default
/// [`WebRetrieveOptions`]: no page is fetched.
impl SupportsWebRetrieve for WebSearch {
    fn retrieve<'a>(&'a self, query: &'a str, max_results: usize) -> GenAiFuture<'a, String> {
        Box::pin(async move {
            Ok(Self::retrieve(
                self,
                query,
                WebRetrieveOptions {
                    max_results,
                    ..WebRetrieveOptions::default()
                },
            )
            .await?)
        })
    }
}
