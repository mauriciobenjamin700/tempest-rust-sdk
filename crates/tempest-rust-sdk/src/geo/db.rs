//! Database integration for geolocation: `GeoPointMixin`,
//! `haversine_distance_sql`, `GeoRepositoryMixin` and
//! `PostGisRepositoryMixin` — the port of `tempest_fastapi_sdk.geo.db`.

use std::fmt;

use sea_orm::sea_query::{
    Alias, CaseStatement, Condition, Expr, ExprTrait, Func, Index, IndexCreateStatement, SimpleExpr,
};
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, DatabaseTransaction, DbErr,
    EntityTrait, FromQueryResult, IdenStatic, IntoActiveModel, ModelTrait, Order, PaginatorTrait,
    QueryFilter, QueryOrder, QueryResult, QuerySelect, Select, TransactionTrait,
};
use serde::{Deserialize, Serialize};

use super::distance::{EARTH_RADIUS_KM, haversine_km};
use super::geometry::{GeometryError, bounding_box};
use super::schemas::{BoundingBox, Coordinate};
use crate::core::BoxFuture;
use crate::db::filters::Filters;
use crate::db::model::TempestModel;
use crate::db::q::Where;
use crate::db::repository::{BaseRepository, ListOptions, column_named};
use crate::exceptions::AppError;
use crate::python;
use crate::schemas::BasePaginationSchema;

/// Degrees-to-radians constant matching Python's `math.pi / 180.0`.
const DEGREES_TO_RADIANS: f64 = std::f64::consts::PI / 180.0;

/// Extract an `f64` from a numeric `SeaORM` `Value`, or `None` when `NULL`
/// or non-numeric.
fn read_float(value: &sea_orm::Value) -> Option<f64> {
    match value {
        sea_orm::Value::Double(Some(number)) => Some(*number),
        sea_orm::Value::Float(Some(number)) => Some(f64::from(*number)),
        sea_orm::Value::Int(Some(number)) => Some(f64::from(*number)),
        sea_orm::Value::SmallInt(Some(number)) => Some(f64::from(*number)),
        sea_orm::Value::TinyInt(Some(number)) => Some(f64::from(*number)),
        sea_orm::Value::BigInt(Some(number)) => i32::try_from(*number).ok().map(f64::from),
        _ => None,
    }
}

/// Resolve a mapped coordinate column of `E`, returning Python's exact
/// `ValueError` message when missing.
fn resolve_coordinate_column<E: TempestModel>(name: &str) -> Result<E::Column, GeoDbError> {
    column_named::<E>(name).ok_or_else(|| {
        GeoDbError::InvalidArgument(format!(
            "{} has no column {}",
            python::repr_str(E::MODEL_NAME),
            python::repr_str(name)
        ))
    })
}

/// Failure of a spatial repository query: Python's `ValueError` or a
/// repository [`AppError`] (page-size ceiling, filter validation, or
/// database error).
#[derive(Debug)]
pub enum GeoDbError {
    /// A bad argument (`radius_km < 0`, `page < 1`, `page_size < 1`, or an
    /// unmapped coordinate column): Python's `ValueError`, with the same
    /// message.
    InvalidArgument(String),
    /// A repository error (`PageSizeTooLargeException`,
    /// `UnknownFilterKeyException`, `InvalidFilterValueException`, or a
    /// database failure).
    Repository(AppError),
}

impl fmt::Display for GeoDbError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(message) => formatter.write_str(message),
            Self::Repository(error) => fmt::Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for GeoDbError {}

impl From<GeometryError> for GeoDbError {
    fn from(error: GeometryError) -> Self {
        Self::InvalidArgument(error.0)
    }
}

impl From<AppError> for GeoDbError {
    fn from(error: AppError) -> Self {
        Self::Repository(error)
    }
}

impl From<DbErr> for GeoDbError {
    fn from(error: DbErr) -> Self {
        Self::Repository(AppError::from(error))
    }
}

