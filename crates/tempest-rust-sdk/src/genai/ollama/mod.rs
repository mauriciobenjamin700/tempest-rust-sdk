//! Generation and embeddings on an [Ollama](https://ollama.com) daemon:
//! Python's `genai.ollama`, behind `genai-ollama`.
//!
//! [`OllamaGenerator`] implements every text trait of
//! [`genai`](crate::genai) and [`OllamaEmbedder`] the embedding one. The
//! daemon downloads, quantizes and unloads the models, so there is nothing
//! to load here; the model must have been pulled (`ollama pull llama3.2`).
//!
//! ```no_run
//! use tempest_rust_sdk::genai::ollama::{OllamaGenerator, OllamaGeneratorOptions};
//! use tempest_rust_sdk::genai::{GenAiError, GenerationOptions, SupportsGenerate, TextBackend};
//!
//! # async fn run() -> Result<(), GenAiError> {
//! let generator: OllamaGenerator =
//!     OllamaGenerator::new(OllamaGeneratorOptions::new("llama3.2"))?;
//! let answer: String = generator
//!     .generate("Explain Pix in one sentence.", GenerationOptions::default())
//!     .await?;
//!
//! let mut pieces = generator.stream("Tell me a joke.", GenerationOptions::default());
//! while let Some(piece) = pieces.next().await {
//!     print!("{}", piece?);
//! }
//! # let _ = answer;
//! # Ok(())
//! # }
//! ```

mod daemon;
mod embedder;
mod errors;
mod generator;
mod ndjson;
mod params;
mod requests;
mod schema;
mod stream;
mod truncation;

pub use embedder::{OllamaEmbedder, OllamaEmbedderOptions};
pub use errors::{OllamaError, OllamaErrorKind};
pub use generator::{OllamaGenerator, OllamaGeneratorOptions};
pub use params::{KeepAlive, OllamaCallOptions, ThinkLevel};

/// Where a local daemon listens.
pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";

/// Seconds a connect, and each read, may take.
const DEFAULT_TIMEOUT: f64 = 120.0;

/// A JSON object: a request, a reply or a line of a stream.
type Body = serde_json::Map<String, serde_json::Value>;
