//! `Db` and `Inject<T>`: the connection comes from any router state, and
//! the injected chain owns it.

#![cfg(all(feature = "api", feature = "testing"))]

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::FromRef;
use axum::http::Request;
use axum::routing::get;
use sea_orm::{DatabaseConnection, Set};
use tempest_rust_sdk::api::{Db, Inject};
use tempest_rust_sdk::db::{BaseRepository, WhereOptions};
use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};
use tower::ServiceExt;

mod product {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ProductModel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "product")]
    pub struct Model {
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

#[derive(Clone)]
struct AppState {
    db: DatabaseConnection,
    greeting: &'static str,
}

impl FromRef<AppState> for DatabaseConnection {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

async fn count(Inject(products): Inject<BaseRepository<'static, product::Entity>>) -> String {
    products
        .count(&serde_json::Map::new(), WhereOptions::default())
        .await
        .expect("count")
        .to_string()
}

async fn ping(Db(db): Db) -> &'static str {
    if db.ping().await.is_ok() {
        "up"
    } else {
        "down"
    }
}

async fn body(app: &Router, uri: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("infallible");
    String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf-8")
}

#[tokio::test]
async fn the_connection_comes_from_a_custom_state() {
    let database = make_test_database(&TestDatabaseOptions::default(), |schema| {
        schema.register(product::Entity)
    })
    .await
    .expect("database");
    let db: DatabaseConnection = database.connection().expect("connected");
    let state: AppState = AppState {
        db: db.clone(),
        greeting: "hi",
    };
    assert_eq!(state.greeting, "hi");
    let app: Router = Router::new()
        .route("/count", get(count))
        .route("/ping", get(ping))
        .with_state(state);
    assert_eq!(body(&app, "/ping").await, "up");
    assert_eq!(body(&app, "/count").await, "0");
    BaseRepository::<product::Entity>::owned(db)
        .add(product::ActiveModel {
            name: Set("Caneta".to_owned()),
            ..Default::default()
        })
        .await
        .expect("insert");
    assert_eq!(body(&app, "/count").await, "1");
}
