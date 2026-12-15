//! Admin page: how the rows of a model spread across Brazil. Python's
//! `tempest_fastapi_sdk.admin.location_map`.
//!
//! A [`BrLocationMap`] in [`AdminSiteOptions::location_maps`](super::AdminSiteOptions)
//! becomes a page under "Maps" in the sidebar: a map of Brazil with each
//! state shaded by its row count and a bubble per city, a legend, the state
//! and city tables, and how many rows have no location. The counts come
//! from [`br_location_distribution`] over a table with
//! [`BrLocationMixin`]; the map is drawn offline by [`render_br_map_svg`].

use std::fmt;
use std::sync::Arc;

use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, Condition, DatabaseConnection, DbErr, IntoActiveModel,
};
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use super::config::{AdminModel, AdminModelOptions};
use crate::core::BoxFuture;
use crate::db::TempestModel;
use crate::geo::{
    BR_MAP_LEVELS, BrLocationDistributionOptions, BrLocationDistributionSchema, BrLocationMixin,
    BrMapError, BrMapLegendEntry, BrMapPoint, Coordinate, RenderBrMapSvgOptions,
    br_location_distribution, br_map_legend, render_br_map_svg,
};
use crate::python::repr_str;

/// Default of [`BrLocationMapOptions::city_limit`].
pub const BR_LOCATION_MAP_CITY_LIMIT: usize = 50;

/// Builds the extra filter of every count, per request: Python's `where`
/// callable.
pub type BrLocationWhere = Arc<dyn Fn() -> Condition + Send + Sync>;

/// Counts a map's rows: [`br_location_distribution`] over the map's table,
/// with the filter and the city cap.
pub type BrLocationCounter = Arc<
    dyn Fn(
            DatabaseConnection,
            BrLocationDistributionOptions,
        ) -> BoxFuture<'static, Result<BrLocationDistributionSchema, DbErr>>
        + Send
        + Sync,
>;

/// A map option refused at construction: Python's `ValueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrLocationMapError(pub String);

impl fmt::Display for BrLocationMapError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for BrLocationMapError {}

/// The options of [`BrLocationMap::new`]: Python's keyword arguments.
#[derive(Clone)]
pub struct BrLocationMapOptions {
    /// Builds an extra filter for every count
    /// (`|| users::Column::IsActive.eq(true).into_condition()`); a closure,
    /// so the condition is built per request.
    pub where_: Option<BrLocationWhere>,
    /// How many cities the bubbles and the table show, largest first; at
    /// least 1.
    pub city_limit: usize,
    /// Word after each number in the tooltips and the tables
    /// (`"usuários"`).
    pub value_label: String,
}

impl Default for BrLocationMapOptions {
    fn default() -> Self {
        Self {
            where_: None,
            city_limit: BR_LOCATION_MAP_CITY_LIMIT,
            value_label: "users".to_owned(),
        }
    }
}

impl fmt::Debug for BrLocationMapOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrLocationMapOptions")
            .field("where_", &self.where_.is_some())
            .field("city_limit", &self.city_limit)
            .field("value_label", &self.value_label)
            .finish()
    }
}

/// The URL slug of a map title, accents dropped: Python's
/// `_location_slug`. Lowercase ASCII words joined by `-`.
fn location_slug(title: &str) -> String {
    let ascii: String = title
        .nfkd()
        .filter(char::is_ascii)
        .collect::<String>()
        .to_ascii_lowercase();
    ascii
        .split(|character: char| !(character.is_ascii_lowercase() || character.is_ascii_digit()))
        .filter(|word| !word.is_empty())
        .collect::<Vec<&str>>()
        .join("-")
}

/// A map page of where a table's rows are in Brazil: Python's
/// `BRLocationMap`.
///
/// The page needs `View` on the table under the `access_policy` (it shows
/// the table's data, aggregated), asked of the table's registered
/// [`AdminModel`] or, when the table is not registered, of a throwaway
/// `AdminModel` over it.
///
/// ```
/// use tempest_rust_sdk::admin::{BrLocationMap, BrLocationMapOptions};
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
///     let map = BrLocationMap::new::<customers::Entity>(
///         "Usuários por estado",
///         BrLocationMapOptions::default(),
///     )
///     .expect("valid map");
///     assert_eq!(map.slug, "usuarios-por-estado");
/// }
/// ```
#[derive(Clone)]
pub struct BrLocationMap {
    /// The page heading and the sidebar label.
    pub title: String,
    /// Builds the extra filter of every count.
    pub where_: Option<BrLocationWhere>,
    /// How many cities the bubbles and the table show.
    pub city_limit: usize,
    /// Word after each number in the tooltips and the tables.
    pub value_label: String,
    /// The URL segment, derived from `title`.
    pub slug: String,
    admin: AdminModel,
    counter: BrLocationCounter,
}

