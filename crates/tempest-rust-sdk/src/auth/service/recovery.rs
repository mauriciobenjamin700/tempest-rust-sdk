//! Moving an account whose mailbox is lost, on proof of the password and,
//! when enrolled, the second factor: the port of `request_email_recovery`.
//! Also the [`SecondFactor`] seam the MFA flow plugs into.

use std::fmt;

use super::record::user_hashed_password;
use super::session::AuthSession;
use super::{AuthUserModel, UserAuthService};
use crate::auth::schemas::EmailChangeToken;
use crate::core::BoxFuture;
use crate::exceptions::AppError;
use crate::throttle::{AttemptThrottle, ThrottleError, ThrottleRefusalOptions, login_throttle_key};

/// The second factor of an account, as the password and e-mail flows ask
/// for it: Python's `is_mfa_enrolled` plus `_verify_mfa_code` under the
/// `mfa_throttle` budget.
///
/// The MFA flow implements it; without one no account is enrolled, as
/// with [`MfaChallenge`](crate::auth::router::MfaChallenge).
pub trait SecondFactor<M>: Send + Sync {
    /// Whether `user` has an active second factor: Python's
    /// `is_mfa_enrolled`, kill switch included.
    fn is_enrolled(&self, user: &M) -> bool;

    /// Spend `code` (a TOTP step or a recovery code) for `user`, under the
    /// per-account budget (`mfa:<id>`): reserved before the check, reset
    /// on success.
    ///
    /// `Ok(true)` accepted, `Ok(false)` refused.
    ///
    /// # Errors
    ///
    /// `429 MFA_THROTTLED` when the budget is spent, before the code is
    /// checked; a `500` on a database failure.
    fn verify<'a>(
        &'a self,
        session: &'a mut AuthSession,
        user: &'a M,
        code: &'a str,
    ) -> BoxFuture<'a, Result<bool, AppError>>;
}

/// The optional keyword arguments of [`UserAuthService::request_email_recovery`].
pub struct EmailRecoveryOptions<'a, M> {
    /// The TOTP or recovery code, required when the account is enrolled.
    pub mfa_code: Option<&'a str>,
    /// The second factor. `None`: no account is enrolled.
    pub second_factor: Option<&'a dyn SecondFactor<M>>,
    /// The per-e-mail login budget, spent by the password check.
    pub login_throttle: Option<&'a AttemptThrottle>,
    /// The per-IP login budget (`login-ip:<ip>`). Ignored without
    /// `client_ip`.
    pub login_ip_throttle: Option<&'a AttemptThrottle>,
    /// The caller's address, for `login_ip_throttle`.
    pub client_ip: Option<&'a str>,
}

impl<M> Default for EmailRecoveryOptions<'_, M> {
    fn default() -> Self {
        Self {
            mfa_code: None,
            second_factor: None,
            login_throttle: None,
            login_ip_throttle: None,
            client_ip: None,
        }
    }
}

impl<M> fmt::Debug for EmailRecoveryOptions<'_, M> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EmailRecoveryOptions")
            .field("mfa_code", &self.mfa_code.map(|_| "<redacted>"))
            .field("second_factor", &self.second_factor.is_some())
            .field("client_ip", &self.client_ip)
            .finish_non_exhaustive()
    }
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// Start a move to `new_email` for a user who lost their mailbox:
    /// Python's `request_email_recovery`.
    ///
    /// Unauthenticated: the account is found by its current `email` and
    /// proven by the password and, when enrolled, the second factor. The
    /// `email_change` link goes to the new address and confirms through
    /// [`confirm_email_change`](Self::confirm_email_change).
    ///
    /// Every soft failure answers `None`, so the route's `202` does not
    /// enumerate accounts: unknown address, wrong password, missing or
    /// wrong code, and a spent budget. The password spends the login
    /// budgets and the code the MFA one, so this route is no way around
    /// them: the IP slot is reserved first and given back only when both
    /// proofs matched; the e-mail budget is counted before the password
    /// and reset when it matched.
    ///
    /// # Errors
    ///
    /// The `503 INTEGRATION_DISABLED` of a link with nowhere to go, before
    /// the lookup; once the proofs matched, `422` for the current address,
    /// `email_taken` (`409`) and the mailer's `503 EMAIL_UNAVAILABLE`.
    pub async fn request_email_recovery(
        &self,
        session: &mut AuthSession,
        email: &str,
        new_email: &str,
        current_password: &str,
        options: EmailRecoveryOptions<'_, U::Model>,
    ) -> Result<Option<EmailChangeToken>, AppError> {
        self.require_mail_delivery(true)?;
        let ip_throttle: Option<(&AttemptThrottle, String)> = options
            .login_ip_throttle
            .zip(options.client_ip)
            .map(|(throttle, ip)| (throttle, format!("login-ip:{ip}")));
        if let Some((throttle, key)) = &ip_throttle {
            match throttle
                .reserve(key, ThrottleRefusalOptions::default())
                .await
            {
                Ok(_) => {}
                Err(ThrottleError::Throttled(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
        let email_key: String = login_throttle_key(email);
        if let Some(throttle) = options.login_throttle
            && throttle.hit(&email_key).await?.attempts > throttle.max_attempts
        {
            return Ok(None);
        }
        let normalized_old: String = email.trim().to_lowercase();
        let Some(user) = self.find_user_by_email(session, &normalized_old).await? else {
            return Ok(None);
        };
        if !self
            .passwords()
            .verify(current_password, &user_hashed_password::<U>(&user))
        {
            return Ok(None);
        }
        if let Some(throttle) = options.login_throttle {
            throttle.reset(&email_key).await?;
        }
        if let Some(second_factor) = options
            .second_factor
            .filter(|second_factor| second_factor.is_enrolled(&user))
        {
            let Some(code) = options.mfa_code.filter(|code| !code.is_empty()) else {
                return Ok(None);
            };
            match second_factor.verify(session, &user, code).await {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) if error.status_code == 429 => return Ok(None),
                Err(error) => return Err(error),
            }
        }
        if let Some((throttle, key)) = &ip_throttle {
            throttle.release(key).await?;
        }
        let normalized_new: String = new_email.trim().to_lowercase();
        Self::require_new_address(&user, &normalized_new)?;
        self.require_free_address(session, &normalized_new, super::user_id::<U>(&user))
            .await?;
        self.stage_email_change(session, &user, normalized_new)
            .await
    }
}
