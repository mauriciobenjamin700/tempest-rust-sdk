//! Contract of the simulated Mercado Pago with the Python SDK, recorded by
//! `scripts/python_fake_mercado_pago_fixtures.py`: the Orders API, its state
//! file, the simulation routes and the remote simulation.
#![cfg(all(feature = "mercado-pago", feature = "api", feature = "testing"))]

#[path = "http/fake_http.rs"]
mod fake_http;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::response::Response;
use chrono::{DateTime, TimeDelta, Utc};
use fake_http::FakeHttp;
use sea_orm::{ConnectionTrait, Database, DatabaseConnection};
use serde_json::{Map, Value, json};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::integrations::payment::adapters::{
    MercadoPagoCardProvider, MercadoPagoDeliveryHandler, MercadoPagoOrderDelivery,
    MercadoPagoPixProvider, MercadoPagoProviderForOptions, MercadoPagoProviderOptions,
    MercadoPagoRouterOptions, MercadoPagoSimulationBackend, MercadoPagoSimulationError,
    MercadoPagoSimulationSource, MercadoPagoTransition, RemoteMercadoPagoSimulation,
    make_mercado_pago_router, mercado_pago_provider_for,
};
use tempest_rust_sdk::integrations::payment::{
    CardChargeRequest, CardProvider, PixChargeRequest, PixPayer, PixProvider, PixWebhookProvider,
};
use tempest_rust_sdk::settings::{
    AppEnvironment, BaseAppSettings, MercadoPagoSettings, SettingsSources,
};
use tempest_rust_sdk::testing::fakes::{
    FakeMercadoPagoOrdersApi, FakeMercadoPagoOrdersApiOptions, FakeOrdersSnapshot, STATE_SCHEMA,
    SqliteOrdersStateStore, make_fake_orders_app,
};
use tower::ServiceExt;

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/fake_mercado_pago.json")).expect("fixture")
}

fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().expect("string")
}

fn list<'a>(value: &'a Value, name: &str) -> &'a [Value] {
    value[name].as_array().expect("array")
}

/// The simulator of the recorder: the same ids, and a clock that advances a
/// second per reading.
fn simulator(fixtures: &Value) -> FakeMercadoPagoOrdersApi {
    let start: DateTime<Utc> = text(fixtures, "start").parse().expect("a moment");
    let readings: AtomicI64 = AtomicI64::new(0);
    let api: FakeMercadoPagoOrdersApi =
        FakeMercadoPagoOrdersApi::new(FakeMercadoPagoOrdersApiOptions {
            webhook_secret: text(fixtures, "secret").to_owned(),
            clock: Arc::new(move || {
                start + TimeDelta::seconds(readings.fetch_add(1, Ordering::SeqCst))
            }),
        });
    let mut state: FakeOrdersSnapshot = api.snapshot();
    text(fixtures, "instance").clone_into(&mut state.instance);
    api.restore(state);
    api
}

async fn send(app: &Router, step: &Value) -> Value {
    let mut request = Request::builder()
        .method(text(step, "method"))
        .uri(text(step, "target"))
        .header("content-type", "application/json");
    for (name, value) in step["headers"].as_object().expect("headers") {
        request = request.header(name, value.as_str().expect("text"));
    }
    let request: Request<Body> = request
        .body(Body::from(text(step, "body").to_owned()))
        .expect("a request");
    let response: Response = app.clone().oneshot(request).await.expect("infallible");
    let status: u16 = response.status().as_u16();
    let content = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    let body: Value = serde_json::from_slice(&content)
        .unwrap_or_else(|_| String::from_utf8_lossy(&content).into_owned().into());
    json!([status, body])
}

