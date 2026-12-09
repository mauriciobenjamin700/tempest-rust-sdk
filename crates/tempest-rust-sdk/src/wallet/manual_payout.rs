//! A payout provider that asks a person to send the Pix: the port of
//! `tempest_fastapi_sdk.wallet.manual_payout`.
//!
//! [`ManualPayoutProvider`] implements [`PayoutProvider`] by e-mailing the
//! administrators the transfer to make by hand: amount, Pix key and its
//! type, the wallet owner's id ([`PayoutRequest::payee_id`], which
//! [`WalletService::withdraw`](super::WalletService::withdraw) fills), the
//! correlation id and the withdrawal's comment. It exists for the provider
//! whose automated payout is not available to the account, so a service
//! can still let a user withdraw, with the wallet debited exactly as for an
//! automated provider.
//!
//! The result is always [`PayoutStatusEnum::Pending`] with
//! `provider_status = "manual_review"`: the money leaves when a person
//! sends it, and nothing in the service observes that.
//!
//! [`format_brl`] and [`mask_pix_key`] are in every build; the provider
//! needs `db`.

#[cfg(feature = "db")]
use std::fmt;
#[cfg(feature = "db")]
use std::sync::Arc;

#[cfg(feature = "db")]
use chrono::Utc;
#[cfg(feature = "db")]
use sea_orm::sea_query::Expr;
#[cfg(feature = "db")]
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction,
    IntoActiveModel, QueryFilter, TransactionTrait,
};
#[cfg(feature = "db")]
use uuid::Uuid;

#[cfg(feature = "db")]
use super::ledger::WalletError;
#[cfg(feature = "db")]
use super::manual_payout_models::{BaseManualPayoutModel, ManualPayoutStatusEnum};
#[cfg(feature = "db")]
use super::manual_payout_service::{ManualPayoutHooks, load, named, run_hook};
#[cfg(feature = "db")]
use crate::alerts::AdminMailer;
#[cfg(feature = "db")]
use crate::core::{BoxError, BoxFuture};
#[cfg(feature = "db")]
use crate::db::model::set_column;
#[cfg(feature = "db")]
use crate::db::{BaseRepository, TempestModel};
#[cfg(feature = "db")]
use crate::exceptions::{
    AppError, AppException, EmailDeliveryException, IntegrationDisabledException,
    PayoutRejectedException,
};
#[cfg(feature = "db")]
use crate::integrations::payment::{
    PayoutError, PayoutProvider, PayoutRequest, PayoutResult, PayoutStatusEnum,
};

/// Default [`ManualPayoutProviderOptions::provider_name`].
pub const MANUAL_PAYOUT_PROVIDER: &str = "manual";

/// The `provider_status` every manual payout answers with.
pub const MANUAL_REVIEW_STATUS: &str = "manual_review";

/// Write an amount of cents the way a Brazilian reads it.
///
/// `R$ 1.234,56`: dot for thousands, comma for decimals, and a leading
/// `-` for a negative amount.
///
/// ```
/// use tempest_rust_sdk::wallet::format_brl;
///
/// assert_eq!(format_brl(123_456), "R$ 1.234,56");
/// assert_eq!(format_brl(-5), "-R$ 0,05");
/// ```
#[must_use]
pub fn format_brl(cents: i64) -> String {
    let sign: &str = if cents < 0 { "-" } else { "" };
    let magnitude: u64 = cents.unsigned_abs();
    let reais: String = (magnitude / 100).to_string();
    let grouped: String = reais
        .chars()
        .rev()
        .enumerate()
        .fold(String::new(), |mut grouped, (index, digit)| {
            if index > 0 && index % 3 == 0 {
                grouped.push('.');
            }
            grouped.push(digit);
            grouped
        })
        .chars()
        .rev()
        .collect();
    format!("{sign}R$ {grouped},{:02}", magnitude % 100)
}

