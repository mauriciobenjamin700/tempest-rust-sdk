//! The simulated orders in a `SQLite` file: the port of
//! `testing/fakes/mercado_pago/state.py`.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, DbErr, QueryResult,
    Statement, TransactionTrait, Value as Bound,
};
use serde_json::{Map, Value};

use super::values::{FakeOrderReply, FakeOrdersSnapshot};
use crate::python::{dumps_ascii, quote};

/// The tables [`SqliteOrdersStateStore`] creates on first use, the Python
/// SDK's: either SDK reads the other's file.
///
/// `orders.position` keeps the creation order, which picks the most recent
/// order of an `external_reference`.
pub const STATE_SCHEMA: [&str; 3] = [
    "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS orders (position INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, body TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS replies (key TEXT PRIMARY KEY, route TEXT NOT NULL, content BLOB NOT NULL, status INTEGER NOT NULL, answer TEXT NOT NULL)",
];

/// Keep a simulator's orders in a `SQLite` file, so a restarted `fake-api`
/// still knows them.
///
/// Each [`save`](Self::save) rewrites the whole state in one transaction.
#[derive(Debug, Clone)]
pub struct SqliteOrdersStateStore {
    path: PathBuf,
}

impl SqliteOrdersStateStore {
    /// Point the store at a file; nothing is opened yet.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    async fn connect(&self) -> Result<DatabaseConnection, DbErr> {
        if let Some(parent) = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| DbErr::Custom(format!("{}: {error}", parent.display())))?;
        }
        let path: &str = self.path.to_str().ok_or_else(|| {
            DbErr::Custom(format!("{}: the path is not UTF-8", self.path.display()))
        })?;
        let mut options: ConnectOptions =
            ConnectOptions::new(format!("sqlite://{}?mode=rwc", quote(path, b"/")));
        options.max_connections(1).sqlx_logging(false);
        let connection: DatabaseConnection = Database::connect(options).await?;
        for statement in STATE_SCHEMA {
            connection.execute_unprepared(statement).await?;
        }
        Ok(connection)
    }

    /// Read the state of the last [`save`](Self::save); `None` when the file
    /// does not exist or holds none.
    ///
    /// # Errors
    ///
    /// [`DbErr`] when the file is not a state this store wrote.
    pub async fn load(&self) -> Result<Option<FakeOrdersSnapshot>, DbErr> {
        if !self.path.exists() {
            return Ok(None);
        }
        let connection: DatabaseConnection = self.connect().await?;
        let snapshot: Result<Option<FakeOrdersSnapshot>, DbErr> = read(&connection).await;
        connection.close().await?;
        snapshot
    }

    /// Replace the saved state with `snapshot`, in one transaction. Creates
    /// the file and its directories.
    ///
    /// # Errors
    ///
    /// [`DbErr`] when the file cannot be written.
    pub async fn save(&self, snapshot: &FakeOrdersSnapshot) -> Result<(), DbErr> {
        let connection: DatabaseConnection = self.connect().await?;
        let written: Result<(), DbErr> = write(&connection, snapshot).await;
        connection.close().await?;
        written
    }
}

fn statement(sql: &str, values: Vec<Bound>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, sql, values)
}

async fn rows(connection: &DatabaseConnection, sql: &str) -> Result<Vec<QueryResult>, DbErr> {
    connection.query_all_raw(statement(sql, Vec::new())).await
}

fn json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, DbErr> {
    serde_json::from_str(text).map_err(|error| DbErr::Json(error.to_string()))
}

async fn read(connection: &DatabaseConnection) -> Result<Option<FakeOrdersSnapshot>, DbErr> {
    let mut meta: IndexMap<String, String> = IndexMap::new();
    for row in rows(connection, "SELECT key, value FROM meta").await? {
        meta.insert(row.try_get("", "key")?, row.try_get("", "value")?);
    }
    let Some(instance) = meta.get("instance") else {
        return Ok(None);
    };
    let minted: u64 = meta
        .get("minted")
        .and_then(|minted| minted.parse().ok())
        .ok_or_else(|| DbErr::Custom("the saved state has no readable 'minted'".to_owned()))?;
    let mut orders: IndexMap<String, Map<String, Value>> = IndexMap::new();
    for row in rows(connection, "SELECT id, body FROM orders ORDER BY position").await? {
        let body: String = row.try_get("", "body")?;
        orders.insert(row.try_get("", "id")?, json(&body)?);
    }
    let mut replies: IndexMap<String, FakeOrderReply> = IndexMap::new();
    for row in rows(
        connection,
        "SELECT key, route, content, status, answer FROM replies ORDER BY rowid",
    )
    .await?
    {
        let answer: String = row.try_get("", "answer")?;
        let status: i64 = row.try_get("", "status")?;
        replies.insert(
            row.try_get("", "key")?,
            FakeOrderReply {
                route: row.try_get("", "route")?,
                content: row.try_get("", "content")?,
                status: u16::try_from(status)
                    .map_err(|_| DbErr::Custom(format!("status out of range: {status}")))?,
                answer: json(&answer)?,
            },
        );
    }
    Ok(Some(FakeOrdersSnapshot {
        orders,
        replies,
        instance: instance.clone(),
        minted,
    }))
}

async fn write(
    connection: &DatabaseConnection,
    snapshot: &FakeOrdersSnapshot,
) -> Result<(), DbErr> {
    let transaction = connection.begin().await?;
    for table in ["meta", "orders", "replies"] {
        transaction
            .execute_unprepared(&format!("DELETE FROM {table}"))
            .await?;
    }
    for (key, value) in [
        ("instance", snapshot.instance.clone()),
        ("minted", snapshot.minted.to_string()),
    ] {
        transaction
            .execute_raw(statement(
                "INSERT INTO meta (key, value) VALUES (?, ?)",
                vec![key.into(), value.into()],
            ))
            .await?;
    }
    for (position, (id, order)) in (0_i64..).zip(&snapshot.orders) {
        let body: String = dumps_ascii(&Value::Object(order.clone()), false);
        transaction
            .execute_raw(statement(
                "INSERT INTO orders (position, id, body) VALUES (?, ?, ?)",
                vec![position.into(), id.clone().into(), body.into()],
            ))
            .await?;
    }
    for (key, reply) in &snapshot.replies {
        transaction
            .execute_raw(statement(
                "INSERT INTO replies (key, route, content, status, answer) VALUES (?, ?, ?, ?, ?)",
                vec![
                    key.clone().into(),
                    reply.route.clone().into(),
                    reply.content.clone().into(),
                    i64::from(reply.status).into(),
                    dumps_ascii(&reply.answer, false).into(),
                ],
            ))
            .await?;
    }
    transaction.commit().await
}
