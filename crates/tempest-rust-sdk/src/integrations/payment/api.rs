//! The transport the generated payment clients share: a [`Call`] built from
//! the arguments, sent by [`PaymentApi`], read by [`Answer`].

use std::fmt;

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use reqwest::Method;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::PaymentError;
use crate::http_client::{
    FilePart, HttpClient, HttpClientError, HttpResponse, RequestBody, RequestOptions,
};
use crate::integrations::wire::{WireField, body_of, describe};
use crate::python::{isoformat, quote, repr_float, repr_str};
use crate::schemas::ValidateError;
use crate::schemas::input::{FromInput, parse_input};

/// Why a call to a payment provider's API failed.
///
/// The provider's status and body are in [`Status`](Self::Status); neither
/// `Display` nor `Debug` prints the body, the URL or the refused value,
/// because they carry the payer's data. The one exception is
/// [`InvalidPathSegment`](Self::InvalidPathSegment), whose value is empty or
/// dots.
#[non_exhaustive]
pub enum PaymentClientError {
    /// A path argument is empty, `"."` or `".."`, which would address another
    /// route: Python's `ValueError`, with the same message. Nothing was sent.
    InvalidPathSegment(String),
    /// The body breaks a constraint of the document: Python's
    /// `ValidationError` on building it. Nothing was sent.
    InvalidBody(ValidateError),
    /// No answer: a transport, timeout or circuit breaker failure. After a
    /// timeout or a connection cut once the request was sent, **a write may
    /// have been applied**: look the operation up before sending it again.
    Http(HttpClientError),
    /// The provider answered a status that is not `2xx`: Python's
    /// `httpx.HTTPStatusError`. A `4xx` is a refusal; after a `5xx` a write
    /// may have been applied.
    Status {
        /// The method and the route, without its arguments.
        operation: String,
        /// The answer, body included.
        response: Box<HttpResponse>,
    },
    /// The provider answered `2xx` with a body that is not the documented
    /// one. **The provider accepted the call**: sending it again charges,
    /// refunds or pays twice. The answer is in `response`.
    UnexpectedBody {
        /// The method and the route, without its arguments.
        operation: String,
        /// What is wrong with the body, without its values.
        reason: String,
        /// The answer, body included.
        response: Box<HttpResponse>,
    },
}

impl PaymentClientError {
    /// The status the provider answered, or `None` when it did not.
    #[must_use]
    pub fn status(&self) -> Option<u16> {
        self.response().map(|response| response.status)
    }

    /// The provider's answer, or `None` when there was none.
    #[must_use]
    pub fn response(&self) -> Option<&HttpResponse> {
        match self {
            Self::Status { response, .. } | Self::UnexpectedBody { response, .. } => Some(response),
            _ => None,
        }
    }
}

impl fmt::Display for PaymentClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPathSegment(message) => formatter.write_str(message),
            Self::InvalidBody(error) => {
                write!(formatter, "invalid request body: {}", describe(error))
            }
            Self::Http(error) => error.fmt(formatter),
            Self::Status {
                operation,
                response,
            } => write!(formatter, "HTTP {} from {operation}", response.status),
            Self::UnexpectedBody {
                operation, reason, ..
            } => write!(formatter, "unexpected answer from {operation}: {reason}"),
        }
    }
}

impl fmt::Debug for PaymentClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name: &str = match self {
            Self::InvalidPathSegment(_) => "InvalidPathSegment",
            Self::InvalidBody(_) => "InvalidBody",
            Self::Http(_) => "Http",
            Self::Status { .. } => "Status",
            Self::UnexpectedBody { .. } => "UnexpectedBody",
        };
        write!(formatter, "{name}({:?})", self.to_string())
    }
}

impl std::error::Error for PaymentClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            _ => None,
        }
    }
}

/// `Invalid` is kept for what was refused before anything was sent. No
/// answer and an unreadable one are both `Failed`, with this error as the
/// source: the provider may have applied the call.
impl From<PaymentClientError> for PaymentError {
    fn from(error: PaymentClientError) -> Self {
        match error {
            PaymentClientError::Status { response, .. } => Self::Status {
                status: response.status,
                url: response.url.to_string(),
                body: response.text(),
            },
            error @ (PaymentClientError::Http(_) | PaymentClientError::UnexpectedBody { .. }) => {
                Self::Failed(Box::new(error))
            }
            error @ (PaymentClientError::InvalidPathSegment(_)
            | PaymentClientError::InvalidBody(_)) => Self::Invalid(error.to_string()),
        }
    }
}

/// An argument that goes in the path, the query, a header or a form field:
/// the text Python writes there.
pub(crate) trait Argument {
    /// The text.
    fn text(&self) -> String;
}

