//! The `SeaORM` models of the admin contract scenarios.

pub mod users {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractUser", user, mfa)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "admin_users")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod products {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractProduct")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(32))", unique)]
        pub sku: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub description: Option<String>,
        #[sea_orm(default_value = 0.0)]
        pub price: f64,
        #[sea_orm(default_value = 0)]
        pub quantity: i32,
        #[sea_orm(default_value = true)]
        pub in_stock: bool,
        pub released_on: Option<Date>,
        pub attributes: Option<Json>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod categories {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractCategory")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "categories")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub title: String,
        pub position: Option<i32>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod entries {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractEntry")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "export_entries")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(200))")]
        pub label: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub note: Option<String>,
        pub reference: Option<Uuid>,
        #[sea_orm(default_value = false)]
        pub flag: bool,
        pub happened_at: Option<DateTimeUtc>,
        pub score: Option<f64>,
        pub rank: Option<i32>,
        pub meta: Option<Json>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod prices {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ContractPrice")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "export_prices")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub label: String,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))", nullable)]
        pub amount: Option<f64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ScopedNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "scoped_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod flags {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ScopedFlag")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "scoped_flags")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(60))")]
        pub label: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_teams {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkTeam")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_teams")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_customers {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkCustomer")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_customers")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub email: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_tags {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkTag")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_tags")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))", nullable)]
        pub code: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub label: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_vaults {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkVault")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_vaults")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_externals {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkExternal")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_externals")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fk_work_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FkWorkItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fk_work_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        pub team_id: Uuid,
        pub customer_id: Option<Uuid>,
        pub tag_id: Option<Uuid>,
        pub vault_id: Option<Uuid>,
        pub denied_id: Option<Uuid>,
        pub external_id: Option<Uuid>,
        pub unmanaged_ac_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fk_teams::Entity",
            from = "Column::TeamId",
            to = "super::fk_teams::Column::Id"
        )]
        Team,
        #[sea_orm(
            belongs_to = "super::fk_customers::Entity",
            from = "Column::CustomerId",
            to = "super::fk_customers::Column::Id"
        )]
        Customer,
        #[sea_orm(
            belongs_to = "super::fk_tags::Entity",
            from = "Column::TagId",
            to = "super::fk_tags::Column::Id"
        )]
        Tag,
        #[sea_orm(
            belongs_to = "super::fk_vaults::Entity",
            from = "Column::VaultId",
            to = "super::fk_vaults::Column::Id"
        )]
        Vault,
        #[sea_orm(
            belongs_to = "super::fk_vaults::Entity",
            from = "Column::DeniedId",
            to = "super::fk_vaults::Column::Id"
        )]
        Denied,
        #[sea_orm(
            belongs_to = "super::fk_externals::Entity",
            from = "Column::ExternalId",
            to = "super::fk_externals::Column::Id"
        )]
        External,
        #[sea_orm(
            belongs_to = "super::fk_externals::Entity",
            from = "Column::UnmanagedAcId",
            to = "super::fk_externals::Column::Id"
        )]
        UnmanagedAc,
    }
}

pub mod inline_authors {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineAuthor")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_authors")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod inline_tasks {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineTask")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_tasks")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        pub owner_id: Uuid,
        pub reviewer_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::OwnerId",
            to = "super::inline_authors::Column::Id"
        )]
        Owner,
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::ReviewerId",
            to = "super::inline_authors::Column::Id"
        )]
        Reviewer,
    }
}

pub mod inline_notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(200))")]
        pub body: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub hashed_password: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::OwnerId",
            to = "super::inline_authors::Column::Id"
        )]
        Owner,
    }
}

pub mod inline_vaults {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "InlineVault")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "inline_vaults")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub secret: String,
        pub owner_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::inline_authors::Entity",
            from = "Column::OwnerId",
            to = "super::inline_authors::Column::Id"
        )]
        Owner,
    }
}

pub mod fs_authors {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsAuthor")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_authors")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod fs_labels {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsLabel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_labels")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub text: String,
        pub author_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::AuthorId",
            to = "super::fs_authors::Column::Id"
        )]
        Author,
    }
}

pub mod fs_notes {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsNote")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_notes")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub body: String,
        pub author_id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::AuthorId",
            to = "super::fs_authors::Column::Id"
        )]
        Author,
    }
}

pub mod fs_tasks {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "FsTask")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "fs_tasks")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
        #[sea_orm(default_value = 0)]
        pub points: i32,
        pub author_id: Uuid,
        pub reviewer_id: Option<Uuid>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::AuthorId",
            to = "super::fs_authors::Column::Id"
        )]
        Author,
        #[sea_orm(
            belongs_to = "super::fs_authors::Entity",
            from = "Column::ReviewerId",
            to = "super::fs_authors::Column::Id"
        )]
        Reviewer,
    }
}

pub mod m2m_posts {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "M2mPost")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "m2m_posts")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod m2m_tags {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "M2mTag")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "m2m_tags")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod m2m_labels {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "M2mLabel")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "m2m_labels")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub code: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod m2m_vaults {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "M2mVault")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "m2m_vaults")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod date_events {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "DateEvent")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "date_events")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
        pub happened_on: Date,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod tz_events {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TzEvent")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tz_events")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
        pub starts_at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod tz_slots {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "TzSlot")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "tz_slots")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub label: String,
        pub opens_at: Option<DateTimeUtc>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod act_orders {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ActOrder")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "act_orders")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(40))")]
        pub code: String,
        #[sea_orm(column_type = "String(StringLen::N(120))")]
        pub owner: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod aa_versions {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "AdminArtifact", artifact_version)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "aa_versions")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod ap_users {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ApUser", wallet_balance)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ap_users")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod ap_entries {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ApEntry", wallet_entry)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ap_entries")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod ap_payouts {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ApPayout", manual_payout)]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ap_payouts")]
    pub struct Model {}

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod ch_tickets {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "ChTicket")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "ch_tickets")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        #[sea_orm(column_type = "String(StringLen::N(20))", nullable)]
        pub priority: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod lk_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "LkItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "lk_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub title: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub reason: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(80))", nullable)]
        pub note: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod dp_items {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "DpItem")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "dp_items")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(20))", unique)]
        pub sku: String,
        #[sea_orm(nullable)]
        pub price: Option<f64>,
        #[sea_orm(default_value = false)]
        pub featured: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}

pub mod dp_plain {
    use sea_orm::entity::prelude::*;

    #[tempest_rust_sdk::db::model(name = "DpPlain")]
    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "dp_plain")]
    pub struct Model {
        #[sea_orm(column_type = "String(StringLen::N(80))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
}
