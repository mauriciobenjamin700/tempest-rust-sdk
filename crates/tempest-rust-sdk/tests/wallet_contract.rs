//! Contract tests: the wallet router, ledger and arithmetic answer what
//! the Python SDK answers.
//!
//! `tests/fixtures/wallet.json` is recorded by
//! `scripts/python_wallet_fixtures.py`: requests to `make_wallet_router`
//! and `WalletLedger` calls on SQLite, in order, `claim_once`, the fee and
//! split arithmetic and the tables' columns. Generated ids become `<id:N>`
//! and timestamps `<ts:SHAPE>` on both sides.
#![cfg(all(feature = "sqlite", feature = "api"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::TimeDelta;
use fancy_regex::{Captures, Regex};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, IdenStatic,
    Iterable, Schema, Set,
};
use serde_json::{Value, json};
use tempest_rust_sdk::api::{ExceptionHandlerOptions, register_exception_handlers};
use tempest_rust_sdk::core::BoxFuture;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::integrations::payment::{
    PayoutError, PayoutProvider, PayoutRequest, PayoutResult, PayoutStatusEnum,
};
use tempest_rust_sdk::pix::PixKeyType;
use tempest_rust_sdk::wallet::{
    OPENPIX_FEE_TIERS, PixDestinationSchema, WalletError, WalletLedger, WalletLedgerOptions,
    WalletMove, WalletRouterOptions, WalletService, claim_once, make_wallet_router,
    openpix_fee_cents, split_net,
};
use tempest_rust_sdk::{NotFoundException, PayoutRejectedException, UnauthorizedException};
use tower::ServiceExt;
use uuid::Uuid;

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "WlUser", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "wl_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod entry {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "WalletEntryModel", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "wl_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod charge {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "WlCharge")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "wl_charges")]
    pub struct Model {
        pub credited_at: Option<ChronoDateTimeUtc>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const FIXTURES: &str = include_str!("fixtures/wallet.json");

/// The `ctx.error` of a body that is not JSON comes from `serde_json`, not
/// from Python's `json` module (D11); position, type and shape are the same.
const SERDE_REASON: &str = "expected ident";
const PYTHON_REASON: &str = "Expecting value";

const ANA: &str = "00000000-0000-4000-8000-0000000000a1";
const BIA: &str = "00000000-0000-4000-8000-0000000000b2";
const CHARGE: &str = "00000000-0000-4000-8000-0000000000c3";
const PREFIX: &str = "/api/wallet";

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
        let known: [&str; 3] = [ANA, BIA, CHARGE];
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
}

/// A provider whose answer the `X-Payout` header picks.
struct FakePayout {
    mode: Option<String>,
    name: String,
}

impl PayoutProvider for FakePayout {
    fn provider_name(&self) -> &str {
        &self.name
    }

    fn transfer_to_pix_key<'a>(
        &'a self,
        request: &'a PayoutRequest,
    ) -> BoxFuture<'a, Result<PayoutResult, PayoutError>> {
        Box::pin(async move {
            match self.mode.as_deref() {
                Some("reject") => Err(PayoutError::Rejected(PayoutRejectedException::default())),
                Some("fail") => Err(PayoutError::Failed("timeout".into())),
                _ => Ok(PayoutResult {
                    correlation_id: request.correlation_id.clone(),
                    status: PayoutStatusEnum::Confirmed,
                    provider: self.provider_name().to_owned(),
                    provider_status: Some("COMPLETED".to_owned()),
                }),
            }
        })
    }
}

