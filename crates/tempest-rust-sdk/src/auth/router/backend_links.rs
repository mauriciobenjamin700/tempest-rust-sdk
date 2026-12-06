//! The backend-rendered link pages of
//! [`make_auth_router`](super::make_auth_router), mounted with
//! `AUTH_BACKEND_LINKS`: `GET /activate/{token}`,
//! `GET`/`POST /password-reset/{token}`, `GET /email-change/{token}` and
//! `GET /email-verify/{token}`, each an HTML page instead of JSON.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::IntoResponse;
use axum::routing::get;
use serde_json::{Value, json};

use super::RouterState;
use super::handlers::{Answer, AuthHandler, Reply, handler, service};
use crate::auth::exceptions::{AuthExceptionArgs, AuthExceptions};
use crate::auth::locale::auth_page_message;
use crate::auth::page_support::{
    html_response, is_refusal, page_locale, read_form_fields, render_page, status_of,
};
use crate::auth::service::{AuthSession, AuthUserModel, UserAuthService};
use crate::db::UserTokenPurposeEnum;
use crate::exceptions::AppError;
use crate::settings::{AuthLocale, AuthSettings};

/// Mount the link pages under `prefix`, on the paths the JSON routes
/// already use for `POST`.
pub(super) fn mount<U: AuthUserModel>(
    router: Router,
    state: &Arc<RouterState<U>>,
    prefix: &str,
) -> Router {
    router
        .route(
            &format!("{prefix}/activate/{{token}}"),
            get(activate(state)),
        )
        .route(
            &format!("{prefix}/password-reset/{{token}}"),
            get(password_reset_form(state)).post(password_reset_submit(state)),
        )
        .route(
            &format!("{prefix}/email-change/{{token}}"),
            get(email_change(state)),
        )
        .route(
            &format!("{prefix}/email-verify/{{token}}"),
            get(email_verify(state)),
        )
}

/// The `{token}` of the path.
async fn token(parts: &mut Parts) -> Result<String, Reply> {
    let Path(token): Path<String> =
        <Path<String> as axum::extract::FromRequestParts<()>>::from_request_parts(parts, &())
            .await
            .map_err(|rejection: axum::extract::rejection::PathRejection| {
                Reply(rejection.into_response())
            })?;
    Ok(token)
}

fn settings<U: AuthUserModel>(state: &RouterState<U>) -> &AuthSettings {
    service(state).auth_settings()
}

fn exceptions<U: AuthUserModel>(state: &RouterState<U>) -> &AuthExceptions {
    service(state).exceptions()
}

/// The page language, before the account is known or with it.
fn locale<U: AuthUserModel>(
    state: &RouterState<U>,
    parts: &Parts,
    user: Option<&U::Model>,
) -> AuthLocale {
    let context: Option<Value> = user.map(|user| service(state).user_context(user));
    page_locale(
        parts,
        context
            .as_ref()
            .and_then(|context| context["locale"].as_str()),
        settings(state).auth_default_locale,
    )
}

/// Render `template` as the answer.
fn page<U: AuthUserModel>(
    state: &RouterState<U>,
    template: &str,
    context: &Value,
    locale: AuthLocale,
    status: StatusCode,
) -> Answer {
    let html: String = render_page(&state.templates, template, context, locale)?;
    Ok(html_response(status, html))
}

/// One of the error pages: `400` for a bad link, the refusal's status for
/// an account that refuses e-mailed links. Python's `_render_error`.
fn error_page<U: AuthUserModel>(
    state: &RouterState<U>,
    template: &str,
    reason: &str,
    locale: AuthLocale,
    status: StatusCode,
) -> Answer {
    page(
        state,
        template,
        &json!({"reason": reason, "login_url": settings(state).auth_login_url}),
        locale,
        status,
    )
}