/// Hide most of a Pix key, for a log line or the stored row.
///
/// The first two and the last two characters around `***`; a key of six
/// characters or fewer becomes `***`. Characters, not bytes, as Python
/// slices.
///
/// ```
/// use tempest_rust_sdk::wallet::mask_pix_key;
///
/// assert_eq!(mask_pix_key("ana@example.com"), "an***om");
/// assert_eq!(mask_pix_key("abcdef"), "***");
/// ```
#[must_use]
pub fn mask_pix_key(key: &str) -> String {
    let characters: Vec<char> = key.chars().collect();
    if characters.len() <= 6 {
        return "***".to_owned();
    }
    let head: String = characters[..2].iter().collect();
    let tail: String = characters[characters.len() - 2..].iter().collect();
    format!("{head}***{tail}")
}

/// The settings of a [`ManualPayoutProvider`]: Python's keyword
/// arguments.
#[cfg(feature = "db")]
pub struct ManualPayoutProviderOptions<M> {
    /// The name the result and the ledger carry. Default
    /// [`MANUAL_PAYOUT_PROVIDER`].
    pub provider_name: String,
    /// Prefixed to the subject line. Default `"[Saque manual]"`.
    pub subject_prefix: String,
    /// A link to the row in the admin panel, with `{id}` where the row id
    /// goes. Written into the e-mail when the provider has records.
    pub record_url: Option<String>,
    /// Transition callbacks; only `on_requested` and `on_canceled` run
    /// here, and only with records.
    pub hooks: ManualPayoutHooks<M>,
}

#[cfg(feature = "db")]
impl<M> Default for ManualPayoutProviderOptions<M> {
    fn default() -> Self {
        Self {
            provider_name: MANUAL_PAYOUT_PROVIDER.to_owned(),
            subject_prefix: "[Saque manual]".to_owned(),
            record_url: None,
            hooks: ManualPayoutHooks::default(),
        }
    }
}

/// Pay a withdrawal out by e-mailing the administrators the Pix to send:
/// `ManualPayoutProvider`.
///
/// Error contract, as [`PayoutProvider`] asks:
///
/// - the mailer fails with [`EmailDeliveryException`] or
///   [`IntegrationDisabledException`] (boxed as such, or as their
///   [`AppError`]): [`PayoutError::Rejected`]. No administrator received
///   the order, so nobody will send the money, and the wallet gets its
///   debit back;
/// - any other failure: [`PayoutError::Failed`], and the wallet keeps the
///   debit: the outcome is unknown.
///
/// The e-mail carries the whole Pix key, because a person has to type it;
/// the log line and the stored row carry it masked ([`mask_pix_key`]).
///
/// With records (the connection of `E`, the project's
/// `#[model(..., manual_payout)]`), every payout is also written as a
/// `pending` row **before** the e-mail goes out, and `on_requested` runs
/// in that row's transaction. A row that cannot be written refuses the
/// payout (no e-mail is sent); an e-mail that fails turns the row
/// `canceled` (running `on_canceled`) before the refusal. If the
/// cancellation itself fails, the row stays `pending` and the outcome is
/// unknown.
#[cfg(feature = "db")]
pub struct ManualPayoutProvider<E: BaseManualPayoutModel> {
    mailer: Arc<dyn AdminMailer>,
    admin_emails: Vec<String>,
    provider_name: String,
    subject_prefix: String,
    records: Option<DatabaseConnection>,
    record_url: Option<String>,
    hooks: ManualPayoutHooks<E::Model>,
}

#[cfg(feature = "db")]
impl<E: BaseManualPayoutModel> fmt::Debug for ManualPayoutProvider<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManualPayoutProvider")
            .field("provider_name", &self.provider_name)
            .field("admin_emails", &self.admin_emails)
            .field("records", &self.records.as_ref().map(|_| E::MODEL_NAME))
            .field("record_url", &self.record_url)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "db")]
