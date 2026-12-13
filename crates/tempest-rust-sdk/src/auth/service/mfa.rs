//! The second factor: TOTP enrollment, the login step, recovery codes,
//! fresh proof before a sensitive change and the operator reset. The port
//! of the `MFA (TOTP)` section of `UserAuthService`: `is_mfa_enrolled`,
//! `issue_mfa_token`, `second_factor_amr`, `mfa_enroll`, `mfa_confirm`,
//! `reauthenticate`, `mfa_disable`, `mfa_reset`, `mfa_verify`,
//! `change_password_with_mfa`, `_claim_totp_step` and `_verify_mfa_code`.
//!
//! The columns are `MFAMixin`'s (`#[model(..., user, mfa)]`), found by name
//! as Python's `isinstance(user, MFAMixin)` does; the recovery codes live in
//! [`user_recovery_code_model`](crate::db::user_recovery_code_model).

use std::fmt;
use std::sync::Arc;

use chrono::TimeDelta;
#[cfg(feature = "mfa")]
use sea_orm::sea_query::Condition;
use sea_orm::sea_query::Expr;
#[cfg(feature = "mfa")]
use sea_orm::{ActiveModelTrait, ActiveValue};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Value};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

#[cfg(feature = "mfa")]
use super::record::user_email;
use super::record::{
    column_named, user_datetime, user_hashed_password, user_id, user_is_active, user_text_column,
};
use super::session::AuthSession;
use super::signup::misuse;
use super::{AuthUserModel, SecondFactor, UserAuthService};
use crate::auth::exceptions::{
    MfaAlreadyEnrolledException, MfaNotEnrolledException, MfaThrottledException,
};
use crate::auth::opaque_token::hash_opaque_token;
use crate::auth::token_types::{AMR_CLAIM, AMR_OTP, MFA_TOKEN_TYPE, token_amr};
use crate::core::BoxFuture;
#[cfg(feature = "mfa")]
use crate::db::user_recovery_code_model::ActiveModel as RecoveryActive;
use crate::db::user_recovery_code_model::{Column as RecoveryColumn, Entity as RecoveryCode};
use crate::exceptions::{AppError, UnauthorizedException, ValidationException};
use crate::python::strip;
use crate::throttle::{AttemptThrottle, ThrottleStatus};

/// Bytes of entropy of each recovery code: Python's
/// `generate_opaque_token(8)`, eleven URL-safe characters.
pub const RECOVERY_CODE_BYTES: usize = 8;

/// `purpose` claim of the token bridging the two login steps.
pub const MFA_PENDING_PURPOSE: &str = "mfa_pending";

/// The keyword arguments of [`UserAuthService::mfa_confirm`].
#[derive(Debug, Clone)]
pub struct MfaConfirmOptions {
    /// Revoke every refresh token of the user (default): a session opened
    /// with the password alone does not keep refreshing past the factor.
    pub revoke_sessions: bool,
    /// Failure budget of the factor, keyed `mfa:<user_id>`.
    pub throttle: Option<Arc<AttemptThrottle>>,
}

impl Default for MfaConfirmOptions {
    fn default() -> Self {
        Self {
            revoke_sessions: true,
            throttle: None,
        }
    }
}

/// The keyword arguments of [`UserAuthService::mfa_reset`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MfaResetOptions {
    /// Revoke every session of the user (default).
    pub revoke_sessions: bool,
    /// Delete every passkey of the user (default).
    pub revoke_passkeys: bool,
}

impl Default for MfaResetOptions {
    fn default() -> Self {
        Self {
            revoke_sessions: true,
            revoke_passkeys: true,
        }
    }
}

/// The keyword arguments of [`UserAuthService::reauthenticate`].
#[derive(Debug, Clone, Default)]
pub struct ReauthenticateOptions {
    /// A TOTP code or a recovery code; required when MFA is enrolled.
    pub code: Option<String>,
    /// Accept recovery codes too: Python's `recovery_code_model` given.
    /// `false` (default) accepts TOTP codes only.
    pub recovery_codes: bool,
    /// Failure budget of the factor, keyed `mfa:<user_id>`.
    pub throttle: Option<Arc<AttemptThrottle>>,
}

