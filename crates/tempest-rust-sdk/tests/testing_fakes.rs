//! The fakes where the application puts the real thing, and what Python
//! cannot show: the in-process transport, shared state and concurrency.
#![cfg(all(
    feature = "testing",
    feature = "email",
    feature = "geo",
    feature = "http",
    feature = "storage",
    feature = "webpush"
))]

use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::response::Response;
use indexmap::IndexMap;
use sea_orm::DatabaseConnection;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::alerts::AdminMailer;
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository};
use tempest_rust_sdk::email::{
    BulkEmailReport, EmailAttachment, EmailUtils, SendManyOptions, SendOptions,
};
use tempest_rust_sdk::exceptions::GmapsScraperJobError;
use tempest_rust_sdk::geo::{
    Coordinate, PlaceSchema, PlacesBackend, PlacesError, RouteOptions, RoutingBackend,
    TravelEstimate,
};
use tempest_rust_sdk::integrations::messaging::zap::{
    AcceptedResponse, SendTextRequest, ZapClient, ZapClientError, ZapInbox, ZapInboxError,
    ZapSendTextOptions,
};
use tempest_rust_sdk::integrations::places::gmaps_scraper::{
    GmapsScrapeOptions, GmapsScraperClientOptions,
};
use tempest_rust_sdk::integrations::scraping::apify::{ApifyClientProtocol, ApifyItem};
use tempest_rust_sdk::integrations::social::linkedin::{LinkedInError, PublishPostOptions};
use tempest_rust_sdk::integrations::subscriptions::revenuecat::RevenueCatClientError;
use tempest_rust_sdk::privacy::{
    SubjectObjectStorage, SubjectObjectStorageOptions, SubjectPutOptions,
};
use tempest_rust_sdk::storage::{
    DownloadOptions, PutObjectOptions, StorageError, object_download_response,
};
use tempest_rust_sdk::testing::fakes::{
    FakeApifyClient, FakeEmailUtils, FakeGeocodingBackend, FakeGmapsScraperClient, FakeHttpFailure,
    FakeLinkedInClient, FakeObjectStorageClient, FakePlacesBackend, FakePushDispatcher,
    FakeRevenueCatClient, FakeRoutingBackend, FakeZapClient,
};
use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};

mod message {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapMessageModel", zap_inbound_message)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fake_zap_messages")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod delivery {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ZapDeliveryModel", zap_delivery)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fake_zap_deliveries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const PHONE: &str = "5511999999999";

fn text_to(to: &str) -> SendTextRequest {
    SendTextRequest {
        to: to.to_owned(),
        text: "Hello".to_owned(),
        ..SendTextRequest::default()
    }
}

#[test]
fn every_fake_is_shareable() {
    fn shareable<T: Send + Sync + Clone + 'static>() {}
    shareable::<FakeApifyClient>();
    shareable::<FakeEmailUtils>();
    shareable::<FakeGeocodingBackend>();
    shareable::<FakeGmapsScraperClient>();
    shareable::<FakeLinkedInClient>();
    shareable::<FakeObjectStorageClient>();
    shareable::<FakePlacesBackend>();
    shareable::<FakePushDispatcher>();
    shareable::<FakeRevenueCatClient>();
    shareable::<FakeRoutingBackend>();
    shareable::<FakeZapClient>();
}

#[tokio::test]
async fn the_zap_inbox_runs_over_the_fake() {
    let database: AsyncDatabaseManager =
        make_test_database(&TestDatabaseOptions::default(), |schema| {
            schema.register(message::Entity).register(delivery::Entity)
        })
        .await
        .expect("database");
    let db: DatabaseConnection = database.connection().expect("connection");
    let fake: FakeZapClient = FakeZapClient::default();
    let inbox: ZapInbox<'_, message::Entity, delivery::Entity> = ZapInbox::new(
        BaseRepository::owned(db.clone()),
        BaseRepository::owned(db),
        fake.client(),
    );
    let accepted: AcceptedResponse = inbox
        .send_text(PHONE, "Hello", "key-1", ZapSendTextOptions::default())
        .await
        .expect("accepted");
    assert_eq!(accepted.id.as_deref(), Some("out-1"));
    assert_eq!(fake.sent()[0].idempotency_key.as_deref(), Some("key-1"));
    fake.fail_next(FakeHttpFailure::status(503, json!({"error": "down"})));
    let refused: ZapInboxError = inbox
        .send_text(PHONE, "Hello", "key-2", ZapSendTextOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(
        refused,
        ZapInboxError::Client(ZapClientError::Status(response)) if response.status == 503
    ));
}

#[tokio::test]
async fn a_refused_argument_never_reaches_the_fake() {
    let fake: FakeZapClient = FakeZapClient::default();
    fake.fail_next(FakeHttpFailure::ReadTimeout);
    let refused = fake.client().send_text(&text_to("nobody"), None).await;
    assert!(matches!(refused, Err(ZapClientError::InvalidBody(_))));
    assert!(fake.calls().is_empty());
    assert!(
        fake.client()
            .send_text(&text_to(PHONE), None)
            .await
            .is_err()
    );
    assert_eq!(fake.calls(), ["send_text"]);

    let linkedin: FakeLinkedInClient = FakeLinkedInClient::default();
    let refused = linkedin
        .client()
        .publish_post("someone", "Hi", PublishPostOptions::default())
        .await;
    assert!(matches!(refused, Err(LinkedInError::Invalid(_))));
    assert!(linkedin.calls().is_empty());
}