impl From<GeoDbError> for AppError {
    fn from(error: GeoDbError) -> Self {
        match error {
            GeoDbError::InvalidArgument(message) => {
                tracing::error!(error = %message, "invalid geo repository argument");
                Self::default()
            }
            GeoDbError::Repository(app_error) => app_error,
        }
    }
}

/// One row of [`GeoRepositoryMixin::paginate_nearby`], paired with its
/// database-computed distance: Python's `NearbyMatch`.
///
/// The distance is the value the database computed and sorted by, not a
/// second computation in Rust that could disagree at the radius boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NearbyMatch<T> {
    /// The model instance.
    pub row: T,
    /// Great-circle distance from the search centre, in kilometres.
    pub distance_km: f64,
}

/// Internal `FromQueryResult` adapter that reads a model alongside the
/// `distance_km` alias computed in SQL.
struct NearbyRow<M> {
    row: M,
    distance_km: f64,
}

impl<M: FromQueryResult> FromQueryResult for NearbyRow<M> {
    fn from_query_result(res: &QueryResult, pre: &str) -> Result<Self, DbErr> {
        let row: M = M::from_query_result(res, pre)?;
        let distance_km: f64 = res.try_get(pre, "distance_km")?;
        Ok(Self { row, distance_km })
    }
}

/// A table with a WGS84 geographic point: Python's `GeoPointMixin`.
///
/// `#[model(..., geo_point)]` adds the non-nullable `latitude` and
/// `longitude` (`f64`) columns, implements this trait on `Entity`, and adds
/// `Model::coordinate`:
///
/// ```
/// use sea_orm::entity::prelude::*;
/// use tempest_rust_sdk::geo::{Coordinate, GeoPointMixin};
///
/// mod stores {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "StoreModel", geo_point)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "stores")]
///     pub struct Model {
///         pub name: String,
///     }
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// fn main() {
///     let store = stores::Model {
///         id: Uuid::nil(),
///         is_active: true,
///         created_at: chrono::DateTime::UNIX_EPOCH,
///         updated_at: chrono::DateTime::UNIX_EPOCH,
///         latitude: -23.5505,
///         longitude: -46.6333,
///         name: "Centro".to_owned(),
///     };
///     assert_eq!(store.coordinate(), Coordinate::new(-23.5505, -46.6333));
///     assert_eq!(stores::Entity::coordinate(&store), store.coordinate());
/// }
/// ```
///
/// Create the composite `(latitude, longitude)` index with
/// [`geo_point_index`] so bounding-box pre-filters stay indexed.
pub trait GeoPointMixin: EntityTrait {
    /// The `latitude` column: latitude in decimal degrees (WGS84).
    fn latitude_column() -> Self::Column;

    /// The `longitude` column: longitude in decimal degrees (WGS84).
    fn longitude_column() -> Self::Column;

    /// Return this row's point as a [`Coordinate`]: Python's `coordinate()`.
    fn coordinate(model: &Self::Model) -> Coordinate {
        let latitude: f64 = read_float(&model.get(Self::latitude_column())).unwrap_or_default();
        let longitude: f64 = read_float(&model.get(Self::longitude_column())).unwrap_or_default();
        Coordinate::new(latitude, longitude)
    }
}

/// The composite `(latitude, longitude)` index of [`GeoPointMixin`], named
/// `ix_<table>_lat_lon` as Python's `GeoPointMixin.__table_args__` names it.
#[must_use]
pub fn geo_point_index<E: GeoPointMixin>() -> IndexCreateStatement {
    let table: &str = E::default().table_name();
    let mut index: IndexCreateStatement = Index::create();
    index
        .name(format!("ix_{table}_lat_lon"))
        .table(E::default())
        .col(E::latitude_column())
        .col(E::longitude_column());
    index
}