/// The keyword arguments of [`UserAuthService::mfa_verify`] and
/// [`UserAuthService::mfa_disable`].
#[derive(Debug, Clone, Default)]
pub struct MfaVerifyOptions {
    /// Failure budget of the factor, keyed `mfa:<user_id>`: reserved before
    /// the code is checked, reset on success. `None` leaves it unthrottled.
    pub throttle: Option<Arc<AttemptThrottle>>,
}

/// The keyword arguments of [`UserAuthService::change_password_with_mfa`].
#[derive(Debug, Clone)]
pub struct ChangePasswordWithMfaOptions {
    /// Accept recovery codes too. `false` (default) accepts TOTP codes only.
    pub recovery_codes: bool,
    /// Revoke every session of the user (default).
    pub revoke_sessions: bool,
    /// Failure budget of the factor, keyed `mfa:<user_id>`.
    pub throttle: Option<Arc<AttemptThrottle>>,
}

impl Default for ChangePasswordWithMfaOptions {
    fn default() -> Self {
        Self {
            recovery_codes: false,
            revoke_sessions: true,
            throttle: None,
        }
    }
}

/// The three `MFAMixin` columns of `U`, when it has them.
struct MfaColumns<C> {
    secret: C,
    enabled_at: C,
    last_step: C,
}

fn mfa_columns<U: AuthUserModel>() -> Option<MfaColumns<U::Column>> {
    Some(MfaColumns {
        secret: column_named::<U>("totp_secret")?,
        enabled_at: column_named::<U>("totp_enabled_at")?,
        last_step: column_named::<U>("totp_last_step")?,
    })
}

fn unauthorized(message: &str) -> AppError {
    UnauthorizedException {
        message: Some(message.to_owned()),
        ..UnauthorizedException::default()
    }
    .into()
}

fn validation(message: &str) -> AppError {
    ValidationException {
        message: Some(message.to_owned()),
        ..ValidationException::default()
    }
    .into()
}

impl<U: AuthUserModel> UserAuthService<U> {
    /// The staged secret, when `U` has the columns and one is set.
    fn totp_secret(user: &U::Model) -> Option<String> {
        mfa_columns::<U>()?;
        user_text_column::<U>(user, "totp_secret").filter(|secret| !secret.is_empty())
    }

    /// Whether the factor is active in the columns, kill-switch aside:
    /// Python's `user.totp_secret and user.totp_enabled_at`.
    fn mfa_active(user: &U::Model) -> bool {
        mfa_columns::<U>().is_some_and(|columns| {
            user_datetime::<U>(user, columns.enabled_at).is_some()
                && Self::totp_secret(user).is_some()
        })
    }

    /// Whether `user` finished enrollment: Python's `is_mfa_enrolled`.
    ///
    /// `false` when `AUTH_MFA_ENABLED` is off (the kill-switch keeps the
    /// login single-step), when the user table has no `MFAMixin` columns,
    /// and without the `mfa` feature, where no code can be checked.
    #[must_use]
    pub fn is_mfa_enrolled(&self, user: &U::Model) -> bool {
        cfg!(feature = "mfa")
            && self.auth_settings().auth_mfa_enabled
            && mfa_columns::<U>()
                .is_some_and(|columns| user_datetime::<U>(user, columns.enabled_at).is_some())
    }

