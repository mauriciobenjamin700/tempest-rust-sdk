//! The route handlers of [`make_auth_pages_router`](super::make_auth_pages_router).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::extract::{Path, Request};
use axum::http::header::{LOCATION, RETRY_AFTER, USER_AGENT};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use super::{AUTH_PAGES_MFA_COOKIE, PagesState, UNPROCESSABLE_STATUS};
use crate::api::{
    ClearCookieOptions, DeliberateStatus, SetCookieOptions, clear_cookie, get_client_ip_from_scope,
    set_cookie,
};
use crate::auth::exceptions::{LoginThrottledException, MfaThrottledException};
use crate::auth::form_csrf::{FORM_CSRF_FIELD, is_local_path};
use crate::auth::locale::{LOCALE_QUERY_PARAM, auth_page_message};
use crate::auth::login_flow::throttled_login;
use crate::auth::page_support::{
    html_response, is_refusal, page_locale, query_param, read_form_fields, render_page, status_of,
};
use crate::auth::schemas::{SignupActivation, SignupPayload};
use crate::auth::service::{
    AuthSession, AuthUserModel, MFA_PENDING_PURPOSE, MfaVerifyOptions, user_id,
};
use crate::auth::token_types::{AMR_EMAIL_LINK, PASSWORD_AMR};
use crate::core::BoxFuture;
use crate::exceptions::{
    AppError, AppException, IntegrationDisabledException, MessageParams, VALIDATION_KEY_PREFIX,
    default_message_catalog,
};
use crate::python::{latin1, quote, request_cookie, str_value, strip};
use crate::schemas::{Loc, ValidateError};
use crate::sessions::{LoginOptions, Session};
use crate::settings::{AuthLocale, AuthSettings};
use crate::throttle::{AttemptThrottle, ThrottleStatus};

/// The submitted form, field to value.
type Form = HashMap<String, String>;

/// A handler of the pages router: one request in, one response out.
pub(super) trait PageHandler:
    Fn(Request) -> BoxFuture<'static, Response> + Clone + Send + Sync + 'static
{
}

impl<T> PageHandler for T where
    T: Fn(Request) -> BoxFuture<'static, Response> + Clone + Send + Sync + 'static
{
}

/// Wrap `route`: an [`AppError`] it returns is answered as the JSON
/// error, as an exception escaping a Python page handler.
fn handler<U, F>(state: &Arc<PagesState<U>>, route: F) -> impl PageHandler
where
    U: AuthUserModel,
    F: Fn(Arc<PagesState<U>>, Request) -> BoxFuture<'static, Result<Response, AppError>>
        + Copy
        + Send
        + Sync
        + 'static,
{
    let state: Arc<PagesState<U>> = Arc::clone(state);
    move |request: Request| {
        let state: Arc<PagesState<U>> = Arc::clone(&state);
        Box::pin(async move {
            route(state, request)
                .await
                .unwrap_or_else(IntoResponse::into_response)
        }) as BoxFuture<'static, Response>
    }
}

fn settings<U: AuthUserModel>(state: &PagesState<U>) -> &AuthSettings {
    state.service.auth_settings()
}

fn field<'a>(form: &'a Form, name: &str) -> &'a str {
    form.get(name).map_or("", String::as_str)
}

/// The page language: `?lang=`, `Accept-Language`, then the default.
fn locale<U: AuthUserModel>(state: &PagesState<U>, parts: &Parts) -> AuthLocale {
    page_locale(parts, None, settings(state).auth_default_locale)
}

/// `?lang=<locale>` for a request that asked for one, carried into the
/// page's form actions and links; empty otherwise.
fn lang_query<U: AuthUserModel>(state: &PagesState<U>, parts: &Parts) -> String {
    match query_param(parts, LOCALE_QUERY_PARAM) {
        Some(requested) if !requested.is_empty() => {
            format!("?{LOCALE_QUERY_PARAM}={}", locale(state, parts).as_str())
        }
        _ => String::new(),
    }
}

