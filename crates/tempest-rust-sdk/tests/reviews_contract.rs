//! Contract tests: the reviews router and service answer what the Python
//! SDK answers.
//!
//! `tests/fixtures/reviews.json` is recorded by
//! `scripts/python_reviews_fixtures.py`: every request to
//! `make_reviews_router` on SQLite, in order, with its status and raw body,
//! then the service calls the router does not reach. Generated ids become
//! `<id:N>` (numbered by first appearance) and timestamps `<ts:SHAPE>` on
//! both sides, so the bodies are compared byte for byte.
#![cfg(all(feature = "sqlite", feature = "api"))]

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use fancy_regex::{Captures, Regex};
use sea_orm::sea_query::SqliteQueryBuilder;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, IdenStatic,
    Iterable, Schema, Set,
};
use serde_json::Value;
use tempest_rust_sdk::UnauthorizedException;
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::reviews::{
    AddCommentOptions, ListCommentsOptions, RATING_UNIQUE_CONSTRAINT, ReviewService,
    ReviewsRouterOptions, make_reviews_router, rating_unique_index,
};
use tower::ServiceExt;
use uuid::Uuid;

mod comment {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "CommentModel", comment)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rv_comments")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod rating {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "RatingModel", rating)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "rv_ratings")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const FIXTURES: &str = include_str!("fixtures/reviews.json");

/// The `ctx.error` of a body that is not JSON comes from `serde_json`, not
/// from Python's `json` module (D11); position, type and shape are the same.
const SERDE_REASON: &str = "expected ident";
const PYTHON_REASON: &str = "Expecting value";

const ANA: &str = "00000000-0000-4000-8000-0000000000a1";
const BIA: &str = "00000000-0000-4000-8000-0000000000b2";
const PRODUCT: &str = "00000000-0000-4000-8000-0000000000c3";
const OTHER: &str = "00000000-0000-4000-8000-0000000000d4";

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

/// The Python marker: generated ids numbered by first appearance,
/// timestamps reduced to their shape.
struct Marker {
    ids: HashMap<String, String>,
    uuid: Regex,
    timestamp: Regex,
    digit: Regex,
}

impl Marker {
    fn new() -> Self {
        Self {
            ids: HashMap::new(),
            uuid: Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
                .expect("regex"),
            timestamp: Regex::new(
                r"\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?",
            )
            .expect("regex"),
            digit: Regex::new(r"\d").expect("regex"),
        }
    }

    fn mark(&mut self, text: &str) -> String {
        let known: [&str; 4] = [ANA, BIA, PRODUCT, OTHER];
        let ids: &mut HashMap<String, String> = &mut self.ids;
        let marked: String = self
            .uuid
            .replace_all(text, |captures: &Captures<'_, str>| {
                let value: &str = &captures[0];
                if known.contains(&value) {
                    return value.to_owned();
                }
                let next: String = format!("<id:{}>", ids.len() + 1);
                ids.entry(value.to_owned()).or_insert(next).clone()
            })
            .into_owned();
        let digit: &Regex = &self.digit;
        self.timestamp
            .replace_all(&marked, |captures: &Captures<'_, str>| {
                format!("<ts:{}>", digit.replace_all(&captures[0], "9"))
            })
            .into_owned()
    }

    fn resolve(&self, text: &str) -> String {
        let mut resolved: String = text.to_owned();
        for (real, marker) in &self.ids {
            resolved = resolved.replace(marker.as_str(), real);
        }
        resolved
    }
}

async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    let schema = Schema::new(DbBackend::Sqlite);
    connection
        .execute(&schema.create_table_from_entity(comment::Entity))
        .await
        .expect("comments");
    connection
        .execute(&schema.create_table_from_entity(rating::Entity))
        .await
        .expect("ratings");
    connection
        .execute(&rating_unique_index::<rating::Entity>())
        .await
        .expect("unique index");
    (manager, connection)
}

