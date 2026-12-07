//! Extractors that validate the body and the query as FastAPI does.

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::exceptions::AppError;
use crate::schemas::input::{Schema, parse_input, parse_query};
use crate::schemas::{Loc, ValidateError, ValidationErrorItem};

/// The request failed validation: FastAPI's `RequestValidationError`.
///
/// Answers `422 {"detail": [...]}` with every error item, as FastAPI's own
/// handler. With `envelope_validation_errors` (or `envelope_client_errors`),
/// [`register_exception_handlers`](super::register_exception_handlers)
/// turns it into the SDK envelope.
///
/// A `value_error` or `assertion_error` item answers `"ctx": {"error":
/// {}}`: Pydantic keeps the raised exception there, and FastAPI's
/// `jsonable_encoder` writes an exception as an empty object. The items
/// themselves keep the message.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestValidationError {
    /// The error items, in the order Pydantic reports them.
    pub errors: Vec<ValidationErrorItem>,
}

#[derive(Serialize)]
struct DefaultBody<'a> {
    detail: &'a [ValidationErrorItem],
}

/// The item as FastAPI encodes it: an exception in `ctx.error` is `{}`.
fn encoded(item: &ValidationErrorItem) -> ValidationErrorItem {
    let mut item: ValidationErrorItem = item.clone();
    if matches!(item.error_type.as_str(), "value_error" | "assertion_error")
        && let Some(context) = item.ctx.as_mut()
        && let Some(error) = context.get_mut("error")
    {
        *error = Value::Object(Map::new());
    }
    item
}

impl IntoResponse for RequestValidationError {
    fn into_response(self) -> Response {
        let detail: Vec<ValidationErrorItem> = self.errors.iter().map(encoded).collect();
        let body: String = serde_json::to_string(&DefaultBody { detail: &detail })
            .unwrap_or_else(|_| String::from(r#"{"detail":[]}"#));
        let mut response: Response = (
            StatusCode::UNPROCESSABLE_ENTITY,
            [(CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response();
        response.extensions_mut().insert(self);
        response
    }
}

pub(crate) fn reject(error: ValidateError) -> Response {
    match error {
        ValidateError::Fields(errors) => RequestValidationError { errors }.into_response(),
        ValidateError::App(error) => AppError::into_response(*error),
    }
}

/// Whether the request body is JSON, as FastAPI decides it:
/// `application/json` or `application/*+json`. Without a `Content-Type`
/// the body is text.
fn is_json(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(CONTENT_TYPE) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    let mime: String = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    mime.strip_prefix("application/")
        .is_some_and(|subtype| subtype == "json" || subtype.ends_with("+json"))
}

/// The character offset of a `serde_json` error, as Python's `JSONDecodeError.pos`.
fn char_position(text: &str, line: usize, column: usize) -> usize {
    let before: usize = text
        .split('\n')
        .take(line.saturating_sub(1))
        .map(|previous| previous.chars().count() + 1)
        .sum();
    before + column.saturating_sub(1)
}

/// Where a misspelled `null` / `true` / `false` starts.
///
/// `serde_json` reports the first character that breaks the literal
/// (`"not"` at 1); Python's `json` reports `Expecting value` where the
/// value starts (0). The literal began at the nearest `n`, `t` or `f`
/// before the reported character.
fn literal_start(text: &str, position: usize) -> usize {
    let characters: Vec<char> = text.chars().take(position).collect();
    characters
        .iter()
        .rposition(|character| matches!(character, 'n' | 't' | 'f'))
        .filter(|start| position - start <= 4)
        .unwrap_or(position)
}

pub(crate) fn body_value(headers: &HeaderMap, bytes: &Bytes) -> Result<Value, ValidateError> {
    if bytes.is_empty() {
        return Err(ValidateError::Fields(vec![ValidationErrorItem {
            error_type: "missing".to_owned(),
            loc: vec![Loc::from("body")],
            msg: "Field required".to_owned(),
            input: Value::Null,
            ctx: None,
        }]));
    }
    if !is_json(headers) {
        return Ok(Value::from(String::from_utf8_lossy(bytes).into_owned()));
    }
    serde_json::from_slice(bytes).map_err(|error| {
        let text: String = String::from_utf8_lossy(bytes).into_owned();
        let reason: String = error.to_string();
        let reason: &str = reason.split(" at line ").next().unwrap_or(reason.as_str());
        let mut position: usize = char_position(&text, error.line(), error.column());
        if reason == "expected ident" {
            position = literal_start(&text, position);
        }
        ValidateError::Fields(vec![ValidationErrorItem {
            error_type: "json_invalid".to_owned(),
            loc: vec![Loc::from("body"), Loc::from(position)],
            msg: "JSON decode error".to_owned(),
            input: Value::Object(Map::new()),
            ctx: Some(Map::from_iter([("error".to_owned(), Value::from(reason))])),
        }])
    })
}

/// A JSON body parsed into `T` with Pydantic's rules.
///
/// Rejects with [`RequestValidationError`] (every error, `loc` under
/// `body`) or with the [`AppError`] a `#[schema(validate)]` validator
/// returned. A body without a JSON `Content-Type` is validated as a string,
/// and an empty body is `missing`, as in FastAPI.
///
/// ```
/// use tempest_rust_sdk::Schema;
/// use tempest_rust_sdk::api::ValidJson;
///
/// #[derive(Schema)]
/// struct ProductCreateSchema {
///     #[schema(min_length = 1)]
///     name: String,
///     #[schema(ge = 0)]
///     price: i64,
/// }
///
/// async fn create(ValidJson(body): ValidJson<ProductCreateSchema>) -> String {
///     body.name
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidJson<T>(pub T);

impl<S: Send + Sync, T: Schema> FromRequest<S> for ValidJson<T> {
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let headers: HeaderMap = request.headers().clone();
        let bytes: Bytes = Bytes::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let value: Value = body_value(&headers, &bytes).map_err(reject)?;
        parse_input::<T>(&value, &[Loc::from("body")])
            .map(Self)
            .map_err(reject)
    }
}

/// The query string parsed into `T` with Pydantic's rules: FastAPI's
/// `Annotated[Model, Query()]`.
///
/// A `Vec` field takes every value of a repeated parameter (`?ids=1&ids=2`),
/// any other field the last one. Errors have `loc` under `query`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidQuery<T>(pub T);

impl<S: Send + Sync, T: Schema> FromRequestParts<S> for ValidQuery<T> {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parse_query::<T>(parts.uri.query())
            .map(Self)
            .map_err(reject)
    }
}
