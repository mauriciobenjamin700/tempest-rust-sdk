//! A cache of completions: only a generation that would repeat itself is
//! kept.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value};

use super::error::GenAiError;
use super::protocols::GenAiFuture;
use crate::encoding::sha256_hex;
use crate::python::{dumps_ascii, sort_keys};

/// Where completions are kept: Python's `GenerationCache` and
/// `AsyncGenerationCache` as one trait.
pub trait GenerationCache: Send + Sync {
    /// The completion under `key`, or `None`.
    fn get<'a>(&'a self, key: &'a str) -> GenAiFuture<'a, Option<String>>;

    /// Keep `value` under `key`.
    fn set<'a>(&'a self, key: &'a str, value: &'a str) -> GenAiFuture<'a, ()>;
}

/// The entries, each with the tick of its last use, and the keys by tick.
#[derive(Default)]
struct Entries {
    values: HashMap<String, (u64, String)>,
    by_use: BTreeMap<u64, String>,
    tick: u64,
}

impl Entries {
    fn touch(&mut self, key: &str) -> Option<String> {
        self.tick += 1;
        let tick: u64 = self.tick;
        let (used, value) = self.values.get_mut(key)?;
        self.by_use.remove(used);
        *used = tick;
        self.by_use.insert(tick, key.to_owned());
        Some(value.clone())
    }

    fn insert(&mut self, key: &str, value: &str, capacity: Option<NonZeroUsize>) {
        self.tick += 1;
        let entry: (u64, String) = (self.tick, value.to_owned());
        if let Some((used, _)) = self.values.insert(key.to_owned(), entry) {
            self.by_use.remove(&used);
        }
        self.by_use.insert(self.tick, key.to_owned());
        while capacity.is_some_and(|capacity| self.values.len() > capacity.get()) {
            let Some((_, oldest)) = self.by_use.pop_first() else {
                break;
            };
            self.values.remove(&oldest);
        }
    }
}

/// A cache of this process, the least recently used completion leaving
/// first when it is full. A read is a use.
pub struct InMemoryGenerationCache {
    max_entries: Option<NonZeroUsize>,
    entries: Mutex<Entries>,
}

impl Default for InMemoryGenerationCache {
    /// Room for `1024` completions.
    fn default() -> Self {
        Self::new(NonZeroUsize::new(1024))
    }
}

impl fmt::Debug for InMemoryGenerationCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InMemoryGenerationCache")
            .field("max_entries", &self.max_entries)
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl InMemoryGenerationCache {
    /// A cache of `max_entries` completions; `None` never drops one.
    #[must_use]
    pub fn new(max_entries: Option<NonZeroUsize>) -> Self {
        Self {
            max_entries,
            entries: Mutex::new(Entries::default()),
        }
    }

    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many completions it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries().values.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl GenerationCache for InMemoryGenerationCache {
    fn get<'a>(&'a self, key: &'a str) -> GenAiFuture<'a, Option<String>> {
        Box::pin(async move { Ok(self.entries().touch(key)) })
    }

    fn set<'a>(&'a self, key: &'a str, value: &'a str) -> GenAiFuture<'a, ()> {
        Box::pin(async move {
            self.entries().insert(key, value, self.max_entries);
            Ok(())
        })
    }
}

/// Whether `params` describe a generation that repeats itself: `do_sample`
/// is `false` or `temperature` is `0`.
#[must_use]
pub fn is_deterministic(params: &Map<String, Value>) -> bool {
    params.get("do_sample") == Some(&Value::Bool(false))
        || params.get("temperature").and_then(Value::as_f64) == Some(0.0)
}

/// The key of a completion: a SHA-256 of the model, the prompt and the
/// parameters, the same digest Python computes, so both SDKs share a Redis
/// cache.
///
/// `operation` is the shape of the call (`generate`, `chat`), and
/// `identity` whatever else pins the model behind the id (a revision); its
/// `null` entries are ignored.
#[must_use]
pub fn make_generation_key(
    model_id: &str,
    prompt: &str,
    params: &Map<String, Value>,
    operation: &str,
    identity: &Map<String, Value>,
) -> String {
    let mut body: Map<String, Value> = Map::from_iter([
        ("model".to_owned(), Value::from(model_id)),
        ("prompt".to_owned(), Value::from(prompt)),
        ("params".to_owned(), Value::Object(params.clone())),
    ]);
    if operation != "generate" {
        body.insert("op".to_owned(), Value::from(operation));
    }
    let pinned: Map<String, Value> = identity
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if !pinned.is_empty() {
        body.insert("identity".to_owned(), Value::Object(pinned));
    }
    sha256_hex(&dumps_ascii(&sort_keys(&Value::Object(body)), false))
}

/// The keyword arguments of [`cached_generate`].
#[derive(Debug, Clone, PartialEq)]
pub struct CachedGenerateOptions {
    /// The shape of the call. Default `"generate"`.
    pub operation: String,
    /// What else pins the model; see [`make_generation_key`].
    pub identity: Map<String, Value>,
}

impl Default for CachedGenerateOptions {
    fn default() -> Self {
        Self {
            operation: "generate".to_owned(),
            identity: Map::new(),
        }
    }
}

/// The cached completion, or what `producer` generates, kept for next time.
///
/// Without a cache, or when the generation samples
/// ([`is_deterministic`]), `producer` always runs and nothing is kept.
///
/// # Errors
///
/// What the cache or `producer` fails with.
pub async fn cached_generate<F>(
    cache: Option<&dyn GenerationCache>,
    model_id: &str,
    prompt: &str,
    params: &Map<String, Value>,
    producer: impl FnOnce() -> F + Send,
    options: CachedGenerateOptions,
) -> Result<String, GenAiError>
where
    F: Future<Output = Result<String, GenAiError>> + Send,
{
    let Some(cache) = cache.filter(|_| is_deterministic(params)) else {
        return producer().await;
    };
    let key: String = make_generation_key(
        model_id,
        prompt,
        params,
        &options.operation,
        &options.identity,
    );
    if let Some(hit) = cache.get(&key).await? {
        return Ok(hit);
    }
    let result: String = producer().await?;
    cache.set(&key, &result).await?;
    Ok(result)
}
