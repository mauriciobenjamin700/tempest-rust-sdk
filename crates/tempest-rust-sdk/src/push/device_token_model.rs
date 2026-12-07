//! The push device table: the port of `BaseDeviceTokenModel` as
//! `make_device_token_model` builds it (`device_tokens`).

use sea_orm::entity::prelude::*;

/// One push target of one user: a browser (`p256dh`/`auth` filled) or a
/// phone (an FCM token, no keys).
///
/// `token` is unique: a device that registers again updates its row. The
/// foreign key to the user table belongs to the migration, as in
/// [`user_token_model`](crate::db::user_token_model).
#[crate::db::model(name = "DeviceTokenModel", secret_columns = ["token", "p256dh", "auth"])]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "device_tokens")]
pub struct Model {
    /// The user the device belongs to.
    #[sea_orm(indexed)]
    pub user_id: Uuid,
    /// Push endpoint URL (web) or FCM registration token (`String(512)`).
    #[sea_orm(unique, indexed, column_type = "String(StringLen::N(512))")]
    pub token: String,
    /// `web`, `ios` or `android` (`String(16)`).
    #[sea_orm(indexed, column_type = "String(StringLen::N(16))")]
    pub platform: String,
    /// Browser ECDH public key; web rows only (`String(255)`).
    #[sea_orm(column_type = "String(StringLen::N(255))", nullable)]
    pub p256dh: Option<String>,
    /// Browser auth secret; web rows only (`String(255)`).
    #[sea_orm(column_type = "String(StringLen::N(255))", nullable)]
    pub auth: Option<String>,
    /// The browser's `expirationTime`, milliseconds since epoch.
    pub expiration_time: Option<i64>,
    /// Client build identifier (`String(64)`).
    #[sea_orm(column_type = "String(StringLen::N(64))", nullable)]
    pub app_version: Option<String>,
    /// When the device last registered itself.
    pub last_seen_at: Option<ChronoDateTimeUtc>,
}

/// No relation: see [`Model`].
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
