//! The options the integration fragments map onto: the Python
//! `settings/kwargs.py` `TypedDict`s.
//!
//! Each struct is what a `*_kwargs()` method returns, field for field. The
//! client each one configures is not part of this crate yet; serialized
//! with `serde`, each struct is the JSON of the Python dictionary
//! (a `NotRequired` key is absent when `None`).

use indexmap::IndexMap;
use serde::Serialize;

use super::HostedProvider;

/// `WebPushKwargs`: the Web Push dispatcher's options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebPushKwargs {
    /// `VAPID_PRIVATE_KEY`.
    pub vapid_private_key: String,
    /// `VAPID_SUBJECT`.
    pub vapid_subject: String,
    /// `WEBPUSH_DEFAULT_TTL_SECONDS`.
    pub ttl_seconds: i64,
}

/// `FirebaseKwargs`: the Firebase client's options; every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FirebaseKwargs {
    /// `FIREBASE_CREDENTIALS_JSON`, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials_json: Option<String>,
    /// `FIREBASE_CREDENTIALS_PATH`, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credentials_path: Option<String>,
    /// `FIREBASE_PROJECT_ID`, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// `Some(false)` when `FIREBASE_ENABLED` is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// `StorageKwargs`: the S3-compatible client's options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageKwargs {
    /// `STORAGE_ENDPOINT`.
    pub endpoint: String,
    /// `STORAGE_ACCESS_KEY`.
    pub access_key: String,
    /// `STORAGE_SECRET_KEY`.
    pub secret_key: String,
    /// `STORAGE_DEFAULT_BUCKET`.
    pub default_bucket: String,
    /// `STORAGE_SECURE`.
    pub secure: bool,
    /// `STORAGE_REGION`.
    pub region: String,
    /// `STORAGE_PUBLIC_ENDPOINT`.
    pub public_endpoint: Option<String>,
    /// `STORAGE_PUBLIC_SECURE`.
    pub public_secure: Option<bool>,
    /// `STORAGE_ACCEL_REDIRECT`.
    pub accel_redirect: bool,
    /// `STORAGE_ACCEL_PREFIX`.
    pub accel_prefix: String,
    /// `Some(false)` when `STORAGE_ENABLED` is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// `LocalStorageKwargs`: the local object store's options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalStorageKwargs {
    /// `STORAGE_LOCAL_DIR`.
    pub base_dir: String,
    /// `STORAGE_LOCAL_PUBLIC_URL`.
    pub public_url: String,
    /// `STORAGE_LOCAL_SIGNING_SECRET`.
    pub signing_secret: String,
    /// `STORAGE_DEFAULT_BUCKET`.
    pub default_bucket: String,
    /// `STORAGE_LOCAL_ROUTE_PREFIX`.
    pub route_prefix: String,
    /// `STORAGE_LOCAL_MAX_UPLOAD_BYTES`.
    pub max_upload_bytes: i64,
    /// The decoded `STORAGE_LOCAL_ENCRYPTION_KEYS`, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encryption_keys: Option<IndexMap<String, Vec<u8>>>,
    /// `STORAGE_LOCAL_ALLOW_PLAINTEXT_READ`, when keys are set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_plaintext_read: Option<bool>,
    /// `Some(false)` when `STORAGE_ENABLED` is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// `AnthropicKwargs`: the Anthropic generator's options.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct AnthropicKwargs {
    /// `ANTHROPIC_MODEL`.
    pub model: String,
    /// `ANTHROPIC_API_KEY`.
    pub api_key: String,
    /// `ANTHROPIC_BASE_URL`.
    pub base_url: String,
}

/// `OpenAIKwargs`: the OpenAI-compatible generator's options for OpenAI.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OpenAiKwargs {
    /// `OPENAI_MODEL`.
    pub model: String,
    /// `OPENAI_API_KEY`.
    pub api_key: String,
    /// `OPENAI_BASE_URL`.
    pub base_url: String,
    /// `"openai"`.
    pub provider: String,
    /// `"max_completion_tokens"`: OpenAI marks `max_tokens` deprecated.
    pub max_tokens_field: String,
    /// `"json_schema"`.
    pub structured_output: String,
}

