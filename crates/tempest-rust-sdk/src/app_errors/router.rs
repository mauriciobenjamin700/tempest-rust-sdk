//! [`make_app_error_router`]: the HTTP surface of client error reports,
//! Python's `tempest_fastapi_sdk.app_errors.router`.
//!
//! One public write and one optional administrative read. The write is
//! public because an error in the login flow happens before a token
//! exists: the most valuable report is exactly the one no session can
//! vouch for.

use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, RawQuery, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::NaiveDate;
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::models::BaseAppErrorModel;
use super::schemas::{AppErrorFilterSchema, AppErrorReportSchema, AppPlatformEnum};
use super::service::AppErrorService;
use crate::api::RouteDependency;
use crate::api::extract::{body_value, reject};
use crate::core::{AppErrorSeverityEnum, BoxFuture};
use crate::exceptions::{AppError, ValidationException};
use crate::schemas::Loc;
use crate::schemas::input::{parse_input, parse_query};

/// Builds the request's [`AppErrorService`] on the pool: Python's
/// `service_factory` over the `session_factory` session.
pub type AppErrorServiceFactory<E> = Arc<dyn Fn() -> AppErrorService<'static, E> + Send + Sync>;

/// Resolves the caller of a report, `None` when the request carries no
/// valid token: Python's `current_user_id_optional` dependency.
///
/// Clone what the future needs out of the request parts: it must be
/// `'static`. An `Err` is answered as is.
pub type AppErrorsCurrentUserId =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Option<Uuid>, AppError>> + Send + Sync>;

/// The keyword arguments of [`make_app_error_router`].
///
/// Python's `tags` and `docs_locale` document the routes in OpenAPI; the
/// Rust router is not documented there yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppErrorRouterOptions {
    /// Path prefix of both routes. Default `"/api/app-errors"`.
    pub prefix: String,
}

impl Default for AppErrorRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/api/app-errors".to_owned(),
        }
    }
}

/// The query of `GET {prefix}`: the filters of [`AppErrorFilterSchema`],
/// validated first as FastAPI solves the `Depends()` before the route's
/// own parameters, then the page.
#[derive(crate::Schema)]
struct ListQuery {
    code: Option<String>,
    platform: Option<AppPlatformEnum>,
    app_version: Option<String>,
    severity: Option<AppErrorSeverityEnum>,
    user_id: Option<Uuid>,
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
    #[schema(default = 1, ge = 1)]
    page: i64,
    #[schema(default = 20, ge = 1, le = 200)]
    page_size: i64,
}

/// What the router holds.
struct AppErrorsState<E: BaseAppErrorModel> {
    /// Builds the service per request.
    service_factory: AppErrorServiceFactory<E>,
    /// Resolves the caller of a report; `None` stores every report
    /// anonymous.
    current_user_id_optional: Option<AppErrorsCurrentUserId>,
    /// Gates the listing.
    admin_dependency: Option<RouteDependency>,
}

/// The shared state of the routes.
type Shared<E> = Arc<AppErrorsState<E>>;

/// The caller of a report, resolved before the body is validated.
struct Caller(Option<Uuid>);

impl<E: BaseAppErrorModel> FromRequestParts<Shared<E>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared<E>,
    ) -> Result<Self, Self::Rejection> {
        let Some(resolve) = &state.current_user_id_optional else {
            return Ok(Self(None));
        };
        resolve(parts)
            .await
            .map(Self)
            .map_err(IntoResponse::into_response)
    }
}

/// The admin gate of the listing, run before the query is validated, as a
/// FastAPI route `dependencies=[...]` item.
struct Admin;

impl<E: BaseAppErrorModel> FromRequestParts<Shared<E>> for Admin {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared<E>,
    ) -> Result<Self, Self::Rejection> {
        if let Some(gate) = &state.admin_dependency {
            gate(parts).await.map_err(IntoResponse::into_response)?;
        }
        Ok(Self)
    }
}

/// Answer `value` as JSON with `status`.
fn json<T: Serialize>(status: StatusCode, value: Result<T, AppError>) -> Response {
    match value {
        Ok(value) => (status, axum::Json(value)).into_response(),
        Err(error) => error.into_response(),
    }
}