type Service = ReviewService<'static, comment::Entity, rating::Entity>;

fn service(connection: &DatabaseConnection) -> Service {
    ReviewService::new(
        BaseRepository::owned(connection.clone()),
        BaseRepository::owned(connection.clone()),
    )
}

fn app(connection: &DatabaseConnection) -> Router {
    let connection: DatabaseConnection = connection.clone();
    let routes: Router = make_reviews_router::<comment::Entity, rating::Entity, ()>(
        Arc::new(move || service(&connection)),
        Arc::new(|parts| {
            let user: Option<Result<Uuid, uuid::Error>> = parts
                .headers
                .get("x-user")
                .map(|value| value.to_str().unwrap_or_default().parse());
            Box::pin(async move {
                match user {
                    None => Err(UnauthorizedException::default().into()),
                    Some(parsed) => Ok(parsed.expect("the steps send valid ids")),
                }
            })
        }),
        &ReviewsRouterOptions::default(),
    );
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

fn request(step: &Value, marker: &Marker) -> Request<Body> {
    let mut builder = Request::builder()
        .method(step["method"].as_str().expect("method"))
        .uri(step["path"].as_str().expect("path"));
    if let Some(user) = step["user"].as_str() {
        builder = builder.header("x-user", user);
    }
    let body: Body = if let Some(json) = step.get("json") {
        builder = builder.header("content-type", "application/json");
        Body::from(marker.resolve(&json.to_string()))
    } else if let Some(raw) = step["raw"].as_str() {
        builder = builder.header("content-type", "application/json");
        Body::from(raw.to_owned())
    } else {
        Body::empty()
    };
    builder.body(body).expect("request")
}

/// A `page_size` below 1: Python's answer depends on the database (D11),
/// so these steps are checked by
/// `page_sizes_below_one_answer_an_empty_page_where_python_breaks`.
fn below_one(step: &Value) -> bool {
    step["path"]
        .as_str()
        .is_some_and(|path| path.ends_with("page_size=0") || path.ends_with("page_size=-1"))
}

async fn replay(connection: &DatabaseConnection, marker: &mut Marker) {
    let app: Router = app(connection);
    for step in fixtures()["requests"].as_array().expect("requests") {
        let response = app
            .clone()
            .oneshot(request(step, marker))
            .await
            .expect("infallible");
        let status: StatusCode = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let mut body: String = marker.mark(std::str::from_utf8(&bytes).expect("utf-8"));
        if step.get("raw").is_some() {
            body = body.replace(SERDE_REASON, PYTHON_REASON);
        }
        if below_one(step) {
            continue;
        }
        let expected: u64 = step["status"].as_u64().expect("status");
        assert_eq!(u64::from(status.as_u16()), expected, "{step}");
        assert_eq!(body, step["body"].as_str().expect("body"), "{step}");
    }
}

#[tokio::test]
async fn the_router_and_service_answer_as_python() {
    let (_manager, connection) = database().await;
    let mut marker: Marker = Marker::new();
    replay(&connection, &mut marker).await;
    let service: Service = service(&connection);
    let product: Uuid = PRODUCT.parse().expect("uuid");
    let other: Uuid = OTHER.parse().expect("uuid");
    let ana: Uuid = ANA.parse().expect("uuid");
    let mut calls: Vec<String> = Vec::new();
    for user in [ANA, OTHER] {
        let found = service
            .get_user_rating("product", product, user.parse().expect("uuid"))
            .await
            .expect("rating");
        calls.push(serde_json::to_string(&found).expect("json"));
    }
    let page = service
        .list_comments(
            "product",
            product,
            ListCommentsOptions {
                page: 1,
                page_size: 2,
                ascending: false,
            },
        )
        .await
        .expect("page");
    calls.push(serde_json::to_string(&page).expect("json"));
    for (id, user, stars) in [
        ("00000000-0000-4000-8000-00000000ee01", ANA, 7_i16),
        ("00000000-0000-4000-8000-00000000ee02", BIA, 0),
    ] {
        rating::ActiveModel {
            id: Set(id.parse().expect("uuid")),
            target_type: Set("product".to_owned()),
            target_id: Set(other),
            user_id: Set(user.parse().expect("uuid")),
            stars: Set(stars),
            ..Default::default()
        }
        .insert(&connection)
        .await
        .expect("raw insert");
    }
    let aggregate = service
        .aggregate("product", other)
        .await
        .expect("aggregate");
    calls.push(serde_json::to_string(&aggregate).expect("json"));
    let rerated = service.rate("product", other, ana, 3).await.expect("rate");
    calls.push(serde_json::to_string(&rerated).expect("json"));
    let recorded: Vec<Value> = fixtures()["service"].as_array().expect("calls").clone();
    assert_eq!(calls.len(), recorded.len());
    for (call, expected) in calls.iter().zip(&recorded) {
        let ours: Value = serde_json::from_str(&marker.mark(call)).expect("json");
        let theirs: Value =
            serde_json::from_str(expected["json"].as_str().expect("json")).expect("json");
        assert_eq!(ours, theirs, "{}", expected["call"]);
    }
}

#[tokio::test]
async fn page_sizes_below_one_answer_an_empty_page_where_python_breaks() {
    let recorded: Value = fixtures();
    let steps: Vec<&Value> = recorded["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .filter(|step| below_one(step))
        .collect();
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["status"], 500);
    assert_eq!(steps[1]["status"], 200);
    assert!(
        steps[1]["body"]
            .as_str()
            .expect("body")
            .ends_with(r#""total":3,"page":1,"page_size":-1,"pages":-1}"#)
    );
    let (_manager, connection) = database().await;
    service(&connection)
        .add_comment(
            "product",
            PRODUCT.parse().expect("uuid"),
            ANA.parse().expect("uuid"),
            "kept out of the page",
            AddCommentOptions::default(),
        )
        .await
        .expect("comment");
    for (step, page_size) in steps.into_iter().zip([0, -1]) {
        let response = app(&connection)
            .oneshot(request(step, &Marker::new()))
            .await
            .expect("infallible");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(
            String::from_utf8(bytes.to_vec()).expect("utf-8"),
            format!(r#"{{"items":[],"total":1,"page":1,"page_size":{page_size},"pages":0}}"#)
        );
    }
}

#[test]
fn the_tables_have_the_python_columns() {
    let recorded: Value = fixtures();
    let columns = |kind: &str| -> Vec<(String, bool)> {
        let mut found: Vec<(String, bool)> = recorded["columns"][kind]
            .as_array()
            .expect("columns")
            .iter()
            .map(|column| {
                (
                    column["name"].as_str().expect("name").to_owned(),
                    column["nullable"].as_bool().expect("nullable"),
                )
            })
            .collect();
        found.sort();
        found
    };
    let mut comments: Vec<(String, bool)> = comment::Column::iter()
        .map(|column| (column.as_str().to_owned(), column.def().is_null()))
        .collect();
    comments.sort();
    assert_eq!(comments, columns("comment"));
    let mut ratings: Vec<(String, bool)> = rating::Column::iter()
        .map(|column| (column.as_str().to_owned(), column.def().is_null()))
        .collect();
    ratings.sort();
    assert_eq!(ratings, columns("rating"));
    let unique: String = rating_unique_index::<rating::Entity>().to_string(SqliteQueryBuilder);
    assert!(
        recorded["rating_constraints"]
            .as_array()
            .expect("constraints")
            .contains(&Value::from(format!(
                "{RATING_UNIQUE_CONSTRAINT}:target_type,target_id,user_id"
            )))
    );
    assert_eq!(
        unique,
        r#"CREATE UNIQUE INDEX "uq_rating_target_user" ON "rv_ratings" ("target_type", "target_id", "user_id")"#
    );
}
