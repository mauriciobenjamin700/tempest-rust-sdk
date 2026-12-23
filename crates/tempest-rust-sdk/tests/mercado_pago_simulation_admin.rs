//! The admin actions that simulate Mercado Pago, through the panel: the menu
//! and the messages Python gives, recorded by
//! `scripts/python_fake_mercado_pago_fixtures.py`.
#![cfg(all(feature = "admin", feature = "mercado-pago", feature = "testing"))]

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::response::Response;
use reqwest::Url;
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, Schema, Set};
use serde_json::Value;
use tempest_rust_sdk::admin::{
    AdminAction, AdminModel, AdminModelOptions, AdminRouterOptions, AdminSite, AdminSiteOptions,
    MercadoPagoSimulationActionsOptions, SIMULATION_ACTION_LABELS, UserModelAuthBackend,
    make_admin_router, mercado_pago_simulation_actions,
};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoDeliveryHandler, MercadoPagoOrderDelivery, MercadoPagoPixProvider,
    MercadoPagoProviderOptions, MercadoPagoRouterOptions, MercadoPagoSimulator,
    MercadoPagoSimulatorOptions, MercadoPagoTransition, MercadoPagoWebhookTarget,
    make_mercado_pago_router,
};
use tempest_rust_sdk::integrations::payment::{PixChargeRequest, PixPayer, PixProvider};
use tempest_rust_sdk::settings::{AppEnvironment, SecretStr};
use tempest_rust_sdk::testing::fakes::FakeMercadoPagoOrdersApi;
use tower::ServiceExt;
use uuid::Uuid;

mod mps_users {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MpsUser", user)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mps_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod mps_charges {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MpsCharge")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mps_charges")]
    pub struct Model {
        pub correlation_id: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const SECRET: &str = "mps-secret";

fn fixtures() -> Value {
    let fixtures: Value =
        serde_json::from_str(include_str!("fixtures/fake_mercado_pago.json")).expect("fixture");
    fixtures["admin"].clone()
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string")
}

fn list(value: &Value) -> &[Value] {
    value.as_array().expect("array")
}

fn simulator(
    api: &FakeMercadoPagoOrdersApi,
    target: Option<MercadoPagoWebhookTarget>,
) -> MercadoPagoSimulator {
    MercadoPagoSimulator::new(
        Arc::new(api.clone()),
        MercadoPagoSimulatorOptions {
            secret: Some(SecretStr::new(SECRET.to_owned())),
            environment: Some(AppEnvironment::Test),
            target,
            ..MercadoPagoSimulatorOptions::default()
        },
    )
    .expect("a simulator")
}

/// The service's webhook route, whose handler refuses the order `boom`.
fn service(provider: &MercadoPagoPixProvider) -> Router {
    let handler: MercadoPagoDeliveryHandler = Arc::new(|delivery: MercadoPagoOrderDelivery| {
        let boom: bool = delivery
            .order
            .is_some_and(|order| order["external_reference"] == "boom");
        Box::pin(async move {
            if boom {
                Err(AppError::default())
            } else {
                Ok(())
            }
        })
    });
    make_mercado_pago_router(
        Arc::new(provider.clone()),
        handler,
        MercadoPagoRouterOptions {
            secret: Some(SecretStr::new(SECRET.to_owned())),
            ..MercadoPagoRouterOptions::default()
        },
    )
    .expect("a router")
}

fn actions(simulator: &MercadoPagoSimulator) -> Vec<AdminAction> {
    let options: MercadoPagoSimulationActionsOptions = MercadoPagoSimulationActionsOptions {
        transitions: SIMULATION_ACTION_LABELS
            .iter()
            .map(|(transition, _)| *transition)
            .collect(),
        labels: vec![(MercadoPagoTransition::Cancel, "Cancelar no MP".to_owned())],
        ..MercadoPagoSimulationActionsOptions::default()
    };
    mercado_pago_simulation_actions::<mps_charges::Entity>(simulator, &options).expect("actions")
}

async fn database() -> DatabaseConnection {
    let manager: AsyncDatabaseManager =
        AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    for table in [
        schema.create_table_from_entity(mps_users::Entity),
        schema.create_table_from_entity(mps_charges::Entity),
    ] {
        db.execute(&table).await.expect("a table");
    }
    db
}

fn cookies(headers: &HeaderMap) -> String {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok()?.split(';').next())
        .collect::<Vec<&str>>()
        .join("; ")
}

fn csrf(html: &str) -> String {
    let marker: &str = "name=\"csrf_token\" value=\"";
    let start: usize = html
        .find(marker)
        .unwrap_or_else(|| panic!("no token: {html}"))
        + marker.len();
    let length: usize = html[start..].find('"').expect("a quote");
    html[start..start + length].to_owned()
}

async fn page(app: &Router, path: &str, cookie: &str) -> (HeaderMap, String) {
    let request: Request<Body> = Request::get(path)
        .header("cookie", cookie)
        .body(Body::empty())
        .expect("a request");
    let response: Response = app.clone().oneshot(request).await.expect("infallible");
    let headers: HeaderMap = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    (headers, String::from_utf8(body.to_vec()).expect("utf-8"))
}

async fn post(app: &Router, path: &str, cookie: &str, form: &[(&str, &str)]) -> Response {
    let body: String = Url::parse_with_params("http://panel/", form)
        .expect("a form")
        .query()
        .expect("a query")
        .to_owned();
    let request: Request<Body> = Request::post(path)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("cookie", cookie)
        .body(Body::from(body))
        .expect("a request");
    app.clone().oneshot(request).await.expect("infallible")
}

