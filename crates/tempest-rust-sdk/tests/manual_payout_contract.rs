//! Contract tests: the manual payout provider and service answer what the
//! Python SDK answers.
//!
//! `tests/fixtures/manual_payout.json` is recorded by
//! `scripts/python_manual_payout_fixtures.py`: withdrawals through a
//! `ManualPayoutProvider` and `ManualPayoutService` transitions on SQLite,
//! in order, with the e-mails sent and the hooks run, then the payout rows
//! and the ledger; and the pure functions. Generated ids become `<id:N>`
//! and timestamps `<ts:SHAPE>` on both sides.
#![cfg(feature = "sqlite")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use fancy_regex::{Captures, Regex};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    DbBackend, EntityTrait, QueryFilter, Schema, Set,
};
use serde_json::{Value, json};
use tempest_rust_sdk::alerts::AdminMailer;
use tempest_rust_sdk::core::{BoxError, BoxFuture};
use tempest_rust_sdk::db::{AsyncDatabaseManager, BaseRepository, DatabaseOptions};
use tempest_rust_sdk::integrations::payment::PayoutRequest;
use tempest_rust_sdk::pix::PixKeyType;
use tempest_rust_sdk::wallet::{
    ManualPayoutHook, ManualPayoutHooks, ManualPayoutProvider, ManualPayoutProviderOptions,
    ManualPayoutService, ManualPayoutServiceOptions, MarkPaidOptions, WalletError, WalletLedger,
    WalletLedgerOptions, WalletMove, WalletService, WithdrawOptions, format_brl, mask_pix_key,
};
use tempest_rust_sdk::{
    AppError, ConflictException, EmailDeliveryException, IntegrationDisabledException,
};
use uuid::Uuid;