/// The answer without what only the interpreter words: the parser's message
/// about a body that is not JSON or an amount that is not a decimal. A
/// refusal keeps its `detail` only: this crate always adds the `code` that
/// the recorded service, without the exception handlers, does not. axum's
/// `405` has no body.
fn neutral(answer: &Value) -> Value {
    let mut answer: Value = answer.clone();
    if answer[0] == 405 && answer[1]["errors"].is_null() {
        answer[1] = Value::Null;
    }
    if !answer[1]["detail"].is_null() {
        answer[1] = json!({"detail": answer[1]["detail"]});
    }
    let Some(error) = answer[1].pointer_mut("/errors/0") else {
        return answer;
    };
    let message: &str = error["message"].as_str().unwrap_or_default();
    if error["code"] == "invalid_json"
        || (message.starts_with("Unreadable amount") && !message.contains("must not"))
    {
        error["message"] = Value::Null;
    }
    answer
}

async fn play(app: &Router, api: &FakeMercadoPagoOrdersApi, steps: &[Value]) {
    for (place, step) in steps.iter().enumerate() {
        if let Some(detail) = step["decline"].as_str() {
            api.decline_next_card(detail);
        } else if step["lose"] == true {
            api.lose_next_answer();
        } else {
            let answer: Value = send(app, step).await;
            assert_eq!(
                neutral(&answer),
                neutral(&step["answer"]),
                "{place}: {} {} {}",
                step["method"],
                step["target"],
                step["body"]
            );
        }
    }
}

fn state_file(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("tempest-mp-{name}-{}.db", uuid::Uuid::new_v4()))
}

async fn open(file: &Path) -> DatabaseConnection {
    Database::connect(format!("sqlite://{}?mode=rwc", file.display()))
        .await
        .expect("opens")
}

async fn table(db: &DatabaseConnection, sql: &str, columns: &[&str]) -> Vec<Vec<Value>> {
    let rows = db
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Sqlite,
            sql.to_owned(),
        ))
        .await
        .expect("rows");
    rows.iter()
        .map(|row| {
            columns
                .iter()
                .map(|column| match *column {
                    "position" | "status" => {
                        json!(row.try_get::<i64>("", column).expect("a number"))
                    }
                    "content" => {
                        let content: Vec<u8> = row.try_get("", column).expect("a blob");
                        json!(String::from_utf8(content).expect("utf-8"))
                    }
                    _ => json!(row.try_get::<String>("", column).expect("a text")),
                })
                .collect()
        })
        .collect()
}

/// The recorded rows with their JSON columns decoded.
fn decoded(rows: &Value, columns: &[usize]) -> Value {
    let mut rows: Value = rows.clone();
    for row in rows.as_array_mut().expect("rows") {
        for column in columns {
            let text: String = row[*column].as_str().expect("JSON text").to_owned();
            row[*column] = serde_json::from_str(&text).expect("JSON");
        }
    }
    rows
}

#[tokio::test]
async fn the_orders_api_answers_and_saves_what_python_does() {
    let fixtures: Value = fixtures();
    let recorded: &Value = &fixtures["orders_app"];
    let api: FakeMercadoPagoOrdersApi = simulator(&fixtures);
    let file: PathBuf = state_file("orders");
    let app: Router = make_fake_orders_app(api.clone(), Some(file.clone()))
        .await
        .expect("an app");
    play(&app, &api, list(recorded, "steps")).await;

    let db: DatabaseConnection = open(&file).await;
    let rows: &Value = &recorded["rows"];
    let meta = table(&db, "SELECT * FROM meta ORDER BY key", &["key", "value"]).await;
    assert_eq!(json!(meta), rows["meta"]);
    let orders = table(
        &db,
        "SELECT * FROM orders ORDER BY position",
        &["position", "id", "body"],
    )
    .await;
    assert_eq!(
        decoded(&json!(orders), &[2]),
        decoded(&rows["orders"], &[2])
    );
    let replies = table(
        &db,
        "SELECT * FROM replies ORDER BY key",
        &["key", "route", "content", "status", "answer"],
    )
    .await;
    assert_eq!(
        decoded(&json!(replies), &[4]),
        decoded(&rows["replies"], &[4])
    );
    db.close().await.expect("closes");
    std::fs::remove_file(file).expect("removes");
}