/// `value` when it is a path on this site, else empty.
fn safe_next(value: Option<&str>) -> String {
    value
        .filter(|value| !value.is_empty() && is_local_path(value))
        .unwrap_or_default()
        .to_owned()
}

fn message(locale: AuthLocale, key: &str) -> Value {
    auth_page_message(locale, key).map_or(Value::Null, Value::from)
}

/// Render a page carrying the CSRF token in the form and the cookie:
/// Python's `_page`.
fn page<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    template: &str,
    context: Value,
    status: StatusCode,
    locale: AuthLocale,
) -> Result<Response, AppError> {
    let token: String = state.csrf.issue(&parts.headers);
    let mut context: Map<String, Value> = match context {
        Value::Object(context) => context,
        _ => Map::new(),
    };
    context.insert("csrf_field".to_owned(), Value::from(FORM_CSRF_FIELD));
    context.insert("csrf_token".to_owned(), Value::from(token.as_str()));
    context.insert("prefix".to_owned(), Value::from(state.prefix.as_str()));
    context.insert(
        "lang_query".to_owned(),
        Value::from(lang_query(state, parts)),
    );
    context.insert(
        "signup_enabled".to_owned(),
        Value::from(state.signup_enabled),
    );
    let html: String = render_page(&state.templates, template, &Value::Object(context), locale)?;
    let mut response: Response = html_response(status, html);
    state
        .csrf
        .attach(response.headers_mut(), &token)
        .map_err(|_| AppError::default())?;
    Ok(response)
}

/// The `303` every completed step answers with, `Location` quoted as
/// Starlette's `RedirectResponse` quotes it.
fn redirect(target: &str) -> Response {
    let location: String = quote(target, b":/%#?=@[]!$&'()*+,;");
    let mut response: Response = StatusCode::SEE_OTHER.into_response();
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(LOCATION, value);
    }
    response
}

fn retry_after(response: &mut Response, seconds: u64) {
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(seconds.max(1)));
}

/// The cooldown a throttle refusal carries: `details.retry_after_seconds`.
fn refusal_retry_after(error: &AppError) -> u64 {
    error
        .details
        .get("retry_after_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(1)
}

fn client_ip<U: AuthUserModel>(state: &PagesState<U>, parts: &Parts) -> String {
    get_client_ip_from_scope(
        &parts.headers,
        &parts.extensions,
        state.trusted_ip_header.as_deref(),
    )
}

/// A refusal the service raised, localized through the SDK catalog:
/// Python's `_service_message`.
fn service_message(error: &AppError, locale: AuthLocale) -> String {
    let key: &str = error.message_key.as_deref().unwrap_or(&error.code);
    if key.is_empty() {
        return error.message.clone();
    }
    default_message_catalog()
        .resolve(key, locale.as_str(), Some(&error.message_params))
        .unwrap_or_else(|| error.message.clone())
}

/// Open a cookie session for `user`, recording `amr`; the cookie the
/// request carried is revoked first under `SESSION_ROTATE_ON_LOGIN`.
async fn open_session<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    response: &mut Response,
    user: &U::Model,
    amr: Vec<String>,
) -> Result<(), AppError> {
    let session_settings = state.session_auth.settings();
    let (mut session, plaintext): (Session, String) = state
        .session_auth
        .login(
            user_id::<U>(user),
            LoginOptions {
                ip: Some(client_ip(state, parts)),
                user_agent: parts
                    .headers
                    .get(USER_AGENT)
                    .map(|value| latin1(value.as_bytes())),
                previous_session_id: request_cookie(
                    &parts.headers,
                    &session_settings.session_cookie_name,
                ),
            },
        )
        .await?;
    session.amr = amr;
    state
        .session_auth
        .store()
        .set(&session)
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "session store operation failed");
            AppError::default()
        })?;
    let kwargs = session_settings.session_cookie_kwargs();
    set_cookie(
        response.headers_mut(),
        &kwargs.key,
        &plaintext,
        &SetCookieOptions::from(&kwargs),
    )
    .map_err(|_| AppError::default())
}

