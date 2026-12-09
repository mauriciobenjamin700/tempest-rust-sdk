//! [`make_wallet_router`]: the wallet's HTTP surface, Python's
//! `tempest_fastapi_sdk.wallet.router`.
//!
//! No endpoint takes a Pix key or a user id from the request: the key
//! comes from `pix_destination` (the user's profile) and the user from
//! `current_user_id`. A withdrawal endpoint that accepted either would let
//! one user pay themselves out of another's wallet, or to a key the owner
//! never registered.

use std::sync::Arc;

use axum::Router;
use axum::extract::{FromRequestParts, RawQuery, Request, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::ledger::WalletError;
use super::models::BaseWalletEntryModel;
use super::schemas::{PixDestinationSchema, WithdrawRequestSchema};
use super::service::{WalletService, WithdrawOptions};
use crate::api::extract::{body_value, reject};
use crate::core::BoxFuture;
use crate::db::TempestModel;
use crate::exceptions::AppError;
use crate::integrations::payment::PayoutProvider;
use crate::schemas::Loc;
use crate::schemas::input::{parse_input, parse_query};

/// Builds the request's [`WalletService`] on the pool: Python's
/// `service_factory` over the `session_factory` session.
pub type WalletServiceFactory<U, W> =
    Arc<dyn Fn() -> Result<WalletService<'static, U, W>, WalletError> + Send + Sync>;

/// Resolves the authenticated user: Python's `current_user_id`
/// dependency. An `Err` is answered as is.
pub type WalletCurrentUserId =
    Arc<dyn Fn(&Parts) -> BoxFuture<'static, Result<Uuid, AppError>> + Send + Sync>;

/// Resolves who sends the Pix: Python's `payout_provider` dependency.
pub type WalletPayoutProvider = Arc<
    dyn Fn(&Parts) -> BoxFuture<'static, Result<Arc<dyn PayoutProvider>, AppError>> + Send + Sync,
>;

/// Resolves the current user's registered key from their profile:
/// Python's `pix_destination` dependency, given the user id. Answer an
/// `Err` when the user has no key registered.
pub type WalletPixDestination = Arc<
    dyn Fn(&Parts, Uuid) -> BoxFuture<'static, Result<PixDestinationSchema, AppError>>
        + Send
        + Sync,
>;

/// The keyword arguments of [`make_wallet_router`].
///
/// Python's `tags` and `docs_locale` document the routes in OpenAPI; the
/// Rust router is not documented there yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalletRouterOptions {
    /// URL prefix. Default `"/api/wallet"`.
    pub prefix: String,
}

impl Default for WalletRouterOptions {
    fn default() -> Self {
        Self {
            prefix: "/api/wallet".to_owned(),
        }
    }
}

/// The query of `GET {prefix}/statement`.
#[derive(crate::Schema)]
struct StatementQuery {
    #[schema(default = 1)]
    page: i64,
    #[schema(default = 20)]
    page_size: i64,
}

/// What the router holds.
struct WalletState<U: TempestModel, W: BaseWalletEntryModel> {
    service_factory: WalletServiceFactory<U, W>,
    current_user_id: WalletCurrentUserId,
    payout_provider: WalletPayoutProvider,
    pix_destination: WalletPixDestination,
}

/// The shared state of the routes.
type Shared<U, W> = Arc<WalletState<U, W>>;

/// The authenticated user, resolved before anything is validated.
struct Caller(Uuid);

impl<U: TempestModel, W: BaseWalletEntryModel> FromRequestParts<Shared<U, W>> for Caller {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Shared<U, W>,
    ) -> Result<Self, Self::Rejection> {
        (state.current_user_id)(parts)
            .await
            .map(Self)
            .map_err(IntoResponse::into_response)
    }
}

/// Answer `value` as `200` JSON.
fn json<T: Serialize>(value: Result<T, WalletError>) -> Response {
    match value {
        Ok(value) => (StatusCode::OK, axum::Json(value)).into_response(),
        Err(error) => error.into_response(),
    }
}