/// A file the Python `fake-api` left is one the Rust one goes on from.
#[tokio::test]
async fn a_state_file_of_python_is_taken_over() {
    let fixtures: Value = fixtures();
    let recorded: &Value = &fixtures["orders_app"];
    let file: PathBuf = state_file("python");
    let db: DatabaseConnection = open(&file).await;
    for statement in STATE_SCHEMA {
        db.execute_unprepared(statement).await.expect("a table");
    }
    for (name, marks) in [
        ("meta", "?,?"),
        ("orders", "?,?,?"),
        ("replies", "?,?,?,?,?"),
    ] {
        for row in list(&recorded["rows"], name) {
            let values: Vec<sea_orm::Value> = row
                .as_array()
                .expect("a row")
                .iter()
                .enumerate()
                .map(|(column, value)| match value {
                    Value::Number(number) => number.as_i64().into(),
                    Value::String(text) if name == "replies" && column == 2 => {
                        text.clone().into_bytes().into()
                    }
                    other => other.as_str().expect("text").into(),
                })
                .collect();
            db.execute_raw(sea_orm::Statement::from_sql_and_values(
                sea_orm::DbBackend::Sqlite,
                format!("INSERT INTO {name} VALUES ({marks})"),
                values,
            ))
            .await
            .expect("a row");
        }
    }
    db.close().await.expect("closes");

    let api: FakeMercadoPagoOrdersApi = FakeMercadoPagoOrdersApi::default();
    let app: Router = make_fake_orders_app(api.clone(), Some(file.clone()))
        .await
        .expect("an app");
    let saved: Vec<Value> = api.orders().into_iter().map(Value::Object).collect();
    let rows: Value = decoded(&recorded["rows"]["orders"], &[2]);
    let expected: Vec<Value> = rows
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row[2].clone())
        .collect();
    assert_eq!(saved, expected);

    let create: &Value = list(recorded, "steps")
        .iter()
        .find(|step| step["method"] == "POST" && step["answer"][0] == 201)
        .expect("a create");
    let replayed: Value = send(&app, create).await;
    assert_eq!(replayed, create["answer"]);
    assert_eq!(api.orders().len(), expected.len());
    let mut again: Value = create.clone();
    again["headers"] = json!({"X-Idempotency-Key": "after the restart"});
    let made: Value = send(&app, &again).await;
    assert_eq!(made[0], 201);
    assert_eq!(api.orders().len(), expected.len() + 1);

    let restarted: Option<FakeOrdersSnapshot> = SqliteOrdersStateStore::new(&file)
        .load()
        .await
        .expect("loads");
    assert_eq!(restarted, Some(api.snapshot()));
    std::fs::remove_file(file).expect("removes");
}

fn settings(secret: &str) -> MercadoPagoSettings {
    MercadoPagoSettings::load_from(
        SettingsSources::new().with_env("MERCADOPAGO_WEBHOOK_SECRET", secret),
    )
    .expect("settings")
}

fn buyer() -> PixPayer {
    PixPayer {
        email: Some("buyer@example.com".to_owned()),
        ..PixPayer::default()
    }
}

type Handled = Arc<Mutex<Vec<Value>>>;

fn handler(handled: &Handled, provider: MercadoPagoPixProvider) -> MercadoPagoDeliveryHandler {
    let handled: Handled = Arc::clone(handled);
    Arc::new(move |delivery: MercadoPagoOrderDelivery| {
        let event = provider.parse_webhook(&delivery).expect("an event");
        let order: &Map<String, Value> = delivery.order.as_ref().expect("an order");
        handled.lock().expect("lock").push(json!([
            order["external_reference"],
            order["status"],
            event.event_type,
            event.provider_event_name
        ]));
        let boom: bool = order["external_reference"] == "boom";
        Box::pin(async move {
            if boom {
                Err(AppError::default())
            } else {
                Ok(())
            }
        })
    })
}