    /// The short-lived JWT bridging step one and step two of a login:
    /// Python's `issue_mfa_token`.
    ///
    /// Its `typ` (`mfa`) keeps a route guard from taking it as an access
    /// token. `amr` names what step one proved (`["pwd"]` after the
    /// password, `["email"]` after a link, `["ext"]` after a social login);
    /// [`second_factor_amr`](Self::second_factor_amr) reads it back. `None`
    /// or empty leaves the claim out.
    #[must_use]
    pub fn issue_mfa_token(&self, user: &U::Model, amr: Option<&[String]>) -> String {
        let mut claims: Map<String, Json> = Map::new();
        claims.insert("sub".to_owned(), Json::from(user_id::<U>(user).to_string()));
        claims.insert("purpose".to_owned(), Json::from(MFA_PENDING_PURPOSE));
        claims.insert("typ".to_owned(), Json::from(MFA_TOKEN_TYPE));
        if let Some(methods) = amr.filter(|methods| !methods.is_empty()) {
            claims.insert(AMR_CLAIM.to_owned(), Json::from(methods.to_vec()));
        }
        self.jwt().encode_at(
            &claims,
            Some(TimeDelta::seconds(
                self.auth_settings().auth_mfa_token_ttl_seconds,
            )),
            self.now(),
        )
    }

    /// The `amr` of the session `POST /auth/mfa/verify` opens: Python's
    /// `second_factor_amr`.
    ///
    /// The step-one methods of `mfa_token`, then `otp`: a password login
    /// becomes `["pwd", "otp"]`. A token without the claim falls back to
    /// `["pwd"]` as step one. Call it after
    /// [`mfa_verify`](Self::mfa_verify) accepted the token.
    #[must_use]
    pub fn second_factor_amr(&self, mfa_token: &str) -> Vec<String> {
        let first: Vec<String> = self
            .jwt()
            .decode_at(mfa_token, self.now())
            .ok()
            .and_then(|claims| token_amr(&claims))
            .filter(|methods| !methods.is_empty())
            .unwrap_or_else(Self::password_amr);
        first
            .into_iter()
            .filter(|method| method != AMR_OTP)
            .chain(std::iter::once(AMR_OTP.to_owned()))
            .collect()
    }

    /// The TOTP helper of the service: `AUTH_MFA_ISSUER`, on the service
    /// clock.
    #[cfg(feature = "mfa")]
    #[must_use]
    pub fn totp(&self) -> crate::auth::TotpHelper {
        let clock = Arc::clone(&self.inner.clock);
        crate::auth::TotpHelper::new(self.auth_settings().auth_mfa_issuer.clone())
            .with_clock(move || clock().timestamp())
    }

    /// Stage a fresh TOTP secret and recovery codes for `user`: Python's
    /// `mfa_enroll`.
    ///
    /// Returns `(secret, provisioning_uri, recovery_codes)`, to show the
    /// user exactly once; only the digest of each code is stored. MFA is
    /// not active until [`mfa_confirm`](Self::mfa_confirm). Enrolling over
    /// a pending enrollment replaces the secret and the codes; over an
    /// active one it is refused (the column decides, kill-switch aside).
    ///
    /// # Errors
    ///
    /// `409 MFA_ALREADY_ENROLLED` over an active factor; a `500` when the
    /// user table has no `MFAMixin` columns (Python's `TypeError`).
    #[cfg(feature = "mfa")]
    pub async fn mfa_enroll(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
    ) -> Result<(String, String, Vec<String>), AppError> {
        let Some(columns) = mfa_columns::<U>() else {
            return Err(misuse(&format!(
                "{} has no MFA columns; declare the user table with #[model(..., user, mfa)] and migrate before enrolling MFA.",
                U::MODEL_NAME
            )));
        };
        if user_datetime::<U>(user, columns.enabled_at).is_some() {
            return Err(MfaAlreadyEnrolledException.into());
        }
        let secret: String = (self.inner.totp_secret_factory)();
        let provisioning: String = self
            .totp()
            .provisioning_uri(&secret, &user_email::<U>(user));
        let id: Uuid = user_id::<U>(user);
        RecoveryCode::delete_many()
            .filter(RecoveryColumn::UserId.eq(id))
            .exec(session.transaction().await?)
            .await?;
        let count: i64 = self.auth_settings().auth_mfa_recovery_codes_count;
        let mut plaintexts: Vec<String> = Vec::new();
        for _ in 0..count {
            let (plain, digest): (String, String) = self.new_opaque_token(RECOVERY_CODE_BYTES);
            plaintexts.push(plain);
            RecoveryActive {
                id: ActiveValue::Set(self.new_id()),
                is_active: ActiveValue::Set(true),
                created_at: ActiveValue::Set(self.now()),
                updated_at: ActiveValue::Set(self.now()),
                user_id: ActiveValue::Set(id),
                code_hash: ActiveValue::Set(digest),
                used_at: ActiveValue::Set(None),
            }
            .insert(session.transaction().await?)
            .await?;
        }
        self.update_user(
            session,
            id,
            vec![
                (columns.secret, Some(secret.clone()).into()),
                (columns.last_step, Option::<i32>::None.into()),
            ],
        )
        .await?;
        Ok((secret, provisioning, plaintexts))
    }

