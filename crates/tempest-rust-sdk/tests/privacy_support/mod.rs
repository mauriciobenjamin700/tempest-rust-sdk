//! The subject schema of `fixtures/privacy.json` as `SeaORM` entities, and
//! the helpers that seed and dump it.

#![allow(dead_code)]

use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, EntityTrait, IntoActiveModel, Statement,
};
use serde_json::{Value, json};
use tempest_rust_sdk::privacy::TableMetadata;
use tempest_rust_sdk::testing::{TestDatabaseOptions, make_test_database};

const FIXTURES: &str = include_str!("../fixtures/privacy.json");

/// The recorded fixture document.
pub fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

pub mod users {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "users")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub email: String,
        pub name: Option<String>,
        pub password_hash: Option<String>,
        pub api_token: Option<String>,
        pub ssn: Option<String>,
        pub avatar: Option<Vec<u8>>,
        pub born_on: Option<Date>,
        pub joined_at: Option<DateTimeUtc>,
        pub last_seen: Option<DateTime>,
        pub wake_at: Option<Time>,
        pub public_id: Option<Uuid>,
        pub prefs: Option<Json>,
        pub is_admin: Option<bool>,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub balance: Option<f64>,
        pub score: Option<f64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod addresses {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "addresses")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub user_id: i32,
        pub street: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::users::Entity",
            from = "Column::UserId",
            to = "super::users::Column::Id",
            on_delete = "Cascade"
        )]
        User,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod orders {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub user_id: i32,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub total: f64,
        pub placed_at: DateTime,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::users::Entity",
            from = "Column::UserId",
            to = "super::users::Column::Id",
            on_delete = "Cascade"
        )]
        User,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod invoices {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "invoices")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub user_id: Option<i32>,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub amount: f64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::users::Entity",
            from = "Column::UserId",
            to = "super::users::Column::Id",
            on_delete = "SetNull"
        )]
        User,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod invites {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "invites")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub sender_id: i32,
        pub to_email: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::users::Entity",
            from = "Column::SenderId",
            to = "super::users::Column::Id",
            on_delete = "Cascade"
        )]
        User,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod order_lines {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "order_lines")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub order_id: i32,
        #[sea_orm(primary_key, auto_increment = false)]
        pub line_no: i32,
        pub sku: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::orders::Entity",
            from = "Column::OrderId",
            to = "super::orders::Column::Id",
            on_delete = "Cascade"
        )]
        Order,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod line_notes {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "line_notes")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub order_id: i32,
        pub line_no: i32,
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::order_lines::Entity",
            from = "(Column::OrderId, Column::LineNo)",
            to = "(super::order_lines::Column::OrderId, super::order_lines::Column::LineNo)",
            on_delete = "Cascade"
        )]
        Line,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod comments {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "comments")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub user_id: i32,
        pub parent_id: Option<i32>,
        pub edited_by: Option<i32>,
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::users::Entity",
            from = "Column::UserId",
            to = "super::users::Column::Id",
            on_delete = "Cascade"
        )]
        User,
        #[sea_orm(
            belongs_to = "super::users::Entity",
            from = "Column::EditedBy",
            to = "super::users::Column::Id"
        )]
        Editor,
        #[sea_orm(
            belongs_to = "Entity",
            from = "Column::ParentId",
            to = "Column::Id",
            on_delete = "Cascade"
        )]
        Parent,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod invite_notes {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "invite_notes")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub invite_id: i32,
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::invites::Entity",
            from = "Column::InviteId",
            to = "super::invites::Column::Id",
            on_delete = "Cascade"
        )]
        Invite,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod audit {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "audit")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub user_id: Option<i32>,
        pub event: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod tags {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, serde::Deserialize)]
    #[sea_orm(table_name = "tags")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub label: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Every table of the schema, read from its entity, in the recorder's