async fn database() -> (AsyncDatabaseManager, DatabaseConnection) {
    let manager =
        AsyncDatabaseManager::new("sqlite+aiosqlite:///:memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let connection: DatabaseConnection = manager.connection().expect("connected");
    let schema = Schema::new(DbBackend::Sqlite);
    connection
        .execute(&schema.create_table_from_entity(user::Entity))
        .await
        .expect("users");
    connection
        .execute(&schema.create_table_from_entity(entry::Entity))
        .await
        .expect("entries");
    connection
        .execute(&schema.create_table_from_entity(charge::Entity))
        .await
        .expect("charges");
    user::ActiveModel {
        id: Set(ANA.parse().expect("uuid")),
        wallet_cents: Set(0),
        ..Default::default()
    }
    .insert(&connection)
    .await
    .expect("ana");
    charge::ActiveModel {
        id: Set(CHARGE.parse().expect("uuid")),
        credited_at: Set(None),
        ..Default::default()
    }
    .insert(&connection)
    .await
    .expect("charge");
    (manager, connection)
}

type Ledger = WalletLedger<'static, user::Entity, entry::Entity>;

fn ledger(connection: &DatabaseConnection) -> Ledger {
    WalletLedger::owned(connection.clone(), WalletLedgerOptions::default()).expect("ledger")
}

fn app(connection: &DatabaseConnection) -> Router {
    let connection: DatabaseConnection = connection.clone();
    let routes: Router = make_wallet_router::<user::Entity, entry::Entity, ()>(
        Arc::new(move || Ok(WalletService::new(ledger(&connection)))),
        Arc::new(|parts| {
            let user: Option<Uuid> = parts
                .headers
                .get("x-user")
                .map(|value| value.to_str().expect("ascii").parse().expect("uuid"));
            Box::pin(async move { user.ok_or_else(|| UnauthorizedException::default().into()) })
        }),
        Arc::new(|parts| {
            let mode: Option<String> = parts
                .headers
                .get("x-payout")
                .map(|value| value.to_str().expect("ascii").to_owned());
            Box::pin(async move {
                Ok(Arc::new(FakePayout {
                    mode,
                    name: "fake".to_owned(),
                }) as Arc<dyn PayoutProvider>)
            })
        }),
        Arc::new(|parts, _user| {
            let none: bool = parts
                .headers
                .get("x-pix")
                .is_some_and(|value| value == "none");
            Box::pin(async move {
                if none {
                    return Err(NotFoundException {
                        message: Some("No Pix key registered".to_owned()),
                        ..NotFoundException::default()
                    }
                    .into());
                }
                Ok(PixDestinationSchema {
                    pix_key: "ana@example.com".to_owned(),
                    pix_key_type: PixKeyType::Email,
                })
            })
        }),
        &WalletRouterOptions::default(),
    );
    register_exception_handlers(routes, ExceptionHandlerOptions::default())
}

fn request(step: &Value) -> Request<Body> {
    let mut builder = Request::builder()
        .method(step["method"].as_str().expect("method"))
        .uri(format!("{PREFIX}{}", step["path"].as_str().expect("path")));
    if let Some(headers) = step["headers"].as_object() {
        for (name, value) in headers {
            builder = builder.header(name.as_str(), value.as_str().expect("header"));
        }
    }
    let body: Body = if let Some(json) = step.get("json") {
        builder = builder.header("content-type", "application/json");
        Body::from(json.to_string())
    } else if let Some(raw) = step["raw"].as_str() {
        builder = builder.header("content-type", "application/json");
        Body::from(raw.to_owned())
    } else {
        Body::empty()
    };
    builder.body(body).expect("request")
}

/// Run one ledger call as the recorder does: the JSON it returned, or the
/// error.
async fn call(connection: &DatabaseConnection, step: &Value, marker: &mut Marker) -> Value {
    let ledger: Ledger = ledger(connection);
    let user: Uuid = step["user"].as_str().unwrap_or(ANA).parse().expect("uuid");
    let amount: i64 = step["amount"].as_i64().expect("amount");
    let details: WalletMove = WalletMove {
        description: step["description"].as_str().unwrap_or_default().to_owned(),
        reference_type: step["reference_type"].as_str().map(ToOwned::to_owned),
        reference_id: step["reference_id"].as_str().map(ToOwned::to_owned),
    };
    let kind: &str = step["kind"].as_str().unwrap_or_default();
    let result: Result<Option<String>, WalletError> = match step["call"].as_str().expect("call") {
        "credit" => ledger
            .credit(
                user,
                amount,
                kind,
                details,
                TimeDelta::days(step["hold_days"].as_i64().unwrap_or(0)),
            )
            .await
            .map(|entry| Some(serde_json::to_string(&entry).expect("json"))),
        "debit_available" => ledger
            .debit_available(user, amount, kind, details)
            .await
            .map(|entry| Some(serde_json::to_string(&entry).expect("json"))),
        _ => ledger
            .reverse(user, amount, details)
            .await
            .map(|entry| entry.map(|entry| serde_json::to_string(&entry).expect("json"))),
    };
    match result {
        Ok(text) => json!({"json": text.map(|text| marker.mark(&text))}),
        Err(WalletError::App(error)) => {
            json!({"error": {"status": error.status_code, "code": error.code}})
        }
        Err(WalletError::Invalid(message)) => {
            json!({"error": {"type": "ValueError", "message": message}})
        }
        Err(WalletError::NoWallet(user)) => {
            json!({"error": {"type": "LookupError", "message": format!("no wallet for user {user}")}})
        }
    }
}

#[tokio::test]
async fn the_router_and_ledger_answer_as_python() {
    let (_manager, connection) = database().await;
    let app: Router = app(&connection);
    let mut marker: Marker = Marker::new();
    for step in fixtures()["steps"].as_array().expect("steps") {
        if step.get("call").is_some() {
            let ours: Value = call(&connection, step, &mut marker).await;
            match step.get("json") {
                Some(Value::String(expected)) => {
                    let ours: Value = serde_json::from_str(
                        ours["json"].as_str().unwrap_or_else(|| panic!("{ours}")),
                    )
                    .expect("json");
                    let theirs: Value = serde_json::from_str(expected).expect("json");
                    assert_eq!(ours, theirs, "{step}");
                }
                Some(_) => assert_eq!(ours["json"], Value::Null, "{step}"),
                None => assert_eq!(ours["error"], step["error"], "{step}"),
            }
            continue;
        }
        let response = app
            .clone()
            .oneshot(request(step))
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
        assert_eq!(
            u64::from(status.as_u16()),
            step["status"].as_u64().expect("status"),
            "{step}: {body}"
        );
        assert_eq!(body, step["body"].as_str().expect("body"), "{step}");
    }
    let mut claims: Vec<bool> = Vec::new();
    for row in [CHARGE, CHARGE, BIA] {
        claims.push(
            claim_once::<charge::Entity, _>(&connection, row.parse().expect("uuid"), "credited_at")
                .await
                .expect("claim"),
        );
    }
    assert_eq!(json!(claims), fixtures()["claims"]);
}

#[test]
fn fees_and_splits_are_the_python_arithmetic() {
    let recorded: Value = fixtures();
    for case in recorded["fees"].as_array().expect("fees") {
        let total: i64 = case["total"].as_i64().expect("total");
        let ours: Value = match openpix_fee_cents(total, &OPENPIX_FEE_TIERS) {
            Ok(fee) => json!({"total": total, "fee": fee}),
            Err(error) => json!({"total": total, "error": error.to_string()}),
        };
        assert_eq!(&ours, case);
    }
    for case in recorded["splits"].as_array().expect("splits") {
        let shares: Vec<(String, i64)> = case["shares"]
            .as_object()
            .expect("shares")
            .iter()
            .map(|(name, bps)| (name.clone(), bps.as_i64().expect("bps")))
            .collect();
        let result = split_net(
            case["total"].as_i64().expect("total"),
            case["platform_bps"].as_i64().expect("bps"),
            case["gateway"].as_i64().expect("gateway"),
            case["residual"].as_str().expect("residual"),
            &shares,
        );
        match result {
            Ok(split) => assert_eq!(
                json!({
                    "total_cents": split.total_cents,
                    "platform_cents": split.platform_cents,
                    "gateway_fee_cents": split.gateway_fee_cents,
                    "net_cents": split.net_cents,
                    "shares": split.shares.iter().map(|(name, cents)| json!([name, cents])).collect::<Vec<Value>>(),
                }),
                case["split"],
                "{case}"
            ),
            Err(error) => assert_eq!(json!(error.to_string()), case["error"], "{case}"),
        }
    }
}

#[test]
fn the_tables_have_the_python_columns() {
    let recorded: Value = fixtures();
    let columns: Vec<&Value> = recorded["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .collect();
    let mut expected: Vec<(String, bool)> = columns
        .iter()
        .filter(|column| column["table"] == "wl_entries")
        .map(|column| {
            (
                column["name"].as_str().expect("name").to_owned(),
                column["nullable"].as_bool().expect("nullable"),
            )
        })
        .collect();
    expected.sort();
    let mut ours: Vec<(String, bool)> = entry::Column::iter()
        .map(|column| (column.as_str().to_owned(), column.def().is_null()))
        .collect();
    ours.sort();
    assert_eq!(ours, expected);
    let indexed: BTreeSet<String> = columns
        .iter()
        .filter(|column| column["table"] == "wl_entries" && column["index"] == true)
        .map(|column| column["name"].as_str().expect("name").to_owned())
        .collect();
    let ours: BTreeSet<String> = Schema::new(DbBackend::Sqlite)
        .create_index_from_entity(entry::Entity)
        .iter()
        .flat_map(|index| index.get_index_spec().get_column_names())
        .collect();
    assert_eq!(ours, indexed);
    let balance: &Value = columns
        .iter()
        .find(|column| column["name"] == "wallet_cents")
        .expect("balance column");
    assert_eq!(
        balance["nullable"],
        json!(user::Column::WalletCents.def().is_null())
    );
    assert_eq!(balance["server_default"], "0");
}