    /// Turn MFA on once the user proves they read the QR: Python's
    /// `mfa_confirm`.
    ///
    /// The accepted step is spent, so the confirming code cannot open the
    /// first login. By default every session of the user is revoked in the
    /// same transaction; the bundled route then issues the caller a pair
    /// stamped `["pwd", "otp"]`.
    ///
    /// # Errors
    ///
    /// `409 MFA_ALREADY_ENROLLED` when MFA is already active (checked
    /// before the code); `422` `"MFA not initialized — call enroll first"`
    /// without a staged secret; `429 MFA_THROTTLED` past the budget; `401`
    /// `"invalid MFA code"` for a wrong or spent code.
    pub async fn mfa_confirm(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        code: &str,
        options: MfaConfirmOptions,
    ) -> Result<(), AppError> {
        if let Some(columns) = mfa_columns::<U>()
            && user_datetime::<U>(user, columns.enabled_at).is_some()
        {
            return Err(MfaAlreadyEnrolledException.into());
        }
        let (Some(columns), Some(_)) = (mfa_columns::<U>(), Self::totp_secret(user)) else {
            return Err(validation("MFA not initialized — call enroll first"));
        };
        self.second_factor(session, user, code, false, options.throttle.as_deref())
            .await?;
        let id: Uuid = user_id::<U>(user);
        self.update_user(session, id, vec![(columns.enabled_at, self.now().into())])
            .await?;
        if options.revoke_sessions {
            self.revoke_user_sessions(session, id).await?;
        }
        Ok(())
    }

    /// Demand fresh proof of the account's factors before a sensitive
    /// change: Python's `reauthenticate`.
    ///
    /// The password first; then, when MFA is enrolled, a code, spent as at
    /// login. Without MFA the code is ignored. Returns the account as
    /// stored.
    ///
    /// # Errors
    ///
    /// `401` `"current password is incorrect"`; `401` `"invalid MFA code"`
    /// for a missing, wrong or spent code; `429 MFA_THROTTLED` past the
    /// budget, before the code is checked.
    pub async fn reauthenticate(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        current_password: &str,
        options: ReauthenticateOptions,
    ) -> Result<U::Model, AppError> {
        if !self
            .passwords()
            .verify(current_password, &user_hashed_password::<U>(user))
        {
            return Err(unauthorized("current password is incorrect"));
        }
        let user: U::Model = self.get_user(session, user_id::<U>(user)).await?;
        if !self.is_mfa_enrolled(&user) {
            return Ok(user);
        }
        let Some(code) = options.code else {
            return Err(unauthorized("invalid MFA code"));
        };
        self.second_factor(
            session,
            &user,
            &code,
            options.recovery_codes,
            options.throttle.as_deref(),
        )
        .await?;
        Ok(user)
    }