fn mfa_cookie_options<U: AuthUserModel>(state: &PagesState<U>) -> ClearCookieOptions {
    ClearCookieOptions {
        path: state.login_path(),
        domain: None,
        http_only: false,
        secure: false,
        samesite: crate::api::SameSite::Lax,
    }
}

/// Hold the second-factor step in its cookie and redirect to it.
fn start_mfa<U: AuthUserModel>(
    state: &PagesState<U>,
    user: &U::Model,
    amr: &[String],
    next: &str,
) -> Result<Response, AppError> {
    let query: String = if next.is_empty() {
        String::new()
    } else {
        format!("?next={}", quote(next, b"/"))
    };
    let mut response: Response = redirect(&format!("{}{query}", state.mfa_path()));
    let token: String = state.service.issue_mfa_token(user, Some(amr));
    let session_settings = state.session_auth.settings();
    set_cookie(
        response.headers_mut(),
        AUTH_PAGES_MFA_COOKIE,
        &token,
        &SetCookieOptions {
            max_age: Some(settings(state).auth_mfa_token_ttl_seconds),
            path: state.login_path(),
            domain: None,
            http_only: true,
            secure: session_settings.session_cookie_secure,
            samesite: session_settings.session_cookie_samesite.into(),
        },
    )
    .map_err(|_| AppError::default())?;
    Ok(response)
}

/// Open the session, or start the second factor, and redirect.
async fn finish_login<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    user: &U::Model,
    amr: Vec<String>,
    next: &str,
) -> Result<Response, AppError> {
    if state.service.is_mfa_enrolled(user) {
        return start_mfa(state, user, &amr, next);
    }
    let target: &str = if next.is_empty() {
        &settings(state).auth_pages_login_redirect
    } else {
        next
    };
    let mut response: Response = redirect(target);
    open_session(state, parts, &mut response, user, amr).await?;
    Ok(response)
}

fn strings(methods: &[&str]) -> Vec<String> {
    methods.iter().map(|method| (*method).to_owned()).collect()
}

/// The login form, with `email` kept and `error` shown.
fn login_page<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    email: &str,
    next: &str,
    error: Value,
    status: StatusCode,
) -> Result<Response, AppError> {
    let mut context: Value = json!({"email": email, "next": next});
    context["error"] = error;
    page(
        state,
        parts,
        &settings(state).auth_login_page_template,
        context,
        status,
        locale(state, parts),
    )
}

pub(super) fn login_form<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _) = request.into_parts();
            let next: String = safe_next(query_param(&parts, "next").as_deref());
            login_page(&state, &parts, "", &next, Value::Null, StatusCode::OK)
        })
    })
}

pub(super) fn login_submit<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, form): (Parts, Form) = read_form_fields(request).await;
            let email: &str = strip(field(&form, "email"));
            let next: String = safe_next(form.get("next").map(String::as_str));
            let locale: AuthLocale = locale(&state, &parts);
            if !state
                .csrf
                .verify(&parts.headers, field(&form, FORM_CSRF_FIELD))
            {
                let error: Value = message(locale, "form_expired");
                return login_page(&state, &parts, email, &next, error, StatusCode::FORBIDDEN);
            }
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let outcome: Result<U::Model, AppError> = throttled_login(
                &state.service,
                &mut session,
                email,
                field(&form, "password"),
                &client_ip(&state, &parts),
                &state.throttles,
            )
            .await;
            let user: U::Model = match outcome {
                Ok(user) => user,
                Err(error) if error.code == LoginThrottledException::CODE => {
                    let mut page: Response = login_page(
                        &state,
                        &parts,
                        email,
                        &next,
                        message(locale, "too_many_attempts"),
                        StatusCode::TOO_MANY_REQUESTS,
                    )?;
                    retry_after(&mut page, refusal_retry_after(&error));
                    return Ok(page);
                }
                Err(error) if error.status_code == 401 => {
                    let error: Value = message(locale, "invalid_credentials");
                    return login_page(
                        &state,
                        &parts,
                        email,
                        &next,
                        error,
                        StatusCode::UNAUTHORIZED,
                    );
                }
                Err(error) => {
                    let text: Value = Value::from(service_message(&error, locale));
                    return login_page(&state, &parts, email, &next, text, status_of(&error));
                }
            };
            let response: Response =
                finish_login(&state, &parts, &user, strings(PASSWORD_AMR), &next).await?;
            session.commit().await?;
            Ok(response)
        })
    })
}

