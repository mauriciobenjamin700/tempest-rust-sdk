//! A typed client for the Stripe resources a payments flow uses.
//!
//! One generic [`StripeResource`] with the verbs Stripe gives every
//! resource, request parameters as JSON objects form-encoded by
//! [`form_encode`], and an `Idempotency-Key` on every write, because
//! retrying a charge without one is how a customer gets billed twice.

use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;

use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use uuid::Uuid;

use super::environment::STRIPE_IDEMPOTENCY_HEADER;
use super::schemas::{
    StripeCheckoutSession, StripeCustomer, StripeDeleted, StripeEventObject, StripeInvoice,
    StripeList, StripeModel, StripePaymentIntent, StripePrice, StripeProduct, StripeRefund,
    StripeSubscription,
};
use crate::http_client::{
    HttpClient, HttpClientError, HttpResponse, RequestBody, RequestOptions, form_encode, reqwest,
};
use crate::python::{is_truthy, quote, repr_str, str_value};

/// Stripe answered with an error: the envelope's fields, typed.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct StripeError {
    /// Stripe's human-readable message.
    pub message: String,
    /// The HTTP status.
    pub status_code: u16,
    /// `card_error`, `invalid_request_error`, `api_error`,
    /// `idempotency_error`, `rate_limit_error`.
    pub error_type: String,
    /// Stripe's code (`card_declined`).
    pub code: String,
    /// The parameter Stripe blames, when it names one.
    pub param: String,
    /// The issuer's reason, for a declined card.
    pub decline_code: String,
    /// Stripe's request id, the one their support asks for.
    pub request_id: String,
    /// The decoded error body. Not shown by `Debug`: it can carry a payment
    /// intent, client secret included.
    pub payload: Map<String, Value>,
}

impl fmt::Display for StripeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl fmt::Debug for StripeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeError")
            .field("message", &self.message)
            .field("status_code", &self.status_code)
            .field("error_type", &self.error_type)
            .field("code", &self.code)
            .field("param", &self.param)
            .field("decline_code", &self.decline_code)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

impl std::error::Error for StripeError {}

/// A successful body that is not the kind of object the call asked for: it
/// did not come from the endpoint the resource addresses.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct StripeObjectMismatchError {
    /// The `object` value the resource expects.
    pub expected_object: String,
    /// The `object` value in the body; empty when missing or not a text.
    pub received_object: String,
    /// The (successful) HTTP status.
    pub status_code: u16,
    /// Stripe's request id.
    pub request_id: String,
    /// The decoded body, not shown by `Debug`.
    pub payload: Map<String, Value>,
}

impl fmt::Display for StripeObjectMismatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Stripe returned object {} where {} was expected",
            repr_str(&self.received_object),
            repr_str(&self.expected_object)
        )
    }
}

impl fmt::Debug for StripeObjectMismatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeObjectMismatchError")
            .field("expected_object", &self.expected_object)
            .field("received_object", &self.received_object)
            .field("status_code", &self.status_code)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

impl std::error::Error for StripeObjectMismatchError {}

/// Why a [`StripeClient`] call failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum StripeClientError {
    /// An argument refused before anything is sent: an id that would address
    /// another path, or parameters that are not an object.
    Invalid(String),
    /// No answer: a transport, timeout or circuit breaker failure. Whether a
    /// write was applied is an open question; repeat it with the **same**
    /// idempotency key.
    Http(HttpClientError),
    /// Stripe answered `4xx` or `5xx`.
    Api(Box<StripeError>),
    /// Stripe answered another kind of object.
    ObjectMismatch(Box<StripeObjectMismatchError>),
    /// The object does not have the shape of the resource's type.
    Decode(serde_json::Error),
}

impl fmt::Display for StripeClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Http(error) => error.fmt(formatter),
            Self::Api(error) => error.fmt(formatter),
            Self::ObjectMismatch(error) => error.fmt(formatter),
            Self::Decode(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for StripeClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(_) => None,
            Self::Http(error) => Some(error),
            Self::Api(error) => Some(error.as_ref()),
            Self::ObjectMismatch(error) => Some(error.as_ref()),
            Self::Decode(error) => Some(error),
        }
    }
}

/// Escape an object id into exactly one path segment. `.` and `..` survive
/// percent-encoding and would be resolved into another path, under the same
/// secret key.
fn path_segment(resource_id: &str) -> Result<String, StripeClientError> {
    if matches!(resource_id, "" | "." | "..") {
        return Err(StripeClientError::Invalid(format!(
            "invalid Stripe object id: {}",
            repr_str(resource_id)
        )));
    }
    Ok(quote(resource_id, b""))
}

