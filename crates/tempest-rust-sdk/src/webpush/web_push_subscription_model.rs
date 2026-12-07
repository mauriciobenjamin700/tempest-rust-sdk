//! The Web Push subscription table: the port of
//! `BaseWebPushSubscriptionModel` as `make_web_push_subscription_model`
//! builds it (`web_push_subscriptions`).

use sea_orm::entity::prelude::*;

/// One subscribed browser of one user: the `PushSubscription` the browser
/// produced, so the backend can deliver to every device a user opted in
/// from.
///
/// `endpoint` is unique: a device that subscribes again updates its row.
/// The foreign key to the user table belongs to the migration, as in
/// [`user_token_model`](crate::db::user_token_model).
#[crate::db::model(
    name = "WebPushSubscriptionModel",
    secret_columns = ["endpoint", "p256dh", "auth"]
)]
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "web_push_subscriptions")]
pub struct Model {
    /// The user the device belongs to.
    #[sea_orm(indexed)]
    pub user_id: Uuid,
    /// Push service endpoint URL: the device identity (`String(512)`).
    #[sea_orm(unique, indexed, column_type = "String(StringLen::N(512))")]
    pub endpoint: String,
    /// Client ECDH P-256 public key, URL-safe base64 (`String(255)`).
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub p256dh: String,
    /// Client auth secret, URL-safe base64 (`String(255)`).
    #[sea_orm(column_type = "String(StringLen::N(255))")]
    pub auth: String,
    /// The browser's `expirationTime`, milliseconds since epoch.
    pub expiration_time: Option<i64>,
    /// Device label for a "your devices" screen (`String(512)`).
    #[sea_orm(column_type = "String(StringLen::N(512))", nullable)]
    pub user_agent: Option<String>,
}

/// No relation: see [`Model`].
#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
