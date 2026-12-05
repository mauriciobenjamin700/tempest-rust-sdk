//! `StorageSettings`: S3-compatible or local object storage.

mod checks;
mod credential;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;

use crate::python::strip;
use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};
use crate::settings::values::literal;
use crate::settings::{LocalStorageKwargs, Settings, SettingsField, StorageKwargs};

use credential::decode_local_encryption_keys;
pub use credential::{
    LOCAL_ENCRYPTION_KEY_BYTES, LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES, StorageBucketCredential,
};

/// Path the signed local-storage routes live under by default.
pub const DEFAULT_LOCAL_STORAGE_ROUTE_PREFIX: &str = "/storage";

/// Largest body the signed local-storage `PUT` accepts by default (25 MiB).
pub const DEFAULT_LOCAL_MAX_UPLOAD_BYTES: i64 = 25 * 1024 * 1024;

/// Development placeholder of `STORAGE_LOCAL_SIGNING_SECRET`, refused in
/// production.
pub const DEV_LOCAL_STORAGE_SIGNING_SECRET: &str = "tempest-local-storage-dev-only";

/// The local MinIO credential, default of both storage keys and refused in
/// production.
const MINIO_DEFAULT_CREDENTIAL: &str = "minioadmin";

/// Where objects live: `STORAGE_BACKEND`, the Python `Literal["s3",
/// "local"]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageBackend {
    /// An S3-compatible service.
    #[default]
    S3,
    /// A directory of this server, with links signed to the app's routes.
    Local,
}

