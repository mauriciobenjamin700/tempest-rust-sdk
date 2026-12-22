//! Web search without a search engine: the port of
//! `testing/fakes/search.py`.

use std::collections::HashMap;

use super::control::{Shared, Steering, steerable};
use crate::genai::rag::{SearchResult, WebSearchBackend};
use crate::genai::{GenAiError, GenAiFuture};
use crate::text::casefold;

#[derive(Default)]
struct State {
    steering: Steering<GenAiError>,
    results: HashMap<String, Vec<SearchResult>>,
    queries: Vec<String>,
}

/// A [`WebSearchBackend`] that answers what you seeded, whatever the case of
/// the query. A query nobody seeded finds nothing.
///
/// ```
/// use tempest_rust_sdk::genai::rag::{SearchResult, WebSearchBackend};
/// use tempest_rust_sdk::testing::fakes::FakeWebSearchBackend;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let web = FakeWebSearchBackend::default();
/// web.add_results("prazo de troca", [SearchResult {
///     title: "Trocas".to_owned(),
///     ..SearchResult::default()
/// }]);
/// assert_eq!(web.search("Prazo de troca", 3).await?[0].title, "Trocas");
/// assert!(web.search("frete", 3).await?.is_empty());
/// assert_eq!(web.queries(), ["Prazo de troca", "frete"]);
/// # Ok::<(), tempest_rust_sdk::genai::GenAiError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakeWebSearchBackend {
    state: Shared<State>,
}

steerable!(FakeWebSearchBackend, GenAiError);

impl FakeWebSearchBackend {
    /// Answer `query` with `results`, best first. Replaces what the query
    /// already had.
    pub fn add_results(&self, query: &str, results: impl IntoIterator<Item = SearchResult>) {
        self.state
            .lock()
            .results
            .insert(casefold(query), results.into_iter().collect());
    }

    /// Every query, in order.
    #[must_use]
    pub fn queries(&self) -> Vec<String> {
        self.state.lock().queries.clone()
    }
}

impl WebSearchBackend for FakeWebSearchBackend {
    fn search<'a>(
        &'a self,
        query: &'a str,
        max_results: usize,
    ) -> GenAiFuture<'a, Vec<SearchResult>> {
        Box::pin(async move {
            let mut state = self.state.lock();
            state.steering.record("search")?;
            state.queries.push(query.to_owned());
            Ok(state
                .results
                .get(&casefold(query))
                .map(|results| results.iter().take(max_results).cloned().collect())
                .unwrap_or_default())
        })
    }
}