/// declaration order; `api_token` carries Python's `info={"secret": True}`.
pub fn schema() -> Vec<TableMetadata> {
    vec![
        TableMetadata::of::<users::Entity>().with_secret("api_token"),
        TableMetadata::of::<addresses::Entity>(),
        TableMetadata::of::<orders::Entity>(),
        TableMetadata::of::<order_lines::Entity>(),
        TableMetadata::of::<line_notes::Entity>(),
        TableMetadata::of::<comments::Entity>(),
        TableMetadata::of::<invoices::Entity>(),
        TableMetadata::of::<invites::Entity>(),
        TableMetadata::of::<invite_notes::Entity>(),
        TableMetadata::of::<audit::Entity>(),
        TableMetadata::of::<tags::Entity>(),
    ]
}

/// Insert one recorded row through its entity.
async fn insert<E>(connection: &DatabaseConnection, row: &Value)
where
    E: EntityTrait,
    E::Model: serde::de::DeserializeOwned + IntoActiveModel<E::ActiveModel>,
    E::ActiveModel: ActiveModelTrait<Entity = E> + Send,
{
    let model: E::Model = serde_json::from_value(row.clone()).expect("row");
    E::insert(model.into_active_model())
        .exec_without_returning(connection)
        .await
        .expect("insert");
}

/// A fresh in-memory database with the schema and the recorded seed.
pub async fn seeded(seed: &Value) -> DatabaseConnection {
    let manager = make_test_database(&TestDatabaseOptions::default(), |schema| {
        schema
            .register(users::Entity)
            .register(addresses::Entity)
            .register(orders::Entity)
            .register(order_lines::Entity)
            .register(line_notes::Entity)
            .register(comments::Entity)
            .register(invoices::Entity)
            .register(invites::Entity)
            .register(invite_notes::Entity)
            .register(audit::Entity)
            .register(tags::Entity)
    })
    .await
    .expect("database");
    let connection: DatabaseConnection = manager.connection().expect("connection");
    for (table, rows) in seed.as_object().expect("seed") {
        for row in rows.as_array().expect("rows") {
            match table.as_str() {
                "users" => insert::<users::Entity>(&connection, row).await,
                "addresses" => insert::<addresses::Entity>(&connection, row).await,
                "orders" => insert::<orders::Entity>(&connection, row).await,
                "order_lines" => insert::<order_lines::Entity>(&connection, row).await,
                "line_notes" => insert::<line_notes::Entity>(&connection, row).await,
                "comments" => insert::<comments::Entity>(&connection, row).await,
                "invoices" => insert::<invoices::Entity>(&connection, row).await,
                "invites" => insert::<invites::Entity>(&connection, row).await,
                "invite_notes" => insert::<invite_notes::Entity>(&connection, row).await,
                "audit" => insert::<audit::Entity>(&connection, row).await,
                "tags" => insert::<tags::Entity>(&connection, row).await,
                other => panic!("no entity for {other}"),
            }
        }
    }
    connection
}

/// The integer columns of every recorded table, ordered by them: the rows
/// the database kept, as the recorder's `dump`.
pub async fn dump(connection: &DatabaseConnection, schema: &Value) -> Value {
    let mut tables = serde_json::Map::new();
    for table in schema.as_array().expect("schema") {
        let columns: Vec<&str> = table["columns"]
            .as_array()
            .expect("columns")
            .iter()
            .filter(|column| column["type"] == "Integer")
            .map(|column| column["name"].as_str().expect("name"))
            .collect();
        let name: &str = table["name"].as_str().expect("name");
        let list: String = columns.join(", ");
        let rows = connection
            .query_all_raw(Statement::from_string(
                connection.get_database_backend(),
                format!("SELECT {list} FROM {name} ORDER BY {list}"),
            ))
            .await
            .expect("dump");
        let values: Vec<Value> = rows
            .iter()
            .map(|row| {
                Value::Array(
                    columns
                        .iter()
                        .map(|column| json!(row.try_get::<Option<i64>>("", column).expect("int")))
                        .collect(),
                )
            })
            .collect();
        tables.insert(name.to_owned(), Value::Array(values));
    }
    Value::Object(tables)
}
