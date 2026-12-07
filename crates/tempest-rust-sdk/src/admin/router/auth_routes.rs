//! Sign-in, sign-out and the second factor: Python's `/login`,
//! `/logout` and `/mfa` routes.

use std::sync::Arc;

use axum::Router;
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::get;
use chrono::{DateTime, Utc};
use minijinja::Value;
use minijinja::value::Serde;

use super::{
    AdminError, AdminResult, AdminState, Context, Incoming, Params, endpoint, none, redirect,
};
use crate::admin::auth::{AdminAuthBackend, AdminAuthError};
use crate::admin::session::AdminSession;
use crate::api::get_client_ip_from_scope;
use crate::throttle::{ThrottleStatus, login_throttle_key};

/// `datetime.now(tz=UTC).timestamp()`.
fn timestamp(now: DateTime<Utc>) -> f64 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a POSIX timestamp fits a float, as in Python"
    )]
    let seconds: f64 = now.timestamp() as f64;
    seconds + f64::from(now.timestamp_subsec_micros()) / 1e6
}

fn throttle_failed<E: std::fmt::Display>(error: E) -> AdminError {
    tracing::error!(%error, "admin throttle failed");
    AdminError::Internal
}

impl<B: AdminAuthBackend> AdminState<B> {
    /// A fresh session for `principal`: csrf token minted first, then the
    /// session id, as Python's dataclass evaluates them.
    fn new_session(&self, principal: &B::Principal, mfa_pending: bool) -> AdminSession {
        let csrf_token: String = self.token(32);
        AdminSession {
            principal_id: self.backend.principal_id(principal),
            issued_at: timestamp(self.now()),
            csrf_token,
            mfa_pending,
            session_id: self.token(16),
            credential_digest: self.credential_digest(principal),
        }
    }

    /// Python's `_render_login`: the login page with a CSRF token, its
    /// cookie (re)attached.
    fn render_login(
        &self,
        incoming: &Incoming,
        error: Option<String>,
        status: StatusCode,
    ) -> AdminResult {
        let token: String = self
            .login_csrf
            .current(&incoming.headers)
            .unwrap_or_else(|| self.token(32));
        let context: Context = Context::from([
            ("user", none()),
            ("error", error.map_or_else(none, Value::from)),
            ("csrf_token", Value::from(token.clone())),
        ]);
        let mut response: Response = self.render(incoming, "login.html", context, status, None)?;
        self.login_csrf.attach(response.headers_mut(), &token);
        Ok(response)
    }

    fn login_throttled(&self, incoming: &Incoming, status: ThrottleStatus) -> AdminResult {
        let mut blocked: Response = self.render_login(
            incoming,
            Some(self.text("login.error.throttled")),
            StatusCode::TOO_MANY_REQUESTS,
        )?;
        if let Ok(value) = HeaderValue::from_str(&status.retry_after_seconds.max(1).to_string()) {
            blocked.headers_mut().insert(RETRY_AFTER, value);
        }
        Ok(blocked)
    }

    fn render_mfa(
        &self,
        incoming: &Incoming,
        session: &AdminSession,
        error: Option<String>,
        status: StatusCode,
    ) -> AdminResult {
        let context: Context = Context::from([
            ("user", none()),
            (
                "session",
                Value::from(Serde(std::collections::BTreeMap::from([(
                    "csrf_token",
                    session.csrf_token.clone(),
                )]))),
            ),
            ("error", error.map_or_else(none, Value::from)),
        ]);
        self.render(incoming, "mfa.html", context, status, None)
    }
}

/// Hosts a browser trusts over plain `http`: Python's `LOOPBACK_HOSTNAMES`.
const LOOPBACK_HOSTNAMES: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// The host name of an absolute URL, as Starlette's `URL.hostname`: no
/// port, no IPv6 brackets, lowercase.
fn hostname(url: &str) -> String {
    let authority: &str = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split('/')
        .next()
        .unwrap_or_default();
    let host: &str = match authority.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    host.to_lowercase()
}