fn form(params: &Value) -> Result<Vec<(String, String)>, StripeClientError> {
    if params.is_object() || params.is_null() {
        Ok(form_encode(params))
    } else {
        Err(StripeClientError::Invalid(
            "Stripe parameters must be a JSON object".to_owned(),
        ))
    }
}

fn decode<T: DeserializeOwned>(body: Map<String, Value>) -> Result<T, StripeClientError> {
    serde_json::from_value(Value::Object(body)).map_err(StripeClientError::Decode)
}

/// The keyword arguments of [`StripeClient::request`].
#[derive(Debug, Clone, Default)]
pub struct StripeRequestOptions {
    /// Query parameters, nested as in a body: `{"expand": ["customer"]}`.
    pub params: Option<Value>,
    /// The request body, form-encoded.
    pub data: Option<Value>,
    /// Sent on every method but `GET`; `None` or empty generates a UUID4.
    pub idempotency_key: Option<String>,
    /// The `object` value a successful body must carry; `None` skips the
    /// check.
    pub expected_object: Option<String>,
}

/// The keyword arguments of [`StripeResource::auto_paginate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripePaginateOptions {
    /// Objects per request. Stripe caps it at `100`, the default.
    pub page_size: u32,
}

impl Default for StripePaginateOptions {
    fn default() -> Self {
        Self { page_size: 100 }
    }
}

/// The calls Stripe gives every resource, typed to one object.
///
/// [`StripeClient`] has the ones a payments flow needs. For another one,
/// build it over the same client:
///
/// ```
/// use tempest_rust_sdk::integrations::payment::stripe::{
///     StripeClient, StripeObject, StripeResource,
/// };
///
/// fn disputes(client: &StripeClient) -> StripeResource<StripeObject> {
///     StripeResource::new(client, "disputes", Some("dispute"))
/// }
/// ```
pub struct StripeResource<T> {
    http: HttpClient,
    path: String,
    object_type: Option<String>,
    model: PhantomData<fn() -> T>,
}

impl<T> Clone for StripeResource<T> {
    fn clone(&self) -> Self {
        Self {
            http: self.http.clone(),
            path: self.path.clone(),
            object_type: self.object_type.clone(),
            model: PhantomData,
        }
    }
}

impl<T> fmt::Debug for StripeResource<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripeResource")
            .field("path", &self.path)
            .field("object_type", &self.object_type)
            .finish_non_exhaustive()
    }
}

impl<T: StripeModel> StripeResource<T> {
    /// A resource under `/v1/{path}` whose single-object answers must carry
    /// `object_type` in `object`; `None` skips the check.
    #[must_use]
    pub fn new(client: &StripeClient, path: &str, object_type: Option<&str>) -> Self {
        Self::over(&client.http, path, object_type)
    }

    fn over(http: &HttpClient, path: &str, object_type: Option<&str>) -> Self {
        Self {
            http: http.clone(),
            path: path.to_owned(),
            object_type: object_type.map(str::to_owned),
            model: PhantomData,
        }
    }

    async fn write(
        &self,
        method: Method,
        path: String,
        data: Option<Value>,
        idempotency_key: Option<&str>,
    ) -> Result<Map<String, Value>, StripeClientError> {
        let options: StripeRequestOptions = StripeRequestOptions {
            data,
            idempotency_key: idempotency_key.map(str::to_owned),
            expected_object: self.object_type.clone(),
            ..StripeRequestOptions::default()
        };
        send(&self.http, method, &path, options).await
    }

    /// Create the resource.
    ///
    /// `params` nests freely: `{"metadata": {"order": "1042"}}` goes out as
    /// `metadata[order]=1042`. `idempotency_key` collapses a retry onto the
    /// first attempt; `None` generates one, which covers the retries of this
    /// call only. Pass your own (the order id) to cover a repeated request.
    ///
    /// # Errors
    ///
    /// [`StripeClientError`].
    pub async fn create(
        &self,
        params: &Value,
        idempotency_key: Option<&str>,
    ) -> Result<T, StripeClientError> {
        let path: String = format!("/v1/{}", self.path);
        decode(
            self.write(Method::POST, path, Some(params.clone()), idempotency_key)
                .await?,
        )
    }

    /// Read one object by id. `params` is the query:
    /// `{"expand": ["customer"]}` inlines an expandable field.
    ///
    /// # Errors
    ///
    /// [`StripeClientError`], [`Api`](StripeClientError::Api) with `404` for
    /// an unknown id included.
    pub async fn retrieve(
        &self,
        resource_id: &str,
        params: Option<&Value>,
    ) -> Result<T, StripeClientError> {
        let path: String = format!("/v1/{}/{}", self.path, path_segment(resource_id)?);
        let options: StripeRequestOptions = StripeRequestOptions {
            params: params.cloned(),
            expected_object: self.object_type.clone(),
            ..StripeRequestOptions::default()
        };
        decode(send(&self.http, Method::GET, &path, options).await?)
    }