pub(super) fn mfa_form<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _) = request.into_parts();
            if request_cookie(&parts.headers, AUTH_PAGES_MFA_COOKIE).is_none() {
                return Ok(redirect(&state.login_path()));
            }
            let next: String = safe_next(query_param(&parts, "next").as_deref());
            page(
                &state,
                &parts,
                &settings(&state).auth_login_mfa_page_template,
                json!({"next": next, "error": null}),
                StatusCode::OK,
                locale(&state, &parts),
            )
        })
    })
}

/// Whether the held second-factor step can still be completed: it
/// decodes as a pending MFA step on the service clock.
fn step_still_valid<U: AuthUserModel>(state: &PagesState<U>, mfa_token: &str) -> bool {
    state
        .service
        .jwt()
        .decode_at(mfa_token, state.service.now())
        .is_ok_and(|claims| {
            claims.get("purpose").and_then(Value::as_str) == Some(MFA_PENDING_PURPOSE)
        })
}

pub(super) fn mfa_submit<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, form): (Parts, Form) = read_form_fields(request).await;
            let next: String = safe_next(form.get("next").map(String::as_str));
            let locale: AuthLocale = locale(&state, &parts);
            let template: &str = &settings(&state).auth_login_mfa_page_template;
            let again = |key: &str, status: StatusCode| {
                page(
                    &state,
                    &parts,
                    template,
                    json!({"next": next, "error": message(locale, key)}),
                    status,
                    locale,
                )
            };
            if !state
                .csrf
                .verify(&parts.headers, field(&form, FORM_CSRF_FIELD))
            {
                return again("form_expired", StatusCode::FORBIDDEN);
            }
            let Some(mfa_token) = request_cookie(&parts.headers, AUTH_PAGES_MFA_COOKIE) else {
                return Ok(redirect(&state.login_path()));
            };
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let outcome: Result<U::Model, AppError> = state
                .service
                .mfa_verify(
                    &mut session,
                    &mfa_token,
                    strip(field(&form, "code")),
                    MfaVerifyOptions {
                        throttle: Some(Arc::clone(&state.mfa_throttle)),
                    },
                )
                .await;
            let user: U::Model = match outcome {
                Ok(user) => user,
                Err(error) if error.code == MfaThrottledException::CODE => {
                    let mut page: Response =
                        again("too_many_attempts", StatusCode::TOO_MANY_REQUESTS)?;
                    retry_after(&mut page, refusal_retry_after(&error));
                    return Ok(page);
                }
                Err(error) if error.status_code == 401 => {
                    drop(session);
                    if step_still_valid(&state, &mfa_token) {
                        return again("invalid_mfa_code", StatusCode::UNAUTHORIZED);
                    }
                    let mut expired: Response = page(
                        &state,
                        &parts,
                        &settings(&state).auth_login_page_template,
                        json!({"email": "", "next": next, "error": message(locale, "mfa_expired")}),
                        StatusCode::UNAUTHORIZED,
                        locale,
                    )?;
                    clear_cookie(
                        expired.headers_mut(),
                        AUTH_PAGES_MFA_COOKIE,
                        &mfa_cookie_options(&state),
                    )
                    .map_err(|_| AppError::default())?;
                    return Ok(expired);
                }
                Err(error) => return Err(error),
            };
            let amr: Vec<String> = state.service.second_factor_amr(&mfa_token);
            let target: &str = if next.is_empty() {
                &settings(&state).auth_pages_login_redirect
            } else {
                &next
            };
            let mut response: Response = redirect(target);
            open_session(&state, &parts, &mut response, &user, amr).await?;
            clear_cookie(
                response.headers_mut(),
                AUTH_PAGES_MFA_COOKIE,
                &mfa_cookie_options(&state),
            )
            .map_err(|_| AppError::default())?;
            session.commit().await?;
            Ok(response)
        })
    })
}