/// An argument type whose text is one expression.
macro_rules! argument {
    ($($ty:ty => |$value:ident| $text:expr;)+) => {$(
        impl Argument for $ty {
            fn text(&self) -> String {
                let $value: &Self = self;
                $text
            }
        }
    )+};
}

argument! {
    str => |value| value.to_owned();
    String => |value| value.clone();
    i64 => |value| value.to_string();
    f64 => |value| repr_float(*value);
    bool => |value| value.to_string();
    Uuid => |value| value.to_string();
    DateTime<Utc> => |value| isoformat(value);
}

impl<T: Argument + ?Sized> Argument for &T {
    fn text(&self) -> String {
        (**self).text()
    }
}

/// `value` percent-encoded into exactly one path segment.
///
/// A raw reserved character does not fail, it retargets the request:
/// `order#42` would address `order`, and `..` the parent route.
fn path_segment(value: &str) -> Result<String, PaymentClientError> {
    if matches!(value, "" | "." | "..") {
        return Err(PaymentClientError::InvalidPathSegment(format!(
            "invalid path segment: {}",
            repr_str(value)
        )));
    }
    Ok(quote(value, b""))
}

/// The optional arguments of an operation, a struct written by
/// [`call_params!`].
pub(crate) trait CallParams {
    /// Add the ones that were set to `call`.
    fn apply(&self, call: Call) -> Call;
}

