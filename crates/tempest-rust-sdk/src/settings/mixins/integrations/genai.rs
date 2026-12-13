//! `GenAISettings`: where local model weights live.

use crate::settings::{SecretStr, Settings};

/// Where model weights live, and whether loads may use the network: the
/// Python `GenAISettings`. Each field reads the variable of the same name
/// in upper case.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct GenAiSettings {
    /// `GENAI_CACHE_DIR`: weight cache directory; `None` keeps the
    /// `huggingface_hub` default. Default: `None`.
    pub genai_cache_dir: Option<String>,
    /// `GENAI_OFFLINE`: load from the cache without touching the network.
    /// Default: `false`.
    #[settings(default)]
    pub genai_offline: bool,
    /// `GENAI_HF_TOKEN`: Hub token for gated or private repositories.
    /// Default: `None`.
    pub genai_hf_token: Option<SecretStr>,
}
