//! The `sql_shell` scenario: the SQL console over its own in-memory
//! database, as `scripts/python_admin_sql_shell_fixtures.py` declares it.

use std::collections::BTreeSet;
use std::sync::Arc;

use sea_orm::{ConnectionTrait, DatabaseConnection};
use serde_json::Value;
use tempest_rust_sdk::admin::{
    AdminRouterOptions, AdminSurface, AdminSurfacePolicy, SqlDialect, SqlShellPolicy,
    SqlShellService, SqlShellServiceOptions, UserModelAuthBackend,
};
use tempest_rust_sdk::db::{AsyncDatabaseManager, DatabaseOptions};

use super::User;
use super::models::users;

/// Python's `_surfaces`: the SQL console for `ana` only.
fn surfaces() -> AdminSurfacePolicy<users::Model> {
    Arc::new(|principal: &users::Model, surface: AdminSurface| {
        surface == AdminSurface::Sql && principal.email == "ana@example.com"
    })
}

/// The console of Python's `SQ_POLICY`, over a database seeded with the
/// recorded `console_seed`, its clock pinned at `0.0`.
async fn console(seed: &Value) -> SqlShellService {
    let manager = AsyncDatabaseManager::new("sqlite::memory:", DatabaseOptions::default());
    manager.connect().await.expect("connects");
    let db: DatabaseConnection = manager.connection().expect("connected");
    for statement in seed.as_array().expect("console_seed") {
        db.execute_unprepared(statement.as_str().expect("statement"))
            .await
            .expect("seeds the console");
    }
    let policy = SqlShellPolicy {
        max_rows: 3,
        denied_tables: BTreeSet::from(["admin_users".to_owned()]),
        ..SqlShellPolicy::default()
    };
    SqlShellService::new(
        db,
        SqlShellServiceOptions {
            policy,
            dialect: Some(SqlDialect::Sqlite),
            monotonic: Some(Arc::new(|| 0.0)),
            ..SqlShellServiceOptions::default()
        },
    )
    .expect("policy")
}

/// Mount the console on the two console scenarios, and the surface
/// policy on `sql_shell` (`sql_shell_default` has none).
pub async fn sql_shell_options(
    scenario: &Value,
    options: &mut AdminRouterOptions<UserModelAuthBackend<User>>,
) {
    if scenario["name"] == "sql_shell" {
        options.surface_policy = Some(surfaces());
    }
    if scenario["name"] == "sql_shell" || scenario["name"] == "sql_shell_default" {
        options.sql_shell = Some(console(&scenario["console_seed"]).await);
    }
}