/// What a call must carry for the provider to recognize a repetition.
#[allow(dead_code)]
pub(crate) enum Key {
    /// A query parameter with this value.
    Flag(&'static str, &'static str),
    /// A header with any value.
    Header(&'static str),
    /// A form field with any value.
    Form(&'static str),
    /// A text field of the JSON body with any value.
    Body(&'static str),
}

/// One request, built argument by argument. The first invalid argument is
/// kept and answered when the call is sent, before anything leaves.
pub(crate) struct Call {
    method: Method,
    route: &'static str,
    path: String,
    query: Option<Vec<(String, String)>>,
    headers: Vec<(String, String)>,
    form: Vec<(String, String)>,
    files: Vec<(String, FilePart)>,
    json: Option<Value>,
    once: bool,
    invalid: Option<PaymentClientError>,
}

impl Call {
    /// `method` on `route`, whose `{name}` placeholders take `segments` in
    /// order, each escaped into one path segment.
    pub(crate) fn new(method: Method, route: &'static str, segments: &[&dyn Argument]) -> Self {
        let mut path: String = String::with_capacity(route.len());
        let mut invalid: Option<PaymentClientError> = None;
        let mut pieces = route.split(['{', '}']);
        path.push_str(pieces.next().unwrap_or_default());
        for segment in segments {
            match path_segment(&segment.text()) {
                Ok(segment) => path.push_str(&segment),
                Err(error) => {
                    invalid.get_or_insert(error);
                }
            }
            path.push_str(pieces.nth(1).unwrap_or_default());
        }
        Self {
            method,
            route,
            path,
            query: None,
            headers: Vec::new(),
            form: Vec::new(),
            files: Vec::new(),
            json: None,
            once: false,
            invalid,
        }
    }

    /// A query parameter, left out when `None`.
    pub(crate) fn query(mut self, name: &str, value: Option<&dyn Argument>) -> Self {
        let query: &mut Vec<(String, String)> = self.query.get_or_insert_default();
        if let Some(value) = value {
            query.push((name.to_owned(), value.text()));
        }
        self
    }

    /// A header, left out when `None`.
    #[allow(dead_code)]
    pub(crate) fn header(mut self, name: &str, value: Option<&dyn Argument>) -> Self {
        if let Some(value) = value {
            self.headers.push((name.to_owned(), value.text()));
        }
        self
    }

    /// A text field of a multipart form, left out when `None`.
    #[cfg_attr(not(feature = "openpix"), allow(dead_code))]
    pub(crate) fn form(mut self, name: &str, value: Option<&dyn Argument>) -> Self {
        if let Some(value) = value {
            self.form.push((name.to_owned(), value.text()));
        }
        self
    }

    /// A file of a multipart form.
    pub(crate) fn file(mut self, name: &str, file: &FilePart) -> Self {
        self.files.push((name.to_owned(), file.clone()));
        self
    }

    /// The optional arguments.
    pub(crate) fn params(self, params: &impl CallParams) -> Self {
        params.apply(self)
    }

    /// The JSON body, checked against its constraints.
    pub(crate) fn body(mut self, body: &dyn WireField) -> Self {
        match body_of(body) {
            Ok(body) => self.json = Some(body),
            Err(error) => {
                self.invalid
                    .get_or_insert(PaymentClientError::InvalidBody(error));
            }
        }
        self
    }

    /// An object nobody modelled as the JSON body, its keys as they came.
    #[allow(dead_code)]
    pub(crate) fn object(mut self, body: &Map<String, Value>) -> Self {
        self.json = Some(Value::Object(body.clone()));
        self
    }

    /// The JSON body, or none at all.
    pub(crate) fn optional_body(self, body: Option<&dyn WireField>) -> Self {
        match body {
            Some(body) => self.body(body),
            None => self,
        }
    }

    /// Send it a single time, whatever the retry policy of the client says.
    pub(crate) const fn once(mut self) -> Self {
        self.once = true;
        self
    }

    /// Send it a single time unless it carries `key`. Goes after the
    /// arguments.
    pub(crate) fn once_without(mut self, key: &Key) -> Self {
        let holds = |pairs: &[(String, String)], name: &str| -> bool {
            pairs
                .iter()
                .any(|(sent, value)| sent == name && !value.trim().is_empty())
        };
        let recognized: bool = match key {
            Key::Flag(name, wanted) => self
                .query
                .iter()
                .flatten()
                .any(|(sent, value)| sent == name && value == wanted),
            Key::Header(name) => holds(&self.headers, name),
            Key::Form(name) => holds(&self.form, name),
            Key::Body(name) => self
                .json
                .as_ref()
                .and_then(|body| body.get(name)?.as_str())
                .is_some_and(|value| !value.trim().is_empty()),
        };
        self.once = !recognized;
        self
    }

    /// The method and the route, for an error message.
    fn operation(&self) -> String {
        format!("{} {}", self.method, self.route)
    }
}

/// The transport of a payment client.
#[derive(Debug, Clone)]
pub(crate) struct PaymentApi {
    http: HttpClient,
}

impl PaymentApi {
    /// Calls through `http`, already pointed at the provider.
    pub(crate) const fn new(http: HttpClient) -> Self {
        Self { http }
    }

    /// Send `call` and refuse any status but `2xx`.
    pub(crate) async fn send(&self, call: Call) -> Result<Answer, PaymentClientError> {
        let operation: String = call.operation();
        if let Some(error) = call.invalid {
            return Err(error);
        }
        let body: Option<RequestBody> = if call.files.is_empty() {
            call.json.map(RequestBody::Json)
        } else {
            Some(RequestBody::Multipart {
                data: call.form,
                files: call.files,
            })
        };
        let options: RequestOptions = RequestOptions {
            params: call.query,
            body,
            headers: call.headers,
            timeout: None,
        };
        let limit: u32 = if call.once { 1 } else { u32::MAX };
        let response: Box<HttpResponse> = self
            .http
            .request_limited(call.method, &call.path, options, limit)
            .await
            .map(Box::new)
            .map_err(|error| PaymentClientError::Http(without_url(error)))?;
        if response.is_success() {
            Ok(Answer {
                operation,
                response,
            })
        } else {
            Err(PaymentClientError::Status {
                operation,
                response,
            })
        }
    }
}

/// Drop the URL from a transport error, which prints it whole: the path and
/// the query carry customer identifiers.
fn without_url(error: HttpClientError) -> HttpClientError {
    match error {
        HttpClientError::Connect(error) => HttpClientError::Connect(error.without_url()),
        HttpClientError::Transport(error) => HttpClientError::Transport(error.without_url()),
        other => other,
    }
}

/// A `2xx` answer.
pub(crate) struct Answer {
    operation: String,
    response: Box<HttpResponse>,
}

impl Answer {
    /// The body as `T`, validated as Pydantic validates it.
    pub(crate) fn json<T: FromInput>(self) -> Result<T, PaymentClientError> {
        self.read(|body| parse_input(&body, &[]))
    }

    /// The body as an object, its keys as they came: a `dict[str, Any]` that
    /// is not a field of a schema, whose keys Pydantic strips.
    pub(crate) fn object(self) -> Result<Map<String, Value>, PaymentClientError> {
        self.read(|body| match body {
            Value::Object(object) => Ok(object),
            other => parse_input(&other, &[]),
        })
    }

    /// The body as JSON, then as `parse` reads it.
    fn read<T>(
        self,
        parse: impl FnOnce(Value) -> Result<T, ValidateError>,
    ) -> Result<T, PaymentClientError> {
        let parsed: Result<T, String> = self
            .response
            .json::<Value>()
            .map_err(|error| error.to_string())
            .and_then(|body| parse(body).map_err(|error| describe(&error)));
        parsed.map_err(|reason| PaymentClientError::UnexpectedBody {
            operation: self.operation,
            reason,
            response: self.response,
        })
    }

    /// The raw body.
    pub(crate) fn bytes(self) -> Bytes {
        self.response.content
    }
}

/// Declare the struct holding the optional arguments of an operation. A
/// field is `place name: Type = "wire-name";`, where the place is a method
/// of [`Call`]: `query`, `header` or `form`.
macro_rules! call_params {
    ($(
        $(#[$meta:meta])*
        $name:ident {
            $(
                $(#[$field_meta:meta])*
                $place:ident $field:ident: $ty:ty = $wire:literal;
            )+
        }
    )+) => {$(
        $(#[$meta])*
        #[derive(Clone, Default, PartialEq)]
        #[non_exhaustive]
        pub struct $name {
            $(
                $(#[$field_meta])*
                pub $field: Option<$ty>,
            )+
        }

        impl $name {
            $(
                $(#[$field_meta])*
                #[must_use]
                pub fn $field(mut self, value: impl Into<$ty>) -> Self {
                    self.$field = Some(value.into());
                    self
                }
            )+
        }

        impl ::std::fmt::Debug for $name {
            /// The names of the arguments that were set: a filter may be
            /// somebody's email.
            fn fmt(&self, formatter: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                let set: Vec<&str> = [$((stringify!($field), self.$field.is_some())),+]
                    .into_iter()
                    .filter_map(|(name, set)| set.then_some(name))
                    .collect();
                formatter.debug_tuple(stringify!($name)).field(&set).finish()
            }
        }

        impl $crate::integrations::payment::api::CallParams for $name {
            fn apply(
                &self,
                call: $crate::integrations::payment::api::Call,
            ) -> $crate::integrations::payment::api::Call {
                call$(.$place(
                    $wire,
                    self.$field.as_ref().map(|value| value as &dyn $crate::integrations::payment::api::Argument),
                ))+
            }
        }
    )+};
}

/// Let an enum of the document be an argument, by its value.
macro_rules! enum_arguments {
    ($($name:ident),+ $(,)?) => {$(
        impl $crate::integrations::payment::api::Argument for $name {
            fn text(&self) -> String {
                self.as_str().to_owned()
            }
        }
    )+};
}

pub(crate) use {call_params, enum_arguments};

#[cfg(test)]
mod tests {
    use reqwest::Method;

    use std::error::Error;

    use axum::body::Bytes;
    use axum::http::HeaderMap;
    use serde_json::{Map, Value};

    use super::{Answer, Call, PaymentClientError};
    use crate::http_client::{HttpClientError, HttpResponse};
    use crate::integrations::payment::PaymentError;

    fn answer(body: &'static str) -> Answer {
        Answer {
            operation: "POST /a".to_owned(),
            response: Box::new(HttpResponse {
                status: 200,
                headers: HeaderMap::new(),
                content: Bytes::from_static(body.as_bytes()),
                url: "http://127.0.0.1/a".parse().expect("url"),
            }),
        }
    }

    #[test]
    fn an_unreadable_answer_is_not_a_refusal() {
        for body in ["<html>s3cret", "[\"s3cret\"]"] {
            let error: PaymentClientError = answer(body)
                .json::<Map<String, Value>>()
                .expect_err("refused");
            assert!(!format!("{error}{error:?}").contains("s3cret"));
            assert_eq!(error.status(), Some(200));
            let error: PaymentError = error.into();
            assert!(!format!("{error}{error:?}").contains("s3cret"));
            assert!(matches!(error, PaymentError::Failed(_)));
            let source: &PaymentClientError = error
                .source()
                .and_then(<dyn Error>::downcast_ref)
                .expect("the source");
            assert!(matches!(source, PaymentClientError::UnexpectedBody { .. }));
        }
    }

    #[test]
    fn only_what_was_never_sent_is_invalid() {
        let lost: PaymentError = PaymentClientError::Http(HttpClientError::ReadTimeout).into();
        assert!(matches!(lost, PaymentError::Failed(_)));
        let refused: PaymentError =
            PaymentClientError::InvalidPathSegment("invalid path segment: ''".to_owned()).into();
        assert!(matches!(refused, PaymentError::Invalid(_)));
    }

    #[test]
    fn a_segment_is_escaped_into_one() {
        let call: Call = Call::new(
            Method::GET,
            "/a/{first}/b/{second}/c",
            &[&"x/y#1 é", &7_i64],
        );
        assert_eq!(call.path, "/a/x%2Fy%231%20%C3%A9/b/7/c");
        assert_eq!(call.operation(), "GET /a/{first}/b/{second}/c");
        assert!(call.invalid.is_none());
        assert_eq!(call.query, None);
        assert_eq!(call.query("q", None).query, Some(Vec::new()));
    }

    #[test]
    fn a_dot_segment_is_refused() {
        for segment in ["", ".", ".."] {
            let call: Call = Call::new(Method::DELETE, "/a/{id}", &[&segment]);
            assert!(matches!(
                call.invalid,
                Some(PaymentClientError::InvalidPathSegment(_))
            ));
        }
    }
}