    /// Update one object with the fields in `params`. For `idempotency_key`,
    /// see [`create`](Self::create).
    ///
    /// # Errors
    ///
    /// [`StripeClientError`].
    pub async fn update(
        &self,
        resource_id: &str,
        params: &Value,
        idempotency_key: Option<&str>,
    ) -> Result<T, StripeClientError> {
        let path: String = format!("/v1/{}/{}", self.path, path_segment(resource_id)?);
        decode(
            self.write(Method::POST, path, Some(params.clone()), idempotency_key)
                .await?,
        )
    }

    /// Delete one object.
    ///
    /// # Errors
    ///
    /// [`StripeClientError`].
    pub async fn delete(&self, resource_id: &str) -> Result<StripeDeleted, StripeClientError> {
        let path: String = format!("/v1/{}/{}", self.path, path_segment(resource_id)?);
        decode(self.write(Method::DELETE, path, None, None).await?)
    }

    /// Read one page. `params` is the query: `limit` (1 to 100),
    /// `starting_after` and the resource's own filters.
    ///
    /// # Errors
    ///
    /// [`StripeClientError`].
    pub async fn list(&self, params: Option<&Value>) -> Result<StripeList<T>, StripeClientError> {
        let path: String = format!("/v1/{}", self.path);
        let options: StripeRequestOptions = StripeRequestOptions {
            params: params.cloned(),
            ..StripeRequestOptions::default()
        };
        decode(send(&self.http, Method::GET, &path, options).await?)
    }

    /// Walk every page, one object at a time, newest first. `params` filters
    /// every page; its `limit` is replaced by the page size.
    ///
    /// The cursor is the last item's id, not an offset, so the walk stays
    /// correct while objects are being created.
    #[must_use]
    pub fn auto_paginate(
        &self,
        params: Option<&Value>,
        options: StripePaginateOptions,
    ) -> StripePager<T> {
        let mut query: Value = params
            .cloned()
            .filter(|params| !params.is_null())
            .unwrap_or_else(|| Value::Object(Map::new()));
        if let Some(entries) = query.as_object_mut() {
            entries.insert("limit".to_owned(), options.page_size.into());
        }
        StripePager {
            resource: self.clone(),
            query: Some(query),
            page: VecDeque::new(),
        }
    }
}

/// The walk of [`StripeResource::auto_paginate`]: a page is requested only
/// when the previous one is used up.
///
/// ```no_run
/// # use tempest_rust_sdk::integrations::payment::stripe::{StripeClient, StripeClientError};
/// # async fn run(stripe: StripeClient) -> Result<(), StripeClientError> {
/// let mut customers = stripe.customers.auto_paginate(None, Default::default());
/// while let Some(customer) = customers.next().await {
///     println!("{}", customer?.id);
/// }
/// # Ok(())
/// # }
/// ```
pub struct StripePager<T> {
    resource: StripeResource<T>,
    query: Option<Value>,
    page: VecDeque<T>,
}

impl<T> fmt::Debug for StripePager<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StripePager")
            .field("resource", &self.resource)
            .field("buffered", &self.page.len())
            .field("done", &self.query.is_none())
            .finish()
    }
}

impl<T: StripeModel> StripePager<T> {
    /// The next object; `None` after the last one. A failed page request is
    /// yielded once and ends the walk.
    pub async fn next(&mut self) -> Option<Result<T, StripeClientError>> {
        if self.page.is_empty() {
            let mut query: Value = self.query.take()?;
            let page: StripeList<T> = match self.resource.list(Some(&query)).await {
                Ok(page) => page,
                Err(error) => return Some(Err(error)),
            };
            if page.has_more
                && let Some(last) = page.data.last()
                && let Some(entries) = query.as_object_mut()
            {
                entries.insert("starting_after".to_owned(), last.id().into());
                self.query = Some(query);
            }
            self.page = page.data.into();
        }
        self.page.pop_front().map(Ok)
    }
}

