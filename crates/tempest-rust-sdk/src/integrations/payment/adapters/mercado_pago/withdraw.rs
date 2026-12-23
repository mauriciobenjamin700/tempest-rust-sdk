//! `POST /api/mercado-pago/withdraw`: the whole available balance, paid out
//! by a [`PayoutProvider`].

use std::fmt;
use std::sync::Arc;

use axum::extract::Request;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};
use uuid::Uuid;

use crate::core::BoxFuture;
use crate::db::TempestModel;
use crate::exceptions::AppError;
use crate::integrations::payment::PayoutProvider;
use crate::wallet::{
    BaseWalletEntryModel, PixDestinationSchema, WalletCurrentUserId, WalletPixDestination,
    WalletServiceFactory, WithdrawOptions, WithdrawalSchema,
};

/// Where the withdrawal route is mounted by default.
pub const DEFAULT_WITHDRAW_PATH: &str = "/api/mercado-pago/withdraw";

/// The route, with the wallet's tables erased.
type Withdraw =
    Arc<dyn Fn(Parts) -> BoxFuture<'static, Result<WithdrawalSchema, AppError>> + Send + Sync>;

/// How the withdrawal route finds the wallet, the user and the payout:
/// Python's `MercadoPagoWithdrawConfig`.
///
/// The user and the Pix key come from the service, never from the request:
/// the route takes no body. Mercado Pago's own payout is not available to
/// every account, so `payout` is usually a
/// [`ManualPayoutProvider`](crate::wallet::ManualPayoutProvider), which
/// e-mails the administrators the Pix to send.
#[derive(Clone)]
pub struct MercadoPagoWithdrawConfig {
    /// The route's path. Default: [`DEFAULT_WITHDRAW_PATH`].
    pub path: String,
    withdraw: Withdraw,
}

impl fmt::Debug for MercadoPagoWithdrawConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MercadoPagoWithdrawConfig")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl MercadoPagoWithdrawConfig {
    /// Withdraw from the `U` (balances) and `W` (entries) wallet through
    /// `payout`, for the user and to the key the service resolves.
    pub fn new<U, W>(
        service_factory: WalletServiceFactory<U, W>,
        current_user_id: WalletCurrentUserId,
        pix_destination: WalletPixDestination,
        payout: Arc<dyn PayoutProvider>,
    ) -> Self
    where
        U: TempestModel,
        U::Model: IntoActiveModel<U::ActiveModel> + Send + Sync,
        U::ActiveModel: ActiveModelTrait<Entity = U> + ActiveModelBehavior + Send,
        W: BaseWalletEntryModel,
        W::Model: IntoActiveModel<W::ActiveModel> + Send + Sync,
        W::ActiveModel: ActiveModelTrait<Entity = W> + ActiveModelBehavior + Send,
    {
        let withdraw =
            move |parts: Parts| -> BoxFuture<'static, Result<WithdrawalSchema, AppError>> {
                let service_factory: WalletServiceFactory<U, W> = Arc::clone(&service_factory);
                let current_user_id: WalletCurrentUserId = Arc::clone(&current_user_id);
                let pix_destination: WalletPixDestination = Arc::clone(&pix_destination);
                let payout: Arc<dyn PayoutProvider> = Arc::clone(&payout);
                Box::pin(async move {
                    let user_id: Uuid = current_user_id(&parts).await?;
                    let destination: PixDestinationSchema =
                        pix_destination(&parts, user_id).await?;
                    let service = service_factory()?;
                    let options: WithdrawOptions =
                        WithdrawOptions::to(destination.pix_key, destination.pix_key_type);
                    Ok(service.withdraw(user_id, payout.as_ref(), options).await?)
                })
            };
        Self {
            path: DEFAULT_WITHDRAW_PATH.to_owned(),
            withdraw: Arc::new(withdraw),
        }
    }

    /// Answer one request.
    pub(super) async fn respond(self, request: Request) -> Response {
        let (parts, _) = request.into_parts();
        match (self.withdraw)(parts).await {
            Ok(withdrawal) => (StatusCode::OK, axum::Json(withdrawal)).into_response(),
            Err(error) => error.into_response(),
        }
    }
}
