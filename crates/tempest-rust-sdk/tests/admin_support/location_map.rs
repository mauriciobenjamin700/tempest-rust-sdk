//! The `location_map` scenarios: two tables with `br_location` and five
//! maps over them, as `scripts/python_admin_location_map_fixtures.py`
//! declares them.

use std::sync::Arc;

use sea_orm::sea_query::{Expr, TableCreateStatement};
use sea_orm::{ColumnTrait, Condition, Schema};
use serde_json::Value;
use tempest_rust_sdk::admin::{
    AdminModel, AdminModelOptions, AdminSiteOptions, BrLocationMap, BrLocationMapOptions,
};

use super::{strings, users};

pub mod lm_customers {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "LocationCustomer", br_location)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "lm_customers")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(10))")]
        pub plan: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod lm_stores {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "LocationStore", br_location)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "lm_stores")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

/// The two tables, for `create_tables`.
pub fn location_tables(schema: &Schema) -> Vec<TableCreateStatement> {
    vec![
        schema.create_table_from_entity(lm_customers::Entity),
        schema.create_table_from_entity(lm_stores::Entity),
    ]
}

pub fn location_map_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<lm_customers::Entity>(AdminModelOptions {
            list_display: Some(strings(&["name", "plan", "state", "city"])),
            ..AdminModelOptions::default()
        })
        .expect("lm_customers"),
    ]
}

/// The tables seeded and compared besides the registered customers.
pub fn location_map_extra_models() -> Vec<AdminModel> {
    vec![
        AdminModel::new::<users::Entity>(AdminModelOptions::default()).expect("users"),
        AdminModel::new::<lm_stores::Entity>(AdminModelOptions::default()).expect("lm_stores"),
    ]
}

fn maps() -> Vec<BrLocationMap> {
    vec![
        BrLocationMap::new::<lm_customers::Entity>(
            "Customers by state",
            BrLocationMapOptions {
                value_label: "customers".to_owned(),
                city_limit: 3,
                ..BrLocationMapOptions::default()
            },
        )
        .expect("customers"),
        BrLocationMap::new::<lm_customers::Entity>(
            "Clientes Pró",
            BrLocationMapOptions {
                where_: Some(Arc::new(|| {
                    Condition::all().add(lm_customers::Column::Plan.eq("pro"))
                })),
                value_label: "clientes".to_owned(),
                ..BrLocationMapOptions::default()
            },
        )
        .expect("pro"),
        BrLocationMap::new::<lm_customers::Entity>(
            "Nobody yet",
            BrLocationMapOptions {
                where_: Some(Arc::new(|| {
                    Condition::all().add(lm_customers::Column::Name.eq("Nobody"))
                })),
                ..BrLocationMapOptions::default()
            },
        )
        .expect("nobody"),
        BrLocationMap::new::<lm_customers::Entity>(
            "Broken map",
            BrLocationMapOptions {
                where_: Some(Arc::new(|| {
                    Condition::all().add(Expr::cust("missing_column = 1"))
                })),
                ..BrLocationMapOptions::default()
            },
        )
        .expect("broken"),
        BrLocationMap::new::<lm_stores::Entity>("Stores", BrLocationMapOptions::default())
            .expect("stores"),
    ]
}

/// The maps of a `location_map*` scenario.
pub fn add_location_maps(scenario: &Value, options: &mut AdminSiteOptions) {
    if scenario["name"]
        .as_str()
        .is_some_and(|name| name.starts_with("location_map"))
    {
        options.location_maps = maps();
    }
}