    /// Switch MFA off on the password and an active code: Python's
    /// `mfa_disable`.
    ///
    /// The sessions and passkeys stay: the owner proved both factors.
    ///
    /// # Errors
    ///
    /// `401` `"invalid password"`; `422` `"MFA not active"`; `401`
    /// `"invalid MFA code"`; `429 MFA_THROTTLED` with a spent budget.
    pub async fn mfa_disable(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        password: &str,
        code: &str,
        options: MfaVerifyOptions,
    ) -> Result<(), AppError> {
        if !self
            .passwords()
            .verify(password, &user_hashed_password::<U>(user))
        {
            return Err(unauthorized("invalid password"));
        }
        if !Self::mfa_active(user) {
            return Err(validation("MFA not active"));
        }
        self.second_factor(session, user, code, true, options.throttle.as_deref())
            .await?;
        self.mfa_reset(
            session,
            user,
            MfaResetOptions {
                revoke_sessions: false,
                revoke_passkeys: false,
            },
        )
        .await?;
        Ok(())
    }

    /// Switch MFA off without proof: the operator's recovery path, Python's
    /// `mfa_reset`. Keep it behind an operator boundary.
    ///
    /// Clears the secret, `totp_enabled_at` and `totp_last_step`, deletes
    /// every recovery code and, by default, every passkey and session of
    /// the user. Returns how many sessions were revoked.
    ///
    /// # Errors
    ///
    /// `422` `"MFA not active"`; a store's error.
    pub async fn mfa_reset(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        options: MfaResetOptions,
    ) -> Result<u64, AppError> {
        let (Some(columns), true) = (mfa_columns::<U>(), Self::mfa_active(user)) else {
            return Err(validation("MFA not active"));
        };
        let id: Uuid = user_id::<U>(user);
        self.update_user(
            session,
            id,
            vec![
                (columns.secret, Option::<String>::None.into()),
                (columns.enabled_at, Value::ChronoDateTimeUtc(None)),
                (columns.last_step, Option::<i32>::None.into()),
            ],
        )
        .await?;
        RecoveryCode::delete_many()
            .filter(RecoveryColumn::UserId.eq(id))
            .exec(session.transaction().await?)
            .await?;
        if options.revoke_passkeys {
            self.revoke_user_passkeys(session, id).await?;
        }
        if options.revoke_sessions {
            return self.revoke_user_sessions(session, id).await;
        }
        Ok(0)
    }

    /// Step two of the login: swap the `mfa_token` and a code for the
    /// account. Python's `mfa_verify`; the caller mints the pair.
    ///
    /// Stamps `last_login_at`. The throttle key is the account, not the
    /// token, so a fresh login does not refill the budget.
    ///
    /// # Errors
    ///
    /// `401` `"invalid MFA token"` (bad, expired or foreign token, gone or
    /// inactive account), `401` `"MFA not enrolled"`, `401` `"invalid MFA
    /// code"`, `429 MFA_THROTTLED`.
    pub async fn mfa_verify(
        &self,
        session: &mut AuthSession,
        mfa_token: &str,
        code: &str,
        options: MfaVerifyOptions,
    ) -> Result<U::Model, AppError> {
        let invalid = || unauthorized("invalid MFA token");
        let claims: Map<String, Json> = self
            .jwt()
            .decode_at(mfa_token, self.now())
            .map_err(|_| invalid())?;
        if claims.get("purpose").and_then(Json::as_str) != Some(MFA_PENDING_PURPOSE) {
            return Err(invalid());
        }
        let id: Uuid = claims
            .get("sub")
            .and_then(Json::as_str)
            .and_then(|subject| Uuid::parse_str(subject).ok())
            .ok_or_else(invalid)?;
        let user: U::Model = self
            .find_user(session.transaction().await?, id)
            .await?
            .filter(|user| user_is_active::<U>(user))
            .ok_or_else(invalid)?;
        if !self.is_mfa_enrolled(&user) {
            return Err(unauthorized("MFA not enrolled"));
        }
        self.second_factor(session, &user, code, true, options.throttle.as_deref())
            .await?;
        self.update_user(
            session,
            id,
            vec![(U::last_login_at_column(), self.now().into())],
        )
        .await
    }

