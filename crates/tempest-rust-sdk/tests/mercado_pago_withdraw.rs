//! The withdrawal route of the Mercado Pago router: who is paid, how much,
//! and what happens to the balance when the payout is refused or uncertain.
#![cfg(all(
    feature = "mercado-pago",
    feature = "api",
    feature = "db",
    feature = "testing"
))]

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use axum::response::Response;
use chrono::TimeDelta;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, Schema, Set,
};
use serde_json::Value;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::integrations::payment::PayoutError;
use tempest_rust_sdk::integrations::payment::adapters::{
    DEFAULT_WITHDRAW_PATH, MercadoPagoPixProvider, MercadoPagoProviderOptions,
    MercadoPagoRouterOptions, MercadoPagoWithdrawConfig, make_mercado_pago_router,
};
use tempest_rust_sdk::pix::PixKeyType;
use tempest_rust_sdk::settings::SecretStr;
use tempest_rust_sdk::testing::fakes::{FakeMercadoPagoOrdersApi, FakePayoutProvider};
use tempest_rust_sdk::wallet::{
    PixDestinationSchema, WalletLedger, WalletLedgerOptions, WalletMove, WalletService,
};
use tempest_rust_sdk::{PayoutRejectedException, UnauthorizedException};
use tower::ServiceExt;
use uuid::Uuid;

mod mpw_users {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MpwUser", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mpw_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

mod mpw_entries {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MpwEntry", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mpw_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

const BALANCE: i64 = 5_000;

type Ledger = WalletLedger<'static, mpw_users::Entity, mpw_entries::Entity>;

fn ledger(db: &DatabaseConnection) -> Ledger {
    WalletLedger::owned(db.clone(), WalletLedgerOptions::default()).expect("a ledger")
}

/// A user with [`BALANCE`] to withdraw.
async fn wallet() -> (DatabaseConnection, Uuid) {
    let manager: AsyncDatabaseManager =
        AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    let schema: Schema = Schema::new(DbBackend::Sqlite);
    for table in [
        schema.create_table_from_entity(mpw_users::Entity),
        schema.create_table_from_entity(mpw_entries::Entity),
    ] {
        db.execute(&table).await.expect("a table");
    }
    let user: Uuid = Uuid::new_v4();
    mpw_users::ActiveModel {
        id: Set(user),
        wallet_cents: Set(0),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("a user");
    ledger(&db)
        .credit(
            user,
            BALANCE,
            "sale",
            WalletMove::default(),
            TimeDelta::zero(),
        )
        .await
        .expect("credited");
    (db, user)
}

async fn balance(db: &DatabaseConnection, user: Uuid) -> i64 {
    mpw_users::Entity::find_by_id(user)
        .one(db)
        .await
        .expect("read")
        .expect("a user")
        .wallet_cents
}

fn service(db: &DatabaseConnection, payout: &FakePayoutProvider) -> Router {
    let db: DatabaseConnection = db.clone();
    let withdraw = MercadoPagoWithdrawConfig::new::<mpw_users::Entity, mpw_entries::Entity>(
        Arc::new(move || Ok(WalletService::new(ledger(&db)))),
        Arc::new(|parts| {
            let user: Option<Uuid> = parts
                .headers
                .get("x-user")
                .and_then(|value| value.to_str().ok()?.parse().ok());
            Box::pin(async move { user.ok_or_else(|| UnauthorizedException::default().into()) })
        }),
        Arc::new(|_, _| {
            Box::pin(async {
                Ok(PixDestinationSchema {
                    pix_key: "ana@example.com".to_owned(),
                    pix_key_type: PixKeyType::Email,
                })
            })
        }),
        Arc::new(payout.clone()),
    );
    let http = FakeMercadoPagoOrdersApi::default().http_client();
    make_mercado_pago_router(
        Arc::new(MercadoPagoPixProvider::new(
            http,
            MercadoPagoProviderOptions::default(),
        )),
        Arc::new(|_| Box::pin(async { Ok(()) })),
        MercadoPagoRouterOptions {
            secret: Some(SecretStr::new("mpw-secret".to_owned())),
            withdraw: Some(withdraw),
            ..MercadoPagoRouterOptions::default()
        },
    )
    .expect("a router")
}

/// Ask for a withdrawal, with a body that tries to choose the key and the
/// amount.
async fn ask(app: &Router, user: Option<Uuid>) -> (u16, Value) {
    let mut request =
        Request::post(DEFAULT_WITHDRAW_PATH).header("content-type", "application/json");
    if let Some(user) = user {
        request = request.header("x-user", user.to_string());
    }
    let request: Request<Body> = request
        .body(Body::from(
            r#"{"amount_cents": 999999, "pix_key": "mallory@example.com"}"#,
        ))
        .expect("a request");
    let response: Response = app.clone().oneshot(request).await.expect("infallible");
    let status: u16 = response.status().as_u16();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a body");
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn the_whole_balance_goes_once_to_the_registered_key() {
    let (db, user) = wallet().await;
    let payout: FakePayoutProvider = FakePayoutProvider::default();
    let app: Router = service(&db, &payout);

    assert_eq!(ask(&app, None).await.0, 401);
    assert!(payout.transfers().is_empty());

    let (status, body) = ask(&app, Some(user)).await;
    assert_eq!(status, 200, "{body}");
    let sent = payout.transfers();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].amount_cents, BALANCE);
    assert_eq!(sent[0].pix_key, "ana@example.com");
    assert_eq!(balance(&db, user).await, 0);

    let (status, _) = ask(&app, Some(user)).await;
    assert!((400..500).contains(&status), "{status}");
    assert_eq!(payout.transfers().len(), 1);
}

#[tokio::test]
async fn only_a_refused_payout_gives_the_balance_back() {
    for (error, left) in [
        (
            PayoutError::Rejected(PayoutRejectedException::default()),
            BALANCE,
        ),
        (PayoutError::Failed("the answer was lost".into()), 0),
    ] {
        let (db, user) = wallet().await;
        let payout: FakePayoutProvider = FakePayoutProvider::default();
        payout.fail_next(error);
        let (status, body) = ask(&service(&db, &payout), Some(user)).await;
        assert!(status >= 400, "{body}");
        assert_eq!(balance(&db, user).await, left, "{status} {body}");
    }
}
