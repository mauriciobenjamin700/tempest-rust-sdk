//! `UploadSettings`: where uploads go and what they may be.

use std::collections::BTreeSet;

use crate::settings::Settings;

/// File upload constraints, the constructor arguments of the Python
/// `UploadUtils`. Each field reads the variable of the same name in upper
/// case; the sets are JSON lists (`UPLOAD_ALLOWED_EXTENSIONS='["png"]'`).
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct UploadSettings {
    /// `UPLOAD_DIR`: root directory of uploaded files; a relative path
    /// resolves from the working directory. Default: `./var/uploads`.
    #[settings(default = "./var/uploads")]
    pub upload_dir: String,
    /// `UPLOAD_MAX_SIZE_BYTES`: limit per file; `0` disables the check.
    /// Default: `10485760` (10 MiB).
    #[settings(default = 10_485_760, ge = 0)]
    pub upload_max_size_bytes: i64,
    /// `UPLOAD_ALLOWED_EXTENSIONS`: lowercase extensions without the dot;
    /// empty allows any. Default: empty.
    #[settings(default)]
    pub upload_allowed_extensions: BTreeSet<String>,
    /// `UPLOAD_ALLOWED_MIMETYPES`: MIME types; empty allows any. Default:
    /// empty.
    #[settings(default)]
    pub upload_allowed_mimetypes: BTreeSet<String>,
}