/// Build the Haversine great-circle distance as a SQL expression: Python's
/// `haversine_distance_sql`.
///
/// Uses only `sin`, `cos`, `asin` and `sqrt` plus arithmetic — no `PostGIS`,
/// no `radians()` (degrees are converted by multiplying with a bound
/// constant). Plain `PostgreSQL` has all four; `SQLite` has them only when
/// built with `SQLITE_ENABLE_MATH_FUNCTIONS` (3.35+). The `SQLite` that
/// `sqlx-sqlite` bundles is not: set
/// `LIBSQLITE3_FLAGS = "-DSQLITE_ENABLE_MATH_FUNCTIONS"` under `[env]` in
/// the application's `.cargo/config.toml`, or the query fails with
/// `no such function: sqrt`.
///
/// The haversine term is clamped to `[0, 1]` with a `CASE` expression before
/// `sqrt` / `asin` so floating-point error on antipodal pairs cannot push
/// the argument past `1.0` (which would return `NULL` on `SQLite` or an
/// out-of-range error on `PostgreSQL`). Returns the distance in kilometres,
/// with the same formula and [`EARTH_RADIUS_KM`] as [`haversine_km`].
#[must_use]
pub fn haversine_distance_sql(
    latitude: impl Into<SimpleExpr>,
    longitude: impl Into<SimpleExpr>,
    center: &Coordinate,
) -> SimpleExpr {
    let latitude: SimpleExpr = latitude.into();
    let longitude: SimpleExpr = longitude.into();
    let half: f64 = DEGREES_TO_RADIANS / 2.0;
    let sin_half_lat: SimpleExpr = Func::cust("sin")
        .arg(latitude.clone().sub(center.latitude).mul(half))
        .into();
    let sin_half_lon: SimpleExpr = Func::cust("sin")
        .arg(longitude.sub(center.longitude).mul(half))
        .into();
    let cos_row_lat: SimpleExpr = Func::cust("cos")
        .arg(latitude.mul(DEGREES_TO_RADIANS))
        .into();
    let cos_center_lat: f64 = center.latitude.to_radians().cos();
    let term: SimpleExpr = sin_half_lat.clone().mul(sin_half_lat).add(
        cos_row_lat
            .mul(cos_center_lat)
            .mul(sin_half_lon.clone())
            .mul(sin_half_lon),
    );
    let clamped: SimpleExpr = CaseStatement::new()
        .case(term.clone().gt(1.0_f64), 1.0_f64)
        .case(term.clone().lt(0.0_f64), 0.0_f64)
        .finally(term)
        .into();
    let sqrt_clamped: SimpleExpr = Func::cust("sqrt").arg(clamped).into();
    let asin_sqrt: SimpleExpr = Func::cust("asin").arg(sqrt_clamped).into();
    asin_sqrt.mul(2.0 * EARTH_RADIUS_KM)
}

/// Options of [`GeoRepositoryMixin::nearby`]: Python's keyword arguments.
#[derive(Debug, Clone)]
pub struct NearbyOptions {
    /// Additional repository filters `AND`ed with the bounding box.
    pub extra_filters: Filters,
    /// Optional cap on the number of rows returned.
    pub limit: Option<usize>,
    /// Name of the latitude column (default `"latitude"`).
    pub latitude_field: String,
    /// Name of the longitude column (default `"longitude"`).
    pub longitude_field: String,
}

impl Default for NearbyOptions {
    fn default() -> Self {
        Self {
            extra_filters: Filters::new(),
            limit: None,
            latitude_field: "latitude".to_owned(),
            longitude_field: "longitude".to_owned(),
        }
    }
}

/// Options of [`GeoRepositoryMixin::paginate_nearby`]: Python's keyword
/// arguments.
#[derive(Clone)]
pub struct PaginateNearbyOptions<E: EntityTrait> {
    /// The 1-indexed page number (default `1`).
    pub page: i64,
    /// Rows per page (default `20`), subject to the repository's
    /// `max_page_size`.
    pub page_size: i64,
    /// Additional repository filters `AND`ed with the radius.
    pub extra_filters: Filters,
    /// A pre-built `Select<E>`; `None` starts from `E::find()`.
    pub query: Option<Select<E>>,
    /// An extra [`Where`] condition tree `AND`ed with the rest.
    pub where_: Option<Where>,
    /// Name of the latitude column (default `"latitude"`).
    pub latitude_field: String,
    /// Name of the longitude column (default `"longitude"`).
    pub longitude_field: String,
}

