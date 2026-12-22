//! Two Pix providers side by side while moving from one to the other.
//!
//! New charges go to the new provider for a share of the orders; every
//! charge already open keeps being read and cancelled where it was created.

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use sha2::{Digest, Sha256};

use super::charge::{PixCharge, PixChargeRequest, PixProvider};
use super::error::PaymentError;
use super::refund::{PixRefund, PixRefundProvider};
use crate::python::repr_str;

/// How many slices [`PixProviderRouter::bucket`] divides references into.
pub const BUCKETS: u8 = 100;

/// The keyword arguments of [`PixProviderRouter::new`]: the rollout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PixProviderRouterOptions {
    /// Name of the provider being rolled out.
    pub candidate: Option<String>,
    /// Share of the new charges, 0 to 100, sent to the candidate. `0` is the
    /// kill switch: nothing new goes there, what is already there is still
    /// served.
    pub candidate_percent: u8,
}

/// A rollout Python refuses with `ValueError`; the message is Python's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixProviderRouterConfigError(pub String);

impl fmt::Display for PixProviderRouterConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for PixProviderRouterConfigError {}

/// Send a percentage of the new charges to a candidate provider:
/// `PixProviderRouter`.
///
/// Not itself a [`PixProvider`]: a charge id alone does not say which
/// provider to ask, so reads take the stored [`PixCharge::provider`] too.
/// Cheap to clone. To change the share, build another router over the same
/// providers.
#[derive(Clone)]
pub struct PixProviderRouter {
    providers: IndexMap<String, Arc<dyn PixProvider>>,
    primary: Arc<dyn PixProvider>,
    candidate: Option<Arc<dyn PixProvider>>,
    candidate_percent: u8,
}

impl fmt::Debug for PixProviderRouter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PixProviderRouter")
            .field("providers", &self.providers.keys().collect::<Vec<_>>())
            .field("primary", &self.primary())
            .field("candidate", &self.candidate())
            .field("candidate_percent", &self.candidate_percent)
            .finish()
    }
}

impl PixProviderRouter {
    /// Register the providers, keyed by [`PixProvider::provider_name`], and
    /// the rollout.
    ///
    /// Pass every provider a stored charge may belong to, including one that
    /// takes no new charge.
    ///
    /// # Errors
    ///
    /// [`PixProviderRouterConfigError`] when `primary` or the candidate is
    /// not registered, or the percentage is above 100 or set without a
    /// candidate.
    pub fn new(
        providers: impl IntoIterator<Item = Arc<dyn PixProvider>>,
        primary: &str,
        options: PixProviderRouterOptions,
    ) -> Result<Self, PixProviderRouterConfigError> {
        let PixProviderRouterOptions {
            candidate,
            candidate_percent,
        } = options;
        let registry: IndexMap<String, Arc<dyn PixProvider>> = providers
            .into_iter()
            .map(|provider| (provider.provider_name().to_owned(), provider))
            .collect();
        let registered = |role: &str, name: &str| {
            registry.get(name).cloned().ok_or_else(|| {
                PixProviderRouterConfigError(format!(
                    "{role} provider {} is not registered",
                    repr_str(name)
                ))
            })
        };
        let primary: Arc<dyn PixProvider> = registered("primary", primary)?;
        let candidate: Option<Arc<dyn PixProvider>> = candidate
            .as_deref()
            .map(|name| registered("candidate", name))
            .transpose()?;
        if candidate_percent > BUCKETS {
            return Err(PixProviderRouterConfigError(format!(
                "candidate_percent must be between 0 and 100: {candidate_percent}"
            )));
        }
        if candidate.is_none() && candidate_percent > 0 {
            return Err(PixProviderRouterConfigError(
                "candidate_percent is set but no candidate is named".to_owned(),
            ));
        }
        Ok(Self {
            providers: registry,
            primary,
            candidate,
            candidate_percent,
        })
    }

    /// Name of the provider that takes every charge outside the candidate's
    /// slice.
    #[must_use]
    pub fn primary(&self) -> &str {
        self.primary.provider_name()
    }

    /// Name of the provider being rolled out.
    #[must_use]
    pub fn candidate(&self) -> Option<&str> {
        self.candidate
            .as_ref()
            .map(|provider| provider.provider_name())
    }

    /// Share of the new charges, 0 to 100, that go to the candidate.
    #[must_use]
    pub const fn candidate_percent(&self) -> u8 {
        self.candidate_percent
    }

