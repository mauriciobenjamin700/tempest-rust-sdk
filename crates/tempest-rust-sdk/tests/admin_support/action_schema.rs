//! The `action_schema` scenario: the orders refunded by an action that
//! asks for a `RefundSchema` first, as
//! `scripts/python_admin_action_schema_fixtures.py` declares them.

use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tempest_rust_sdk::Schema;
use tempest_rust_sdk::admin::{
    AdminAction, AdminActionResult, AdminModel, AdminModelOptions, AdminValue,
};
use tempest_rust_sdk::exceptions::AppError;
use tempest_rust_sdk::settings::SecretStr;
use uuid::Uuid;

use super::strings;

pub mod si_orders {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "SiOrder")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "si_orders")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub code: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        #[sea_orm(column_type = "String(StringLen::N(120))", nullable)]
        pub note: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

/// The recorder's `RefundSchema`.
#[derive(Schema)]
pub struct RefundSchema {
    #[schema(title = "Why", min_length = 3)]
    reason: String,
    #[schema(default = 1, ge = 1)]
    amount: i64,
    #[schema(default = true)]
    notify: bool,
    memo: Option<String>,
    pin: Option<SecretStr>,
}

/// Python's `str()` of a `bool`.
fn python_bool(flag: bool) -> &'static str {
    if flag { "True" } else { "False" }
}

fn refund() -> AdminAction {
    AdminAction::with_schema("refund", "Refund", |data: RefundSchema, ctx| async move {
        if data.reason == "fail" {
            return Err(AppError {
                message: "Refund refused.".to_owned(),
                ..AppError::default()
            });
        }
        let ids: Vec<Uuid> = ctx
            .ids
            .iter()
            .filter_map(|id| match id {
                AdminValue::Uuid(id) => Some(*id),
                _ => None,
            })
            .collect();
        si_orders::Entity::update_many()
            .col_expr(si_orders::Column::Status, Expr::value("refunded"))
            .col_expr(si_orders::Column::Note, Expr::value(data.reason.clone()))
            .filter(si_orders::Column::Id.is_in(ids))
            .exec(ctx.txn.as_ref())
            .await
            .map_err(AppError::from)?;
        Ok(Some(AdminActionResult::new(format!(
            "Refunded {} order(s) by {} (notify={}, memo={}, pin={}).",
            ctx.ids.len(),
            data.amount,
            python_bool(data.notify),
            data.memo.as_deref().unwrap_or("None"),
            python_bool(data.pin.is_some()),
        ))))
    })
}

pub fn action_schema_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<si_orders::Entity>(AdminModelOptions {
            list_display: Some(strings(&["code", "status", "note"])),
            actions: vec![refund()],
            ..AdminModelOptions::default()
        })
        .expect("si_orders"),
    ]
}

#[test]
fn schema_fields_describe_the_generated_form() {
    use tempest_rust_sdk::schemas::{InputKind, SchemaFields};

    let fields = RefundSchema::fields();
    let names: Vec<&str> = fields.iter().map(|field| field.name).collect();
    assert_eq!(names, ["reason", "amount", "notify", "memo", "pin"]);
    assert_eq!(fields[0].title, Some("Why"));
    assert!(fields[0].required);
    assert_eq!(fields[1].kind, InputKind::Integer);
    assert_eq!(fields[1].default.as_deref(), Some("1"));
    assert_eq!(fields[2].kind, InputKind::Boolean);
    assert_eq!(fields[2].default.as_deref(), Some("True"));
    assert!(!fields[3].required);
    assert_eq!(fields[3].default, None);
    assert_eq!(fields[4].kind, InputKind::Secret);
}
