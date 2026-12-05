//! The fragments of the integrations: only their configuration (reading,
//! validation, production rules, the `*_kwargs()` options), not the
//! clients they configure.

mod apify;
mod firebase;
mod genai;
mod gmaps_scraper;
mod google_drive;
mod google_places;
mod hostbridge;
mod hosted_genai;
mod linkedin;
mod mercado_pago;
mod openpix;
mod push;
mod revenuecat;
mod storage;
mod webpush;
mod zap;

pub use apify::{ApifyHttpKwargs, ApifySettings};
pub use firebase::FirebaseSettings;
pub use genai::GenAiSettings;
pub use gmaps_scraper::{GmapsScraperHttpKwargs, GmapsScraperSettings};
pub use google_drive::{GoogleDriveSettings, GoogleDriveStorageKwargs};
pub use google_places::{
    DEFAULT_GOOGLE_PLACES_BASE_URL, GooglePlacesHttpKwargs, GooglePlacesSettings,
};
pub use hostbridge::HostBridgeSettings;
pub use hosted_genai::{
    GOOGLE_EFFORT_VALUES, HostedGenAiError, HostedGenAiSettings, HostedProvider,
};
pub use linkedin::{LinkedInHttpKwargs, LinkedInOAuthKwargs, LinkedInSettings};
pub use mercado_pago::{MERCADO_PAGO_DEFAULT_BASE_URL, MercadoPagoSettings};
pub use openpix::{OpenPixEnvironmentEnum, OpenPixSettings};
pub use push::PushSettings;
pub use revenuecat::{REVENUECAT_API_BASE_URL, RevenueCatSettings};
#[expect(
    deprecated,
    reason = "re-exported so the deprecated name keeps resolving"
)]
pub use storage::MinioSettings;
pub use storage::{
    DEFAULT_LOCAL_MAX_UPLOAD_BYTES, DEFAULT_LOCAL_STORAGE_ROUTE_PREFIX,
    DEV_LOCAL_STORAGE_SIGNING_SECRET, LOCAL_ENCRYPTION_KEY_BYTES,
    LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES, StorageBackend, StorageBucketCredential, StorageSettings,
};
pub use webpush::{
    VAPID_SUBJECT_PATTERN, WebPushSettings, check_vapid_subject, is_valid_vapid_subject,
};
pub use zap::{ZapHttpKwargs, ZapSettings};