impl<E: EntityTrait> fmt::Debug for PaginateNearbyOptions<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PaginateNearbyOptions")
            .field("page", &self.page)
            .field("page_size", &self.page_size)
            .field("extra_filters", &self.extra_filters)
            .field("has_query", &self.query.is_some())
            .field("where_", &self.where_)
            .field("latitude_field", &self.latitude_field)
            .field("longitude_field", &self.longitude_field)
            .finish()
    }
}

impl<E: EntityTrait> Default for PaginateNearbyOptions<E> {
    fn default() -> Self {
        Self {
            page: 1,
            page_size: 20,
            extra_filters: Filters::new(),
            query: None,
            where_: None,
            latitude_field: "latitude".to_owned(),
            longitude_field: "longitude".to_owned(),
        }
    }
}

/// Options of [`PostGisRepositoryMixin::nearby`]: Python's keyword
/// arguments.
#[derive(Debug, Clone)]
pub struct PostGisNearbyOptions {
    /// Optional cap on the number of rows returned.
    pub limit: Option<u64>,
    /// Name of the latitude column (default `"latitude"`).
    pub latitude_field: String,
    /// Name of the longitude column (default `"longitude"`).
    pub longitude_field: String,
}

impl Default for PostGisNearbyOptions {
    fn default() -> Self {
        Self {
            limit: None,
            latitude_field: "latitude".to_owned(),
            longitude_field: "longitude".to_owned(),
        }
    }
}

/// Database-agnostic radius search on [`BaseRepository`]: Python's
/// `GeoRepositoryMixin`.
///
/// [`nearby`](Self::nearby) runs a cheap bounding-box pre-filter in SQL and
/// refines + sorts by exact Haversine distance in Rust;
/// [`paginate_nearby`](Self::paginate_nearby) pushes distance, radius
/// filtering, sorting, counting and paging entirely into SQL via
/// [`haversine_distance_sql`] on `PostgreSQL` and `SQLite` alike.
pub trait GeoRepositoryMixin<E: TempestModel> {
    /// Return rows within `radius_km` of `center`, nearest first.
    ///
    /// Empty is success (`Vec::new()`). Ties keep the database row order
    /// (stable sort). The bounding box is clamped at the antimeridian, so a
    /// circle crossing longitude ±180 misses the far side.
    ///
    /// # Errors
    ///
    /// - [`GeoDbError::InvalidArgument`] when `radius_km` is negative.
    /// - [`GeoDbError::Repository`] when a coordinate field or filter key is
    ///   unknown or has an invalid value, or on a database failure.
    fn nearby<'a>(
        &'a self,
        center: &Coordinate,
        radius_km: f64,
        options: NearbyOptions,
    ) -> BoxFuture<'a, Result<Vec<E::Model>, GeoDbError>>;

    /// Return one page of rows within `radius_km`, nearest first, in SQL.
    ///
    /// Ties on distance break on `id` ascending so pages stay stable. Rows
    /// whose latitude or longitude is `NULL` never match. The bounding box
    /// is clamped at the antimeridian, as in [`nearby`](Self::nearby).
    ///
    /// # Errors
    ///
    /// - [`GeoDbError::InvalidArgument`] when `page < 1`, `page_size < 1`,
    ///   `radius_km < 0`, or either coordinate field is not a mapped column
    ///   of `E`.
    /// - [`GeoDbError::Repository`] with
    ///   [`PageSizeTooLargeException`](crate::PageSizeTooLargeException) when
    ///   `page_size` exceeds the repository's `max_page_size`, on invalid
    ///   filters/`where_`, or on a database failure.
    fn paginate_nearby<'a>(
        &'a self,
        center: &Coordinate,
        radius_km: f64,
        options: PaginateNearbyOptions<E>,
    ) -> BoxFuture<'a, Result<BasePaginationSchema<NearbyMatch<E::Model>>, GeoDbError>>;
}

