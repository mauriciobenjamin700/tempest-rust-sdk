//! The `manual_payout_preset` scenario: `mpp_payouts` registered through
//! `manual_payout_admin` with upload storage, wallet ledger, `on_rejected`
//! hook, `audit_model` and `America/Sao_Paulo` timezone, as
//! `scripts/python_admin_manual_payout_preset_fixtures.py` declares it.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use sea_orm::{ActiveModelTrait, DatabaseTransaction, EntityTrait, Schema, Set};
use tempest_rust_sdk::admin::{
    AdminAction, AdminAuditLog, AdminModel, AdminModelOptions, AdminRouterOptions, AdminSite,
    AdminSiteOptions, LocalUploadStorage, MARK_PAID_ACTION, ManualPayoutAdminOptions,
    ManualPayoutLedger, REJECT_ACTION, UserModelAuthBackend, make_admin_router,
    manual_payout_admin,
};
use tempest_rust_sdk::auth::PasswordUtils;
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::wallet::{ManualPayoutHooks, WalletLedgerOptions};
use tower::ServiceExt;
use uuid::Uuid;

use super::models::users;
use super::strings;
use super::upload::MemoryUploadStorage;

pub mod mpp_users {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MppUser", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mpp_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod mpp_entries {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MppEntry", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mpp_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod mpp_payouts {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MppPayout", manual_payout)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mpp_payouts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod mpp_audit {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "MppAudit", audit_log)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "mpp_audit")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

fn on_rejected<'a>(
    _txn: &'a DatabaseTransaction,
    row: &'a mpp_payouts::Model,
) -> tempest_rust_sdk::core::BoxFuture<'a, Result<(), AppError>> {
    Box::pin(async move {
        if row.correlation_id.ends_with("-boom") {
            return Err(AppError::default());
        }
        Ok(())
    })
}

pub fn manual_payout_preset_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        manual_payout_admin::<mpp_payouts::Entity>(
            Arc::new(MemoryUploadStorage::default()),
            ManualPayoutAdminOptions {
                ledger: Some(ManualPayoutLedger::new::<
                    mpp_users::Entity,
                    mpp_entries::Entity,
                >(WalletLedgerOptions::default())),
                hooks: ManualPayoutHooks {
                    on_rejected: Some(Arc::new(on_rejected)),
                    ..ManualPayoutHooks::default()
                },
                audit_model: Some(AdminAuditLog::new::<mpp_audit::Entity>()),
                display_timezone: Some("America/Sao_Paulo".to_owned()),
                ..ManualPayoutAdminOptions::default()
            },
        )
        .expect("mpp_payouts"),
    ]
}

pub fn manual_payout_preset_extra_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<mpp_users::Entity>(AdminModelOptions::default()).expect("mpp_users"),
        AdminModel::new::<mpp_entries::Entity>(AdminModelOptions::default()).expect("mpp_entries"),
        AdminModel::new::<mpp_audit::Entity>(AdminModelOptions::default()).expect("mpp_audit"),
    ]
}