/// The success page of a link, about `user`.
fn success_page<U: AuthUserModel>(
    state: &RouterState<U>,
    parts: &Parts,
    template: &str,
    user: &U::Model,
) -> Answer {
    let context: Value = json!({
        "user": service(state).user_context(user),
        "login_url": settings(state).auth_login_url,
    });
    page(
        state,
        template,
        &context,
        locale(state, parts, Some(user)),
        StatusCode::OK,
    )
}

fn activate<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let token: String = token(&mut parts).await?;
            let early: AuthLocale = locale(&state, &parts, None);
            let template: &str = &settings(&state).auth_activation_error_template;
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = match service(&state).activate(&mut session, &token).await {
                Ok(user) => user,
                Err(error) if is_refusal(&error, exceptions(&state).invalid_token) => {
                    return error_page(
                        &state,
                        template,
                        &error.message,
                        early,
                        StatusCode::BAD_REQUEST,
                    );
                }
                Err(error) if is_refusal(&error, exceptions(&state).email_link_forbidden) => {
                    return error_page(&state, template, &error.message, early, status_of(&error));
                }
                Err(error) => return Err(error.into()),
            };
            session.commit().await?;
            success_page(
                &state,
                &parts,
                &settings(&state).auth_activation_success_template,
                &user,
            )
        })
    })
}

/// Whether a link lookup failed as Python's
/// `except (InvalidTokenException, NotFoundException)` catches it.
fn bad_link<U: AuthUserModel>(state: &RouterState<U>, error: &AppError) -> bool {
    is_refusal(error, exceptions(state).invalid_token) || error.status_code == 404
}

/// The reset form, about `user`, with `error` shown above it.
fn reset_form<U: AuthUserModel>(
    state: &RouterState<U>,
    parts: &Parts,
    token: &str,
    user: &U::Model,
    error: Option<&str>,
    status: StatusCode,
) -> Answer {
    let settings: &AuthSettings = settings(state);
    let context: Value = json!({
        "user": service(state).user_context(user),
        "form_action": format!("{}/password-reset/{token}", state.prefix),
        "min_length": settings.auth_password_min_length,
        "error": error,
        "login_url": settings.auth_login_url,
    });
    page(
        state,
        &settings.auth_password_reset_form_template,
        &context,
        locale(state, parts, Some(user)),
        status,
    )
}

/// Look up an unspent reset link without spending it.
async fn peek_reset<U: AuthUserModel>(
    service: &UserAuthService<U>,
    db: &sea_orm::DatabaseConnection,
    token: &str,
) -> Result<U::Model, AppError> {
    let mut session: AuthSession = AuthSession::new(db.clone());
    let (_, user) = service
        .peek_token(&mut session, token, UserTokenPurposeEnum::PasswordReset)
        .await?;
    Ok(user)
}

fn password_reset_form<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let token: String = token(&mut parts).await?;
            let early: AuthLocale = locale(&state, &parts, None);
            let template: &str = &settings(&state).auth_password_reset_error_template;
            let user: U::Model = match peek_reset(service(&state), &state.db, &token).await {
                Ok(user) => user,
                Err(error) if bad_link(&state, &error) => {
                    return error_page(
                        &state,
                        template,
                        &error.message,
                        early,
                        StatusCode::BAD_REQUEST,
                    );
                }
                Err(error) => return Err(error.into()),
            };
            if service(&state).email_link_refused(&user) {
                let refusal: AppError =
                    (exceptions(&state).email_link_forbidden)(AuthExceptionArgs::default());
                let late: AuthLocale = locale(&state, &parts, Some(&user));
                return error_page(
                    &state,
                    template,
                    &refusal.message,
                    late,
                    status_of(&refusal),
                );
            }
            reset_form(&state, &parts, &token, &user, None, StatusCode::OK)
        })
    })
}