/// `OpenAISpeechKwargs`: the OpenAI-compatible transcriber's options.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct OpenAiSpeechKwargs {
    /// `OPENAI_STT_MODEL`.
    pub model: String,
    /// `OPENAI_API_KEY`.
    pub api_key: String,
    /// `OPENAI_BASE_URL`.
    pub base_url: String,
    /// `"openai"`.
    pub provider: String,
}

/// `DeepSeekKwargs`: the OpenAI-compatible generator's options for
/// DeepSeek.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct DeepSeekKwargs {
    /// `DEEPSEEK_MODEL`.
    pub model: String,
    /// `DEEPSEEK_API_KEY`.
    pub api_key: String,
    /// `DEEPSEEK_BASE_URL`.
    pub base_url: String,
    /// `"deepseek"`.
    pub provider: String,
    /// `"json_object"`, the only JSON mode DeepSeek documents.
    pub structured_output: String,
    /// `None`: DeepSeek documents no `reasoning_effort`.
    pub effort_field: Option<String>,
    /// `false`: no PDF input documented.
    pub accepts_documents: bool,
}

/// `GeminiKwargs`: the OpenAI-compatible generator's options for Gemini.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct GeminiKwargs {
    /// `GOOGLE_MODEL`.
    pub model: String,
    /// `GOOGLE_API_KEY`.
    pub api_key: String,
    /// `GOOGLE_BASE_URL`.
    pub base_url: String,
    /// `"google"`.
    pub provider: String,
    /// `"json_schema"`.
    pub structured_output: String,
    /// [`GOOGLE_EFFORT_VALUES`](super::GOOGLE_EFFORT_VALUES).
    pub effort_values: IndexMap<String, String>,
    /// `false`: no PDF input documented on the OpenAI-compatible endpoint.
    pub accepts_documents: bool,
}

/// `HostedGenAIKwargs`: `hosted_generator`'s options.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct HostedGenAiKwargs {
    /// The model id.
    pub model: String,
    /// The provider's key.
    pub api_key: String,
    /// The provider's API root.
    pub base_url: String,
    /// The provider.
    pub provider: HostedProvider,
}

/// `HTTPClientKwargs`: an HTTP client's base URL and default headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HttpClientKwargs {
    /// The base URL.
    pub base_url: String,
    /// Headers sent on every request, in order.
    pub default_headers: IndexMap<String, String>,
}

/// `HostBridgeKwargs`: the local host bridge's configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostBridgeKwargs {
    /// `HOST_ALLOWED_BASE_PATHS`.
    pub allowed_base_paths: Vec<String>,
    /// `HOST_POWERSHELL_BINARY`.
    pub powershell_binary: String,
    /// `HOST_CMD_BINARY`.
    pub cmd_binary: String,
    /// `HOST_COMMAND_TIMEOUT`.
    pub default_command_timeout: i64,
    /// `HOST_MAX_FILE_READ_BYTES`.
    pub max_file_read_bytes: i64,
}

/// `RemoteHostBridgeKwargs`: the remote host bridge's options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteHostBridgeKwargs {
    /// `HOST_BRIDGE_URL`.
    pub base_url: String,
    /// `HOST_BRIDGE_TOKEN`, revealed.
    pub token: String,
    /// `HOST_COMMAND_TIMEOUT`.
    pub default_command_timeout: i64,
}

/// `Debug` of keyword arguments that carry a key, which it masks.
macro_rules! debug_without_key {
    ($($name:ident { $($field:ident),* };)*) => {$(
        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter
                    .debug_struct(stringify!($name))
                    .field("api_key", &"***")
                    $(.field(stringify!($field), &self.$field))*
                    .finish()
            }
        }
    )*};
}

debug_without_key! {
    AnthropicKwargs { model, base_url };
    OpenAiKwargs { model, base_url, provider, max_tokens_field, structured_output };
    OpenAiSpeechKwargs { model, base_url, provider };
    DeepSeekKwargs { model, base_url, provider, structured_output, effort_field, accepts_documents };
    GeminiKwargs { model, base_url, provider, structured_output, effort_values, accepts_documents };
    HostedGenAiKwargs { model, base_url, provider };
}
