//! The helpers of `testing` over a real admin panel, a schema graph and an
//! `OpenAPI` document.
#![cfg(all(feature = "testing", feature = "admin", feature = "openapi"))]

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use sea_orm::{ColumnType, DatabaseConnection, Set};
use tempest_rust_sdk::admin::{
    AdminModel, AdminModelOptions, AdminRouterOptions, AdminSite, AdminSiteOptions,
    UserModelAuthBackend, make_admin_router,
};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::db::AsyncDatabaseManager;
use tempest_rust_sdk::privacy::{
    ColumnMetadata, ForeignKeyMetadata, OnDeleteAction, SubjectGraph, SubjectGraphOptions,
    TableMetadata,
};
use tempest_rust_sdk::testing::{
    AdminLoginError, AdminLoginOptions, AdminLoginResponse, ModelFactory, SchemaMetadataFinding,
    TestDatabaseOptions, admin_login, assert_schema_metadata, assert_subject_graph_valid,
    make_test_database, schema_metadata_findings,
};
use tower::ServiceExt;
use utoipa::{OpenApi, ToSchema};

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "UserModel", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "helper_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

async fn panel(prefix: &str) -> (Router, AsyncDatabaseManager) {
    let database: AsyncDatabaseManager =
        make_test_database(&TestDatabaseOptions::default(), |schema| {
            schema.register(user::Entity)
        })
        .await
        .expect("database");
    let db: DatabaseConnection = database.connection().expect("connection");
    let hashed: String = PasswordUtils::new(4, false)
        .hash("secret-password")
        .expect("a hash");
    ModelFactory::new(move |_| user::ActiveModel {
        email: Set("root@example.test".to_owned()),
        hashed_password: Set(hashed.clone()),
        is_admin: Set(true),
        ..Default::default()
    })
    .create(&db, |_| {})
    .await
    .expect("a user");
    let mut site: AdminSite = AdminSite::new("Shop", AdminSiteOptions::default()).expect("a site");
    site.register(AdminModel::new::<user::Entity>(AdminModelOptions::default()).expect("valid"))
        .expect("registered");
    let mut options: AdminRouterOptions<UserModelAuthBackend<user::Entity>> =
        AdminRouterOptions::new(
            db,
            UserModelAuthBackend::<user::Entity>::new("Shop"),
            "admin-secret-with-at-least-32-bytes!!",
        );
    prefix.clone_into(&mut options.prefix);
    (
        make_admin_router(site, options).expect("a router"),
        database,
    )
}

async fn home(app: &Router, prefix: &str, cookie: &str) -> StatusCode {
    let request: Request<Body> = Request::get(format!("{prefix}/"))
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("a request");
    app.clone()
        .oneshot(request)
        .await
        .expect("answered")
        .status()
}

#[tokio::test]
async fn the_login_opens_a_session() {
    let (app, _database): (Router, AsyncDatabaseManager) = panel("/backoffice").await;
    let options = || AdminLoginOptions {
        prefix: "/backoffice".to_owned(),
        headers: vec![("x-real-ip".to_owned(), "203.0.113.7".to_owned())],
    };
    let login: AdminLoginResponse =
        admin_login(&app, "root@example.test", "secret-password", options())
            .await
            .expect("submitted");
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    assert_eq!(
        home(&app, "/backoffice", &login.cookie).await,
        StatusCode::OK
    );
    assert!(!format!("{login:?}").contains(&login.cookie));

    let refused: AdminLoginResponse = admin_login(&app, "root@example.test", "wrong", options())
        .await
        .expect("submitted");
    assert_ne!(refused.status, StatusCode::SEE_OTHER);
    assert_ne!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(
        home(&app, "/backoffice", &refused.cookie).await,
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn a_page_without_a_form_is_an_error() {
    let missing: AdminLoginError = admin_login(
        &Router::new(),
        "root",
        "secret",
        AdminLoginOptions::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(missing, AdminLoginError::NoCsrfToken));
}

fn graph(on_delete: Option<OnDeleteAction>) -> SubjectGraph {
    let column = |name: &str| ColumnMetadata {
        name: name.to_owned(),
        column_type: ColumnType::Integer,
        nullable: false,
        primary_key: name == "id",
        secret: false,
    };
    let table = |name: &str, foreign_keys: Vec<ForeignKeyMetadata>| TableMetadata {
        name: name.to_owned(),
        columns: vec![column("id"), column("user_id")],
        foreign_keys,
    };
    SubjectGraph::new(
        [
            table("users", Vec::new()),
            table(
                "orders",
                vec![ForeignKeyMetadata::new("user_id", "users", "id", on_delete)],
            ),
        ],
        "users",
        SubjectGraphOptions::default(),
    )
    .expect("a graph")
}

#[test]
fn a_cascading_schema_passes() {
    assert_subject_graph_valid(&graph(Some(OnDeleteAction::Cascade)));
}

#[test]
#[should_panic(expected = "subject graph rooted at 'users' has 1 erasure violation(s):\n  - ")]
fn a_foreign_key_that_blocks_erasure_fails() {
    assert_subject_graph_valid(&graph(None));
}

/// Fully documented.
#[derive(ToSchema)]
#[allow(dead_code)]
struct AddressSchema {
    /// City name.
    #[schema(examples("Picos"))]
    city: String,
}

#[derive(ToSchema)]
#[allow(dead_code)]
struct PartialBaseSchema {
    /// Internal code.
    code: String,
}

#[derive(ToSchema)]
#[allow(dead_code)]
enum ChannelEnum {
    Web,
    Store,
}

#[derive(ToSchema)]
#[allow(dead_code)]
struct OrderSchema {
    #[schema(inline)]
    #[serde(flatten)]
    base: PartialBaseSchema,
    total: i64,
    /// Where it was placed.
    channel: ChannelEnum,
    /// Free labels.
    #[schema(examples("gift"))]
    labels: Vec<String>,
    /// Delivery.
    address: AddressSchema,
    /// Billing.
    billing: Option<AddressSchema>,
    /// Billing, inlined.
    #[schema(inline)]
    inlined: AddressSchema,
    /// Past addresses.
    past: Vec<AddressSchema>,
    items: Option<Vec<AddressSchema>>,
    pickup: Option<AddressSchema>,
}

#[derive(OpenApi)]
#[openapi(components(schemas(AddressSchema, OrderSchema, ChannelEnum)))]
struct GapsDoc;

#[derive(OpenApi)]
#[openapi(components(schemas(AddressSchema)))]
struct DocumentedDoc;

#[test]
fn every_gap_of_the_document_is_a_finding() {
    let findings: Vec<SchemaMetadataFinding> = schema_metadata_findings(&GapsDoc::openapi());
    let lines: Vec<String> = findings.iter().map(ToString::to_string).collect();
    assert_eq!(
        lines,
        [
            "OrderSchema.code: missing examples",
            "OrderSchema.items: missing description",
            "OrderSchema.pickup: missing description",
            "OrderSchema.total: missing description, examples",
        ]
    );
}

#[test]
fn a_documented_document_passes() {
    assert_schema_metadata(&DocumentedDoc::openapi());
}

#[test]
#[should_panic(
    expected = "4 schema field(s) without description/examples in the OpenAPI document:\n  \
                OrderSchema.code: missing examples"
)]
fn a_gap_fails_the_assertion() {
    assert_schema_metadata(&GapsDoc::openapi());
}
