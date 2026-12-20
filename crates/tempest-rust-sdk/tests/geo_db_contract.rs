//! Contract tests: the database side of `geo`, as the Python SDK has it.
//!
//! `tests/fixtures/geo_db.json` is recorded by
//! `scripts/python_geo_db_fixtures.py`: the mapper order and index of a
//! model with `GeoPointMixin`, `haversine_distance_sql` evaluated on SQLite,
//! `GeoRepositoryMixin.nearby` and `paginate_nearby` over seeded rows, and
//! the column validation of `PostGISRepositoryMixin.nearby`.

#![cfg(all(feature = "geo", feature = "sqlite"))]

use sea_orm::sea_query::{Expr, PostgresQueryBuilder, Query};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend,
    EntityTrait, QueryFilter, Schema as TableSchema,
};
use serde_json::{Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::db::{
    AsyncDatabaseManager, BaseRepository, DatabaseOptions, Filters, Q, RepositoryOptions,
    TempestModel,
};
use tempest_rust_sdk::geo::{
    Coordinate, GeoDbError, GeoPointMixin, GeoRepositoryMixin, NearbyOptions,
    PaginateNearbyOptions, PostGisNearbyOptions, PostGisRepositoryMixin, geo_point_index,
    haversine_distance_sql,
};
use uuid::Uuid;

const FIXTURES: &str = include_str!("fixtures/geo_db.json");

mod geo_stores {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "GeoStore", geo_point)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "geo_stores")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(64))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(16))")]
        pub kind: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod geo_bare_points {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "BareGeoPoint", geo_point)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "geo_bare_points")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod geo_venues {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "GeoVenue")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "geo_venues")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(64))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(16))")]
        pub kind: String,
        pub lat: Option<f64>,
        pub lng: Option<f64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

type Store = geo_stores::Entity;
type Venue = geo_venues::Entity;

fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("fixture is valid JSON")
}

fn center(case: &Value) -> Coordinate {
    Coordinate::new(
        case["center"][0].as_f64().expect("lat"),
        case["center"][1].as_f64().expect("lon"),
    )
}

fn text(value: &Value) -> String {
    value.as_str().expect("text").to_owned()
}

fn row_id(row: &Value) -> Uuid {
    Uuid::from_u128(u128::from(row["id"].as_u64().expect("id")))
}

fn filters(case: &Value) -> Filters {
    case.get("extra_filters")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn error_value(error: GeoDbError) -> Value {
    match error {
        GeoDbError::InvalidArgument(message) => json!({"value_error": message}),
        GeoDbError::Repository(error) => json!({"app_error": app_error(&error)}),
    }
}

fn app_error(error: &AppError) -> Value {
    json!({
        "status": error.status_code,
        "code": error.code,
        "detail": error.message,
        "details": error.details,
    })
}

#[test]
fn the_mixin_follows_python_mapper_order_index_and_coordinate() {
    let model: Value = fixtures()["model"].clone();
    assert_eq!(json!(Store::COLUMN_ORDER), model["store_columns"]);
    assert_eq!(
        json!(geo_bare_points::Entity::COLUMN_ORDER),
        model["bare_columns"]
    );
    let index = &model["store_indexes"][0];
    let sql: String = geo_point_index::<Store>().to_string(PostgresQueryBuilder);
    let columns: Vec<String> = index["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .map(|column| format!("\"{}\"", column.as_str().expect("column")))
        .collect();
    assert!(
        sql.contains(&format!("\"{}\"", text(&index["name"]))),
        "{sql}"
    );
    assert!(sql.contains(&format!("({})", columns.join(", "))), "{sql}");
    let store = geo_stores::Model {
        id: Uuid::nil(),
        is_active: true,
        created_at: chrono::DateTime::UNIX_EPOCH,
        updated_at: chrono::DateTime::UNIX_EPOCH,
        latitude: -23.5505,
        longitude: -46.6333,
        name: "se".to_owned(),
        kind: "bar".to_owned(),
    };
    assert_eq!(json!(store.coordinate()), model["coordinate"]);
    assert_eq!(Store::coordinate(&store), store.coordinate());
}

async fn seeded() -> DatabaseConnection {
    let fixture: Value = fixtures();
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    let schema = TableSchema::new(DbBackend::Sqlite);
    db.execute(&schema.create_table_from_entity(Store::default()))
        .await
        .expect("stores table");
    db.execute(&schema.create_table_from_entity(Venue::default()))
        .await
        .expect("venues table");
    for row in fixture["stores_seed"].as_array().expect("stores") {
        geo_stores::ActiveModel {
            id: ActiveValue::Set(row_id(row)),
            name: ActiveValue::Set(text(&row["name"])),
            kind: ActiveValue::Set(text(&row["kind"])),
            latitude: ActiveValue::Set(row["latitude"].as_f64().expect("latitude")),
            longitude: ActiveValue::Set(row["longitude"].as_f64().expect("longitude")),
            is_active: ActiveValue::Set(row["is_active"].as_bool().expect("is_active")),
            ..<geo_stores::ActiveModel as Default>::default()
        }
        .insert(&db)
        .await
        .expect("seeds store");
    }
    for row in fixture["venues_seed"].as_array().expect("venues") {
        geo_venues::ActiveModel {
            id: ActiveValue::Set(row_id(row)),
            name: ActiveValue::Set(text(&row["name"])),
            kind: ActiveValue::Set(text(&row["kind"])),
            lat: ActiveValue::Set(row["lat"].as_f64()),
            lng: ActiveValue::Set(row["lng"].as_f64()),
            ..<geo_venues::ActiveModel as Default>::default()
        }
        .insert(&db)
        .await
        .expect("seeds venue");
    }
    db
}