/// `POST {prefix}`: store one report, `201`. Neither a plan nor an active
/// account gates it: whoever has a broken app is exactly who most needs
/// the report to get through.
async fn report_app_error<E>(
    State(state): State<Shared<E>>,
    Caller(user_id): Caller,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response
where
    E: BaseAppErrorModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    let payload: AppErrorReportSchema = match body_value(&headers, &bytes)
        .and_then(|value: Value| parse_input::<AppErrorReportSchema>(&value, &[Loc::from("body")]))
    {
        Ok(payload) => payload,
        Err(error) => return reject(error),
    };
    json(
        StatusCode::CREATED,
        (state.service_factory)()
            .report_error(payload, user_id)
            .await,
    )
}

/// `GET {prefix}`: page through the reports, newest first.
///
/// An inverted range (`start_date` after `end_date`) is the `422` of a
/// [`ValidationException`], raised here rather than in the schema, as in
/// Python.
async fn list_app_errors<E>(
    State(state): State<Shared<E>>,
    Admin: Admin,
    RawQuery(query): RawQuery,
) -> Response
where
    E: BaseAppErrorModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    let query: ListQuery = match parse_query::<ListQuery>(query.as_deref()) {
        Ok(query) => query,
        Err(error) => return reject(error),
    };
    let filters: AppErrorFilterSchema = AppErrorFilterSchema {
        code: query.code,
        platform: query.platform,
        app_version: query.app_version,
        severity: query.severity,
        user_id: query.user_id,
        start_date: query.start_date,
        end_date: query.end_date,
    };
    if let (Some(start), Some(end)) = (filters.start_date, filters.end_date)
        && start > end
    {
        return AppError::from(ValidationException {
            message: Some("end_date must not be earlier than start_date.".to_owned()),
            ..ValidationException::default()
        })
        .into_response();
    }
    json(
        StatusCode::OK,
        (state.service_factory)()
            .list_errors(&filters, query.page, query.page_size)
            .await,
    )
}

/// Build the app-error router.
///
/// Endpoints:
///
/// - `POST {prefix}`: record a report. Public; the caller comes from
///   `current_user_id_optional`, never from the body, and without it every
///   report is stored anonymous.
/// - `GET {prefix}`: page through the reports (filters, `page`,
///   `page_size` up to 200). Mounted **only** when `admin_dependency` is
///   given: an ungated listing would expose stack traces and device
///   identifiers to anyone.
///
/// **The hourly ceiling is not here.** The write is public and needs one,
/// but it belongs to the rate limit middleware configured for this
/// prefix, and that store must **fail open**: losing an error report is
/// worse than accepting traffic above the ceiling, because the moment the
/// counter store is unwell is the moment errors spike.
///
/// ```
/// use std::sync::Arc;
///
/// use sea_orm::DatabaseConnection;
/// use tempest_rust_sdk::ForbiddenException;
/// use tempest_rust_sdk::api::route_dependency;
/// use tempest_rust_sdk::app_errors::{AppErrorRouterOptions, AppErrorService, make_app_error_router};
/// use tempest_rust_sdk::db::BaseRepository;
///
/// mod app_error {
///     use sea_orm::entity::prelude::*;
///
///     #[tempest_rust_sdk::db::model(name = "AppErrorModel", app_error)]
///     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
///     #[sea_orm(table_name = "app_errors")]
///     pub struct Model {}
///
///     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
///     pub enum Relation {}
/// }
///
/// fn routes(db: DatabaseConnection) -> axum::Router {
///     make_app_error_router::<app_error::Entity, ()>(
///         Arc::new(move || AppErrorService::new(BaseRepository::owned(db.clone()))),
///         None,
///         Some(route_dependency(|parts| {
///             let admin: bool = parts.headers.get("x-role").is_some_and(|role| role == "admin");
///             async move { if admin { Ok(()) } else { Err(ForbiddenException::default().into()) } }
///         })),
///         &AppErrorRouterOptions::default(),
///     )
/// }
/// ```
pub fn make_app_error_router<E, S>(
    service_factory: AppErrorServiceFactory<E>,
    current_user_id_optional: Option<AppErrorsCurrentUserId>,
    admin_dependency: Option<RouteDependency>,
    options: &AppErrorRouterOptions,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    E: BaseAppErrorModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    let listed: bool = admin_dependency.is_some();
    let state: Shared<E> = Arc::new(AppErrorsState {
        service_factory,
        current_user_id_optional,
        admin_dependency,
    });
    let prefix: &str = options.prefix.trim_end_matches('/');
    let mut route = post(report_app_error::<E>);
    if listed {
        route = route.get(list_app_errors::<E>);
    }
    Router::new().route(prefix, route).with_state(state)
}