impl StorageBackend {
    const CHOICES: [(&'static str, Self); 2] = [("s3", Self::S3), ("local", Self::Local)];
}

impl FromInput for StorageBackend {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        literal(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for StorageBackend {}

/// Object storage configuration: the Python `StorageSettings`. Each field
/// reads the variable of the same name in upper case; the eight that used
/// to be `MINIO_*` still read the old name as a deprecated fallback.
///
/// The defaults are a local MinIO's (`minioadmin` over plain HTTP). In
/// `ENV=production` those keys, `STORAGE_SECURE=false` (unless the bucket
/// is private behind an HTTPS public endpoint, see
/// [`private_plain_http_allowed`](Self::private_plain_http_allowed)) and
/// an explicit `STORAGE_PUBLIC_SECURE=false` are refused; with
/// `STORAGE_BACKEND=local`, the signing secret, the public URL and the
/// directory are checked instead. `STORAGE_ENABLED=false` skips all of it.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the flags are the Python fields, one environment variable each"
)]
#[settings(
    production_violations = Self::storage_violations,
    disabled_integrations = Self::storage_disabled,
    deprecated_env_aliases = &[
        ("MINIO_ENDPOINT", "STORAGE_ENDPOINT"),
        ("MINIO_ACCESS_KEY", "STORAGE_ACCESS_KEY"),
        ("MINIO_SECRET_KEY", "STORAGE_SECRET_KEY"),
        ("MINIO_SECURE", "STORAGE_SECURE"),
        ("MINIO_REGION", "STORAGE_REGION"),
        ("MINIO_DEFAULT_BUCKET", "STORAGE_DEFAULT_BUCKET"),
        ("MINIO_PUBLIC_ENDPOINT", "STORAGE_PUBLIC_ENDPOINT"),
        ("MINIO_PUBLIC_SECURE", "STORAGE_PUBLIC_SECURE"),
    ],
)]
pub struct StorageSettings {
    /// `STORAGE_ENABLED`: kill-switch; `false` skips the production checks
    /// and lists `"storage"` in `disabled_integrations()`. Default: `true`.
    #[settings(default = true)]
    pub storage_enabled: bool,
    /// `STORAGE_ENDPOINT`: `host[:port]` without scheme. Default:
    /// `localhost:9000`.
    #[settings(default = "localhost:9000")]
    pub storage_endpoint: String,
    /// `STORAGE_ACCESS_KEY`: S3 access key. Default: `minioadmin`.
    #[settings(default = MINIO_DEFAULT_CREDENTIAL)]
    pub storage_access_key: String,
    /// `STORAGE_SECRET_KEY`: S3 secret key. Default: `minioadmin`.
    #[settings(default = MINIO_DEFAULT_CREDENTIAL)]
    pub storage_secret_key: String,
    /// `STORAGE_SECURE`: HTTPS to the endpoint. Default: `false`.
    #[settings(default)]
    pub storage_secure: bool,
    /// `STORAGE_REGION`: S3 region. Default: `us-east-1`.
    #[settings(default = "us-east-1")]
    pub storage_region: String,
    /// `STORAGE_DEFAULT_BUCKET`: the implicit bucket. Default: `uploads`.
    #[settings(default = "uploads")]
    pub storage_default_bucket: String,
    /// `STORAGE_PUBLIC_ENDPOINT`: host presigned URLs are signed against;
    /// `None` reuses `STORAGE_ENDPOINT`. Default: `None`.
    pub storage_public_endpoint: Option<String>,
    /// `STORAGE_PUBLIC_SECURE`: HTTPS for the public endpoint; `None`
    /// follows `STORAGE_SECURE`. Default: `None`.
    pub storage_public_secure: Option<bool>,
    /// `STORAGE_ACCEL_REDIRECT`: deliver through nginx `X-Accel-Redirect`.
    /// Default: `false`.
    #[settings(default)]
    pub storage_accel_redirect: bool,
    /// `STORAGE_ACCEL_PREFIX`: the nginx `internal` location. Default:
    /// `/_bucket/`.
    #[settings(default = "/_bucket/")]
    pub storage_accel_prefix: String,
    /// `STORAGE_BACKEND`: `s3` or `local`. Default: `s3`.
    #[settings(default)]
    pub storage_backend: StorageBackend,
    /// `STORAGE_LOCAL_DIR`: root of the local store; absolute in
    /// production. Default: `var/storage`.
    #[settings(default = "var/storage")]
    pub storage_local_dir: String,
    /// `STORAGE_LOCAL_PUBLIC_URL`: scheme and host local links start with;
    /// `https` in production. Default: `http://127.0.0.1:8000`.
    #[settings(default = "http://127.0.0.1:8000")]
    pub storage_local_public_url: String,
    /// `STORAGE_LOCAL_ROUTE_PREFIX`: path the signed local routes are
    /// mounted at. Default: `/storage`.
    #[settings(default = DEFAULT_LOCAL_STORAGE_ROUTE_PREFIX)]
    pub storage_local_route_prefix: String,
    /// `STORAGE_LOCAL_SIGNING_SECRET`: secret of the local links. Default:
    /// [`DEV_LOCAL_STORAGE_SIGNING_SECRET`], refused in production.
    #[settings(default = DEV_LOCAL_STORAGE_SIGNING_SECRET)]
    pub storage_local_signing_secret: String,
    /// `STORAGE_LOCAL_MAX_UPLOAD_BYTES`: largest local `PUT`. Default: 25
    /// MiB.
    #[settings(default = DEFAULT_LOCAL_MAX_UPLOAD_BYTES, ge = 1)]
    pub storage_local_max_upload_bytes: i64,
    /// `STORAGE_LOCAL_ENCRYPTION_KEYS`: key id to the base64 of a 32-byte
    /// key, as JSON; set, the local store encrypts with the first. Default:
    /// `{}`.
    #[settings(default, validate = Self::check_local_encryption_keys)]
    pub storage_local_encryption_keys: IndexMap<String, String>,
    /// `STORAGE_LOCAL_ALLOW_PLAINTEXT_READ`: with keys, serve a file
    /// written before encryption. Default: `false`.
    #[settings(default)]
    pub storage_local_allow_plaintext_read: bool,
    /// `STORAGE_BUCKET_CREDENTIALS`: bucket name to its own credential, as
    /// JSON. Default: `{}`.
    #[settings(default, validate = Self::check_bucket_credentials)]
    pub storage_bucket_credentials: IndexMap<String, StorageBucketCredential>,
}

