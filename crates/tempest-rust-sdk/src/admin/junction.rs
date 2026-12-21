//! The junction tables of the many-to-many relations: plain statements on
//! two named columns, since the junction has no model of its own.

use sea_orm::ConnectionTrait;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query, Value};

use super::entity::misuse;
use super::m2m::AdminLinks;
use super::value::AdminValue;
use crate::exceptions::AppError;

/// A key as the junction column binds it.
pub(crate) fn link_value(value: &AdminValue) -> Value {
    match value {
        AdminValue::Uuid(id) => (*id).into(),
        AdminValue::Int(number) => (*number).into(),
        AdminValue::Text(text) => text.clone().into(),
        other => other.python_str().into(),
    }
}

/// Replace, for the row `source`, every junction row of each link set.
pub(crate) async fn replace_links<C: ConnectionTrait>(
    connection: &C,
    source: &AdminValue,
    links: &[AdminLinks],
) -> Result<(), AppError> {
    for link in links {
        let source_column = Alias::new(link.source_column.as_str());
        let delete = Query::delete()
            .from_table(Alias::new(link.junction.as_str()))
            .and_where(Expr::col(source_column.clone()).eq(link_value(source)))
            .to_owned();
        connection.execute(&delete).await?;
        if link.targets.is_empty() {
            continue;
        }
        let mut insert = Query::insert();
        insert
            .into_table(Alias::new(link.junction.as_str()))
            .columns([source_column, Alias::new(link.target_column.as_str())]);
        for target in &link.targets {
            insert
                .values([link_value(source).into(), link_value(target).into()])
                .map_err(|error| misuse(&error.to_string()))?;
        }
        connection.execute(&insert).await?;
    }
    Ok(())
}