/// Typed entry point for the Stripe resources a payments flow needs.
///
/// Build it over [`stripe_http_client`](super::stripe_http_client), which
/// carries the key, the pinned version, the retries and the circuit breaker.
/// Cheap to clone.
#[derive(Debug, Clone)]
pub struct StripeClient {
    http: HttpClient,
    /// `/v1/customers`.
    pub customers: StripeResource<StripeCustomer>,
    /// `/v1/payment_intents`.
    pub payment_intents: StripeResource<StripePaymentIntent>,
    /// `/v1/refunds`.
    pub refunds: StripeResource<StripeRefund>,
    /// `/v1/products`.
    pub products: StripeResource<StripeProduct>,
    /// `/v1/prices`.
    pub prices: StripeResource<StripePrice>,
    /// `/v1/subscriptions`.
    pub subscriptions: StripeResource<StripeSubscription>,
    /// `/v1/invoices`.
    pub invoices: StripeResource<StripeInvoice>,
    /// `/v1/checkout/sessions`.
    pub checkout_sessions: StripeResource<StripeCheckoutSession>,
    /// `/v1/events`.
    pub events: StripeResource<StripeEventObject>,
}

impl StripeClient {
    /// The client over an [`HttpClient`] already configured for Stripe.
    #[must_use]
    pub fn new(http: HttpClient) -> Self {
        Self {
            customers: StripeResource::over(&http, "customers", Some("customer")),
            payment_intents: StripeResource::over(&http, "payment_intents", Some("payment_intent")),
            refunds: StripeResource::over(&http, "refunds", Some("refund")),
            products: StripeResource::over(&http, "products", Some("product")),
            prices: StripeResource::over(&http, "prices", Some("price")),
            subscriptions: StripeResource::over(&http, "subscriptions", Some("subscription")),
            invoices: StripeResource::over(&http, "invoices", Some("invoice")),
            checkout_sessions: StripeResource::over(
                &http,
                "checkout/sessions",
                Some("checkout.session"),
            ),
            events: StripeResource::over(&http, "events", Some("event")),
            http,
        }
    }

    /// Perform one Stripe call and answer the decoded body: the way to an
    /// action no resource has, such as
    /// `/v1/payment_intents/{id}/capture`.
    ///
    /// A body that is JSON but not an object comes back under `data`, and
    /// one that is not JSON as an empty object.
    ///
    /// # Errors
    ///
    /// [`StripeClientError`].
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        options: StripeRequestOptions,
    ) -> Result<Map<String, Value>, StripeClientError> {
        send(&self.http, method, path, options).await
    }
}

async fn send(
    http: &HttpClient,
    method: Method,
    path: &str,
    options: StripeRequestOptions,
) -> Result<Map<String, Value>, StripeClientError> {
    let mut headers: Vec<(String, String)> = Vec::new();
    if method != Method::GET {
        let key: String = options
            .idempotency_key
            .filter(|key| !key.is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        headers.push((STRIPE_IDEMPOTENCY_HEADER.to_owned(), key));
    }
    let params: Vec<(String, String)> = form(&options.params.unwrap_or_default())?;
    let request: RequestOptions = RequestOptions {
        params: (!params.is_empty()).then_some(params),
        body: options
            .data
            .map(|data| form(&data))
            .transpose()?
            .map(RequestBody::Form),
        headers,
        ..RequestOptions::default()
    };
    let response: HttpResponse = http
        .request(method, path, request)
        .await
        .map_err(StripeClientError::Http)?;
    let status_code: u16 = response.status;
    let request_id: String = response
        .headers
        .get("Request-Id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let payload: Value = response
        .json()
        .unwrap_or_else(|_| Value::Object(Map::new()));
    if status_code >= 400 {
        return Err(StripeClientError::Api(Box::new(error_from(
            status_code,
            payload,
            request_id,
        ))));
    }
    let body: Map<String, Value> = match payload {
        Value::Object(body) => body,
        other => Map::from_iter([("data".to_owned(), other)]),
    };
    if let Some(expected_object) = options.expected_object {
        let received_object: &str = body
            .get("object")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if body.get("object").and_then(Value::as_str) != Some(expected_object.as_str()) {
            return Err(StripeClientError::ObjectMismatch(Box::new(
                StripeObjectMismatchError {
                    received_object: received_object.to_owned(),
                    expected_object,
                    status_code,
                    request_id,
                    payload: body,
                },
            )));
        }
    }
    Ok(body)
}

fn error_from(status_code: u16, payload: Value, request_id: String) -> StripeError {
    let payload: Map<String, Value> = match payload {
        Value::Object(payload) => payload,
        _ => Map::new(),
    };
    let field = |name: &str| -> Option<&Value> { payload.get("error")?.as_object()?.get(name) };
    let text = |name: &str| -> String {
        field(name)
            .filter(|value| !value.is_null())
            .map(str_value)
            .unwrap_or_default()
    };
    StripeError {
        message: field("message")
            .filter(|value| is_truthy(value))
            .map_or_else(
                || format!("Stripe request failed ({status_code})"),
                str_value,
            ),
        status_code,
        error_type: text("type"),
        code: text("code"),
        param: text("param"),
        decline_code: text("decline_code"),
        request_id,
        payload,
    }
}