#[tokio::test]
async fn the_haversine_sql_matches_python_on_sqlite() {
    let db: DatabaseConnection = seeded().await;
    for case in fixtures()["haversine_sql"].as_array().expect("cases") {
        let query = Query::select()
            .expr(haversine_distance_sql(
                Expr::val(case["point"][0].as_f64().expect("lat")),
                Expr::val(case["point"][1].as_f64().expect("lon")),
                &center(case),
            ))
            .to_owned();
        let row = db
            .query_one_raw(DbBackend::Sqlite.build(&query))
            .await
            .expect("runs")
            .expect("one row");
        let distance: f64 = row.try_get_by_index(0).expect("distance");
        assert_eq!(json!(distance), case["distance_km"], "{}", case["label"]);
    }
}

#[tokio::test]
async fn nearby_matches_python() {
    let db: DatabaseConnection = seeded().await;
    let repo = BaseRepository::<Store>::new(&db);
    for case in fixtures()["nearby"].as_array().expect("cases") {
        let mut options = NearbyOptions {
            extra_filters: filters(case),
            limit: case["limit"]
                .as_u64()
                .map(|limit| usize::try_from(limit).expect("limit")),
            ..NearbyOptions::default()
        };
        if let Some(field) = case["latitude_field"].as_str() {
            field.clone_into(&mut options.latitude_field);
        }
        let radius: f64 = case["radius_km"].as_f64().expect("radius");
        let actual: Value =
            match GeoRepositoryMixin::nearby(&repo, &center(case), radius, options).await {
                Ok(rows) => {
                    json!({"names": rows.iter().map(|row| row.name.clone()).collect::<Vec<_>>()})
                }
                Err(error) => error_value(error),
            };
        let expected: Value = ["names", "value_error", "app_error"]
            .iter()
            .find_map(|key| case.get(*key).map(|value| json!({ *key: value })))
            .expect("outcome");
        assert_eq!(actual, expected, "{}", case["label"]);
    }
}

fn paginate_options(case: &Value) -> PaginateNearbyOptions<Venue> {
    let mut options = PaginateNearbyOptions::<Venue> {
        extra_filters: filters(case),
        latitude_field: case["latitude_field"].as_str().unwrap_or("lat").to_owned(),
        longitude_field: case["longitude_field"].as_str().unwrap_or("lng").to_owned(),
        ..PaginateNearbyOptions::default()
    };
    if let Some(page) = case["page"].as_i64() {
        options.page = page;
    }
    if let Some(page_size) = case["page_size"].as_i64() {
        options.page_size = page_size;
    }
    if let Some(names) = case["where_or_names"].as_array() {
        options.where_ =
            Some((Q::new(json!({"name": names[0]})) | Q::new(json!({"name": names[1]}))).into());
    }
    if let Some(name) = case["exclude_name"].as_str() {
        options.query = Some(Venue::find().filter(geo_venues::Column::Name.ne(name)));
    }
    options
}

#[tokio::test]
async fn paginate_nearby_matches_python() {
    let db: DatabaseConnection = seeded().await;
    let repo = BaseRepository::<Venue>::new(&db);
    let capped = BaseRepository::<Venue>::with_options(
        &db,
        RepositoryOptions {
            max_page_size: Some(2),
            ..RepositoryOptions::default()
        },
    )
    .expect("valid options");
    for case in fixtures()["paginate_nearby"].as_array().expect("cases") {
        let label: String = text(&case["label"]);
        let chosen = if case["capped"] == true {
            &capped
        } else {
            &repo
        };
        let radius: f64 = case["radius_km"].as_f64().expect("radius");
        let outcome = chosen
            .paginate_nearby(&center(case), radius, paginate_options(case))
            .await;
        match outcome {
            Ok(page) => {
                let actual: Value = json!({
                    "items": page
                        .items
                        .iter()
                        .map(|found| json!({"name": found.row.name, "distance_km": found.distance_km}))
                        .collect::<Vec<_>>(),
                    "total": page.total,
                    "page": page.page,
                    "page_size": page.page_size,
                    "pages": page.pages,
                });
                assert_eq!(actual, case["page_result"], "{label}");
            }
            Err(error) => {
                let actual: Value = error_value(error);
                let key: &str = if case.get("value_error").is_some() {
                    "value_error"
                } else {
                    "app_error"
                };
                assert_eq!(actual, json!({ key: case[key] }), "{label}");
            }
        }
    }
}

#[tokio::test]
async fn postgis_nearby_validates_columns_as_python() {
    let db: DatabaseConnection = seeded().await;
    let repo = BaseRepository::<Store>::new(&db);
    let sao_paulo = Coordinate::new(-23.5505, -46.6333);
    for case in fixtures()["postgis_errors"].as_array().expect("cases") {
        let mut options = PostGisNearbyOptions::default();
        if let Some(field) = case["latitude_field"].as_str() {
            field.clone_into(&mut options.latitude_field);
        }
        if let Some(field) = case["longitude_field"].as_str() {
            field.clone_into(&mut options.longitude_field);
        }
        let error: GeoDbError = PostGisRepositoryMixin::nearby(&repo, &sao_paulo, 10.0, options)
            .await
            .expect_err("rejects the column");
        assert_eq!(
            error_value(error),
            json!({"value_error": case["value_error"]}),
            "{case}"
        );
    }
}