    /// Replace the password of an MFA account on proof of the factor:
    /// Python's `change_password_with_mfa`.
    ///
    /// Cheapest check first, factor spent last: MFA must be enrolled, then
    /// the new password must pass the policy, and only then is `code`
    /// checked, so a refused password never burns a recovery code. Not a
    /// login: no pair, `last_login_at` untouched. Sessions are revoked by
    /// default.
    ///
    /// # Errors
    ///
    /// `422 MFA_NOT_ENROLLED`; the password-policy `422`; `429
    /// MFA_THROTTLED`; `401` `"invalid MFA code"`.
    pub async fn change_password_with_mfa(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        code: &str,
        new_password: &str,
        options: ChangePasswordWithMfaOptions,
    ) -> Result<U::Model, AppError> {
        if !self.is_mfa_enrolled(user) {
            return Err(MfaNotEnrolledException.into());
        }
        self.enforce_password_policy(new_password)?;
        let id: Uuid = user_id::<U>(user);
        let user: U::Model = self.get_user(session, id).await?;
        self.second_factor(
            session,
            &user,
            code,
            options.recovery_codes,
            options.throttle.as_deref(),
        )
        .await?;
        let hashed: String = self
            .passwords()
            .hash(new_password)
            .map_err(|violation| misuse(&violation.message))?;
        let user: U::Model = self
            .update_user(
                session,
                id,
                vec![(U::hashed_password_column(), hashed.into())],
            )
            .await?;
        if options.revoke_sessions {
            self.revoke_user_sessions(session, id).await?;
        }
        Ok(user)
    }

    /// Check `code` under the `mfa:<user_id>` budget and refuse a wrong
    /// one with `401 "invalid MFA code"`.
    async fn second_factor(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        code: &str,
        recovery_codes: bool,
        throttle: Option<&AttemptThrottle>,
    ) -> Result<(), AppError> {
        if self
            .spend_second_factor(session, user, code, recovery_codes, throttle)
            .await?
        {
            Ok(())
        } else {
            Err(unauthorized("invalid MFA code"))
        }
    }

    /// Spend `code` under the `mfa:<user_id>` budget: reserve an attempt,
    /// verify, reset on success. `Ok(false)` for a wrong code.
    async fn spend_second_factor(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        code: &str,
        recovery_codes: bool,
        throttle: Option<&AttemptThrottle>,
    ) -> Result<bool, AppError> {
        let key: String = format!("mfa:{}", user_id::<U>(user));
        if let Some(throttle) = throttle {
            let attempt: ThrottleStatus = throttle.hit(&key).await?;
            if attempt.attempts > throttle.max_attempts {
                return Err(MfaThrottledException {
                    message: Some(MfaThrottledException::MESSAGE.to_owned()),
                    retry_after_seconds: Some(attempt.retry_after_seconds),
                }
                .into());
            }
        }
        let accepted: bool = if recovery_codes {
            self.verify_mfa_code(session, user, code).await?
        } else {
            self.claim_totp_step(session, user, code).await?
        };
        if accepted && let Some(throttle) = throttle {
            throttle.reset(&key).await?;
        }
        Ok(accepted)
    }

    /// Accept `code` as a TOTP code at most once: Python's
    /// `_claim_totp_step`.
    ///
    /// The step the code belongs to is written to `totp_last_step` by one
    /// conditional `UPDATE` that matches only while the stored step is
    /// `NULL` or older; the row count is the verdict, so a replayed or
    /// older code is refused even by a caller holding a stale row. `false`
    /// without a secret, without a matching step, or without the `mfa`
    /// feature. The caller owns the commit.
    ///
    /// # Errors
    ///
    /// A `500` when the stored secret is not base32, or on a database
    /// failure.
    pub async fn claim_totp_step(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        code: &str,
    ) -> Result<bool, AppError> {
        let (Some(columns), Some(secret)) = (mfa_columns::<U>(), Self::totp_secret(user)) else {
            return Ok(false);
        };
        #[cfg(not(feature = "mfa"))]
        {
            let _ = (session, code, columns, secret);
            Ok(false)
        }
        #[cfg(feature = "mfa")]
        {
            let step: Option<i64> = self
                .totp()
                .matching_step(
                    &secret,
                    code,
                    crate::auth::TotpVerifyOptions {
                        window: self.auth_settings().auth_mfa_verify_window,
                    },
                )
                .map_err(|error| misuse(&format!("TOTP secret unreadable: {error}")))?;
            let Some(stored) = step.and_then(|step| i32::try_from(step).ok()) else {
                return Ok(false);
            };
            let claimed: u64 = U::update_many()
                .col_expr(columns.last_step, Expr::value(stored))
                .col_expr(U::updated_at_column(), Expr::value(self.now()))
                .filter(U::id_column().eq(user_id::<U>(user)))
                .filter(
                    Condition::any()
                        .add(columns.last_step.is_null())
                        .add(columns.last_step.lt(stored)),
                )
                .exec(session.transaction().await?)
                .await?
                .rows_affected;
            Ok(claimed == 1)
        }
    }