#[tokio::test]
async fn a_route_the_fake_does_not_play_is_a_501() {
    let fake: FakeZapClient = FakeZapClient::default();
    let error: ZapClientError = fake.client().get_session_status().await.unwrap_err();
    let ZapClientError::Status(response) = error else {
        panic!("unexpected {error:?}");
    };
    assert_eq!(response.status, 501);
    assert_eq!(
        response.text(),
        "\"FakeZapClient does not play GET /session/status\""
    );
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn failures_neither_retry_nor_open_the_circuit() {
    let fake: FakeRevenueCatClient = FakeRevenueCatClient::default();
    for _ in 0..20 {
        fake.fail_next(FakeHttpFailure::Connect);
        let error: RevenueCatClientError =
            fake.client().get_subscriber("user-1").await.unwrap_err();
        assert!(matches!(error, RevenueCatClientError::Http(_)));
    }
    assert_eq!(fake.calls().len(), 20);
    let error: RevenueCatClientError = fake.client().get_subscriber("user-1").await.unwrap_err();
    let RevenueCatClientError::Status(response) = error else {
        panic!("unexpected {error:?}");
    };
    assert_eq!(
        response.json::<Value>().expect("JSON"),
        json!({
            "message": "FakeRevenueCatClient has no subscriber 'user-1'; \
                        seed it with set_subscriber()",
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sends_all_land() {
    let fake: FakeZapClient = FakeZapClient::default();
    let sends: Vec<tokio::task::JoinHandle<String>> = (0..64)
        .map(|_| {
            let client: ZapClient = fake.client();
            tokio::spawn(async move {
                client
                    .send_text(&text_to(PHONE), None)
                    .await
                    .expect("accepted")
                    .id
                    .expect("an id")
            })
        })
        .collect();
    let mut ids: Vec<String> = Vec::new();
    for send in sends {
        ids.push(send.await.expect("no panic"));
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 64);
    assert_eq!(fake.sent().len(), 64);
}

#[tokio::test]
async fn the_mailer_goes_where_the_application_takes_one() {
    let fake: FakeEmailUtils = FakeEmailUtils::default();
    let mailer: EmailUtils = fake.mailer();
    let admins: Arc<dyn AdminMailer> = Arc::new(mailer.clone());
    admins
        .send(&["ops@example.test".to_owned()], "Alert", "Disk full")
        .await
        .expect("sent");
    mailer
        .send(
            ["ana@example.test"],
            "Report",
            "Attached",
            SendOptions {
                attachments: vec![
                    EmailAttachment::new("a.txt", b"a".to_vec(), None).expect("a name"),
                ],
                ..SendOptions::default()
            },
        )
        .await
        .expect("sent");
    assert_eq!(fake.sent_to("ops@example.test")[0].subject, "Alert");
    assert_eq!(fake.outbox()[1].attachments.len(), 1);
}

#[tokio::test]
async fn send_many_leaves_one_message_per_address() {
    let fake: FakeEmailUtils = FakeEmailUtils::default();
    let options = || SendManyOptions {
        html: Some("<p>Hi</p>".to_owned()),
        ..SendManyOptions::default()
    };
    let to: [&str; 2] = ["a@example.test", "b@example.test"];
    fake.fail_next(AppError::default());
    assert!(
        fake.mailer()
            .send_many(to, "News", "Hi", options())
            .await
            .is_err()
    );
    let report: BulkEmailReport = fake
        .mailer()
        .send_many(to, "News", "Hi", options())
        .await
        .expect("sent");
    assert_eq!(report.delivered, 2);
    assert_eq!(report.failed(), 0);
    assert_eq!(fake.outbox().len(), 2);
    assert_eq!(fake.sent_to("b@example.test")[0].to, ["b@example.test"]);
    assert_eq!(fake.calls(), ["send_many", "send_many"]);
}

#[tokio::test]
async fn subject_storage_and_downloads_run_over_the_fake() {
    let fake: FakeObjectStorageClient = FakeObjectStorageClient::default();
    let subjects: SubjectObjectStorage = SubjectObjectStorage::new(
        Arc::new(fake.clone()),
        SubjectObjectStorageOptions::default(),
    )
    .expect("valid options");
    for name in ["a.txt", "b.txt"] {
        subjects
            .put(42, name, "hello", SubjectPutOptions::default())
            .await
            .expect("stored");
    }
    fake.fail_delete(["subjects/42/b.txt"]);
    let error: StorageError = subjects.delete_all(42).await.unwrap_err();
    assert!(matches!(error, StorageError::SubjectErasure(_)));
    assert_eq!(fake.deleted(), ["subjects/42/a.txt"]);

    fake.put_object("doc.txt", "0123", PutObjectOptions::default())
        .await
        .expect("stored");
    let response: Response = object_download_response(&fake, "doc.txt", DownloadOptions::default())
        .await
        .expect("a download");
    let body: Bytes = to_bytes(response.into_body(), 100).await.expect("a body");
    assert_eq!(body, "0123");
}

#[tokio::test]
async fn a_route_draws_its_geometry_only_when_asked() {
    let fake: FakeRoutingBackend = FakeRoutingBackend::default();
    let (origin, destination): (Coordinate, Coordinate) =
        (Coordinate::new(0.0, 0.0), Coordinate::new(1.0, 1.0));
    let plain: TravelEstimate = fake
        .route(&origin, &destination, RouteOptions::default())
        .await
        .expect("a route");
    assert!(plain.geometry.is_empty());
    let options: RouteOptions = RouteOptions {
        with_geometry: true,
        ..RouteOptions::default()
    };
    let drawn: TravelEstimate = fake
        .route(&origin, &destination, options)
        .await
        .expect("a route");
    assert_eq!(drawn.geometry, [origin, destination]);
}

fn scraper(places: Vec<PlaceSchema>) -> FakeGmapsScraperClient {
    FakeGmapsScraperClient::new(
        places,
        GmapsScraperClientOptions {
            default_keywords: vec!["bakery".to_owned()],
            ..GmapsScraperClientOptions::default()
        },
    )
    .expect("valid options")
}

#[tokio::test]
async fn a_handmade_place_crosses_the_scraper_client() {
    let here: Coordinate = Coordinate::new(-23.5505, -46.6333);
    let place: PlaceSchema = PlaceSchema {
        source: "gmaps_scraper".to_owned(),
        external_id: "gm-1".to_owned(),
        name: "Say \"cheese\", please\nnow".to_owned(),
        coordinate: Some(here),
        address: Some("Rua A, 10".to_owned()),
        categories: vec!["Bakery, café".to_owned(), "Shop".to_owned()],
        phone: Some("+55 11 98765-4321".to_owned()),
        website_uri: Some("https://bakery.test".to_owned()),
        rating: Some(4.5),
        neighborhood: Some("Centro".to_owned()),
        city: Some("São Paulo".to_owned()),
        state: Some("SP".to_owned()),
        postal_code: Some("01000-000".to_owned()),
        raw_data: Map::new(),
    };
    let fake: FakeGmapsScraperClient = scraper(vec![place.clone()]);
    let found: Vec<PlaceSchema> = fake
        .client()
        .search_nearby(&here, 800)
        .await
        .expect("a search");
    assert_eq!(found.len(), 1);
    let read: PlaceSchema = PlaceSchema {
        raw_data: Map::new(),
        ..found[0].clone()
    };
    assert_eq!(read, place);
    assert_eq!(
        fake.search_nearby(&here, 800).await.expect("a search"),
        [place]
    );
    assert_eq!(fake.calls(), ["scrape", "search_nearby"]);
}

#[tokio::test]
async fn a_scraper_failure_keeps_its_kind_across_the_client() {
    let here: Coordinate = Coordinate::new(0.0, 0.0);
    let fake: FakeGmapsScraperClient = scraper(Vec::new());
    let failures: [PlacesError; 2] = [
        PlacesError::Status {
            status: 503,
            url: String::new(),
        },
        GmapsScraperJobError {
            reason: Some("blocked".to_owned()),
            ..GmapsScraperJobError::default()
        }
        .into(),
    ];
    for failure in failures {
        fake.fail_next(failure);
    }
    let run = async || {
        fake.client()
            .scrape(&here, &["bar"], GmapsScrapeOptions::default())
            .await
    };
    assert!(matches!(
        run().await,
        Err(PlacesError::Status { status: 503, .. })
    ));
    let Err(PlacesError::GmapsScraperJob(error)) = run().await else {
        panic!("expected a failed job");
    };
    assert_eq!(error.reason.as_deref(), Some("blocked"));
    assert!(run().await.expect("a search").is_empty());
}

#[tokio::test]
async fn a_fake_does_not_print_what_it_keeps() {
    let zap: FakeZapClient = FakeZapClient::default();
    zap.client()
        .send_text(&text_to(PHONE), None)
        .await
        .expect("accepted");
    let apify: FakeApifyClient = FakeApifyClient::default();
    let item: ApifyItem = Map::from_iter([("token".to_owned(), json!("s3cret"))]);
    apify.enqueue_items(vec![item], None).expect("queued");
    let storage: FakeObjectStorageClient = FakeObjectStorageClient::default();
    let options: PutObjectOptions = PutObjectOptions {
        metadata: IndexMap::from([("k".to_owned(), "s3cret".to_owned())]),
        ..PutObjectOptions::default()
    };
    storage
        .put_object("k", "s3cret", options)
        .await
        .expect("stored");
    let printed: String = format!("{zap:?}{apify:?}{storage:?}");
    assert!(
        !printed.contains("s3cret") && !printed.contains(PHONE),
        "{printed}"
    );
    assert_eq!(
        apify
            .run_actor_sync_items("apify/a", &Map::new(), None)
            .await
            .expect("a run")
            .len(),
        1
    );
}