impl<E> ManualPayoutProvider<E>
where
    E: BaseManualPayoutModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    /// The provider that sends the order through `mailer` to
    /// `admin_emails`; `records` is the connection the payout rows are
    /// written on, `None` to send the e-mail only.
    ///
    /// # Errors
    ///
    /// [`WalletError::Invalid`] when `admin_emails` is empty or holds a
    /// blank address: the order would go nowhere and the debit would sit
    /// without anyone told to pay it.
    pub fn new(
        mailer: Arc<dyn AdminMailer>,
        admin_emails: impl IntoIterator<Item = impl Into<String>>,
        records: Option<DatabaseConnection>,
        options: ManualPayoutProviderOptions<E::Model>,
    ) -> Result<Self, WalletError> {
        let admin_emails: Vec<String> = admin_emails.into_iter().map(Into::into).collect();
        if admin_emails.is_empty() || admin_emails.iter().any(|address| address.trim().is_empty()) {
            return Err(WalletError::Invalid(
                "ManualPayoutProvider needs at least one non-empty admin e-mail.".to_owned(),
            ));
        }
        Ok(Self {
            mailer,
            admin_emails,
            provider_name: options.provider_name,
            subject_prefix: options.subject_prefix,
            records,
            record_url: options.record_url,
            hooks: options.hooks,
        })
    }

    /// Who receives the order.
    #[must_use]
    pub fn admin_emails(&self) -> &[String] {
        &self.admin_emails
    }

    /// The subject and plain-text body of the order for one payout, with
    /// `link` to the row in the admin panel when known.
    ///
    /// The last instruction names both ways out of a payout the
    /// administrator cannot make: the panel's "Recusar e devolver" action
    /// and a refund by hand.
    #[must_use]
    pub fn render(&self, request: &PayoutRequest, link: Option<&str>) -> (String, String) {
        let amount: String = format_brl(request.amount_cents);
        let subject: String = format!("{} {amount} para chave Pix", self.subject_prefix);
        let mut lines: Vec<String> = vec![
            "Um usuário pediu um saque e o valor já foi debitado da carteira.".to_owned(),
            "Faça o Pix manualmente a partir da conta da plataforma:".to_owned(),
            String::new(),
            format!("Valor: {amount}"),
            format!("Chave Pix: {}", request.pix_key),
            format!("Tipo da chave: {}", request.pix_key_type),
            format!(
                "Usuário (user_id): {}",
                request.payee_id.as_deref().filter(|id| !id.is_empty()).unwrap_or("-")
            ),
            format!("Identificador (correlation_id): {}", request.correlation_id),
            format!(
                "Comentário: {}",
                request.comment.as_deref().filter(|text| !text.is_empty()).unwrap_or("-")
            ),
            String::new(),
            "Use o identificador acima como descrição do Pix, para conciliar.".to_owned(),
            "Se não for possível pagar, recuse o saque pelo painel (ação “Recusar e devolver”) ou estorne o débito na carteira do usuário com o mesmo identificador.".to_owned(),
        ];
        if let Some(link) = link.filter(|link| !link.is_empty()) {
            lines.push(String::new());
            lines.push(format!(
                "Depois de pagar, anexe o comprovante e marque como pago: {link}"
            ));
        }
        (subject, lines.join("\n"))
    }

    /// Write the `pending` row and run `on_requested`, in one transaction.
    async fn record(
        &self,
        connection: &DatabaseConnection,
        request: &PayoutRequest,
    ) -> Result<E::Model, WalletError> {
        let user_id: Uuid = request
            .payee_id
            .as_deref()
            .unwrap_or_default()
            .parse()
            .map_err(|_| WalletError::Invalid("badly formed hexadecimal UUID string".to_owned()))?;
        let transaction: DatabaseTransaction = connection.begin().await?;
        let mut row: E::ActiveModel = E::ActiveModel::default();
        set_column::<E, _>(&mut row, "user_id", user_id);
        set_column::<E, _>(&mut row, "amount_cents", request.amount_cents);
        set_column::<E, _>(&mut row, "pix_key_masked", mask_pix_key(&request.pix_key));
        set_column::<E, _>(&mut row, "pix_key_type", request.pix_key_type.value());
        set_column::<E, _>(&mut row, "correlation_id", request.correlation_id.clone());
        set_column::<E, _>(&mut row, "status", ManualPayoutStatusEnum::Pending.value());
        let stored: E::Model = BaseRepository::<E, DatabaseTransaction>::new(&transaction)
            .add(row)
            .await?;
        run_hook(self.hooks.on_requested.as_ref(), &transaction, &stored).await?;
        transaction.commit().await?;
        Ok(stored)
    }

    /// Turn the row `canceled` and run `on_canceled`, in one transaction.
    async fn cancel(
        &self,
        connection: &DatabaseConnection,
        row_id: Uuid,
    ) -> Result<(), WalletError> {
        let transaction: DatabaseTransaction = connection.begin().await?;
        E::update_many()
            .col_expr(
                E::status_column(),
                Expr::val(ManualPayoutStatusEnum::Canceled.value()),
            )
            .col_expr(named::<E>("updated_at")?, Expr::val(Utc::now()))
            .filter(<E as TempestModel>::id_column().eq(row_id))
            .exec(&transaction)
            .await?;
        if let Some(row) = load::<E>(&transaction, row_id).await? {
            run_hook(self.hooks.on_canceled.as_ref(), &transaction, &row).await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Whether the mailer's `error` means nobody received the order.
    fn undelivered(error: &BoxError) -> bool {
        if error.is::<EmailDeliveryException>() || error.is::<IntegrationDisabledException>() {
            return true;
        }
        error.downcast_ref::<AppError>().is_some_and(|error| {
            error.code == EmailDeliveryException::CODE
                || error.code == IntegrationDisabledException::CODE
        })
    }

    /// E-mail the administrators the Pix to send.
    async fn transfer(&self, request: &PayoutRequest) -> Result<PayoutResult, PayoutError> {
        let mut row_id: Option<Uuid> = None;
        if let Some(connection) = &self.records {
            match self.record(connection, request).await {
                Ok(row) => row_id = Some(E::payout_of(&row).id),
                Err(error) => {
                    tracing::error!(
                        correlation_id = %request.correlation_id,
                        error = %error,
                        "manual payout not recorded; refusing it"
                    );
                    return Err(PayoutError::Rejected(PayoutRejectedException::default()));
                }
            }
        }
        let link: Option<String> = row_id
            .zip(self.record_url.as_deref())
            .map(|(id, url)| url.replace("{id}", &id.to_string()));
        let (subject, body) = self.render(request, link.as_deref());
        if let Err(error) = self.mailer.send(&self.admin_emails, &subject, &body).await {
            if !Self::undelivered(&error) {
                return Err(PayoutError::Failed(error));
            }
            if let (Some(connection), Some(id)) = (&self.records, row_id) {
                self.cancel(connection, id)
                    .await
                    .map_err(|cancel| PayoutError::Failed(Box::new(AppError::from(cancel))))?;
            }
            tracing::error!(
                correlation_id = %request.correlation_id,
                error = %error,
                key = %mask_pix_key(&request.pix_key),
                "manual payout not sent to the admins"
            );
            return Err(PayoutError::Rejected(PayoutRejectedException::default()));
        }
        tracing::info!(
            correlation_id = %request.correlation_id,
            amount_cents = request.amount_cents,
            key_type = %request.pix_key_type,
            key = %mask_pix_key(&request.pix_key),
            "manual payout requested"
        );
        Ok(PayoutResult {
            correlation_id: request.correlation_id.clone(),
            status: PayoutStatusEnum::Pending,
            provider: self.provider_name.clone(),
            provider_status: Some(MANUAL_REVIEW_STATUS.to_owned()),
        })
    }
}

#[cfg(feature = "db")]
impl<E> PayoutProvider for ManualPayoutProvider<E>
where
    E: BaseManualPayoutModel,
    E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
    E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
{
    fn provider_name(&self) -> &str {
        &self.provider_name
    }

    fn transfer_to_pix_key<'a>(
        &'a self,
        request: &'a PayoutRequest,
    ) -> BoxFuture<'a, Result<PayoutResult, PayoutError>> {
        Box::pin(self.transfer(request))
    }
}