    /// Check `code` as a TOTP code, then as an unused recovery code, and
    /// spend what matches: Python's `_verify_mfa_code`.
    ///
    /// The recovery code is spent by one conditional `UPDATE ... WHERE
    /// used_at IS NULL`, so two requests racing with the same code cannot
    /// both pass (D11).
    ///
    /// # Errors
    ///
    /// As [`claim_totp_step`](Self::claim_totp_step).
    pub async fn verify_mfa_code(
        &self,
        session: &mut AuthSession,
        user: &U::Model,
        code: &str,
    ) -> Result<bool, AppError> {
        if self.claim_totp_step(session, user, code).await? {
            return Ok(true);
        }
        let now = self.now();
        let spent: u64 = RecoveryCode::update_many()
            .col_expr(RecoveryColumn::UsedAt, Expr::value(now))
            .col_expr(RecoveryColumn::UpdatedAt, Expr::value(now))
            .filter(RecoveryColumn::UserId.eq(user_id::<U>(user)))
            .filter(RecoveryColumn::CodeHash.eq(hash_opaque_token(strip(code))))
            .filter(RecoveryColumn::UsedAt.is_null())
            .exec(session.transaction().await?)
            .await?
            .rows_affected;
        Ok(spent == 1)
    }
}

/// The bundled flow's [`SecondFactor`]: what `POST /password-change` and
/// `POST /email-recovery/request` check for an enrolled account.
///
/// `is_enrolled` is [`UserAuthService::is_mfa_enrolled`]; `verify` takes a
/// TOTP code or an unused recovery code under the `mfa:<user_id>` budget,
/// the same one `/mfa/verify` spends, as Python's `reauthenticate` with
/// `recovery_code_model` and `mfa_throttle`. `make_auth_router` installs it
/// when [`AuthRouterOptions::second_factor`](crate::auth::router::AuthRouterOptions::second_factor)
/// is `None`.
pub struct MfaSecondFactor<U: AuthUserModel> {
    service: UserAuthService<U>,
    throttle: Option<Arc<AttemptThrottle>>,
}

impl<U: AuthUserModel> MfaSecondFactor<U> {
    /// The second factor of `service`, counted on `throttle` (`None`: no
    /// budget).
    #[must_use]
    pub fn new(service: UserAuthService<U>, throttle: Option<Arc<AttemptThrottle>>) -> Self {
        Self { service, throttle }
    }
}

impl<U: AuthUserModel> fmt::Debug for MfaSecondFactor<U> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MfaSecondFactor")
            .field("throttle", &self.throttle.is_some())
            .finish_non_exhaustive()
    }
}

impl<U: AuthUserModel> SecondFactor<U::Model> for MfaSecondFactor<U> {
    fn is_enrolled(&self, user: &U::Model) -> bool {
        self.service.is_mfa_enrolled(user)
    }

    fn verify<'a>(
        &'a self,
        session: &'a mut AuthSession,
        user: &'a U::Model,
        code: &'a str,
    ) -> BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(self.service.spend_second_factor(
            session,
            user,
            code,
            true,
            self.throttle.as_deref(),
        ))
    }
}