/// The signup form, keeping what was typed (never a password).
fn signup_page<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    values: &Form,
    errors: &BTreeMap<String, String>,
    error: Value,
    status: StatusCode,
) -> Result<Response, AppError> {
    let kept: Map<String, Value> = values
        .iter()
        .filter(|(key, _)| key.as_str() != "password")
        .map(|(key, value)| (key.clone(), Value::from(value.as_str())))
        .collect();
    let locale: AuthLocale = locale(state, parts);
    let mut context: Value = json!({
        "fields": state.signup_field_json(locale),
        "values": kept,
        "errors": errors,
    });
    context["error"] = error;
    context["min_length"] = json!(settings(state).auth_password_min_length);
    page(
        state,
        parts,
        &settings(state).auth_signup_page_template,
        context,
        status,
        locale,
    )
}

pub(super) fn signup_form<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _) = request.into_parts();
            signup_page(
                &state,
                &parts,
                &Form::new(),
                &BTreeMap::new(),
                Value::Null,
                StatusCode::OK,
            )
        })
    })
}

/// The per-field messages of a refused signup form, localized: the first
/// location after `body` names the field, a later error on the same field
/// wins.
fn field_errors(
    items: &[crate::schemas::ValidationErrorItem],
    locale: AuthLocale,
) -> BTreeMap<String, String> {
    let catalog = default_message_catalog();
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    for item in items {
        let mut locations = item.loc.iter().skip_while(|loc| **loc == Loc::from("body"));
        let Some(first) = locations.next() else {
            continue;
        };
        let params: MessageParams = item
            .ctx
            .iter()
            .flatten()
            .map(|(key, value)| (key.clone(), str_value(value)))
            .collect();
        let key: String = format!("{VALIDATION_KEY_PREFIX}{}", item.error_type);
        let text: String = catalog
            .resolve(&key, locale.as_str(), item.ctx.as_ref().map(|_| &params))
            .unwrap_or_else(|| item.msg.clone());
        let name: String = match first {
            Loc::Key(key) => key.clone(),
            Loc::Index(index) => index.to_string(),
        };
        errors.insert(name, text);
    }
    errors
}

/// Throttle `key`; the page with `429` and `Retry-After` past the budget.
async fn spend(throttle: &AttemptThrottle, key: &str) -> Result<Option<u64>, AppError> {
    let attempt: ThrottleStatus = throttle.hit(key).await.map_err(AppError::from)?;
    Ok((attempt.attempts > throttle.max_attempts).then_some(attempt.retry_after_seconds))
}

/// The signup form again after the service refused: the e-mail taken, a
/// password rule, or the refusal's own message.
fn signup_refused<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    form: &Form,
    locale: AuthLocale,
    error: &AppError,
) -> Result<Response, AppError> {
    let status: StatusCode = status_of(error);
    if error.status_code == 409 {
        let errors: BTreeMap<String, String> = BTreeMap::from([(
            "email".to_owned(),
            auth_page_message(locale, "email_taken")
                .unwrap_or_default()
                .to_owned(),
        )]);
        return signup_page(state, parts, form, &errors, Value::Null, status);
    }
    let key: &str = error.message_key.as_deref().unwrap_or(&error.code);
    let text: String = service_message(error, locale);
    if key.starts_with("PASSWORD_") {
        let errors: BTreeMap<String, String> = BTreeMap::from([("password".to_owned(), text)]);
        return signup_page(state, parts, form, &errors, Value::Null, status);
    }
    signup_page(
        state,
        parts,
        form,
        &BTreeMap::new(),
        Value::from(text),
        status,
    )
}

/// The non-blank values of the declared signup fields, as the schema
/// reads them.
fn submitted<U: AuthUserModel>(state: &PagesState<U>, form: &Form) -> Value {
    Value::Object(
        state
            .signup_fields
            .iter()
            .filter_map(|input| {
                form.get(&input.name)
                    .filter(|value| !value.is_empty())
                    .map(|value| (input.name.clone(), Value::from(value.as_str())))
            })
            .collect(),
    )
}

