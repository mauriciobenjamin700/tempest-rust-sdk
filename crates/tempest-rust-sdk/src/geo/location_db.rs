//! Where a row is in Brazil, in the database: `BRLocationMixin` and
//! `br_location_distribution` of `tempest_fastapi_sdk.geo.location`.

use sea_orm::sea_query::{Asterisk, Expr, Func};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DbErr, EntityTrait, ModelTrait,
    QueryFilter, QuerySelect, Value,
};

use super::location::{
    BrCityCountSchema, BrLocationDistributionSchema, BrStateCountSchema, ResolveMunicipalityError,
    resolve_br_municipality,
};
use super::municipalities::{Municipality, municipality_by_ibge_code};

/// A table with a Brazilian city and state: Python's `BRLocationMixin`.
///
/// `#[model(..., br_location)]` adds the three nullable columns (`city`,
/// `state` and `city_ibge_code`, the last two indexed) and implements this
/// trait, so it is never written by hand:
///
/// ```
/// use sea_orm::entity::prelude::*;
/// use sea_orm::ActiveValue;
/// use tempest_rust_sdk::geo::BrLocationMixin;
///
/// mod customers {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "CustomerModel", br_location)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "customers")]
///     pub struct Model {
///         pub name: String,
///     }
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// fn main() {
///     let mut row = <customers::ActiveModel as Default>::default();
///     let city = customers::Entity::set_br_location(&mut row, "sao paulo", "sp", None).unwrap();
///     assert_eq!(city.ibge_code, 3550308);
///     assert_eq!(row.city, ActiveValue::Set(Some("São Paulo".to_owned())));
///     assert_eq!(row.state, ActiveValue::Set(Some("SP".to_owned())));
///     assert!(customers::Entity::set_br_location(&mut row, "Atlantis", "SP", None).is_err());
/// }
/// ```
///
/// Write through [`set_br_location`](Self::set_br_location), which stores
/// the official spelling and the IBGE code; a row with a state and no code
/// counts in the states of [`br_location_distribution`] but not in its
/// cities.
pub trait BrLocationMixin: EntityTrait {
    /// The `city` column: the official IBGE name.
    fn city_column() -> Self::Column;

    /// The `state` column: the two-letter acronym.
    fn state_column() -> Self::Column;

    /// The `city_ibge_code` column: the seven-digit IBGE code.
    fn city_ibge_code_column() -> Self::Column;

    /// Set the city and state of `row`, checked against the IBGE
    /// municipalities: Python's `set_br_location`. See
    /// [`resolve_br_municipality`] for the matching and `typo_cutoff`.
    ///
    /// # Errors
    ///
    /// As [`resolve_br_municipality`]; `row` is left unchanged.
    fn set_br_location(
        row: &mut Self::ActiveModel,
        city: &str,
        state: &str,
        typo_cutoff: Option<f64>,
    ) -> Result<&'static Municipality, ResolveMunicipalityError> {
        let municipality: &'static Municipality =
            resolve_br_municipality(city, state, typo_cutoff)?;
        row.set(
            Self::city_column(),
            Value::from(Some(municipality.name.clone())),
        );
        row.set(
            Self::state_column(),
            Value::from(Some(municipality.uf.value().to_owned())),
        );
        row.set(
            Self::city_ibge_code_column(),
            Value::from(i32::try_from(municipality.ibge_code).ok()),
        );
        Ok(municipality)
    }

    /// Forget the city and state of `row`: Python's `clear_br_location`.
    fn clear_br_location(row: &mut Self::ActiveModel) {
        row.set(Self::city_column(), Value::from(None::<String>));
        row.set(Self::state_column(), Value::from(None::<String>));
        row.set(Self::city_ibge_code_column(), Value::from(None::<i32>));
    }

    /// The stored city's municipality record, `None` when no IBGE code is
    /// stored or the code is unknown: Python's `br_municipality`.
    fn br_municipality(model: &Self::Model) -> Option<&'static Municipality> {
        match model.get(Self::city_ibge_code_column()) {
            Value::Int(Some(code)) => municipality_by_ibge_code(u32::try_from(code).ok()?),
            Value::BigInt(Some(code)) => municipality_by_ibge_code(u32::try_from(code).ok()?),
            _ => None,
        }
    }
}

