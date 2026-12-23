//! Stand-ins for the third parties a service talks to: the port of
//! `tempest_fastapi_sdk.testing.fakes`.
//!
//! No fake needs a credential or a network. Each one holds state and lets a
//! test move it: seed an answer, read what was sent, make the next call fail
//! ([`fail_next`](FakeTextBackend::fail_next)) as the provider would.
//!
//! A fake goes where the real thing goes, in one of two ways:
//!
//! - where the crate asks for a trait, the fake implements it:
//!   `FakeGeocodingBackend`, `FakeRoutingBackend`, `FakePlacesBackend`,
//!   `FakePushDispatcher`, `FakeObjectStorageClient`, `FakeApifyClient`,
//!   `FakeGmapsScraperClient`, [`FakeTextBackend`],
//!   [`FakeToolStreamingBackend`], [`FakeStructuredBackend`],
//!   [`FakeModerationBackend`], `FakeWebSearchBackend`, [`FakePixProvider`],
//!   [`FakeCardProvider`], [`FakePayoutProvider`];
//! - where the crate takes a concrete client, the fake hands out the **real**
//!   client, answered in process: `FakeZapClient::client`,
//!   `FakeRevenueCatClient::client`, `FakeLinkedInClient::client`,
//!   `FakeGmapsScraperClient::client`, `FakeEmailUtils::mailer` and
//!   `FakeMercadoPagoOrdersApi::http_client`. What the
//!   client refuses before sending (a malformed URN, an empty text) never
//!   reaches the fake: it is not in `calls` and does not use up a queued
//!   failure.
//!
//! Every fake is `Send + Sync`. A clone shares the state of the original, so
//! a test keeps one and gives the other away.

#[cfg(feature = "http")]
mod apify;
mod control;
#[cfg(feature = "email")]
mod email;
mod genai;
#[cfg(feature = "geo")]
mod geo;
#[cfg(all(feature = "geo", feature = "http"))]
mod gmaps_scraper;
#[cfg(feature = "http")]
mod http;
#[cfg(feature = "http")]
mod linkedin;
#[cfg(feature = "mercado-pago")]
mod mercado_pago;
mod moderation;
mod payment;
#[cfg(feature = "webpush")]
mod push;
#[cfg(feature = "http")]
mod search;
#[cfg(feature = "storage")]
mod storage;
#[cfg(feature = "http")]
mod subscriptions;
#[cfg(feature = "http")]
mod zap;

#[cfg(feature = "http")]
pub use apify::{ApifyActorCall, FakeApifyClient};
#[cfg(feature = "email")]
pub(crate) use email::Outbox;
#[cfg(feature = "email")]
pub use email::{FakeEmailUtils, FakeEmailUtilsOptions, SentEmail};
pub use genai::{
    FakeStructuredBackend, FakeTextBackend, FakeToolStreamingBackend, StructuredRequest,
};
#[cfg(feature = "geo")]
pub use geo::{FakeGeocodingBackend, FakePlaceOptions, FakePlacesBackend, FakeRoutingBackend};
#[cfg(all(feature = "geo", feature = "http"))]
pub use gmaps_scraper::{FakeGmapsScraperClient, GmapsScrapeCall};
#[cfg(feature = "http")]
pub use http::FakeHttpFailure;
#[cfg(feature = "http")]
pub use linkedin::{FakeLinkedInClient, PublishedLinkedInPost, UploadedLinkedInImage};
#[cfg(all(feature = "mercado-pago", feature = "api"))]
pub(crate) use mercado_pago::amount_cents_query;
#[cfg(all(feature = "mercado-pago", feature = "api"))]
pub use mercado_pago::make_fake_orders_app;
#[cfg(feature = "mercado-pago")]
pub use mercado_pago::{
    DEFAULT_PIX_EXPIRATION, FAKE_APPLICATION_ID, FAKE_CONTROL_PREFIX, FAKE_USER_ID,
    FAKE_WEBHOOK_SECRET, FakeMercadoPagoOrdersApi, FakeMercadoPagoOrdersApiOptions, FakeOrderReply,
    FakeOrdersError, FakeOrdersSnapshot, MercadoPagoDelivery, MercadoPagoDeliveryOptions,
    MercadoPagoTransition, STATE_SCHEMA, SqliteOrdersStateStore, build_mercado_pago_delivery,
    order_action,
};
pub use moderation::FakeModerationBackend;
pub use payment::{FakeCardProvider, FakePayoutProvider, FakePixProvider, FakePixWebhookEvent};
#[cfg(feature = "webpush")]
pub use push::{FakePushDispatcher, SentPush};
#[cfg(feature = "http")]
pub use search::FakeWebSearchBackend;
#[cfg(feature = "storage")]
pub use storage::{DEFAULT_FAKE_BUCKET, FakeObjectStorageClient};
#[cfg(feature = "http")]
pub use subscriptions::FakeRevenueCatClient;
#[cfg(feature = "http")]
pub use zap::{
    FakeZapClient, FakeZapClientOptions, ZapInboundOptions, ZapSentText, ZapStatusEventError,
    ZapStatusOptions, make_zap_inbound, make_zap_status, sign_zap_webhook,
};
