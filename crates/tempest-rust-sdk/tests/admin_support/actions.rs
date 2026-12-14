//! The custom-action scenarios: the orders admin, its four actions and the
//! router's action policy (`scripts/python_admin_actions_fixtures.py`), and
//! the artifact versions with the activate action
//! (`scripts/python_admin_artifact_fixtures.py`).

use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tempest_rust_sdk::admin::{
    AdminAction, AdminActionPolicy, AdminActionResult, AdminModel, AdminModelOptions, AdminSecret,
    AdminValue, make_mark_paid_action, make_reject_action,
};
use tempest_rust_sdk::artifacts::make_activate_artifact_action;
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::wallet::{ManualPayoutHooks, WalletLedgerOptions};
use uuid::Uuid;

use super::models::{aa_versions, act_orders, ap_entries, ap_payouts, ap_users, users};
use super::strings;

fn shipped_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0)
        .single()
        .expect("instant")
}

fn uuids(ids: &[AdminValue]) -> Vec<Uuid> {
    ids.iter()
        .filter_map(|id| match id {
            AdminValue::Uuid(id) => Some(*id),
            _ => None,
        })
        .collect()
}

fn actions() -> Vec<AdminAction> {
    vec![
        AdminAction::new("mark_shipped", "Mark shipped", |ctx| async move {
            act_orders::Entity::update_many()
                .col_expr(act_orders::Column::Status, Expr::value("shipped"))
                .col_expr(act_orders::Column::UpdatedAt, Expr::value(shipped_at()))
                .filter(act_orders::Column::Id.is_in(uuids(&ctx.ids)))
                .exec(ctx.txn.as_ref())
                .await
                .map_err(AppError::from)?;
            Ok(Some(AdminActionResult::new(format!(
                "Shipped {} order(s).",
                ctx.ids.len()
            ))))
        }),
        AdminAction::new("issue_key", "Issue key", |ctx| async move {
            let secrets: Vec<AdminSecret> = ctx
                .ids
                .iter()
                .map(|id| AdminSecret {
                    label: format!("Key for {}", id.python_str()),
                    value: format!("sk-<{}>", id.python_str()),
                })
                .collect();
            Ok(Some(
                AdminActionResult::new(format!("Issued {} key(s).", ctx.ids.len()))
                    .with_category("warning")
                    .with_secrets(secrets),
            ))
        })
        .dangerous(),
        AdminAction::new("silent", "Silent", |_ctx| async move { Ok(None) }),
        AdminAction::new("restricted", "Restricted", |_ctx| async move {
            Ok(Some(AdminActionResult::new("unreachable")))
        }),
    ]
}

pub fn action_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<act_orders::Entity>(AdminModelOptions {
            list_display: Some(strings(&["code", "owner", "status"])),
            actions: actions(),
            ..AdminModelOptions::default()
        })
        .expect("act_orders"),
    ]
}

pub fn artifact_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<aa_versions::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "version", "is_current"])),
            actions: vec![make_activate_artifact_action::<aa_versions::Entity>()],
            ..AdminModelOptions::default()
        })
        .expect("aa_versions"),
    ]
}

pub fn payout_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions {
            list_display: Some(strings(&["email", "name"])),
            ..AdminModelOptions::default()
        })
        .expect("users"),
        AdminModel::new::<ap_payouts::Entity>(AdminModelOptions {
            list_display: Some(strings(&["correlation_id", "amount_cents", "status"])),
            actions: vec![
                make_mark_paid_action::<ap_payouts::Entity>(ManualPayoutHooks::default()),
                make_reject_action::<ap_payouts::Entity, ap_users::Entity, ap_entries::Entity>(
                    WalletLedgerOptions::default(),
                    ManualPayoutHooks::default(),
                ),
            ],
            ..AdminModelOptions::default()
        })
        .expect("ap_payouts"),
    ]
}

pub fn payout_extra_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<ap_users::Entity>(AdminModelOptions::default()).expect("ap_users"),
        AdminModel::new::<ap_entries::Entity>(AdminModelOptions::default()).expect("ap_entries"),
    ]
}

pub fn action_policy() -> AdminActionPolicy<users::Model> {
    Arc::new(
        |_principal: &users::Model, _admin: &AdminModel, action: &AdminAction| {
            action.name != "restricted"
        },
    )
}
