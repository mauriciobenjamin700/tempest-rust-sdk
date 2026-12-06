//! The login behind its throttles: the port of
//! `tempest_fastapi_sdk.auth._login_flow`.

use std::sync::Arc;

use super::exceptions::LoginThrottledException;
use super::service::{AuthSession, AuthUserModel, UserAuthService};
use crate::exceptions::AppError;
use crate::throttle::{
    AttemptThrottle, ThrottleRefusalOptions, ThrottleStatus, login_throttle_key,
};

/// The throttles a login runs behind.
#[derive(Debug, Clone, Default)]
pub struct LoginThrottles {
    /// Failures per e-mail.
    pub per_email: Option<Arc<AttemptThrottle>>,
    /// Attempts in flight per client IP.
    pub per_ip: Option<Arc<AttemptThrottle>>,
}

/// Run [`UserAuthService::login`] behind the per-IP and per-e-mail
/// throttles: Python's `throttled_login`.
///
/// The IP slot (`login-ip:<ip>`) is reserved first and released unless
/// the login failed with a `401`; the e-mail budget is counted before the
/// password is checked and reset on success.
///
/// # Errors
///
/// `429 LOGIN_THROTTLED` past a budget, and every error of `login`.
pub async fn throttled_login<U: AuthUserModel>(
    service: &UserAuthService<U>,
    session: &mut AuthSession,
    email: &str,
    password: &str,
    client_ip: &str,
    throttles: &LoginThrottles,
) -> Result<U::Model, AppError> {
    let ip_key: String = format!("login-ip:{client_ip}");
    if let Some(per_ip) = &throttles.per_ip {
        per_ip
            .reserve(
                &ip_key,
                ThrottleRefusalOptions {
                    message: Some(LoginThrottledException::MESSAGE.to_owned()),
                    exception: LoginThrottledException::factory,
                },
            )
            .await?;
    }
    let email_key: String = login_throttle_key(email);
    let outcome: Result<U::Model, AppError> = async {
        if let Some(per_email) = &throttles.per_email {
            let attempt: ThrottleStatus = per_email.hit(&email_key).await?;
            if attempt.attempts > per_email.max_attempts {
                return Err(LoginThrottledException::factory(
                    Some(LoginThrottledException::MESSAGE.to_owned()),
                    attempt.retry_after_seconds,
                ));
            }
        }
        service.login(session, email, password).await
    }
    .await;
    let failed: bool = matches!(&outcome, Err(error) if error.status_code == 401);
    if let Some(per_ip) = &throttles.per_ip
        && !failed
    {
        per_ip.release(&ip_key).await?;
    }
    let user: U::Model = outcome?;
    if let Some(per_email) = &throttles.per_email {
        per_email.reset(&email_key).await?;
    }
    Ok(user)
}