impl<E, C> GeoRepositoryMixin<E> for BaseRepository<'_, E, C>
where
    E: TempestModel + Send + Sync,
    E::Model: IntoActiveModel<E::ActiveModel> + FromQueryResult + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction> + Sync,
{
    fn nearby<'a>(
        &'a self,
        center: &Coordinate,
        radius_km: f64,
        options: NearbyOptions,
    ) -> BoxFuture<'a, Result<Vec<E::Model>, GeoDbError>> {
        let center: Coordinate = *center;
        Box::pin(async move {
            let bbox: BoundingBox = bounding_box(&center, radius_km)?;
            let mut filters: Filters = Filters::new();
            filters.insert(
                format!("{}__gte", options.latitude_field),
                serde_json::Value::from(bbox.min_latitude),
            );
            filters.insert(
                format!("{}__lte", options.latitude_field),
                serde_json::Value::from(bbox.max_latitude),
            );
            filters.insert(
                format!("{}__gte", options.longitude_field),
                serde_json::Value::from(bbox.min_longitude),
            );
            filters.insert(
                format!("{}__lte", options.longitude_field),
                serde_json::Value::from(bbox.max_longitude),
            );
            for (key, value) in options.extra_filters {
                filters.insert(key, value);
            }
            let rows: Vec<E::Model> = self.list(&filters, ListOptions::default()).await?;
            let lat_col: E::Column = resolve_coordinate_column::<E>(&options.latitude_field)?;
            let lon_col: E::Column = resolve_coordinate_column::<E>(&options.longitude_field)?;
            let mut scored: Vec<(E::Model, f64)> = Vec::new();
            for row in rows {
                let (Some(latitude), Some(longitude)) =
                    (read_float(&row.get(lat_col)), read_float(&row.get(lon_col)))
                else {
                    continue;
                };
                let distance: f64 = haversine_km(&center, &Coordinate::new(latitude, longitude));
                if distance <= radius_km {
                    scored.push((row, distance));
                }
            }
            scored.sort_by(|left, right| left.1.total_cmp(&right.1));
            let mut result: Vec<E::Model> = scored.into_iter().map(|(row, _)| row).collect();
            if let Some(limit) = options.limit {
                result.truncate(limit);
            }
            Ok(result)
        })
    }

    fn paginate_nearby<'a>(
        &'a self,
        center: &Coordinate,
        radius_km: f64,
        options: PaginateNearbyOptions<E>,
    ) -> BoxFuture<'a, Result<BasePaginationSchema<NearbyMatch<E::Model>>, GeoDbError>> {
        let center: Coordinate = *center;
        Box::pin(async move {
            if options.page < 1 || options.page_size < 1 {
                return Err(GeoDbError::InvalidArgument(
                    "page and page_size must be at least 1".to_owned(),
                ));
            }
            self.check_page_size(options.page_size)?;
            let lat_col: E::Column = resolve_coordinate_column::<E>(&options.latitude_field)?;
            let lon_col: E::Column = resolve_coordinate_column::<E>(&options.longitude_field)?;
            let bbox: BoundingBox = bounding_box(&center, radius_km)?;

            let lat_expr: SimpleExpr = Expr::col((E::default(), lat_col));
            let lon_expr: SimpleExpr = Expr::col((E::default(), lon_col));
            let distance: SimpleExpr =
                haversine_distance_sql(lat_expr.clone(), lon_expr.clone(), &center);

            let mut condition: Condition = Condition::all()
                .add(lat_expr.clone().is_not_null())
                .add(lon_expr.clone().is_not_null())
                .add(lat_expr.between(bbox.min_latitude, bbox.max_latitude))
                .add(lon_expr.between(bbox.min_longitude, bbox.max_longitude));
            condition =
                condition.add(self.condition(&options.extra_filters, options.where_.as_ref())?);
            condition = condition.add(distance.clone().lte(radius_km));

            let base: Select<E> = options.query.unwrap_or_else(E::find).filter(condition);
            let total: u64 = base.clone().count(self.connection()).await?;

            let offset: u64 = u64::try_from((options.page - 1).saturating_mul(options.page_size))
                .unwrap_or(u64::MAX);
            let limit: u64 = u64::try_from(options.page_size).unwrap_or(u64::MAX);
            let rows: Vec<NearbyRow<E::Model>> = base
                .column_as(distance, "distance_km")
                .order_by(Expr::col(Alias::new("distance_km")), Order::Asc)
                .order_by(E::id_column(), Order::Asc)
                .offset(offset)
                .limit(limit)
                .into_model::<NearbyRow<E::Model>>()
                .all(self.connection())
                .await?;

            let items: Vec<NearbyMatch<E::Model>> = rows
                .into_iter()
                .map(|entry| NearbyMatch {
                    row: entry.row,
                    distance_km: entry.distance_km,
                })
                .collect();
            let total_i64: i64 = i64::try_from(total).unwrap_or(i64::MAX);
            let pages: i64 = total_i64.saturating_add(options.page_size - 1) / options.page_size;
            Ok(BasePaginationSchema {
                items,
                total: total_i64,
                page: options.page,
                page_size: options.page_size,
                pages,
            })
        })
    }
}