mod user {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MpUser", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mp_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod entry {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MpEntry", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mp_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod payout {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MpPayout", manual_payout)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mp_payouts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const FIXTURES: &str = include_str!("fixtures/manual_payout.json");
const ANA: &str = "00000000-0000-4000-8000-0000000000a1";
const GHOST: &str = "00000000-0000-4000-8000-0000000000f0";
const ADMINS: [&str; 2] = ["ops@example.com", "fin@example.com"];
const RECORD_URL: &str = "https://api.example.com/admin/m/mp_payouts/{id}";
const OPENING_CENTS: i64 = 100_000;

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
        let ids: &mut HashMap<String, String> = &mut self.ids;
        let marked: String = self
            .uuid
            .replace_all(text, |captures: &Captures<'_, str>| {
                let value: &str = &captures[0];
                if value == ANA || value == GHOST {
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

    fn mark_value(&mut self, value: &Value) -> Value {
        serde_json::from_str(&self.mark(&value.to_string())).expect("json")
    }
}

/// Record every e-mail; fail as the step asks.
struct FakeMailer {
    mode: String,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl AdminMailer for FakeMailer {
    fn send<'a>(
        &'a self,
        to: &'a [String],
        subject: &'a str,
        body: &'a str,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            self.sent
                .lock()
                .expect("lock")
                .push(json!({"to": to, "subject": subject, "body": body}));
            match self.mode.as_str() {
                "delivery" => Err(Box::new(AppError::from(EmailDeliveryException)) as BoxError),
                "disabled" => Err(Box::new(AppError::from(IntegrationDisabledException::new(
                    "email",
                ))) as BoxError),
                "boom" => Err("smtp went away".into()),
                _ => Ok(()),
            }
        })
    }
}

type Calls = Arc<Mutex<Vec<Value>>>;

fn hook(name: &'static str, calls: &Calls, fail: Option<&str>) -> ManualPayoutHook<payout::Model> {
    let calls: Calls = Arc::clone(calls);
    let fails: bool = fail == Some(name);
    Arc::new(move |_: &DatabaseTransaction, row: &payout::Model| {
        calls.lock().expect("lock").push(json!([name, row.status]));
        Box::pin(async move {
            if fails {
                return Err(ConflictException::default().into());
            }
            Ok(())
        })
    })
}

fn hooks(calls: &Calls, fail: Option<&str>) -> ManualPayoutHooks<payout::Model> {
    ManualPayoutHooks {
        on_requested: Some(hook("on_requested", calls, fail)),
        on_canceled: Some(hook("on_canceled", calls, fail)),
        on_paid: Some(hook("on_paid", calls, fail)),
        on_rejected: Some(hook("on_rejected", calls, fail)),
    }
}

fn row(model: &payout::Model) -> Value {
    json!({
        "id": model.id.to_string(),
        "user_id": model.user_id.to_string(),
        "amount_cents": model.amount_cents,
        "pix_key_masked": model.pix_key_masked,
        "pix_key_type": model.pix_key_type,
        "correlation_id": model.correlation_id,
        "status": model.status,
        "receipt_key": model.receipt_key,
        "completed_at": model.completed_at.is_some(),
        "completed_by": model.completed_by,
        "end_to_end_id": model.end_to_end_id,
        "rejection_reason": model.rejection_reason,
        "rejected_at": model.rejected_at.is_some(),
        "rejected_by": model.rejected_by,
    })
}

fn error(error: WalletError) -> Value {
    match error {
        WalletError::App(error) => json!({"status": error.status_code, "code": error.code}),
        WalletError::Invalid(message) => json!({"type": "ValueError", "message": message}),
        WalletError::NoWallet(user) => {
            json!({"type": "LookupError", "message": format!("no wallet for user {user}")})
        }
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
        .execute(&schema.create_table_from_entity(payout::Entity))
        .await
        .expect("payouts");
    user::ActiveModel {
        id: Set(ANA.parse().expect("uuid")),
        wallet_cents: Set(0),
        ..Default::default()
    }
    .insert(&connection)
    .await
    .expect("ana");
    ledger(&connection)
        .credit(
            ANA.parse().expect("uuid"),
            OPENING_CENTS,
            "SALE",
            WalletMove {
                description: "Abertura".to_owned(),
                ..WalletMove::default()
            },
            chrono::TimeDelta::zero(),
        )
        .await
        .expect("opening");
    (manager, connection)
}

fn ledger(connection: &DatabaseConnection) -> WalletLedger<'static, user::Entity, entry::Entity> {
    WalletLedger::owned(connection.clone(), WalletLedgerOptions::default()).expect("ledger")
}

async fn row_id(connection: &DatabaseConnection, correlation: &Value) -> Uuid {
    match correlation.as_str() {
        None => GHOST.parse().expect("uuid"),
        Some(correlation) => {
            payout::Entity::find()
                .filter(payout::Column::CorrelationId.eq(correlation))
                .one(connection)
                .await
                .expect("query")
                .expect("row")
                .id
        }
    }
}

/// Run one step: the result or the error, the e-mails and the hooks.
async fn step(
    connection: &DatabaseConnection,
    step: &Value,
) -> (Result<Value, Value>, Vec<Value>, Vec<Value>) {
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let calls: Calls = Arc::default();
    let hooks: ManualPayoutHooks<payout::Model> = hooks(&calls, step["fail"].as_str());
    let outcome: Result<Value, WalletError> = match step["op"].as_str().expect("op") {
        "withdraw" => {
            let provider = ManualPayoutProvider::<payout::Entity>::new(
                Arc::new(FakeMailer {
                    mode: step["mailer"].as_str().expect("mailer").to_owned(),
                    sent: Arc::clone(&sent),
                }),
                ADMINS,
                step["records"]
                    .as_bool()
                    .expect("records")
                    .then(|| connection.clone()),
                ManualPayoutProviderOptions {
                    record_url: Some(RECORD_URL.to_owned()),
                    hooks,
                    ..ManualPayoutProviderOptions::default()
                },
            )
            .expect("provider");
            WalletService::new(ledger(connection))
                .withdraw(
                    ANA.parse().expect("uuid"),
                    &provider,
                    WithdrawOptions {
                        amount_cents: step["amount"].as_i64(),
                        correlation_id: step["id"].as_str().map(ToOwned::to_owned),
                        ..WithdrawOptions::to("ana@example.com", PixKeyType::Email)
                    },
                )
                .await
                .map(|withdrawal| serde_json::to_value(withdrawal).expect("json"))
        }
        "attach" => {
            payout::Entity::update_many()
                .col_expr(
                    payout::Column::ReceiptKey,
                    Expr::val(step["receipt_key"].as_str()),
                )
                .filter(payout::Column::CorrelationId.eq(step["row"].as_str()))
                .exec(connection)
                .await
                .expect("attach");
            Ok(Value::Null)
        }
        operation => {
            let service = ManualPayoutService::new(
                BaseRepository::<payout::Entity>::new(connection),
                ManualPayoutServiceOptions {
                    hooks,
                    ..ManualPayoutServiceOptions::default()
                },
            );
            let id: Uuid = row_id(connection, &step["row"]).await;
            let actor: Option<String> = step["actor"].as_str().map(ToOwned::to_owned);
            let model = if operation == "mark_paid" {
                service
                    .mark_paid(
                        id,
                        MarkPaidOptions {
                            end_to_end_id: step["end_to_end_id"].as_str().map(ToOwned::to_owned),
                            actor,
                            require_receipt: step["require_receipt"].as_bool().unwrap_or(false),
                        },
                    )
                    .await
            } else {
                service
                    .reject::<user::Entity, entry::Entity>(
                        id,
                        step["reason"].as_str().expect("reason"),
                        actor,
                    )
                    .await
            };
            model.map(|model| row(&model))
        }
    };
    let emails: Vec<Value> = sent.lock().expect("lock").clone();
    let calls: Vec<Value> = calls.lock().expect("lock").clone();
    (outcome.map_err(error), emails, calls)
}

#[tokio::test]
async fn withdrawals_and_transitions_answer_as_python() {
    let (_manager, connection) = database().await;
    let recorded: Value = fixtures();
    let mut marker: Marker = Marker::new();
    for expected in recorded["steps"].as_array().expect("steps") {
        let (outcome, emails, calls) = step(&connection, expected).await;
        match outcome {
            Ok(result) => assert_eq!(marker.mark_value(&result), expected["result"], "{expected}"),
            Err(error) => assert_eq!(error, expected["error"], "{expected}"),
        }
        assert_eq!(
            marker.mark_value(&json!(emails)),
            expected["emails"],
            "{expected}"
        );
        assert_eq!(json!(calls), expected["hooks"], "{expected}");
    }
    let rows: Vec<Value> = payout::Entity::find()
        .all(&connection)
        .await
        .expect("rows")
        .iter()
        .map(row)
        .collect();
    let mut rows: Vec<Value> = rows;
    rows.sort_by_key(|row| row["correlation_id"].as_str().expect("id").to_owned());
    assert_eq!(marker.mark_value(&json!(rows)), recorded["rows"]);
    let mut statement: Vec<String> = entry::Entity::find()
        .all(&connection)
        .await
        .expect("entries")
        .into_iter()
        .map(|entry| {
            json!([
                entry.kind,
                entry.amount_cents,
                entry.balance_after_cents,
                entry.description,
                entry.reference_type,
                entry.reference_id
            ])
            .to_string()
        })
        .collect();
    let mut expected: Vec<String> = recorded["statement"]
        .as_array()
        .expect("statement")
        .iter()
        .map(Value::to_string)
        .collect();
    statement.sort();
    expected.sort();
    assert_eq!(statement, expected);
    let balance: i64 = user::Entity::find_by_id(ANA.parse::<Uuid>().expect("uuid"))
        .one(&connection)
        .await
        .expect("query")
        .expect("ana")
        .wallet_cents;
    assert_eq!(json!(balance), recorded["balance"]);
}

#[test]
fn the_pure_functions_answer_as_python() {
    let recorded: Value = fixtures();
    for case in recorded["brl"].as_array().expect("brl") {
        assert_eq!(
            json!(format_brl(case[0].as_i64().expect("cents"))),
            case[1],
            "{case}"
        );
    }
    for case in recorded["masks"].as_array().expect("masks") {
        assert_eq!(
            json!(mask_pix_key(case[0].as_str().expect("key"))),
            case[1],
            "{case}"
        );
    }
    let mailer = || -> Arc<dyn AdminMailer> {
        Arc::new(FakeMailer {
            mode: "ok".to_owned(),
            sent: Arc::default(),
        })
    };
    for case in recorded["constructor"].as_array().expect("constructor") {
        let addresses: Vec<String> =
            serde_json::from_value(case["admin_emails"].clone()).expect("list");
        let built = ManualPayoutProvider::<payout::Entity>::new(
            mailer(),
            addresses,
            None,
            ManualPayoutProviderOptions::default(),
        );
        match built {
            Ok(_) => assert_eq!(case["ok"], true, "{case}"),
            Err(built) => assert_eq!(error(built)["message"], case["error"], "{case}"),
        }
    }
    let provider = ManualPayoutProvider::<payout::Entity>::new(
        mailer(),
        ADMINS,
        None,
        ManualPayoutProviderOptions::default(),
    )
    .expect("provider");
    for case in recorded["renders"].as_array().expect("renders") {
        let request: &Value = &case["request"];
        let request: PayoutRequest = PayoutRequest {
            amount_cents: request["amount_cents"].as_i64().expect("amount"),
            pix_key: request["pix_key"].as_str().expect("key").to_owned(),
            pix_key_type: PixKeyType::from_value(request["pix_key_type"].as_str().expect("type"))
                .expect("member"),
            correlation_id: request["correlation_id"].as_str().expect("id").to_owned(),
            comment: request["comment"].as_str().map(ToOwned::to_owned),
            payee_id: request["payee_id"].as_str().map(ToOwned::to_owned),
        };
        let (subject, body) = provider.render(&request, case["link"].as_str());
        assert_eq!(json!(subject), case["subject"]);
        assert_eq!(json!(body), case["body"]);
    }
}

#[test]
fn the_table_has_the_python_columns() {
    use std::collections::BTreeSet;

    use sea_orm::{IdenStatic, Iterable};

    let recorded: Value = fixtures();
    let columns: &Vec<Value> = recorded["columns"].as_array().expect("columns");
    let set = |flag: &str| -> BTreeSet<String> {
        columns
            .iter()
            .filter(|column| column[flag] == true)
            .map(|column| column["name"].as_str().expect("name").to_owned())
            .collect()
    };
    let mut expected: Vec<String> = columns
        .iter()
        .map(|column| column["name"].as_str().expect("name").to_owned())
        .collect();
    let mut ours: Vec<String> = payout::Column::iter()
        .map(|column| column.as_str().to_owned())
        .collect();
    expected.sort();
    ours.sort();
    assert_eq!(ours, expected);
    let nullable: BTreeSet<String> = payout::Column::iter()
        .filter(|column| column.def().is_null())
        .map(|column| column.as_str().to_owned())
        .collect();
    assert_eq!(nullable, set("nullable"));
    let unique: BTreeSet<String> = payout::Column::iter()
        .filter(|column| column.def().is_unique())
        .map(|column| column.as_str().to_owned())
        .collect();
    assert_eq!(unique, set("unique"));
    let indexed: BTreeSet<String> = Schema::new(DbBackend::Sqlite)
        .create_index_from_entity(payout::Entity)
        .iter()
        .flat_map(|index| index.get_index_spec().get_column_names())
        .collect();
    assert_eq!(indexed, set("index"));
}