fn password_reset_submit<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, fields): (Parts, HashMap<String, String>) =
                read_form_fields(request).await;
            let token: String = token(&mut parts).await?;
            let new_password: &str = fields.get("new_password").map_or("", String::as_str);
            let confirm_password: &str = fields.get("confirm_password").map_or("", String::as_str);
            let early: AuthLocale = locale(&state, &parts, None);
            let template: &str = &settings(&state).auth_password_reset_error_template;
            if new_password != confirm_password {
                let user: U::Model = match peek_reset(service(&state), &state.db, &token).await {
                    Ok(user) => user,
                    Err(error) if bad_link(&state, &error) => {
                        return error_page(
                            &state,
                            template,
                            &error.message,
                            early,
                            StatusCode::BAD_REQUEST,
                        );
                    }
                    Err(error) => return Err(error.into()),
                };
                let late: AuthLocale = locale(&state, &parts, Some(&user));
                return reset_form(
                    &state,
                    &parts,
                    &token,
                    &user,
                    auth_page_message(late, "passwords_do_not_match"),
                    StatusCode::BAD_REQUEST,
                );
            }
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let outcome: Result<U::Model, AppError> = service(&state)
                .confirm_password_reset(&mut session, &token, new_password, true, true)
                .await;
            let user: U::Model = match outcome {
                Ok(user) => user,
                Err(error) if bad_link(&state, &error) => {
                    return error_page(
                        &state,
                        template,
                        &error.message,
                        early,
                        StatusCode::BAD_REQUEST,
                    );
                }
                Err(error) if is_refusal(&error, exceptions(&state).email_link_forbidden) => {
                    return error_page(&state, template, &error.message, early, status_of(&error));
                }
                Err(error) if error.status_code == 422 => {
                    drop(session);
                    let user: U::Model = match peek_reset(service(&state), &state.db, &token).await
                    {
                        Ok(user) => user,
                        Err(peek) if bad_link(&state, &peek) => {
                            return error_page(
                                &state,
                                template,
                                &error.message,
                                early,
                                StatusCode::BAD_REQUEST,
                            );
                        }
                        Err(peek) => return Err(peek.into()),
                    };
                    return reset_form(
                        &state,
                        &parts,
                        &token,
                        &user,
                        Some(&error.message),
                        StatusCode::BAD_REQUEST,
                    );
                }
                Err(error) => return Err(error.into()),
            };
            session.commit().await?;
            success_page(
                &state,
                &parts,
                &settings(&state).auth_password_reset_success_template,
                &user,
            )
        })
    })
}

fn email_change<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let token: String = token(&mut parts).await?;
            let early: AuthLocale = locale(&state, &parts, None);
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = match service(&state)
                .confirm_email_change(&mut session, &token, true)
                .await
            {
                Ok(user) => user,
                Err(error)
                    if is_refusal(&error, exceptions(&state).invalid_token)
                        || error.status_code == 409 =>
                {
                    return error_page(
                        &state,
                        &settings(&state).auth_email_change_error_template,
                        &error.message,
                        early,
                        StatusCode::BAD_REQUEST,
                    );
                }
                Err(error) => return Err(error.into()),
            };
            session.commit().await?;
            success_page(
                &state,
                &parts,
                &settings(&state).auth_email_change_success_template,
                &user,
            )
        })
    })
}

fn email_verify<U: AuthUserModel>(state: &Arc<RouterState<U>>) -> impl AuthHandler {
    handler(state, |state: Arc<RouterState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let token: String = token(&mut parts).await?;
            let early: AuthLocale = locale(&state, &parts, None);
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let user: U::Model = match service(&state)
                .confirm_email_verification(&mut session, &token)
                .await
            {
                Ok(user) => user,
                Err(error) if is_refusal(&error, exceptions(&state).invalid_token) => {
                    return error_page(
                        &state,
                        &settings(&state).auth_email_verification_error_template,
                        &error.message,
                        early,
                        StatusCode::BAD_REQUEST,
                    );
                }
                Err(error) => return Err(error.into()),
            };
            session.commit().await?;
            success_page(
                &state,
                &parts,
                &settings(&state).auth_email_verification_success_template,
                &user,
            )
        })
    })
}