/// Build the `PostGIS` `ST_DWithin` / `ST_Distance` query for
/// [`PostGisRepositoryMixin::nearby`].
fn build_postgis_nearby_query<E, C>(
    repo: &BaseRepository<'_, E, C>,
    center: &Coordinate,
    radius_km: f64,
    options: &PostGisNearbyOptions,
) -> Result<Select<E>, GeoDbError>
where
    E: TempestModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction>,
{
    let lat_col: E::Column = resolve_coordinate_column::<E>(&options.latitude_field)?;
    let lon_col: E::Column = resolve_coordinate_column::<E>(&options.longitude_field)?;
    let point: String = format!(
        "ST_SetSRID(ST_MakePoint(\"{}\", \"{}\"), 4326)::geography",
        lon_col.as_str(),
        lat_col.as_str()
    );
    let origin: &str = "ST_SetSRID(ST_MakePoint($1, $2), 4326)::geography";
    let dwithin: SimpleExpr = Expr::cust_with_values(
        format!("ST_DWithin({point}, {origin}, $3)"),
        [
            sea_orm::Value::from(center.longitude),
            sea_orm::Value::from(center.latitude),
            sea_orm::Value::from(radius_km * 1000.0),
        ],
    );
    let distance: SimpleExpr = Expr::cust_with_values(
        format!("ST_Distance({point}, {origin})"),
        [
            sea_orm::Value::from(center.longitude),
            sea_orm::Value::from(center.latitude),
        ],
    );
    let mut query: Select<E> = E::find()
        .filter(repo.scoped(Condition::all().add(dwithin)))
        .order_by(distance, Order::Asc);
    if let Some(limit) = options.limit {
        query = query.limit(limit);
    }
    Ok(query)
}

/// `PostGIS` radius search on [`BaseRepository`]: Python's
/// `PostGISRepositoryMixin`.
///
/// Pushes the radius filter and distance sort into `PostgreSQL` via
/// `ST_DWithin` / `ST_Distance` over `geography` points built from the plain
/// `latitude` / `longitude` columns — requiring the `PostGIS` extension on
/// the database, with no extra Rust dependency.
pub trait PostGisRepositoryMixin<E: TempestModel> {
    /// Return rows within `radius_km` of `center`, nearest first.
    ///
    /// Column names are validated against `E`'s mapped columns before being
    /// placed into the SQL expression; coordinates and radius are always
    /// bound parameters.
    ///
    /// # Errors
    ///
    /// - [`GeoDbError::InvalidArgument`] when either field name is not a
    ///   mapped column of `E`.
    /// - [`GeoDbError::Repository`] on a database failure.
    fn nearby<'a>(
        &'a self,
        center: &Coordinate,
        radius_km: f64,
        options: PostGisNearbyOptions,
    ) -> BoxFuture<'a, Result<Vec<E::Model>, GeoDbError>>;
}