/// The login page. With `Secure` cookies served over `http` to a host that
/// is not loopback, the browser drops the cookies, so a warning is logged,
/// as Python's `login_form` logs it.
async fn login_form<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _: Params,
) -> AdminResult {
    let host: String = hostname(&incoming.url_base);
    if state.store.secure
        && incoming.url_base.starts_with("http://")
        && !LOOPBACK_HOSTNAMES.contains(&host.as_str())
    {
        tracing::warn!(
            "Admin login page served over http on {host} with Secure cookies: the form posts to http:// and the \
             browser flags it as not secure. Behind a TLS-terminating proxy, set SERVER_PUBLIC_SCHEME=https and add \
             PublicSchemeMiddleware."
        );
    }
    state.render_login(&incoming, None, StatusCode::OK)
}

/// How a password attempt ended.
enum LoginOutcome<P> {
    Throttled(ThrottleStatus),
    Refused(AdminAuthError),
    Signed(P),
}

async fn login_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _: Params,
) -> AdminResult {
    let fields: Vec<String> = incoming.require_form(&["identifier", "password"])?;
    let (identifier, password) = (&fields[0], &fields[1]);
    let csrf_token: &str = incoming.form_field("csrf_token").unwrap_or_default();
    if !state.login_csrf.verify(&incoming.headers, csrf_token) {
        return state.render_login(
            &incoming,
            Some(state.text("login.error.csrf")),
            StatusCode::FORBIDDEN,
        );
    }
    let ip_key: String = format!(
        "admin-login-ip:{}",
        get_client_ip_from_scope(
            &incoming.headers,
            &incoming.extensions,
            state.trusted_ip_header.as_deref()
        )
    );
    if let Some(throttle) = &state.login_ip_throttle {
        let status: ThrottleStatus = throttle.hit(&ip_key).await.map_err(throttle_failed)?;
        if status.attempts > throttle.max_attempts {
            return state.login_throttled(&incoming, status);
        }
    }
    let identifier_key: String = login_throttle_key(identifier);
    let outcome: Result<LoginOutcome<B::Principal>, AdminError> = async {
        if let Some(throttle) = &state.login_throttle {
            let status: ThrottleStatus = throttle
                .hit(&identifier_key)
                .await
                .map_err(throttle_failed)?;
            if status.attempts > throttle.max_attempts {
                return Ok(LoginOutcome::Throttled(status));
            }
        }
        Ok(
            match state
                .backend
                .authenticate(&state.db, identifier, password, state.now())
                .await?
            {
                Ok(principal) => LoginOutcome::Signed(principal),
                Err(refused) => LoginOutcome::Refused(refused),
            },
        )
    }
    .await;
    let failed: bool = matches!(outcome, Ok(LoginOutcome::Refused(_)));
    if !failed && let Some(throttle) = &state.login_ip_throttle {
        throttle.release(&ip_key).await.map_err(throttle_failed)?;
    }
    let principal: B::Principal = match outcome? {
        LoginOutcome::Throttled(status) => return state.login_throttled(&incoming, status),
        LoginOutcome::Refused(refused) => {
            let status: StatusCode =
                StatusCode::from_u16(refused.status_code).unwrap_or(StatusCode::UNAUTHORIZED);
            return state.render_login(&incoming, Some(refused.message), status);
        }
        LoginOutcome::Signed(principal) => principal,
    };
    if let Some(throttle) = &state.login_throttle {
        throttle
            .reset(&identifier_key)
            .await
            .map_err(throttle_failed)?;
    }
    let pending: bool = state.backend.mfa_enabled(&principal);
    let session: AdminSession = state.new_session(&principal, pending);
    let target: String = if pending {
        format!("{}/mfa", state.prefix)
    } else {
        format!("{}/", state.prefix)
    };
    let mut response: Response = redirect(&target);
    state.store.save(response.headers_mut(), &session);
    state.login_csrf.clear(response.headers_mut());
    Ok(response)
}