/// `GET {prefix}/balance`: the caller's balance split into held and
/// available.
async fn get_balance<U, W>(State(state): State<Shared<U, W>>, Caller(user_id): Caller) -> Response
where
    U: TempestModel,
    U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
    U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
    W: BaseWalletEntryModel,
    W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
    W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
{
    let service = match (state.service_factory)() {
        Ok(service) => service,
        Err(error) => return error.into_response(),
    };
    json(service.ledger.balance(user_id, None).await)
}

/// `GET {prefix}/statement`: a page of the caller's ledger, newest first.
async fn get_statement<U, W>(
    State(state): State<Shared<U, W>>,
    Caller(user_id): Caller,
    RawQuery(query): RawQuery,
) -> Response
where
    U: TempestModel,
    U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
    U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
    W: BaseWalletEntryModel,
    W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
    W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
{
    let query: StatementQuery = match parse_query::<StatementQuery>(query.as_deref()) {
        Ok(query) => query,
        Err(error) => return reject(error),
    };
    let service = match (state.service_factory)() {
        Ok(service) => service,
        Err(error) => return error.into_response(),
    };
    json(
        service
            .ledger
            .statement(user_id, query.page, query.page_size)
            .await,
    )
}

/// `POST {prefix}/withdraw`: pay the caller's wallet out to their
/// registered Pix key. The dependencies (user, provider, destination) run
/// before the body is validated, as FastAPI solves them first.
async fn withdraw<U, W>(State(state): State<Shared<U, W>>, request: Request) -> Response
where
    U: TempestModel,
    U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
    U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
    W: BaseWalletEntryModel,
    W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
    W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
{
    let (parts, body) = request.into_parts();
    let user_id: Uuid = match (state.current_user_id)(&parts).await {
        Ok(user_id) => user_id,
        Err(error) => return error.into_response(),
    };
    let payout: Arc<dyn PayoutProvider> = match (state.payout_provider)(&parts).await {
        Ok(payout) => payout,
        Err(error) => return error.into_response(),
    };
    let destination: PixDestinationSchema = match (state.pix_destination)(&parts, user_id).await {
        Ok(destination) => destination,
        Err(error) => return error.into_response(),
    };
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let body: WithdrawRequestSchema = match body_value(&parts.headers, &bytes)
        .and_then(|value: Value| parse_input::<WithdrawRequestSchema>(&value, &[Loc::from("body")]))
    {
        Ok(body) => body,
        Err(error) => return reject(error),
    };
    let service = match (state.service_factory)() {
        Ok(service) => service,
        Err(error) => return error.into_response(),
    };
    let mut options: WithdrawOptions =
        WithdrawOptions::to(destination.pix_key, destination.pix_key_type);
    options.amount_cents = body.amount_cents;
    json(service.withdraw(user_id, payout.as_ref(), options).await)
}

/// Build the wallet router.
///
/// Endpoints, all for the authenticated user:
///
/// - `GET {prefix}/balance`: the [`WalletBalanceSchema`](super::WalletBalanceSchema).
/// - `GET {prefix}/statement`: a page of ledger lines, newest first.
/// - `POST {prefix}/withdraw`: pays the available balance (or
///   `amount_cents` of it) to the user's registered Pix key.
pub fn make_wallet_router<U, W, S>(
    service_factory: WalletServiceFactory<U, W>,
    current_user_id: WalletCurrentUserId,
    payout_provider: WalletPayoutProvider,
    pix_destination: WalletPixDestination,
    options: &WalletRouterOptions,
) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    U: TempestModel,
    U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
    U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
    W: BaseWalletEntryModel,
    W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
    W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
{
    let state: Shared<U, W> = Arc::new(WalletState {
        service_factory,
        current_user_id,
        payout_provider,
        pix_destination,
    });
    let prefix: &str = options.prefix.trim_end_matches('/');
    Router::new()
        .route(&format!("{prefix}/balance"), get(get_balance::<U, W>))
        .route(&format!("{prefix}/statement"), get(get_statement::<U, W>))
        .route(&format!("{prefix}/withdraw"), post(withdraw::<U, W>))
        .with_state(state)
}