    /// The slice in `0..100` a reference falls in, the same on every process
    /// and in the Python SDK.
    #[must_use]
    pub fn bucket(reference: &str) -> u8 {
        Sha256::digest(reference.as_bytes())
            .iter()
            .take(8)
            .fold(0_u16, |rest, byte| {
                (rest * 256 + u16::from(*byte)) % u16::from(BUCKETS)
            })
            .try_into()
            .unwrap_or_default()
    }

    /// The provider that should create this charge: the candidate when the
    /// reference falls in its slice, the primary otherwise. Raising the
    /// percentage only adds references to the candidate's slice.
    #[must_use]
    pub fn select(&self, request: &PixChargeRequest) -> &Arc<dyn PixProvider> {
        match &self.candidate {
            Some(candidate) if Self::bucket(&request.reference) < self.candidate_percent => {
                candidate
            }
            _ => &self.primary,
        }
    }

    /// The provider a stored charge belongs to.
    ///
    /// # Errors
    ///
    /// [`PaymentError::UnknownProvider`] when no provider with that name is
    /// registered.
    pub fn provider_for(&self, provider_name: &str) -> Result<&Arc<dyn PixProvider>, PaymentError> {
        self.providers.get(provider_name).ok_or_else(|| {
            PaymentError::UnknownProvider(format!(
                "no provider registered as {}; keep a provider registered while it still has \
                 open charges",
                repr_str(provider_name)
            ))
        })
    }

    /// Create the charge at the provider [`select`](Self::select) picks.
    /// Store its `provider` next to its `provider_charge_id`.
    ///
    /// # Errors
    ///
    /// Whatever the provider answers.
    pub async fn create_pix_charge(
        &self,
        request: &PixChargeRequest,
    ) -> Result<PixCharge, PaymentError> {
        self.select(request).create_pix_charge(request).await
    }

    /// Read a stored charge from the provider that created it.
    ///
    /// # Errors
    ///
    /// As [`provider_for`](Self::provider_for), or whatever the provider
    /// answers.
    pub async fn get_pix_charge(
        &self,
        provider_name: &str,
        charge_id: &str,
    ) -> Result<PixCharge, PaymentError> {
        self.provider_for(provider_name)?
            .get_pix_charge(charge_id)
            .await
    }

    /// Cancel a stored charge at the provider that created it.
    ///
    /// # Errors
    ///
    /// As [`provider_for`](Self::provider_for), or whatever the provider
    /// answers.
    pub async fn cancel_pix_charge(
        &self,
        provider_name: &str,
        charge_id: &str,
    ) -> Result<PixCharge, PaymentError> {
        self.provider_for(provider_name)?
            .cancel_pix_charge(charge_id)
            .await
    }

    /// The provider a stored charge belongs to, as one that refunds.
    ///
    /// # Errors
    ///
    /// As [`provider_for`](Self::provider_for), and
    /// [`PaymentError::CannotRefund`] when the provider does not refund.
    pub fn refund_provider_for(
        &self,
        provider_name: &str,
    ) -> Result<&dyn PixRefundProvider, PaymentError> {
        self.provider_for(provider_name)?
            .refund_provider()
            .ok_or_else(|| {
                PaymentError::CannotRefund(format!(
                    "provider {} cannot refund: it has no refund_pix_charge, \
                     get_refunded_cents (PixRefundProvider)",
                    repr_str(provider_name)
                ))
            })
    }

    /// Refund a stored charge at the provider that created it.
    ///
    /// # Errors
    ///
    /// As [`refund_provider_for`](Self::refund_provider_for), or whatever
    /// [`PixRefundProvider::refund_pix_charge`] answers.
    pub async fn refund_pix_charge(
        &self,
        provider_name: &str,
        charge_id: &str,
        amount_cents: Option<i64>,
        refund_reference: &str,
    ) -> Result<PixRefund, PaymentError> {
        self.refund_provider_for(provider_name)?
            .refund_pix_charge(charge_id, amount_cents, refund_reference)
            .await
    }

    /// How much of a stored charge was refunded, in cents.
    ///
    /// # Errors
    ///
    /// As [`refund_provider_for`](Self::refund_provider_for), or whatever
    /// the provider answers.
    pub async fn get_refunded_cents(
        &self,
        provider_name: &str,
        charge_id: &str,
    ) -> Result<i64, PaymentError> {
        self.refund_provider_for(provider_name)?
            .get_refunded_cents(charge_id)
            .await
    }
}