async fn logout<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _: Params,
) -> AdminResult {
    let csrf_token: String = incoming.require_form(&["csrf_token"])?.remove(0);
    let session: Option<AdminSession> = state.store.load(&incoming.headers);
    if let Some(current) = &session {
        AdminState::<B>::check_csrf(current, &csrf_token)?;
        state.revocations.revoke(current).await;
    }
    let mut response: Response = redirect(&format!("{}/login", state.prefix));
    state.store.clear(response.headers_mut());
    Ok(response)
}

async fn mfa_challenge<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _: Params,
) -> AdminResult {
    let Some(session) = state.load_session(&incoming.headers).await else {
        return Ok(redirect(&format!("{}/login", state.prefix)));
    };
    if !session.mfa_pending {
        return Ok(redirect(&format!("{}/", state.prefix)));
    }
    state.render_mfa(&incoming, &session, None, StatusCode::OK)
}

async fn mfa_submit<B: AdminAuthBackend>(
    state: Arc<AdminState<B>>,
    incoming: Incoming,
    _: Params,
) -> AdminResult {
    let fields: Vec<String> = incoming.require_form(&["code", "csrf_token"])?;
    let (code, csrf_token) = (&fields[0], &fields[1]);
    let login: String = format!("{}/login", state.prefix);
    let Some(session) = state
        .load_session(&incoming.headers)
        .await
        .filter(|session| session.mfa_pending)
    else {
        return Ok(redirect(&login));
    };
    AdminState::<B>::check_csrf(&session, csrf_token)?;
    let principal: Option<B::Principal> = state
        .backend
        .load_principal(&state.db, &session.principal_id)
        .await?;
    let Some(principal) =
        principal.filter(|principal| state.credential_matches(&session, principal))
    else {
        return Ok(redirect(&login));
    };
    let throttle_key: String = format!("admin-mfa:{}", session.principal_id);
    let attempt: ThrottleStatus = state
        .mfa_throttle
        .hit(&throttle_key)
        .await
        .map_err(throttle_failed)?;
    if attempt.attempts > state.mfa_throttle.max_attempts {
        let mut blocked: Response = state.render_mfa(
            &incoming,
            &session,
            Some(state.text("mfa.error.throttled")),
            StatusCode::TOO_MANY_REQUESTS,
        )?;
        if let Ok(value) = HeaderValue::from_str(&attempt.retry_after_seconds.to_string()) {
            blocked.headers_mut().insert(RETRY_AFTER, value);
        }
        return Ok(blocked);
    }
    if !state
        .backend
        .claim_mfa_step(&state.db, &principal, code, state.now())
        .await?
    {
        return state.render_mfa(
            &incoming,
            &session,
            Some(state.text("mfa.error.invalid")),
            StatusCode::UNAUTHORIZED,
        );
    }
    state
        .mfa_throttle
        .reset(&throttle_key)
        .await
        .map_err(throttle_failed)?;
    let upgraded: AdminSession = AdminSession {
        principal_id: session.principal_id.clone(),
        ..state.new_session(&principal, false)
    };
    let mut response: Response = redirect(&format!("{}/", state.prefix));
    state.store.save(response.headers_mut(), &upgraded);
    Ok(response)
}

/// The sign-in routes.
pub(super) fn routes<B: AdminAuthBackend>(prefix: &str, state: &Arc<AdminState<B>>) -> Router {
    Router::new()
        .route(
            &format!("{prefix}/login"),
            get(endpoint(state, login_form::<B>)).post(endpoint(state, login_submit::<B>)),
        )
        .route(
            &format!("{prefix}/logout"),
            axum::routing::post(endpoint(state, logout::<B>)),
        )
        .route(
            &format!("{prefix}/mfa"),
            get(endpoint(state, mfa_challenge::<B>)).post(endpoint(state, mfa_submit::<B>)),
        )
}

#[cfg(test)]
mod tests {
    use super::hostname;

    #[test]
    fn hostname_drops_the_port_and_the_brackets() {
        assert_eq!(hostname("http://Example.COM:8000/admin"), "example.com");
        assert_eq!(hostname("http://[::1]:8000/admin"), "::1");
        assert_eq!(hostname("http://127.0.0.1/admin"), "127.0.0.1");
        assert_eq!(hostname("http://testserver"), "testserver");
    }
}
