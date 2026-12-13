//! `GoogleDriveSettings`: the service account and folder of the Google
//! Drive upload backend.

use serde::Serialize;

use crate::settings::{SecretStr, Settings};

/// `GoogleDriveStorageKwargs`: the Google Drive backend's options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GoogleDriveStorageKwargs {
    /// `GOOGLE_DRIVE_FOLDER_ID`.
    pub folder_id: String,
    /// `GOOGLE_DRIVE_CREDENTIALS_PATH`, or `None` when empty.
    pub credentials_path: Option<String>,
    /// `GOOGLE_DRIVE_CREDENTIALS_JSON`, or `None` when empty.
    pub credentials_json: Option<String>,
    /// `GOOGLE_DRIVE_DRIVE_ID`, or `None` when empty.
    pub drive_id: Option<String>,
}

/// Service account and target folder of the Google Drive upload backend:
/// the Python `GoogleDriveSettings`. Each field reads the variable of the
/// same name in upper case. With both credential fields set, the inline
/// JSON wins.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct GoogleDriveSettings {
    /// `GOOGLE_DRIVE_CREDENTIALS_PATH`: path to the service-account key.
    /// Default: `""`.
    #[settings(default)]
    pub google_drive_credentials_path: String,
    /// `GOOGLE_DRIVE_CREDENTIALS_JSON`: the service-account key inline.
    /// Default: `""`.
    #[settings(default)]
    pub google_drive_credentials_json: SecretStr,
    /// `GOOGLE_DRIVE_FOLDER_ID`: the folder uploads are written into,
    /// shared with the service account. Default: `""`.
    #[settings(default)]
    pub google_drive_folder_id: String,
    /// `GOOGLE_DRIVE_DRIVE_ID`: the Shared Drive holding the folder.
    /// Default: `""`.
    #[settings(default)]
    pub google_drive_drive_id: String,
}

impl GoogleDriveSettings {
    /// The backend's options, empty strings as `None`.
    #[must_use]
    pub fn google_drive_kwargs(&self) -> GoogleDriveStorageKwargs {
        let filled = |value: &str| (!value.is_empty()).then(|| value.to_owned());
        GoogleDriveStorageKwargs {
            folder_id: self.google_drive_folder_id.clone(),
            credentials_path: filled(&self.google_drive_credentials_path),
            credentials_json: filled(self.google_drive_credentials_json.get_secret_value()),
            drive_id: filled(&self.google_drive_drive_id),
        }
    }
}
