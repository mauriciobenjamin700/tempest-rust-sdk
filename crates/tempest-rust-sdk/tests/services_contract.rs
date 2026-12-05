//! Contract tests: `BaseService` and `BaseController` answer the JSON the
//! Python ones answer.
//!
//! The `service` steps of `tests/fixtures/db.json` run a Python
//! `BaseController(BaseService(repository))` whose `map_to_response`
//! builds a `BaseResponseSchema` subclass. Here the response implements
//! `From<Model>`; each response must serialize to the same bytes.
#![cfg(feature = "sqlite")]

mod common;

use chrono::NaiveDate;
use common::{fixtures, product, seeded};
use serde::Serialize;
use serde_json::{Value, json};
use tempest_rust_sdk::controllers::BaseController;
use tempest_rust_sdk::db::{BaseRepository, Filters, ListOptions, PaginateOptions};
use tempest_rust_sdk::services::BaseService;
use tempest_rust_sdk::{AppError, BaseResponseSchema};
use uuid::Uuid;

#[derive(Serialize)]
struct ProductResponseSchema {
    #[serde(flatten)]
    base: BaseResponseSchema,
    sku: String,
    name: String,
    category: Option<String>,
    price: Option<i64>,
    rating: Option<f64>,
    released_on: Option<NaiveDate>,
}

impl From<product::Model> for ProductResponseSchema {
    fn from(row: product::Model) -> Self {
        Self {
            base: BaseResponseSchema {
                id: row.id,
                is_active: row.is_active,
                created_at: row.created_at,
                updated_at: row.updated_at,
            },
            sku: row.sku,
            name: row.name,
            category: row.category,
            price: row.price,
            rating: row.rating,
            released_on: row.released_on,
        }
    }
}

#[derive(Serialize)]
struct ProductUpdateSchema {
    name: Option<String>,
    price: Option<i64>,
    category: Option<String>,
}

type Controller<'c> = BaseController<'c, product::Entity, ProductResponseSchema>;

fn json_text(value: &impl Serialize) -> Value {
    Value::from(serde_json::to_string(value).expect("serializes"))
}

fn filters(value: &Value) -> Filters {
    value.as_object().expect("object").clone()
}

fn first() -> Uuid {
    "00000000-0000-4000-8000-000000000001"
        .parse()
        .expect("uuid")
}

fn missing() -> Uuid {
    "00000000-0000-4000-8000-0000000000ff"
        .parse()
        .expect("uuid")
}

async fn run(controller: &Controller<'_>, step: &str) -> Result<Value, AppError> {
    Ok(match step {
        "get_by_id" => json_text(&controller.get_by_id(first()).await?),
        "get_missing" => json_text(&controller.get_by_id(missing()).await?),
        "list" => {
            let rows = controller
                .list(
                    &filters(&json!({"category": "eletronicos"})),
                    ListOptions {
                        order_by: Some(product::Column::Sku),
                        ..Default::default()
                    },
                )
                .await?;
            rows.iter().map(json_text).collect()
        }
        "paginate" => json_text(
            &controller
                .paginate(
                    &Filters::new(),
                    PaginateOptions {
                        order_by: Some("sku".to_owned()),
                        page: 2,
                        page_size: 2,
                        ..Default::default()
                    },
                )
                .await?,
        ),
        "count" => json!(
            controller
                .count(&filters(&json!({"is_active": true})))
                .await?
        ),
        "update" | "update_missing" => {
            let (id, data) = if step == "update" {
                (
                    first(),
                    ProductUpdateSchema {
                        name: Some("Notebook Max".to_owned()),
                        price: None,
                        category: None,
                    },
                )
            } else {
                (
                    missing(),
                    ProductUpdateSchema {
                        name: Some("x".to_owned()),
                        price: None,
                        category: None,
                    },
                )
            };
            let mut value: Value =
                serde_json::to_value(controller.update(id, &data).await?).expect("serializes");
            value.as_object_mut().expect("object").remove("updated_at");
            value
        }
        "delete" => {
            controller.delete(first()).await?;
            json!(controller.count(&Filters::new()).await?)
        }
        "service_get_or_none" => controller
            .service
            .get_or_none(&filters(&json!({"sku": "ZZ"})))
            .await?
            .map_or(Value::Null, |row| json_text(&row)),
        "service_exists" => json!(
            controller
                .service
                .exists(&filters(&json!({"sku": "B1"})))
                .await?
        ),
        other => panic!("no Rust step for {other}"),
    })
}

#[tokio::test]
async fn service_and_controller_answer_the_python_json() {
    let fixture: Value = fixtures();
    let (_manager, connection) = seeded(fixture["rows"].as_array().expect("rows")).await;
    let controller: Controller<'_> =
        BaseController::new(BaseService::new(BaseRepository::new(&connection)));
    for case in fixture["service"].as_array().expect("steps") {
        let step: &str = case["step"].as_str().expect("step");
        let actual: Value = match run(&controller, step).await {
            Ok(result) => json!({ "step": step, "result": result }),
            Err(error) => json!({"step": step, "error": {
                "status": error.status_code,
                "code": error.code,
                "message": error.message,
                "details": error.details,
            }}),
        };
        assert_eq!(&actual, case, "step {step}");
    }
}