pub(super) fn signup_submit<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, form): (Parts, Form) = read_form_fields(request).await;
            let locale: AuthLocale = locale(&state, &parts);
            let none: BTreeMap<String, String> = BTreeMap::new();
            if !state
                .csrf
                .verify(&parts.headers, field(&form, FORM_CSRF_FIELD))
            {
                let error: Value = message(locale, "form_expired");
                return signup_page(&state, &parts, &form, &none, error, StatusCode::FORBIDDEN);
            }
            let key: String = format!("signup-page:{}", client_ip(&state, &parts));
            if let Some(seconds) = spend(&state.signup_throttle, &key).await? {
                let error: Value = message(locale, "too_many_attempts");
                let mut page: Response = signup_page(
                    &state,
                    &parts,
                    &form,
                    &none,
                    error,
                    StatusCode::TOO_MANY_REQUESTS,
                )?;
                retry_after(&mut page, seconds);
                return Ok(page);
            }
            let payload: Box<dyn SignupPayload> =
                match (state.signup_schema)(&submitted(&state, &form)) {
                    Ok(payload) => payload,
                    Err(ValidateError::Fields(items)) => {
                        let errors: BTreeMap<String, String> = field_errors(&items, locale);
                        let status: StatusCode = StatusCode::from_u16(UNPROCESSABLE_STATUS)
                            .unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
                        return signup_page(&state, &parts, &form, &errors, Value::Null, status);
                    }
                    Err(ValidateError::App(error)) => return Err(*error),
                };
            let columns = state.service.signup_column_names();
            let fields: Map<String, Value> = payload
                .fields()
                .into_iter()
                .filter(|(key, _)| columns.contains(key))
                .collect();
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let outcome: Result<(U::Model, SignupActivation), AppError> = async {
                let created = state
                    .service
                    .signup(
                        &mut session,
                        payload.email(),
                        payload.password(),
                        payload.name(),
                        &fields,
                    )
                    .await?;
                if let Some(hook) = &state.on_signup {
                    hook(&mut session, &created.0, payload.as_ref()).await?;
                }
                Ok(created)
            }
            .await;
            let (user, activation): (U::Model, SignupActivation) = match outcome {
                Ok(created) => created,
                Err(error) => {
                    drop(session);
                    return signup_refused(&state, &parts, &form, locale, &error);
                }
            };
            let token = match activation {
                SignupActivation::Active => {
                    let mut response: Response =
                        redirect(&settings(&state).auth_pages_login_redirect);
                    open_session(&state, &parts, &mut response, &user, strings(PASSWORD_AMR))
                        .await?;
                    session.commit().await?;
                    return Ok(response);
                }
                SignupActivation::Token(token) => Some(token),
                SignupActivation::Withheld(_) => None,
            };
            session.commit().await?;
            let surfaced: bool =
                settings(&state).auth_return_token_in_response || state.service.email().is_none();
            let activation_url: Option<String> = token.filter(|_| surfaced).map(|token| token.url);
            page(
                &state,
                &parts,
                &settings(&state).auth_signup_done_template,
                json!({"email": payload.email(), "activation_url": activation_url}),
                StatusCode::OK,
                locale,
            )
        })
    })
}

pub(super) fn activate<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (mut parts, _) = request.into_parts();
            let Path(token): Path<String> =
                <Path<String> as axum::extract::FromRequestParts<()>>::from_request_parts(
                    &mut parts,
                    &(),
                )
                .await
                .map_err(|_| AppError::default())?;
            let locale: AuthLocale = locale(&state, &parts);
            let mut session: AuthSession = AuthSession::new(state.db.clone());
            let exceptions = state.service.exceptions();
            match state.service.activate(&mut session, &token).await {
                Ok(user) => {
                    let response: Response =
                        finish_login(&state, &parts, &user, strings(&[AMR_EMAIL_LINK]), "").await?;
                    session.commit().await?;
                    Ok(response)
                }
                Err(error) if is_refusal(&error, exceptions.invalid_token) => {
                    error_page(&state, &parts, &error, StatusCode::BAD_REQUEST, locale)
                }
                Err(error) if is_refusal(&error, exceptions.email_link_forbidden) => {
                    error_page(&state, &parts, &error, status_of(&error), locale)
                }
                Err(error) => Err(error),
            }
        })
    })
}