/// The session cookie of the operator.
async fn sign_in(app: &Router) -> String {
    let (headers, html) = page(app, "/admin/login", "").await;
    let login: Response = post(
        app,
        "/admin/login",
        &cookies(&headers),
        &[
            ("identifier", "root@example.com"),
            ("password", "Str0ng-pass!"),
            ("csrf_token", &csrf(&html)),
        ],
    )
    .await;
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    cookies(login.headers())
}

#[tokio::test]
async fn the_panel_moves_orders_and_says_what_python_says() {
    let fixtures: Value = fixtures();
    let api: FakeMercadoPagoOrdersApi = FakeMercadoPagoOrdersApi::default();
    let provider: MercadoPagoPixProvider =
        MercadoPagoPixProvider::new(api.http_client(), MercadoPagoProviderOptions::default());
    let actions: Vec<AdminAction> = actions(&simulator(
        &api,
        Some(MercadoPagoWebhookTarget::App {
            app: service(&provider),
            webhook_url: "/webhooks/mercado-pago".to_owned(),
        }),
    ));
    let menu: Vec<Value> = actions
        .iter()
        .map(|action| serde_json::json!([action.name, action.label, action.dangerous]))
        .collect();
    assert_eq!(menu, list(&fixtures["menu"]));

    let db: DatabaseConnection = database().await;
    let mut ids: HashMap<String, String> = HashMap::new();
    for reference in list(&fixtures["references"])
        .iter()
        .map(text)
        .chain(["nobody"])
    {
        if reference != "nobody" {
            let mut request: PixChargeRequest =
                PixChargeRequest::new(1990, reference).expect("valid");
            request.payer = Some(PixPayer {
                email: Some("buyer@example.com".to_owned()),
                ..PixPayer::default()
            });
            provider.create_pix_charge(&request).await.expect("created");
        }
        let id: Uuid = Uuid::new_v4();
        mps_charges::ActiveModel {
            id: Set(id),
            correlation_id: Set(reference.to_owned()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .expect("a charge");
        ids.insert(reference.to_owned(), id.to_string());
    }
    mps_users::ActiveModel {
        email: Set("root@example.com".to_owned()),
        hashed_password: Set(PasswordUtils::default().hash("Str0ng-pass!").expect("hash")),
        is_admin: Set(true),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("an admin");
    let mut site: AdminSite = AdminSite::new("Admin", AdminSiteOptions::default()).expect("a site");
    site.register(
        AdminModel::new::<mps_charges::Entity>(AdminModelOptions {
            actions,
            ..AdminModelOptions::default()
        })
        .expect("a model"),
    )
    .expect("registered");
    let mut options = AdminRouterOptions::new(
        db,
        UserModelAuthBackend::<mps_users::Entity>::new("Admin"),
        "a-secret-key-with-at-least-thirty-two-bytes",
    );
    options.cookie_secure = false;
    let app: Router = make_admin_router(site, options).expect("a router");

    let session: String = sign_in(&app).await;
    let (_, html) = page(&app, "/admin/m/mps_charges/", &session).await;
    let token: String = csrf(&html);
    for run in list(&fixtures["runs"]) {
        let selected: &[Value] = list(&run["selected"]);
        if selected.is_empty() {
            continue;
        }
        let action: String = format!("custom:simulate_mercado_pago_{}", text(&run["move"]));
        let mut form: Vec<(&str, &str)> = vec![("csrf_token", &token), ("action", &action)];
        form.extend(
            selected
                .iter()
                .map(|name| ("ids", ids[text(name)].as_str())),
        );
        let answer: Response = post(&app, "/admin/m/mps_charges/bulk", &session, &form).await;
        assert_eq!(answer.status(), StatusCode::SEE_OTHER, "{run}");
        let location: &str = answer.headers()["location"].to_str().expect("text");
        let flashed: HashMap<String, String> = Url::parse("http://panel/")
            .and_then(|panel| panel.join(location))
            .expect("a location")
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(flashed["flash"], text(&run["message"]));
        assert_eq!(flashed["flash_cat"], text(&run["category"]));
    }
}

#[test]
fn actions_that_could_not_work_are_not_built() {
    let api: FakeMercadoPagoOrdersApi = FakeMercadoPagoOrdersApi::default();
    let target: MercadoPagoWebhookTarget = MercadoPagoWebhookTarget::App {
        app: Router::new(),
        webhook_url: "/webhooks/mercado-pago".to_owned(),
    };
    let refused = |target: Option<MercadoPagoWebhookTarget>,
                   options: MercadoPagoSimulationActionsOptions|
     -> String {
        mercado_pago_simulation_actions::<mps_charges::Entity>(&simulator(&api, target), &options)
            .expect_err("refused")
            .to_string()
    };
    let default = MercadoPagoSimulationActionsOptions::default;
    assert!(refused(None, default()).contains("`target`"));
    let repeated: String = refused(
        Some(target.clone()),
        MercadoPagoSimulationActionsOptions {
            transitions: vec![MercadoPagoTransition::Pay, MercadoPagoTransition::Pay],
            ..default()
        },
    );
    assert_eq!(repeated, "repeated move in ['pay', 'pay']");
    let missing: String = refused(
        Some(target),
        MercadoPagoSimulationActionsOptions {
            reference_field: "order_ref".to_owned(),
            ..default()
        },
    );
    assert_eq!(missing, "MpsCharge has no column 'order_ref'");
}