impl StorageSettings {
    /// Decode the base64 keys of `STORAGE_LOCAL_ENCRYPTION_KEYS`, in order.
    ///
    /// # Errors
    ///
    /// `STORAGE_LOCAL_ENCRYPTION_KEYS['<id>'] is not valid base64`, for the
    /// first value `base64.b64decode(value, validate=True)` refuses; the
    /// message names the key id, never the key.
    pub fn decode_local_encryption_keys(
        value: &IndexMap<String, String>,
    ) -> Result<IndexMap<String, Vec<u8>>, String> {
        decode_local_encryption_keys(value)
    }

    /// Refuse an empty bucket name.
    fn check_bucket_credentials(
        value: IndexMap<String, StorageBucketCredential>,
    ) -> Result<IndexMap<String, StorageBucketCredential>, String> {
        if value.keys().any(|bucket| strip(bucket).is_empty()) {
            return Err("STORAGE_BUCKET_CREDENTIALS has an empty bucket name".to_owned());
        }
        Ok(value)
    }

    /// Refuse a key that is not the base64 of 32 bytes, or a bad key id.
    fn check_local_encryption_keys(
        value: IndexMap<String, String>,
    ) -> Result<IndexMap<String, String>, String> {
        credential::check_encryption_keys(&decode_local_encryption_keys(&value)?)?;
        Ok(value)
    }

    /// The S3 client's options: the Python `storage_kwargs()`. `enabled`
    /// is `Some(false)` only when `STORAGE_ENABLED` is off.
    #[must_use]
    pub fn storage_kwargs(&self) -> StorageKwargs {
        StorageKwargs {
            endpoint: self.storage_endpoint.clone(),
            access_key: self.storage_access_key.clone(),
            secret_key: self.storage_secret_key.clone(),
            default_bucket: self.storage_default_bucket.clone(),
            secure: self.storage_secure,
            region: self.storage_region.clone(),
            public_endpoint: self.storage_public_endpoint.clone(),
            public_secure: self.storage_public_secure,
            accel_redirect: self.storage_accel_redirect,
            accel_prefix: self.storage_accel_prefix.clone(),
            enabled: (!self.storage_enabled).then_some(false),
        }
    }

    /// [`storage_kwargs`](Self::storage_kwargs) under its pre-rename name.
    #[deprecated(note = "use `storage_kwargs`")]
    #[must_use]
    pub fn minio_kwargs(&self) -> StorageKwargs {
        self.storage_kwargs()
    }

    /// The local store's options: the Python `local_storage_kwargs()`.
    /// With keys set, the decoded keys and the plaintext-read switch are
    /// included.
    #[must_use]
    pub fn local_storage_kwargs(&self) -> LocalStorageKwargs {
        let keyed: bool = !self.storage_local_encryption_keys.is_empty();
        LocalStorageKwargs {
            base_dir: self.storage_local_dir.clone(),
            public_url: self.storage_local_public_url.clone(),
            signing_secret: self.storage_local_signing_secret.clone(),
            default_bucket: self.storage_default_bucket.clone(),
            route_prefix: self.storage_local_route_prefix.clone(),
            max_upload_bytes: self.storage_local_max_upload_bytes,
            encryption_keys: keyed
                .then(|| decode_local_encryption_keys(&self.storage_local_encryption_keys).ok())
                .flatten(),
            allow_plaintext_read: keyed.then_some(self.storage_local_allow_plaintext_read),
            enabled: (!self.storage_enabled).then_some(false),
        }
    }

    /// List `"storage"` when `STORAGE_ENABLED` is off.
    fn storage_disabled(&self, mut disabled: Vec<String>) -> Vec<String> {
        if !self.storage_enabled {
            disabled.push("storage".to_owned());
        }
        disabled
    }
}

/// The deprecated name of [`StorageSettings`]: the Python `MinIOSettings`.
///
/// The `MINIO_*` variables keep working on [`StorageSettings`]; compose it
/// instead.
#[deprecated(note = "compose `StorageSettings`; the `MINIO_*` variables keep working")]
pub type MinioSettings = StorageSettings;
