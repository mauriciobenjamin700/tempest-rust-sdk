//! What the HTML auth pages share: the request reading and the rendering
//! of Python's `render_auth_page`, `_read_form_fields` and `_page_locale`.

use std::collections::HashMap;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Request};
use axum::http::header::{ACCEPT_LANGUAGE, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use super::exceptions::{AuthExceptionArgs, AuthExceptionFactory};
use super::locale::{LOCALE_QUERY_PARAM, resolve_locale};
use crate::email::{EmailTemplates, TemplateError};
use crate::exceptions::AppError;
use crate::python::latin1;
use crate::schemas::input::query_pairs;
use crate::settings::AuthLocale;

/// The last value of query parameter `name`, as Starlette's
/// `request.query_params.get`.
pub(crate) fn query_param(parts: &Parts, name: &str) -> Option<String> {
    query_pairs(parts.uri.query()?)
        .into_iter()
        .rev()
        .find_map(|(key, value)| (key == name).then_some(value))
}

/// The page language: `?lang=`, the user's stored `locale`,
/// `Accept-Language`, then `default`. Python's `_page_locale` and the
/// pages' `_locale`.
pub(crate) fn page_locale(
    parts: &Parts,
    user_locale: Option<&str>,
    default: AuthLocale,
) -> AuthLocale {
    let accept: Option<String> = parts
        .headers
        .get(ACCEPT_LANGUAGE)
        .map(|value| latin1(value.as_bytes()));
    resolve_locale(
        user_locale,
        query_param(parts, LOCALE_QUERY_PARAM).as_deref(),
        accept.as_deref(),
        default,
    )
}

/// The fields of a submitted HTML form: Python's `_read_form_fields`.
///
/// The body is read as `application/x-www-form-urlencoded`, decoded as
/// UTF-8 with replacement; a repeated field keeps its last value and a
/// blank one is kept. A `multipart/form-data` body carries no field here
/// (D11).
pub(crate) async fn read_form_fields(request: Request) -> (Parts, HashMap<String, String>) {
    let (parts, body): (Parts, Body) = request.into_parts();
    let multipart: bool = parts
        .headers
        .get(CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"multipart/form-data"));
    let bytes: Bytes = Bytes::from_request(Request::from_parts(parts.clone(), body), &())
        .await
        .unwrap_or_default();
    let fields: HashMap<String, String> = if multipart {
        HashMap::new()
    } else {
        query_pairs(&String::from_utf8_lossy(&bytes))
            .into_iter()
            .collect()
    };
    (parts, fields)
}

/// Render `template` with `context`: Python's `render_auth_page`, a
/// failure being the `500` an exception in the handler answers.
pub(crate) fn render_page(
    templates: &EmailTemplates,
    template: &str,
    context: &Value,
    locale: AuthLocale,
) -> Result<String, AppError> {
    templates
        .render(template, context, Some(locale.as_str()))
        .map_err(|error: TemplateError| {
            tracing::error!(error = %error, template, "cannot render an auth page");
            AppError::default()
        })
}

/// An `HTMLResponse`: the page with `text/html; charset=utf-8`.
pub(crate) fn html_response(status: StatusCode, html: String) -> Response {
    let mut response: Response = (status, html).into_response();
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
}

/// Whether `error` is the refusal `factory` builds: Python's `except` on
/// the class, read off the stable `code` (a replacement keeps the class
/// it subclasses, only the code changes).
pub(crate) fn is_refusal(error: &AppError, factory: AuthExceptionFactory) -> bool {
    error.code == factory(AuthExceptionArgs::default()).code
}

/// A status code from a refusal, `500` when it is out of range.
pub(crate) fn status_of(error: &AppError) -> StatusCode {
    StatusCode::from_u16(error.status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::Request;

    use super::read_form_fields;

    #[tokio::test]
    async fn a_multipart_form_carries_no_field() {
        let request: Request = Request::post("/login")
            .header("content-type", "multipart/form-data; boundary=x")
            .body(Body::from(
                "--x\r\nContent-Disposition: form-data; name=\"email\"\r\n\r\na@b.c\r\n--x--\r\n",
            ))
            .unwrap();
        let (_, fields) = read_form_fields(request).await;
        assert!(fields.is_empty());
    }

    #[tokio::test]
    async fn an_urlencoded_form_keeps_the_last_value() {
        let request: Request = Request::post("/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from("email=a&email=b&next="))
            .unwrap();
        let (_, fields) = read_form_fields(request).await;
        assert_eq!(fields.get("email").map(String::as_str), Some("b"));
        assert_eq!(fields.get("next").map(String::as_str), Some(""));
    }
}