impl fmt::Debug for BrLocationMap {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BrLocationMap")
            .field("title", &self.title)
            .field("slug", &self.slug)
            .field("table", &self.admin.get_slug())
            .field("city_limit", &self.city_limit)
            .field("value_label", &self.value_label)
            .finish_non_exhaustive()
    }
}

impl BrLocationMap {
    /// A map titled `title` of the rows of `E`.
    ///
    /// Python's `TypeError` for a model without the mixin's columns is the
    /// [`BrLocationMixin`] bound here.
    ///
    /// # Errors
    ///
    /// [`BrLocationMapError`] when `title` has no letter or digit to build
    /// a slug, or `city_limit` is 0.
    pub fn new<E>(
        title: impl Into<String>,
        options: BrLocationMapOptions,
    ) -> Result<Self, BrLocationMapError>
    where
        E: BrLocationMixin + TempestModel + 'static,
        E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
        E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    {
        let title: String = title.into();
        let slug: String = location_slug(&title);
        if slug.is_empty() {
            return Err(BrLocationMapError(format!(
                "BRLocationMap title {} has no letter or digit",
                repr_str(&title)
            )));
        }
        if options.city_limit < 1 {
            return Err(BrLocationMapError(
                "BRLocationMap city_limit must be at least 1".to_owned(),
            ));
        }
        let admin: AdminModel = AdminModel::new::<E>(AdminModelOptions::default())
            .map_err(|error| BrLocationMapError(error.to_string()))?;
        let counter: BrLocationCounter = Arc::new(
            |db: DatabaseConnection, options: BrLocationDistributionOptions| {
                Box::pin(async move { br_location_distribution::<E, _>(&db, options).await })
            },
        );
        Ok(Self {
            title,
            where_: options.where_,
            city_limit: options.city_limit,
            value_label: options.value_label,
            slug,
            admin,
            counter,
        })
    }

    /// The throwaway admin over the map's table, asked `View` when the
    /// table is not registered on the site.
    #[must_use]
    pub fn admin(&self) -> &AdminModel {
        &self.admin
    }

    /// Count the table's rows per state and city, cities capped at
    /// [`city_limit`](Self::city_limit): Python's `collect`.
    ///
    /// # Errors
    ///
    /// The [`DbErr`] of a count.
    pub async fn collect(
        &self,
        db: &DatabaseConnection,
    ) -> Result<BrLocationDistributionSchema, DbErr> {
        (self.counter)(
            db.clone(),
            BrLocationDistributionOptions {
                where_: self.where_.as_ref().map(|build| build()),
                city_limit: Some(self.city_limit),
            },
        )
        .await
    }

    /// What the page template renders from the counts: Python's
    /// `page_context`. `svg` (the map markup, escaped inside), `legend`
    /// (`level`, `low` and `high` per shade), `distribution` and
    /// `value_label`.
    ///
    /// # Errors
    ///
    /// [`BrMapError`] when a stored state is not a Brazilian state.
    pub fn page_context(
        &self,
        distribution: &BrLocationDistributionSchema,
    ) -> Result<Map<String, Value>, BrMapError> {
        let counts = distribution.state_counts();
        let points: Vec<BrMapPoint> = distribution
            .cities
            .iter()
            .map(|city| BrMapPoint {
                label: format!("{} ({})", city.city, city.state),
                coordinate: Coordinate::new(city.latitude, city.longitude),
                value: city.count,
            })
            .collect();
        let svg: String = render_br_map_svg(
            counts.iter().map(|(state, count)| (state.as_str(), *count)),
            &points,
            &RenderBrMapSvgOptions {
                title: self.title.clone(),
                value_label: self.value_label.clone(),
                ..RenderBrMapSvgOptions::default()
            },
        )?;
        let legend: Vec<Value> = br_map_legend(
            counts.iter().map(|(state, count)| (state.as_str(), *count)),
            BR_MAP_LEVELS,
        )?
        .iter()
        .map(|entry: &BrMapLegendEntry| {
            json!({"level": entry.level, "low": entry.low, "high": entry.high})
        })
        .collect();
        let mut context: Map<String, Value> = Map::new();
        context.insert("svg".to_owned(), Value::from(svg));
        context.insert("legend".to_owned(), Value::from(legend));
        context.insert(
            "distribution".to_owned(),
            serde_json::to_value(distribution).unwrap_or_default(),
        );
        context.insert(
            "value_label".to_owned(),
            Value::from(self.value_label.clone()),
        );
        Ok(context)
    }
}