fn error_page<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    error: &AppError,
    status: StatusCode,
    locale: AuthLocale,
) -> Result<Response, AppError> {
    page(
        state,
        parts,
        &settings(state).auth_activation_error_template,
        json!({"reason": error.message, "login_url": state.login_path()}),
        status,
        locale,
    )
}

/// The resend form, with `email` kept and the message of `error_key`.
fn resend_page<U: AuthUserModel>(
    state: &PagesState<U>,
    parts: &Parts,
    email: &str,
    error_key: Option<&str>,
    status: StatusCode,
) -> Result<Response, AppError> {
    let locale: AuthLocale = locale(state, parts);
    page(
        state,
        parts,
        &settings(state).auth_activation_request_page_template,
        json!({"email": email, "error": error_key.map_or(Value::Null, |key| message(locale, key))}),
        status,
        locale,
    )
}

pub(super) fn resend_form<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, _) = request.into_parts();
            resend_page(&state, &parts, "", None, StatusCode::OK)
        })
    })
}

pub(super) fn resend_submit<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, form): (Parts, Form) = read_form_fields(request).await;
            let email: &str = strip(field(&form, "email"));
            if !state
                .csrf
                .verify(&parts.headers, field(&form, FORM_CSRF_FIELD))
            {
                return resend_page(
                    &state,
                    &parts,
                    email,
                    Some("form_expired"),
                    StatusCode::FORBIDDEN,
                );
            }
            let key: String = format!("activation-page:{}", client_ip(&state, &parts));
            if let Some(seconds) = spend(&state.activation_throttle, &key).await? {
                let mut page: Response = resend_page(
                    &state,
                    &parts,
                    email,
                    Some("too_many_attempts"),
                    StatusCode::TOO_MANY_REQUESTS,
                )?;
                retry_after(&mut page, seconds);
                return Ok(page);
            }
            if !email.is_empty() {
                let mut session: AuthSession = AuthSession::new(state.db.clone());
                match state.service.request_activation(&mut session, email).await {
                    Ok(_) => session.commit().await?,
                    Err(error) if error.code == IntegrationDisabledException::CODE => {
                        return resend_page(
                            &state,
                            &parts,
                            email,
                            Some("email_unavailable"),
                            StatusCode::SERVICE_UNAVAILABLE,
                        );
                    }
                    Err(error) => return Err(error),
                }
            }
            page(
                &state,
                &parts,
                &settings(&state).auth_activation_request_done_template,
                json!({"email": email}),
                StatusCode::OK,
                locale(&state, &parts),
            )
        })
    })
}

pub(super) fn logout<U: AuthUserModel>(state: &Arc<PagesState<U>>) -> impl PageHandler {
    handler(state, |state: Arc<PagesState<U>>, request: Request| {
        Box::pin(async move {
            let (parts, form): (Parts, Form) = read_form_fields(request).await;
            if !state
                .csrf
                .verify(&parts.headers, field(&form, FORM_CSRF_FIELD))
            {
                let mut refused: Response = StatusCode::FORBIDDEN.into_response();
                refused.extensions_mut().insert(DeliberateStatus);
                return Ok(refused);
            }
            let session_settings = state.session_auth.settings();
            if let Some(cookie) =
                request_cookie(&parts.headers, &session_settings.session_cookie_name)
                    .filter(|cookie| !cookie.is_empty())
            {
                state.session_auth.revoke(&cookie).await?;
            }
            let target: String = settings(&state)
                .auth_pages_logout_redirect
                .clone()
                .unwrap_or_else(|| state.login_path());
            let mut response: Response = redirect(&target);
            let kwargs = session_settings.session_cookie_delete_kwargs();
            clear_cookie(
                response.headers_mut(),
                &kwargs.key,
                &ClearCookieOptions::from(&kwargs),
            )
            .map_err(|_| AppError::default())?;
            Ok(response)
        })
    })
}