impl<E, C> PostGisRepositoryMixin<E> for BaseRepository<'_, E, C>
where
    E: TempestModel + Send + Sync,
    E::Model: IntoActiveModel<E::ActiveModel> + FromQueryResult + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    C: ConnectionTrait + TransactionTrait<Transaction = DatabaseTransaction> + Sync,
{
    fn nearby<'a>(
        &'a self,
        center: &Coordinate,
        radius_km: f64,
        options: PostGisNearbyOptions,
    ) -> BoxFuture<'a, Result<Vec<E::Model>, GeoDbError>> {
        let center: Coordinate = *center;
        Box::pin(async move {
            let query: Select<E> = build_postgis_nearby_query(self, &center, radius_km, &options)?;
            Ok(query.all(self.connection()).await?)
        })
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::sea_query::PostgresQueryBuilder;
    use sea_orm::{DbBackend, QueryTrait};

    use super::*;

    mod postgis_stores {
        use sea_orm::entity::prelude::*;

        #[crate::db::model(name = "PostGisStore", geo_point)]
        #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
        #[sea_orm(table_name = "postgis_stores")]
        pub struct Model {
            pub name: String,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}
    }

    #[test]
    fn haversine_sql_renders_for_postgresql_without_postgis() {
        let center = Coordinate::new(-23.5505, -46.6333);
        let expr = haversine_distance_sql(
            Expr::col((postgis_stores::Entity, postgis_stores::Column::Latitude)),
            Expr::col((postgis_stores::Entity, postgis_stores::Column::Longitude)),
            &center,
        );
        let query = sea_orm::sea_query::Query::select()
            .expr(expr)
            .from(postgis_stores::Entity)
            .to_owned();
        let sql = query.to_string(PostgresQueryBuilder).to_lowercase();
        for token in ["sin(", "cos(", "asin(", "sqrt(", "case when"] {
            assert!(sql.contains(token), "expected {token} in {sql}");
        }
        assert!(!sql.contains("st_"), "unexpected PostGIS call in {sql}");
        assert!(!sql.contains("radians("), "unexpected radians() in {sql}");
    }

    #[test]
    fn geo_point_index_matches_python_name_and_columns() {
        let sql = geo_point_index::<postgis_stores::Entity>().to_string(PostgresQueryBuilder);
        assert!(
            sql.contains("\"ix_postgis_stores_lat_lon\""),
            "unexpected index SQL: {sql}"
        );
        assert!(
            sql.contains("(\"latitude\", \"longitude\")"),
            "unexpected index columns: {sql}"
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn postgis_query_builds_st_dwithin_and_rejects_bad_columns() {
        let manager = crate::db::AsyncDatabaseManager::new(
            "sqlite::memory:",
            crate::db::DatabaseOptions::default(),
        );
        manager.connect().await.expect("connects");
        let db = manager.connection().expect("connected");
        let repo = BaseRepository::<postgis_stores::Entity>::new(&db);
        let center = Coordinate::new(-23.5505, -46.6333);

        let query = build_postgis_nearby_query(
            &repo,
            &center,
            10.0,
            &PostGisNearbyOptions {
                limit: Some(5),
                ..PostGisNearbyOptions::default()
            },
        )
        .expect("builds");
        let sql = query.build(DbBackend::Postgres).to_string();
        assert!(sql.contains("ST_DWithin("), "{sql}");
        assert!(sql.contains("ST_Distance("), "{sql}");
        assert!(
            sql.contains("ST_SetSRID(ST_MakePoint(\"longitude\", \"latitude\"), 4326)::geography"),
            "{sql}"
        );
        assert!(sql.contains("10000"), "{sql}");
        assert!(sql.contains("LIMIT 5"), "{sql}");

        let bad = build_postgis_nearby_query(
            &repo,
            &center,
            10.0,
            &PostGisNearbyOptions {
                latitude_field: "name; DROP TABLE stores".to_owned(),
                ..PostGisNearbyOptions::default()
            },
        )
        .unwrap_err();
        assert_eq!(
            bad.to_string(),
            "'PostGisStore' has no column 'name; DROP TABLE stores'"
        );
    }
}