#[tokio::test]
async fn the_simulation_routes_answer_what_python_does() {
    let fixtures: Value = fixtures();
    let recorded: &Value = &fixtures["service"];
    let secret: &str = text(&fixtures, "secret");
    let api: FakeMercadoPagoOrdersApi = simulator(&fixtures);
    let provider: MercadoPagoPixProvider = mercado_pago_provider_for(
        Some(&settings(secret)),
        MercadoPagoProviderForOptions {
            simulate: true,
            environment: Some(AppEnvironment::Test),
            simulation_api: Some(api.clone()),
            ..MercadoPagoProviderForOptions::default()
        },
    )
    .expect("a provider");
    for reference in ["order-1", "order-2", "order-1", "boom"] {
        let mut request: PixChargeRequest = PixChargeRequest::new(1990, reference).expect("valid");
        request.payer = Some(buyer());
        provider.create_pix_charge(&request).await.expect("created");
    }
    let card: MercadoPagoCardProvider =
        MercadoPagoCardProvider::new(api.http_client(), MercadoPagoProviderOptions::default());
    let mut request: CardChargeRequest =
        CardChargeRequest::new(10000, "card-1", "tok_1", "visa").expect("valid");
    request.capture = false;
    request.payer = Some(buyer());
    card.create_card_charge(&request).await.expect("created");

    let handled: Handled = Handled::default();
    let app: Router = make_mercado_pago_router(
        Arc::new(provider.clone()),
        handler(&handled, provider),
        MercadoPagoRouterOptions {
            settings: Some(settings(secret)),
            environment: Some(AppEnvironment::Test),
            simulation: Some(MercadoPagoSimulationSource::Provider),
            ..MercadoPagoRouterOptions::default()
        },
    )
    .expect("a router");
    play(&app, &api, list(recorded, "steps")).await;
    let pay: Value = json!({
        "method": "POST", "target": "/dev/mercado-pago/orders/boom/pay", "headers": {}, "body": "",
    });
    let failed: Value = send(&app, &pay).await;
    assert_eq!(failed[1]["delivery"]["status_code"], recorded["failed"]);
    assert_eq!(json!(*handled.lock().expect("lock")), recorded["handled"]);
}

#[tokio::test]
async fn a_remote_simulation_reads_answers_as_python_does() {
    let fixtures: Value = fixtures();
    for case in list(&fixtures, "remote") {
        let server: FakeHttp = FakeHttp::start(&case["script"]).await;
        let base_url: String = format!("http://127.0.0.1:{}/", server.port);
        let remote: RemoteMercadoPagoSimulation =
            RemoteMercadoPagoSimulation::new(&base_url, None).expect("a client");
        let args: &Value = &case["args"];
        let reference: &str = args[0].as_str().unwrap_or_default();
        let outcome: Result<Value, MercadoPagoSimulationError> = match text(case, "op") {
            "list" => remote.list_orders().await.map(|orders| json!(orders)),
            "find" => remote.find_order(reference).await.map(Value::Object),
            _ => {
                let transition: MercadoPagoTransition =
                    MercadoPagoTransition::parse(args[1].as_str().expect("a move")).expect("known");
                remote
                    .apply(reference, transition, args[2].as_i64())
                    .await
                    .map(|moved| json!(moved))
            }
        };
        let outcome: Value = match outcome {
            Ok(answer) => json!({"ok": answer}),
            Err(MercadoPagoSimulationError::UnknownOrder(reference)) => {
                json!({"unknown": reference})
            }
            Err(MercadoPagoSimulationError::Refused(message)) => json!({"refused": message}),
            Err(MercadoPagoSimulationError::Unavailable(_)) => json!({"unavailable": true}),
            Err(other) => panic!("unexpected {other:?}"),
        };
        assert_eq!(outcome, case["outcome"], "{}", case["script"]);
        let requests: Value = server.requests();
        let mut sent: Vec<String> = Vec::new();
        for received in requests.as_object().expect("paths").values() {
            for request in received.as_array().expect("requests") {
                sent.push(format!(
                    "{} {}",
                    text(request, "method"),
                    text(request, "target")
                ));
            }
        }
        assert_eq!(json!(sent), case["sent"]);
    }
}