#[test]
fn preset_without_ledger_omits_reject_action() {
    let dir = std::env::temp_dir().join(format!(
        "tempest-manual-payout-preset-{}",
        uuid::Uuid::new_v4()
    ));
    let storage = Arc::new(LocalUploadStorage::new(&dir).expect("temp dir"));
    let config: AdminModel =
        manual_payout_admin::<mpp_payouts::Entity>(storage, ManualPayoutAdminOptions::default())
            .expect("preset");
    let names: Vec<&str> = config
        .options
        .actions
        .iter()
        .map(|action| action.name.as_str())
        .collect();
    assert_eq!(names, [MARK_PAID_ACTION]);
    assert_eq!(config.get_verbose_name(), "Saque manual");
    assert_eq!(config.get_verbose_name_plural(), "Saques manuais");
    assert!(!config.options.can_create);
    assert!(!config.options.can_delete);
    assert!(!config.options.can_toggle_active);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preset_appends_extra_actions_and_refuses_duplicates() {
    let storage = Arc::new(MemoryUploadStorage::default());
    let extra = AdminAction::new("export_summary", "Export summary", |_ctx| async move {
        Ok(None)
    });
    let config: AdminModel = manual_payout_admin::<mpp_payouts::Entity>(
        Arc::clone(&storage) as Arc<_>,
        ManualPayoutAdminOptions {
            ledger: Some(ManualPayoutLedger::new::<
                mpp_users::Entity,
                mpp_entries::Entity,
            >(WalletLedgerOptions::default())),
            verbose_name: "Retirada".to_owned(),
            verbose_name_plural: "Retiradas".to_owned(),
            actions: vec![extra],
            ..ManualPayoutAdminOptions::default()
        },
    )
    .expect("preset");
    let names: Vec<&str> = config
        .options
        .actions
        .iter()
        .map(|action| action.name.as_str())
        .collect();
    assert_eq!(names, [MARK_PAID_ACTION, REJECT_ACTION, "export_summary"]);
    assert_eq!(config.get_verbose_name(), "Retirada");
    assert_eq!(config.get_verbose_name_plural(), "Retiradas");

    let duplicate = AdminAction::new(MARK_PAID_ACTION, "Dup", |_ctx| async move { Ok(None) });
    let error = manual_payout_admin::<mpp_payouts::Entity>(
        storage,
        ManualPayoutAdminOptions {
            actions: vec![duplicate],
            ..ManualPayoutAdminOptions::default()
        },
    )
    .expect_err("duplicate action name refused");
    assert!(error.to_string().contains(MARK_PAID_ACTION));
}

fn multipart_upload(csrf: &str, filename: &str, content_type: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(
        format!(
            "--b1\r\nContent-Disposition: form-data; name=\"csrf_token\"\r\n\r\n{csrf}\r\n\
             --b1\r\nContent-Disposition: form-data; name=\"receipt_key\"; filename=\"{filename}\"\r\n\
             Content-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n--b1--\r\n");
    body
}

fn extract_csrf(html: &str) -> String {
    let marker: &str = "name=\"csrf_token\" value=\"";
    let start: usize = html.find(marker).expect("csrf input") + marker.len();
    let end: usize = html[start..].find('"').expect("closing quote");
    html[start..start + end].to_owned()
}

fn collect_cookies(headers: &axum::http::HeaderMap) -> String {
    headers
        .get_all(axum::http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|cookie| cookie.split(';').next())
        .collect::<Vec<&str>>()
        .join("; ")
}

async fn setup_local_panel(
    dir: &std::path::Path,
) -> (axum::Router, sea_orm::DatabaseConnection, Uuid) {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db = manager.connection().expect("connected");
    let schema = Schema::new(sea_orm::DbBackend::Sqlite);
    for stmt in [
        schema.create_table_from_entity(users::Entity),
        schema.create_table_from_entity(mpp_payouts::Entity),
    ] {
        sea_orm::ConnectionTrait::execute(&db, &stmt)
            .await
            .expect("table");
    }
    let hashed: String = PasswordUtils::default().hash("Str0ng-pass!").expect("hash");
    let admin_id: Uuid = Uuid::new_v4();
    let payout_id: Uuid = Uuid::new_v4();
    users::ActiveModel {
        id: Set(admin_id),
        email: Set("root@example.com".to_owned()),
        name: Set(Some("Root".to_owned())),
        hashed_password: Set(hashed),
        is_admin: Set(true),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("admin user");
    mpp_payouts::ActiveModel {
        id: Set(payout_id),
        user_id: Set(admin_id),
        amount_cents: Set(5_000),
        pix_key_masked: Set("mo***om".to_owned()),
        pix_key_type: Set("email".to_owned()),
        correlation_id: Set("local-1".to_owned()),
        status: Set("pending".to_owned()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .expect("payout");

    let storage = Arc::new(LocalUploadStorage::new(dir).expect("storage"));
    let mut site = AdminSite::new("Admin", AdminSiteOptions::default()).expect("site");
    site.register(
        manual_payout_admin::<mpp_payouts::Entity>(storage, ManualPayoutAdminOptions::default())
            .expect("preset"),
    )
    .expect("register");
    let mut router_options = AdminRouterOptions::new(
        db.clone(),
        UserModelAuthBackend::<users::Entity>::new("Admin"),
        "a-secret-key-with-at-least-thirty-two-bytes",
    );
    router_options.cookie_secure = false;
    let app = make_admin_router(site, router_options).expect("router");
    (app, db, payout_id)
}

async fn sign_in_local(app: &axum::Router) -> String {
    let login_page = app
        .clone()
        .oneshot(
            Request::get("/admin/login")
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let login_cookie: String = collect_cookies(login_page.headers());
    let login_html: String = String::from_utf8(
        to_bytes(login_page.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    let login_csrf: String = extract_csrf(&login_html);
    let login = app
        .clone()
        .oneshot(
            Request::post("/admin/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .header("cookie", &login_cookie)
                .body(Body::from(format!(
                    "identifier=root%40example.com&password=Str0ng-pass%21&csrf_token={login_csrf}"
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    collect_cookies(login.headers())
}

#[tokio::test]
async fn local_storage_rejects_png_bytes_and_serves_pdf_with_nosniff() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("tempest-manual-payout-local-{}", Uuid::new_v4()));
    let (app, db, payout_id) = setup_local_panel(&dir).await;
    let session_cookie: String = sign_in_local(&app).await;

    let edit_url: String = format!("/admin/m/mpp_payouts/{payout_id}/edit");
    let edit_page = app
        .clone()
        .oneshot(
            Request::get(&edit_url)
                .header("cookie", &session_cookie)
                .body(Body::empty())
                .expect("req"),
        )
        .await
        .expect("res");
    let edit_html: String = String::from_utf8(
        to_bytes(edit_page.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec(),
    )
    .expect("utf8");
    let csrf: String = extract_csrf(&edit_html);

    let mut png: Vec<u8> = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&[0_u8; 32]);
    let bad = app
        .clone()
        .oneshot(
            Request::post(&edit_url)
                .header("content-type", "multipart/form-data; boundary=b1")
                .header("cookie", &session_cookie)
                .body(Body::from(multipart_upload(
                    &csrf,
                    "comprovante.pdf",
                    "application/pdf",
                    &png,
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(std::fs::read_dir(&dir).expect("dir").count(), 0);

    let pdf: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";
    let ok = app
        .clone()
        .oneshot(
            Request::post(&edit_url)
                .header("content-type", "multipart/form-data; boundary=b1")
                .header("cookie", &session_cookie)
                .body(Body::from(multipart_upload(
                    &csrf,
                    "comprovante.pdf",
                    "application/pdf",
                    pdf,
                )))
                .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(ok.status(), StatusCode::SEE_OTHER);

    let stored = mpp_payouts::Entity::find_by_id(payout_id)
        .one(&db)
        .await
        .expect("query")
        .expect("row");
    let key: String = stored.receipt_key.expect("receipt key");
    assert_eq!(std::fs::read(dir.join(&key)).expect("disk bytes"), pdf);

    let download = app
        .oneshot(
            Request::get(format!(
                "/admin/m/mpp_payouts/{payout_id}/upload/receipt_key"
            ))
            .header("cookie", &session_cookie)
            .body(Body::empty())
            .expect("req"),
        )
        .await
        .expect("res");
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        download
            .headers()
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    let body = to_bytes(download.into_body(), usize::MAX)
        .await
        .expect("download body");
    assert_eq!(body.as_ref(), pdf);

    let _ = std::fs::remove_dir_all(&dir);
}