/// The options of [`br_location_distribution`]: Python's keyword
/// arguments.
#[derive(Debug, Clone, Default)]
pub struct BrLocationDistributionOptions {
    /// An extra condition every count is filtered by
    /// (`users::Column::IsActive.eq(true)`).
    pub where_: Option<Condition>,
    /// Keep only the largest cities; `None` keeps all.
    pub city_limit: Option<usize>,
}

/// `query` filtered by `condition`, when there is one.
fn filtered<Q: QueryFilter>(query: Q, condition: Option<&Condition>) -> Q {
    match condition {
        Some(condition) => query.filter(condition.clone()),
        None => query,
    }
}

/// Count `E`'s rows per state and per city: Python's
/// `br_location_distribution`.
///
/// Three aggregate queries (the total, a `GROUP BY state` and a
/// `GROUP BY city_ibge_code`), so the cost does not grow with the rows
/// loaded. A code the shipped municipalities do not know (a row written by
/// hand) is left out of `cities`. States sort by count, then acronym;
/// cities by count, then name.
///
/// # Errors
///
/// The [`DbErr`] of any of the three queries.
pub async fn br_location_distribution<E, C>(
    db: &C,
    options: BrLocationDistributionOptions,
) -> Result<BrLocationDistributionSchema, DbErr>
where
    E: BrLocationMixin,
    C: ConnectionTrait,
{
    let condition: Option<&Condition> = options.where_.as_ref();
    let total: i64 = filtered(
        E::find()
            .select_only()
            .column_as(Expr::from(Func::count(Expr::col(Asterisk))), "total"),
        condition,
    )
    .into_tuple::<i64>()
    .one(db)
    .await?
    .unwrap_or_default();
    let state: E::Column = E::state_column();
    let mut states: Vec<BrStateCountSchema> = filtered(
        E::find()
            .select_only()
            .column_as(state, "state")
            .column_as(Expr::from(Func::count(Expr::col(Asterisk))), "total")
            .filter(state.is_not_null())
            .group_by(state),
        condition,
    )
    .into_tuple::<(String, i64)>()
    .all(db)
    .await?
    .into_iter()
    .map(|(state, count)| BrStateCountSchema { state, count })
    .collect();
    states.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.state.cmp(&right.state))
    });
    let code: E::Column = E::city_ibge_code_column();
    let mut cities: Vec<BrCityCountSchema> = filtered(
        E::find()
            .select_only()
            .column_as(code, "code")
            .column_as(Expr::from(Func::count(Expr::col(Asterisk))), "total")
            .filter(code.is_not_null())
            .group_by(code),
        condition,
    )
    .into_tuple::<(i64, i64)>()
    .all(db)
    .await?
    .into_iter()
    .filter_map(|(code, count)| {
        let municipality: &Municipality = municipality_by_ibge_code(u32::try_from(code).ok()?)?;
        Some(BrCityCountSchema {
            city_ibge_code: municipality.ibge_code,
            city: municipality.name.clone(),
            state: municipality.uf.value().to_owned(),
            latitude: municipality.coordinate.latitude,
            longitude: municipality.coordinate.longitude,
            count,
        })
    })
    .collect();
    cities.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.city.cmp(&right.city))
    });
    if let Some(limit) = options.city_limit {
        cities.truncate(limit);
    }
    let located: i64 = states.iter().map(|entry| entry.count).sum();
    Ok(BrLocationDistributionSchema {
        total,
        located,
        unlocated: total - located,
        states,
        cities,
    })
}
